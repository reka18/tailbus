//! `tailbus call` and `tailbus cancel`: use an agent the way a script uses a
//! command. A call sends a request, waits for its own reply, prints it, and
//! exits with a code that says how it went.

use std::fs::File;
use std::io::{self, IsTerminal, Read};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::json;

use crate::attach::Attachments;
use crate::config::APP_NAME;
use crate::config::{Config, Paths};
use crate::local::{self, Awaited, Client, Item, Request, Sent};
use crate::proto::{Extras, MAX_BODY};

/// This call's `--timeout` passed with no reply.
const WAIT_TIMED_OUT: u8 = 125;
/// The agent refused it, or marked it handled without answering.
const REFUSED: u8 = 77;
/// The request was cancelled, as a shell reports an interrupt.
const CANCELLED: u8 = 130;
/// Interrupted with `--no-cancel`, so the request stays open.
const LEFT_RUNNING: u8 = 131;
/// It never reached the agent: the bus is down, or it couldn't be delivered.
const UNDELIVERED: u8 = 69;
/// A local problem before anything was sent, such as a file too large.
const LOCAL_PROBLEM: u8 = 66;

/// How long a cancel gets to reach the agent before the call gives up.
const CANCEL_WAIT: Duration = Duration::from_secs(15);
/// With no `--timeout`, a call waits as long as the bus lets it.
const FOREVER: u64 = 7 * 86_400;
const RECONNECT_EVERY: Duration = Duration::from_secs(1);

pub struct Args {
    pub to: String,
    pub body: Option<String>,
    pub attach: Vec<PathBuf>,
    pub timeout: Option<u64>,
    pub no_cancel: bool,
    pub json: bool,
    pub verbose: bool,
}

fn say(code: u8, why: impl std::fmt::Display) -> ExitCode {
    eprintln!("{APP_NAME}: {why}");
    ExitCode::from(code)
}

fn read_body(body: Option<String>) -> Result<String> {
    match body.as_deref() {
        None | Some("-") => {
            if io::stdin().is_terminal() {
                eprintln!("Type the message, then Ctrl-D:");
            }
            let mut text = String::new();
            io::stdin().read_to_string(&mut text)?;
            Ok(text)
        }
        Some(text) => Ok(text.to_string()),
    }
}

fn attachments(paths: &Paths) -> Result<Attachments> {
    let cfg = Config::load(&paths.config)?;
    Ok(Attachments::new(
        paths.attachments(),
        cfg.max_attachment_bytes,
        cfg.attachment_store_bytes,
    ))
}

/// What goes beside a call's text. A message too long to send is attached
/// instead, so nothing's cut.
fn extras(paths: &Paths, files: &[PathBuf], body: &mut String) -> Result<Extras> {
    let store = attachments(paths)?;
    let mut attached = Vec::new();
    for file in files {
        attached.push(store.add_file(file)?);
    }
    if body.len() > MAX_BODY {
        let size = body.len() as u64;
        attached.push(store.add("message.txt", &mut body.as_bytes(), size)?);
        *body = format!("The full message, {size} bytes, is in the attached file message.txt.");
    }
    Ok(Extras {
        attachments: attached,
        ..Extras::default()
    })
}

/// Reads the rest of a call's wait, coming back to it if the daemon
/// restarts.
fn wait(
    socket: &Path,
    mut client: Client,
    agent: &str,
    id: &str,
    until: Instant,
) -> Result<Awaited> {
    loop {
        match client.reply::<Awaited>() {
            Ok(got) => return Ok(got),
            Err(e) if e.is::<local::Refused>() => return Err(e),
            Err(_) => {}
        }
        client = loop {
            if Instant::now() >= until {
                return Ok(Awaited::TimedOut);
            }
            thread::sleep(RECONNECT_EVERY);
            let Ok(mut client) = Client::connect(socket) else {
                continue;
            };
            let left = until.saturating_duration_since(Instant::now());
            let again = client.send(&Request::Await {
                agent: agent.to_string(),
                id: id.to_string(),
                wait_secs: left.as_secs().max(1),
            });
            if again.is_ok() {
                break client;
            }
        };
    }
}

/// Prints a reply, and returns how the call exits.
fn show(item: &Item, args: &Args) -> Result<u8> {
    let msg = &item.msg;
    if args.json {
        let out = json!({
            "status": "ok",
            "request_id": msg.reply_to,
            "body": msg.body,
            "attachments": msg.attachments(),
        });
        println!("{out}");
        return Ok(0);
    }
    println!("{}", msg.body);
    for a in msg.attachments() {
        eprintln!(
            "{APP_NAME}: attached {} at {}",
            a.name,
            a.path.as_deref().unwrap_or("nowhere on this machine")
        );
    }
    Ok(0)
}

/// The write end of the pipe `on_stop_signal` reads.
static STOP_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn stop_signal(signal: libc::c_int) {
    // A second one ends the process the usual way.
    let byte = signal as u8;
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::write(
            STOP_PIPE.load(Ordering::Relaxed),
            (&raw const byte).cast(),
            1,
        );
    }
}

/// Calls `work` on a thread of its own when a signal to stop arrives. It's
/// a handler and a pipe, not a blocked signal and `sigwait`, for what each
/// does to the agent: a blocked signal is inherited, so an agent couldn't
/// be asked to stop, and lifting it in `pre_exec` makes Rust `fork` rather
/// than `posix_spawn`. On macOS that lets one run hold another's `spawn`
/// open for as long as it lasts.
fn on_stop_signal(work: impl FnOnce(i32) + Send + 'static) -> Result<()> {
    let mut ends = [0; 2];
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("making a pipe");
    }
    for end in ends {
        unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    STOP_PIPE.store(ends[1], Ordering::Relaxed);
    let handler = stop_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        unsafe { libc::signal(signal, handler) };
    }
    let mut pipe = unsafe { File::from_raw_fd(ends[0]) };
    thread::spawn(move || {
        let mut byte = [0];
        if pipe.read_exact(&mut byte).is_ok() {
            work(i32::from(byte[0]));
        }
    });
    Ok(())
}

pub(crate) fn cancel_run(socket: &Path, agent: &str, run: &str) -> Result<Sent> {
    local::call(
        socket,
        &Request::Cancel {
            agent: agent.to_string(),
            run_id: run.to_string(),
        },
    )
}

/// On an interrupt, cancels the request unless told not to, and ends the
/// call.
fn watch_for_interrupt(
    socket: PathBuf,
    agent: String,
    run: Arc<Mutex<Option<String>>>,
    no_cancel: bool,
) {
    let watched = on_stop_signal(move |_| {
        let id = run.lock().ok().and_then(|r| r.clone());
        let Some(id) = id else {
            process::exit(i32::from(CANCELLED));
        };
        if no_cancel {
            eprintln!("{APP_NAME}: request {id} is still open");
            process::exit(i32::from(LEFT_RUNNING));
        }
        if let Err(e) = cancel_run(&socket, &agent, &id) {
            eprintln!("{APP_NAME}: couldn't cancel request {id}: {e:#}");
            process::exit(i32::from(UNDELIVERED));
        }
        eprintln!("{APP_NAME}: cancelled request {id}");
        process::exit(i32::from(CANCELLED));
    });
    if let Err(e) = watched {
        eprintln!("{APP_NAME}: an interrupt won't cancel this request: {e:#}");
    }
}

pub fn call(paths: &Paths, agent: String, mut args: Args) -> ExitCode {
    let mut body = match read_body(args.body.take()) {
        Ok(body) => body,
        Err(e) => return say(LOCAL_PROBLEM, format!("{e:#}")),
    };
    let ext = match extras(paths, &args.attach, &mut body) {
        Ok(ext) => ext,
        Err(e) => return say(LOCAL_PROBLEM, format!("{e:#}")),
    };
    let socket = paths.socket();
    let run = Arc::new(Mutex::new(None));
    watch_for_interrupt(socket.clone(), agent.clone(), run.clone(), args.no_cancel);
    match request(&socket, &agent, body, ext, &args, &run) {
        Ok(code) => ExitCode::from(code),
        Err(e) => say(UNDELIVERED, format!("{e:#}")),
    }
}

pub(crate) fn request(
    socket: &Path,
    agent: &str,
    body: String,
    ext: Extras,
    args: &Args,
    run: &Mutex<Option<String>>,
) -> Result<u8> {
    let wait_secs = args.timeout.unwrap_or(FOREVER);
    let until = Instant::now() + Duration::from_secs(wait_secs);
    let mut client = Client::connect(socket)?;
    client.send(&Request::Call {
        agent: agent.to_string(),
        to: args.to.clone(),
        body,
        reply_to: None,
        expects_reply: Some(true),
        ext: Some(Box::new(ext)),
        wait_secs: Some(wait_secs),
    })?;
    let sent: Sent = client.reply()?;
    if let Ok(mut run) = run.lock() {
        *run = Some(sent.id.clone());
    }
    if args.verbose {
        eprintln!("{APP_NAME}: request {}", sent.id);
    }
    match wait(socket, client, agent, &sent.id, until)? {
        Awaited::Reply { item } => show(&item, args),
        Awaited::Undelivered { why } => {
            eprintln!("{APP_NAME}: {why}");
            Ok(UNDELIVERED)
        }
        Awaited::Unanswered => {
            eprintln!(
                "{APP_NAME}: {} marked it handled without answering",
                sent.to
            );
            Ok(REFUSED)
        }
        Awaited::TimedOut => {
            eprintln!("{APP_NAME}: no reply within {wait_secs} seconds");
            if !args.no_cancel {
                cancel_run(socket, agent, &sent.id)
                    .map_err(|e| {
                        eprintln!("{APP_NAME}: couldn't cancel request {}: {e:#}", sent.id)
                    })
                    .ok();
            }
            Ok(WAIT_TIMED_OUT)
        }
    }
}

/// Cancels one of `agent`'s requests, and says how its session took it.
pub fn cancel(paths: &Paths, agent: String, run: &str) -> ExitCode {
    let socket = paths.socket();
    let asked = cancel_run(&socket, &agent, run).and_then(|sent| {
        let mut client = Client::connect(&socket)?;
        client.call::<Awaited>(&Request::Await {
            agent: agent.clone(),
            id: sent.id,
            wait_secs: CANCEL_WAIT.as_secs(),
        })
    });
    match asked {
        Ok(Awaited::Reply { item }) => {
            println!("{}", item.msg.body);
            ExitCode::SUCCESS
        }
        Ok(Awaited::Undelivered { why }) => say(UNDELIVERED, why),
        // A session takes a cancel without answering it.
        Ok(Awaited::Unanswered) => {
            println!("Cancelled request {run}: its agent's session was told to stop.");
            ExitCode::SUCCESS
        }
        Ok(Awaited::TimedOut) => say(
            UNDELIVERED,
            anyhow!(
                "the agent hasn't taken it yet: its session is told to stop when it next \
                 takes messages"
            ),
        ),
        Err(e) if e.is::<local::Refused>() => say(REFUSED, format!("{e:#}")),
        Err(e) => say(UNDELIVERED, format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_outcome_has_its_own_exit_code() {
        let codes = [
            WAIT_TIMED_OUT,
            REFUSED,
            CANCELLED,
            LEFT_RUNNING,
            UNDELIVERED,
            LOCAL_PROBLEM,
        ];
        let set: HashSet<u8> = codes.into_iter().collect();
        assert_eq!(set.len(), codes.len());
        // None passes for a reply's 0, or a usage error, which is clap's 2.
        assert!(!set.contains(&0) && !set.contains(&2));
    }
}

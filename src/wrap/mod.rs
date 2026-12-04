//! The tailbus terminal: `tailbus @name codex|gemini [args…]`.
//!
//! Neither Codex nor Gemini can be woken for a message from outside, so
//! tailbus runs the app on a pseudo-terminal of its own and passes every
//! byte through both ways unchanged. The app's hooks tell it when a turn
//! starts and ends and when a permission prompt is open, and it watches
//! the bus for messages to the agent. When one is waiting, the session is
//! idle, no prompt is open and the user hasn't typed for a moment, it types
//! one line in, as a paste, and presses Enter: the session then takes the
//! message with `msg_recv`.

pub mod apps;
pub mod core;
pub mod hook;
mod term;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use self::core::{App, Core, Signal};
use crate::config::{APP_NAME, Paths, app};
use crate::local::{self, Client, Request, Seen, Waiting};
use crate::util;

/// What a hook tells the terminal, one JSON line on its socket.
#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub event: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub model: Option<String>,
    /// Gemini's Notification: which kind.
    #[serde(default)]
    pub notification_type: Option<String>,
}

/// The terminal's answer: who the session is, so the hook can hand it
/// what's waiting.
#[derive(Debug, Serialize, Deserialize)]
pub struct Answer {
    pub agent: String,
    pub session: String,
    /// The daemon's socket.
    pub socket: PathBuf,
    /// The terminal's process.
    pub pid: u32,
    /// The turn starting is one the user started, not one a prompt typed
    /// in by the terminal started.
    pub typed: bool,
}

fn var(name: &str) -> String {
    format!("{}_{name}", app().env[0])
}

/// Finds `word`'s program where a shell would, then where installers put
/// it that a shell started without a login PATH misses.
pub fn find_app(word: &str) -> Result<PathBuf> {
    crate::setup::find_program(word).with_context(|| {
        format!("can't find the `{word}` command: install it, or put it on your PATH")
    })
}

/// Files that last only as long as the terminal.
struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

/// Marks in the state folder that Codex's hooks have run once, so they're
/// trusted, and that the user was told how to trust them.
fn codex_marks(paths: &Paths) -> (PathBuf, PathBuf) {
    (
        paths.state.join("codex-hooks-ran"),
        paths.state.join("codex-hooks-told"),
    )
}

/// Runs `app` in a tailbus terminal as `name`, or as the folder's name.
/// Returns the app's exit status.
pub fn run(app_kind: App, name: Option<String>, args: Vec<OsString>) -> Result<i32> {
    let program = find_app(app_kind.word())?;
    let paths = Paths::find()?;
    paths.make_state_dir()?;
    paths.check_socket()?;
    let socket = paths.socket();
    let agent = match &name {
        Some(n) => n.clone(),
        None => util::derive_agent_name(&env::current_dir()?),
    };
    let pid = std::process::id();
    let session = format!("wrap-{pid}-{}", util::new_id());
    let bin = crate::setup::installed_exe(&paths)
        .or_else(|_| env::current_exe())
        .context("finding the tailbus binary the app's hooks run")?;
    let wrap = paths.state.join(format!("wrap-{pid}.sock"));
    if wrap.as_os_str().len() >= 104 {
        bail!(
            "{APP_NAME}'s state folder's path is too long for its terminal's socket: {}",
            wrap.display()
        );
    }
    let _ = fs::remove_file(&wrap);
    let listener =
        UnixListener::bind(&wrap).with_context(|| format!("listening on {}", wrap.display()))?;
    fs::set_permissions(&wrap, fs::Permissions::from_mode(0o600))?;
    let mut cleanup = Cleanup(vec![wrap.clone()]);

    // What the MCP server needs to be this session's: Codex starts it with
    // only a few of its own variables.
    let mut server_env = vec![
        (var("AGENT"), agent.clone()),
        (var("SESSION"), session.clone()),
    ];
    for key in [
        var("HOME"),
        "XDG_STATE_HOME".into(),
        "XDG_CONFIG_HOME".into(),
    ] {
        if let Some(v) = env::var_os(&key).filter(|v| !v.is_empty()) {
            server_env.push((key, v.to_string_lossy().into_owned()));
        }
    }
    let plan = apps::Plan {
        bin: bin.clone(),
        wrap: wrap.clone(),
        server_env,
    };

    let mut cmd = Command::new(&program);
    if let Some(n) = &name {
        cmd.env(var("AGENT"), n);
    }
    cmd.env(var("BIN"), &bin)
        .env(var("WRAP"), &wrap)
        .env("TERM", "xterm-256color");
    let mut idle_when_quiet = false;
    match app_kind {
        App::Codex => {
            cmd.env("CODEX_TUI_DISABLE_KEYBOARD_ENHANCEMENT", "1");
            cmd.args(apps::codex_args(&plan));
            let (ran, told) = codex_marks(&paths);
            let bin_text = bin.to_string_lossy().into_owned();
            idle_when_quiet = fs::read_to_string(&ran).is_ok_and(|b| b == bin_text);
            // Told again once the keep-out hook came, which needs trust too.
            let told_text = format!("{bin_text}\nkeep-out");
            if fs::read_to_string(&told).map_or(true, |b| b != told_text) {
                eprintln!(
                    "{APP_NAME}: Codex asks you to review {APP_NAME}'s hooks the first time. Choose \
                     \"Trust all and continue\" (or trust them in /hooks): they tell {APP_NAME} \
                     when the session is idle, so it can type in a prompt when a message arrives, \
                     and keep the session out of {APP_NAME}'s own state and secrets. Codex runs \
                     no hook it doesn't trust."
                );
                let _ = fs::write(&told, &told_text);
            }
        }
        App::Gemini => {
            let real = apps::gemini_defaults_path(
                env::var("GEMINI_CLI_SYSTEM_DEFAULTS_PATH").ok().as_deref(),
                env::var("GEMINI_CLI_SYSTEM_SETTINGS_PATH").ok().as_deref(),
                cfg!(target_os = "macos"),
            );
            let base = fs::read_to_string(&real)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok());
            let settings = apps::gemini_settings(&plan, base);
            let file = paths.state.join(format!("wrap-{pid}-gemini.json"));
            fs::write(&file, serde_json::to_string_pretty(&settings)?)?;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
            cleanup.0.push(file.clone());
            cmd.env("GEMINI_CLI_SYSTEM_DEFAULTS_PATH", &file);
        }
    }
    cmd.args(&args);

    let core = Arc::new(Mutex::new(Core::new(Instant::now(), idle_when_quiet)));
    let who = Arc::new(Answer {
        agent: agent.clone(),
        session: session.clone(),
        socket: socket.clone(),
        pid,
        typed: true,
    });
    {
        let (core, who, paths) = (core.clone(), who.clone(), paths.clone());
        thread::spawn(move || listen(listener, app_kind, &core, &who, &paths, &bin));
    }
    {
        let (core, who) = (core.clone(), who.clone());
        thread::spawn(move || watch(&core, &who));
    }

    let mut signals = term::Signals::catch()?;
    let size = term::window_size(0);
    let mut pty =
        term::Pty::spawn(cmd, size).with_context(|| format!("starting {}", program.display()))?;
    let raw = term::RawMode::enter()?;
    let status = pump(&mut pty, &mut signals, app_kind, &core, &who);
    drop(raw);
    drop(cleanup);
    status
}

/// Passes bytes both ways until the app exits, typing a prompt in when the
/// state says to. Returns the app's exit status.
fn pump(
    pty: &mut term::Pty,
    signals: &mut term::Signals,
    app_kind: App,
    core: &Mutex<Core>,
    who: &Answer,
) -> Result<i32> {
    let master = pty.master.as_raw_fd();
    let mut stdin_open = true;
    let mut buf = vec![0u8; 16 * 1024];
    let mut enter_at: Option<Instant> = None;
    let mut exited: Option<std::process::ExitStatus> = None;
    let mut exited_at: Option<Instant> = None;
    loop {
        let fds = if stdin_open {
            vec![master, signals.fd(), 0]
        } else {
            vec![master, signals.fd()]
        };
        let ready = term::poll_read(&fds, 50);
        let now = Instant::now();
        if ready[0] {
            match term::read_some(master, &mut buf) {
                Some(0) => {}
                Some(n) => {
                    lock(core).output(now);
                    let _ = term::write_all(1, &buf[..n]);
                }
                // The app and everything it started closed the terminal.
                None => break,
            }
        }
        if ready[1] {
            for sig in signals.take() {
                if sig == libc::SIGWINCH {
                    if let Some(ws) = term::window_size(0) {
                        term::set_window_size(master, &ws);
                    }
                } else {
                    unsafe {
                        libc::kill(pty.child.id() as libc::pid_t, sig);
                    }
                }
            }
        }
        if stdin_open && ready.get(2).copied().unwrap_or(false) {
            match term::read_some(0, &mut buf) {
                Some(0) => {}
                Some(n) => {
                    lock(core).key(now);
                    let _ = term::write_all(master, &buf[..n]);
                }
                None => stdin_open = false,
            }
        }
        if let Some(at) = enter_at
            && now >= at
        {
            enter_at = None;
            let _ = term::write_all(master, b"\r");
        }
        let tick = lock(core).tick(now);
        if tick.ended {
            turn_ended(who);
        }
        if let Some(line) = tick.inject {
            let _ = term::write_all(master, &core::paste(&line));
            enter_at = Some(now + app_kind.enter_after());
        }
        if exited.is_none()
            && let Ok(Some(status)) = pty.child.try_wait()
        {
            exited = Some(status);
            exited_at = Some(now);
        }
        // What the app started may keep the terminal open after it exits:
        // what's left to show gets a moment, then the terminal goes.
        if exited_at.is_some_and(|t| now.duration_since(t) > Duration::from_millis(500)) {
            break;
        }
    }
    let status = match exited {
        Some(s) => s,
        None => pty.child.wait()?,
    };
    use std::os::unix::process::ExitStatusExt;
    Ok(status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1))
}

fn lock(core: &Mutex<Core>) -> std::sync::MutexGuard<'_, Core> {
    core.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the daemon a turn ended, as Claude Code's wait hook does by
/// starting again: the responses the session was handed count as handled.
fn turn_ended(who: &Answer) {
    let (socket, agent) = (who.socket.clone(), who.agent.clone());
    thread::spawn(move || {
        let _ = local::call::<serde_json::Value>(&socket, &Request::TurnEnded { agent });
    });
}

/// Tells the daemon the session's model, off the hook's path, so a slow
/// daemon never holds up the app.
fn report_model(who: &Answer, model: String) -> thread::JoinHandle<()> {
    let req = Request::Model {
        agent: who.agent.clone(),
        session: who.session.clone(),
        client_pid: who.pid,
        model: Seen {
            model,
            at: util::now_ms(),
        },
    };
    let socket = who.socket.clone();
    thread::spawn(move || {
        if let Ok(mut c) = Client::connect(&socket)
            && let Ok(s) = c.socket()
        {
            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = c.call::<serde_json::Value>(&req);
        }
    })
}

/// Answers the app's hooks on the terminal's socket.
fn listen(
    listener: UnixListener,
    app_kind: App,
    core: &Mutex<Core>,
    who: &Answer,
    paths: &Paths,
    bin: &Path,
) {
    let mut marked = false;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let Some(report) = read_report(&stream) else {
            continue;
        };
        if app_kind == App::Codex && !marked {
            // Codex ran a hook, so they're trusted: later launches may count
            // a still screen as idle before the first turn.
            let _ = fs::write(codex_marks(paths).0, bin.to_string_lossy().as_bytes());
            marked = true;
        }
        let signal = core::classify(app_kind, &report.event, report.notification_type.as_deref());
        let outcome = {
            let mut c = lock(core);
            let model = report.model.as_deref().and_then(|m| c.set_model(m));
            (c.signal(signal), model)
        };
        let (outcome, model) = outcome;
        if let Some(model) = model {
            report_model(who, model);
        }
        if outcome.ended {
            turn_ended(who);
        }
        let answer = Answer {
            agent: who.agent.clone(),
            session: who.session.clone(),
            socket: who.socket.clone(),
            pid: who.pid,
            typed: signal != Signal::Busy || outcome.typed,
        };
        let mut stream = stream;
        if let Ok(line) = serde_json::to_string(&answer) {
            let _ = writeln!(stream, "{line}");
        }
    }
}

fn read_report(stream: &UnixStream) -> Option<Report> {
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// Keeps the state's list of what may wake the session up to date, as the
/// daemon says it changes.
fn watch(core: &Mutex<Core>, who: &Answer) {
    loop {
        let known = lock(core).waiting_ids();
        let got = Client::connect(&who.socket).and_then(|mut c| {
            c.call::<Waiting>(&Request::Pending {
                agent: who.agent.clone(),
                session: who.session.clone(),
                known,
                wait_secs: 30,
            })
        });
        match got {
            Ok(w) => lock(core).set_waiting(w.messages),
            // The daemon is down or restarting: try again in a while.
            Err(_) => thread::sleep(Duration::from_secs(2)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_goes_to_the_daemon_as_this_session_s() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let who = Answer {
            agent: "api".into(),
            session: "wrap-1-x".into(),
            socket: socket.clone(),
            pid: 42,
            typed: true,
        };
        let sent = report_model(&who, "gpt-5.5".into());
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let mut stream = stream;
        writeln!(stream, "{{\"ok\":true,\"data\":{{}}}}").unwrap();
        sent.join().unwrap();
        let req: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(req["op"], "model");
        assert_eq!(req["agent"], "api");
        assert_eq!(req["session"], "wrap-1-x");
        assert_eq!(req["client_pid"], 42);
        assert_eq!(req["model"]["model"], "gpt-5.5");
    }
}

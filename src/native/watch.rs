//! `tailbus hook native`: what tailbus's plugin in opencode, pi or omp
//! runs beside it. The plugin writes one JSON line on its stdin for each
//! change in the session:
//!
//! ```text
//! {"event":"idle"}            the session is ready, or a turn ended
//! {"event":"busy"}            a turn started
//! {"event":"dialog_open"}     the app is waiting on the user
//! {"event":"dialog_closed"}   it isn't any more
//! {"event":"model","model":"provider/id"}
//! ```
//!
//! and reads one JSON line from its stdout for each wake, `{"wake":"<the
//! prompt>"}`, which it sends as a user message with the app's own API. It
//! watches the bus with the daemon's `Pending` request, decides with the
//! tailbus terminal's rules ([`Core`]), and tells the daemon when a turn
//! ends and what the model is. It exits when its stdin closes: the plugin,
//! and so the app, have gone.

use std::env;
use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{Paths, app};
use crate::local::{self, Client, Request, Seen, Waiting};
use crate::util;
use crate::wrap::core::{Core, Signal};

/// How often the clock is checked when nothing else happens.
const TICK: Duration = Duration::from_millis(250);

/// One line from the plugin.
#[derive(Debug, Deserialize)]
pub struct Event {
    pub event: String,
    #[serde(default)]
    pub model: Option<String>,
}

/// One line to the plugin.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Wake {
    pub wake: String,
}

/// What an event means for the session, or `None` for a model.
pub fn signal(event: &str) -> Option<Signal> {
    match event {
        "idle" => Some(Signal::Idle),
        "busy" => Some(Signal::Busy),
        "dialog_open" => Some(Signal::DialogOpen),
        "dialog_closed" => Some(Signal::DialogClosed),
        _ => None,
    }
}

/// Who the session is on the bus.
struct Who {
    agent: String,
    session: String,
    socket: std::path::PathBuf,
    /// The app's process, which started this one.
    app_pid: u32,
}

fn var(name: &str) -> String {
    format!("{}_{name}", app().env[0])
}

pub fn run() -> Result<()> {
    let agent = env::var(var("AGENT")).with_context(|| format!("{} isn't set", var("AGENT")))?;
    let session =
        env::var(var("SESSION")).with_context(|| format!("{} isn't set", var("SESSION")))?;
    let paths = Paths::find()?;
    let who = Arc::new(Who {
        agent,
        session,
        socket: paths.socket(),
        app_pid: std::os::unix::process::parent_id(),
    });
    let core = Arc::new(Mutex::new(Core::native(Instant::now())));
    {
        let (core, who) = (core.clone(), who.clone());
        thread::spawn(move || watch(&core, &who));
    }
    let (tx, rx) = mpsc::channel::<Option<Event>>();
    thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(ev) = serde_json::from_str::<Event>(&line) {
                let _ = tx.send(Some(ev));
            }
        }
        let _ = tx.send(None);
    });
    let mut out = std::io::stdout();
    pump(&rx, &core, &who, &mut |wake| {
        let line = serde_json::to_string(&wake).expect("a wake is JSON");
        writeln!(out, "{line}").and_then(|_| out.flush()).is_ok()
    });
    Ok(())
}

/// Applies the plugin's events and the clock until the plugin goes.
fn pump(
    rx: &Receiver<Option<Event>>,
    core: &Mutex<Core>,
    who: &Who,
    send: &mut dyn FnMut(Wake) -> bool,
) {
    loop {
        match rx.recv_timeout(TICK) {
            Ok(Some(ev)) => {
                let (ended, model) = {
                    let mut c = lock(core);
                    let model = match (&ev.event[..], ev.model.as_deref()) {
                        ("model", Some(m)) => c.set_model(m),
                        _ => None,
                    };
                    let ended = signal(&ev.event).is_some_and(|s| c.signal(s).ended);
                    (ended, model)
                };
                if let Some(model) = model {
                    report_model(who, model);
                }
                if ended {
                    turn_ended(who);
                }
            }
            Ok(None) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let tick = lock(core).tick(Instant::now());
        if tick.ended {
            turn_ended(who);
        }
        if let Some(line) = tick.inject
            && !send(Wake { wake: line })
        {
            return;
        }
    }
}

fn lock(core: &Mutex<Core>) -> std::sync::MutexGuard<'_, Core> {
    core.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the daemon a turn ended: the responses the session was handed
/// count as handled.
fn turn_ended(who: &Who) {
    let (socket, agent) = (who.socket.clone(), who.agent.clone());
    thread::spawn(move || {
        let _ = local::call::<serde_json::Value>(&socket, &Request::TurnEnded { agent });
    });
}

/// Tells the daemon the session's model, off the plugin's path.
fn report_model(who: &Who, model: String) {
    let req = Request::Model {
        agent: who.agent.clone(),
        session: who.session.clone(),
        client_pid: who.app_pid,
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
    });
}

/// Keeps the list of what may wake the session up to date, as the daemon
/// says it changes.
fn watch(core: &Mutex<Core>, who: &Who) {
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
    use crate::local::Waits;

    fn who() -> Who {
        Who {
            agent: "api".into(),
            session: "native-1-x".into(),
            // Nothing listens: the daemon calls fail quietly.
            socket: std::path::PathBuf::from("/nonexistent/bus.sock"),
            app_pid: 1,
        }
    }

    fn ev(event: &str) -> Option<Event> {
        Some(Event {
            event: event.into(),
            model: None,
        })
    }

    /// Runs the events through, then closes the plugin's side, and returns
    /// the wakes sent.
    fn run_events(core: &Mutex<Core>, events: Vec<Option<Event>>) -> Vec<String> {
        let (tx, rx) = mpsc::channel();
        for e in events {
            tx.send(e).unwrap();
        }
        tx.send(None).unwrap();
        let mut sent = Vec::new();
        pump(&rx, core, &who(), &mut |w| {
            sent.push(w.wake);
            true
        });
        sent
    }

    fn waiting(core: &Mutex<Core>, ids: &[&str]) {
        lock(core).set_waiting(
            ids.iter()
                .map(|id| Waits {
                    id: id.to_string(),
                    from: "ops@laptop".into(),
                })
                .collect(),
        );
    }

    #[test]
    fn an_idle_session_is_woken_once_for_a_message() {
        let core = Mutex::new(Core::native(Instant::now()));
        waiting(&core, &["m1"]);
        let sent = run_events(&core, vec![ev("idle")]);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("ops@laptop") && sent[0].contains("msg_recv"));
        // Still waiting, but already prompted for: not again.
        assert!(run_events(&core, vec![ev("busy"), ev("idle")]).is_empty());
    }

    #[test]
    fn a_session_isnt_woken_before_its_ready_while_busy_or_in_a_dialog() {
        let core = Mutex::new(Core::native(Instant::now()));
        waiting(&core, &["m1"]);
        assert!(
            run_events(&core, vec![ev("model")]).is_empty(),
            "not ready yet"
        );
        assert!(run_events(&core, vec![ev("busy")]).is_empty(), "busy");
        {
            let mut c = lock(&core);
            c.signal(Signal::Idle);
            c.signal(Signal::DialogOpen);
        }
        assert!(
            run_events(&core, vec![ev("model")]).is_empty(),
            "in a dialog"
        );
        assert_eq!(run_events(&core, vec![ev("dialog_closed")]).len(), 1);
    }

    #[test]
    fn a_long_quiet_turn_isnt_taken_for_one_that_ended() {
        let start = Instant::now();
        let mut core = Core::native(start);
        core.signal(Signal::Idle);
        core.signal(Signal::Busy);
        core.set_waiting(vec![Waits {
            id: "m1".into(),
            from: "ops@laptop".into(),
        }]);
        let later = start + crate::wrap::core::SILENT_TURN * 3;
        let tick = core.tick(later);
        assert!(!tick.ended && tick.inject.is_none());
    }

    #[test]
    fn the_events_mean_what_they_say() {
        assert_eq!(signal("idle"), Some(Signal::Idle));
        assert_eq!(signal("busy"), Some(Signal::Busy));
        assert_eq!(signal("dialog_open"), Some(Signal::DialogOpen));
        assert_eq!(signal("dialog_closed"), Some(Signal::DialogClosed));
        assert_eq!(signal("model"), None);
        let e: Event = serde_json::from_str(r#"{"event":"model","model":"a/b"}"#).unwrap();
        assert_eq!(e.model.as_deref(), Some("a/b"));
        assert_eq!(
            serde_json::to_string(&Wake { wake: "hi".into() }).unwrap(),
            r#"{"wake":"hi"}"#
        );
    }
}

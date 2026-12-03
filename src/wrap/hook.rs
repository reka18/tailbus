//! `tailbus hook wrap <codex|gemini> <event>`: the hooks a tailbus
//! terminal gives the app. Each reports its event to the terminal, and the
//! ones that start a session or a turn the user typed bring along what's
//! waiting for the agent, as context. They print nothing else, to stdout
//! or stderr (Gemini reads stderr when stdout is empty), always exit 0,
//! and give up quickly, so they never change or hold up the app.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::Value;

use super::core::{self, App};
use super::{Answer, Report, apps};
use crate::format::{self, Tools};
use crate::local::{Client, Messages, Request};

/// How long any one step may take.
const STEP: Duration = Duration::from_secs(3);

pub fn run(app: &str, event: &str) -> ExitCode {
    let _ = report(app, event);
    ExitCode::SUCCESS
}

fn report(app: &str, event: &str) -> Option<()> {
    let app = App::from_word(app)?;
    let mut text = String::new();
    let _ = io::stdin().take(4 << 20).read_to_string(&mut text);
    let input: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let wrap = crate::config::env_var("WRAP")?;
    let answer = tell(
        Path::new(&wrap),
        &Report {
            event: event.to_string(),
            session_id: input
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            model: apps::model_of(&input),
            notification_type: input
                .get("notification_type")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
    )?;
    // A turn the terminal started with a prompt takes its messages with
    // msg_recv, where they count toward the handoff limit.
    if !core::adds_context(app, event) || !answer.typed {
        return Some(());
    }
    let mut client = Client::connect(&answer.socket).ok()?;
    let stream = client.socket().ok()?;
    stream.set_read_timeout(Some(STEP)).ok()?;
    stream.set_write_timeout(Some(STEP)).ok()?;
    let got = client
        .call::<Messages>(&Request::Turn {
            agent: answer.agent.clone(),
            session: answer.session.clone(),
            client_pid: answer.pid,
            typed: true,
            // The terminal reports the model itself, when it changes.
            model: None,
        })
        .ok()?;
    if got.messages.is_empty() {
        return Some(());
    }
    let context = format::messages_for_agent(&got.messages, Tools::Mcp);
    let mut out = io::stdout();
    writeln!(out, "{}", apps::hook_output(event, &context)).ok()?;
    out.flush().ok()?;
    // Printed is handed over: the app adds it to the turn.
    let _ = client.call::<Value>(&Request::Confirm);
    Some(())
}

/// Reports to the terminal and reads its answer.
pub fn tell(wrap: &Path, report: &Report) -> Option<Answer> {
    let mut stream = UnixStream::connect(wrap).ok()?;
    stream.set_read_timeout(Some(STEP)).ok()?;
    stream.set_write_timeout(Some(STEP)).ok()?;
    writeln!(stream, "{}", serde_json::to_string(report).ok()?).ok()?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

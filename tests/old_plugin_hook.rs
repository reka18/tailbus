#![cfg(unix)]
//! A plugin written by 0.3 runs `<exe> hook subagent` before every
//! Agent/Task call, and sessions started before an upgrade keep those hooks
//! until they restart. Claude Code reads a PreToolUse hook's exit status 2
//! (clap's status for an unknown subcommand) as "block this tool call", so
//! the command must stay a quiet no-op that exits 0. It can go after 1.0.

use std::io::Write;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_tailbus");

#[test]
fn an_old_plugins_subagent_hook_exits_0_and_says_nothing() {
    let home = std::env::temp_dir().join(format!("tailbus_old_hook_{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(BIN)
        .args(["hook", "subagent"])
        .env("CLAUDECODE", "1")
        .env("HOME", &home)
        .env("TAILBUS_HOME", home.join("tb"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"session_id":"s","transcript_path":"/nonexistent","cwd":"/tmp","hook_event_name":"PreToolUse","tool_name":"Agent","tool_input":{"prompt":"x"},"tool_use_id":"t1"}"#,
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        out.stdout.is_empty(),
        "the hook prints nothing the app would read"
    );
    assert!(stderr.is_empty(), "{stderr}");
}

/// A plugin written by 1.0 runs `<exe> hook permission` on every
/// permission prompt. Prompts are answered in the app's own terminal now,
/// so the command stays a no-op that exits 0 and prints nothing, which
/// leaves the prompt where it is.
#[test]
fn an_old_plugins_permission_hook_exits_0_and_says_nothing() {
    let home = std::env::temp_dir().join(format!("tailbus_old_perm_{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(BIN)
        .args(["hook", "permission"])
        .env("CLAUDECODE", "1")
        .env("HOME", &home)
        .env("TAILBUS_HOME", home.join("tb"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"session_id":"s","transcript_path":"/nonexistent","cwd":"/tmp","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        out.stdout.is_empty(),
        "no decision: the prompt stays in the terminal"
    );
    assert!(stderr.is_empty(), "{stderr}");
}

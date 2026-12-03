#![cfg(unix)]
//! The tailbus terminal end to end: the built binary runs a stand-in
//! `codex` in its pty, against a daemon of its own on a local bus in a temp
//! `TAILBUS_HOME`, with `HOME` a temp folder too, so nothing of the user's
//! is read or written. The stand-in reports hooks itself by running
//! `$TAILBUS_BIN hook wrap codex <event>`, as Codex would, and logs every
//! line the terminal types into it.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_tailbus");

/// Stands in for Codex: records how it was started, says the session is
/// idle with a Stop hook, then logs each line typed in. A line the terminal
/// typed in runs a turn's hooks; `prompt` is a prompt the user typed, whose
/// hook output it logs; `quit` exits with status 3.
const FAKE_CODEX: &str = r#"#!/bin/sh
stty -echo 2>/dev/null
hook() {
  printf '{"session_id":"fake","hook_event_name":"%s","model":"gpt-test"}' "$1" \
    | "$TAILBUS_BIN" hook wrap codex "$1"
}
{
  echo "ARGS: $*"
  echo "AGENT=$TAILBUS_AGENT"
  echo "WRAP=$TAILBUS_WRAP"
  echo "BIN=$TAILBUS_BIN"
  echo "TERM=$TERM"
  echo "KEYS=$CODEX_TUI_DISABLE_KEYBOARD_ENHANCEMENT"
} >> "$FAKE_LOG"
hook Stop > /dev/null
echo READY >> "$FAKE_LOG"
while IFS= read -r line; do
  case "$line" in
    '') ;;
    quit) exit 3 ;;
    prompt)
      out=$(hook UserPromptSubmit)
      printf 'HOOK:%s\n' "$out" >> "$FAKE_LOG"
      hook Stop > /dev/null ;;
    *)
      printf 'GOT:%s\n' "$line" >> "$FAKE_LOG"
      out=$(hook UserPromptSubmit)
      printf 'NUDGED-HOOK:%s\n' "$out" >> "$FAKE_LOG"
      hook Stop > /dev/null ;;
  esac
done
"#;

struct Rig {
    dir: PathBuf,
    daemon: Child,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // By its recorded PID, never by name.
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn home(&self) -> PathBuf {
        self.dir.join("bus")
    }

    fn log(&self) -> PathBuf {
        self.dir.join("fake.log")
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear()
            .env("TAILBUS_HOME", self.home())
            .env("HOME", self.dir.join("user"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.dir.join("bin").display()),
            )
            .env("FAKE_LOG", self.log());
        c
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.cmd().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "tailbus {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn log_text(&self) -> String {
        fs::read_to_string(self.log()).unwrap_or_default()
    }

    /// Waits for the stand-in's log to hold a line starting `prefix`.
    fn wait_for(&self, prefix: &str) -> String {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let text = self.log_text();
            if let Some(line) = text.lines().find(|l| l.starts_with(prefix)) {
                return line.to_string();
            }
            assert!(
                Instant::now() < until,
                "no line starting {prefix:?} in the log:\n{text}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn rig() -> Rig {
    // Short, for the sockets' path limit.
    let dir = tempfile::Builder::new()
        .prefix("tbw")
        .tempdir_in("/tmp")
        .unwrap()
        .keep();
    let dir = dir.canonicalize().unwrap();
    for sub in ["bus", "user", "bin"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    fs::write(
        dir.join("bus/config.toml"),
        "network = \"local\"\nmachine = \"testbox\"\nowner = \"test@example.com\"\nalerts = false\n",
    )
    .unwrap();
    let fake = dir.join("bin/codex");
    fs::write(&fake, FAKE_CODEX).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let mut rig = Rig {
        daemon: Command::new("/usr/bin/true").spawn().unwrap(),
        dir,
    };
    let _ = rig.daemon.wait();
    rig.daemon = rig
        .cmd()
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while !rig.cmd().arg("status").output().unwrap().status.success() {
        assert!(Instant::now() < until, "the test daemon didn't start");
        thread::sleep(Duration::from_millis(100));
    }
    rig
}

fn drain(mut from: impl Read + Send + 'static) {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while matches!(from.read(&mut buf), Ok(n) if n > 0) {}
    });
}

#[test]
fn a_message_to_an_idle_wrapped_session_types_a_prompt_in() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let r = rig();
    r.run(&["agent", "add", "wrapped"]);
    let mut wrapper = r
        .cmd()
        .args(["@wrapped", "codex", "--their-arg"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drain(wrapper.stdout.take().unwrap());
    drain(wrapper.stderr.take().unwrap());
    let mut keys = wrapper.stdin.take().unwrap();

    r.wait_for("READY");
    let text = r.log_text();
    let args = r.wait_for("ARGS: ");
    assert!(args.contains("-c mcp_servers.tailbus={command="), "{args}");
    assert!(
        args.contains("hooks.Stop=[{hooks=[{type=\"command\""),
        "{args}"
    );
    assert!(
        args.ends_with("--their-arg"),
        "the user's args come last: {args}"
    );
    assert!(text.contains("AGENT=wrapped\n"), "{text}");
    assert!(text.contains("TERM=xterm-256color\n"), "{text}");
    assert!(text.contains("KEYS=1\n"), "{text}");
    let wrap = r.wait_for("WRAP=");
    assert!(
        wrap.ends_with(".sock") && wrap.contains("/bus/wrap-"),
        "{wrap}"
    );

    // A message arrives while the session is idle and nobody's typing.
    r.run(&["--as", "sender", "send", "wrapped@testbox", "hello"]);
    let got = r.wait_for("GOT:");
    assert_eq!(
        got,
        "GOT:\x1b[200~tailbus: new message from sender@testbox. Read it with msg_recv and \
         handle it.\x1b[201~"
    );
    // The turn it started takes nothing in its hook: the session takes the
    // message itself, so it's still new.
    assert_eq!(r.wait_for("NUDGED-HOOK:"), "NUDGED-HOOK:");
    let inbox: serde_json::Value =
        serde_json::from_str(&r.run(&["--as", "wrapped", "inbox", "--json"])).unwrap();
    assert_eq!(inbox["incoming"][0]["state"], "new", "{inbox}");

    // While the user types, nothing is typed in; the prompt they send
    // brings what's waiting as context.
    keys.write_all(b"\n").unwrap();
    r.run(&["--as", "sender", "send", "wrapped@testbox", "second"]);
    keys.write_all(b"prompt\n").unwrap();
    let hook = r.wait_for("HOOK:");
    let out: serde_json::Value = serde_json::from_str(&hook["HOOK:".len()..]).unwrap();
    assert_eq!(
        out["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    let context = out["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.contains("second") && context.contains("hello"),
        "{context}"
    );
    assert_eq!(
        r.log_text().matches("GOT:").count(),
        1,
        "nothing else was typed in"
    );

    keys.write_all(b"quit\n").unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(s) = wrapper.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < until, "the wrapper didn't exit");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(3), "the app's exit status");
    assert!(
        !Path::new(&wrap["WRAP=".len()..]).exists(),
        "its socket is gone"
    );
}

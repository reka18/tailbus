#![cfg(unix)]
//! `tailbus @name telchar`, run as a built binary against a stand-in
//! `telchar` on `PATH` that prints the name, the tailbus and the arguments
//! it was started with. tailbus replaces itself with the app, so these run
//! the binary rather than calling in.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const TELCHAR: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
    echo "telchar ${FAKE_VERSION:-1.0.0} (abcdef)"
    exit 0
fi
echo "AGENT=$TAILBUS_AGENT"
echo "BIN=$TAILBUS_BIN"
echo "ARGS=$*"
"#;

struct Setup {
    root: PathBuf,
}

impl Setup {
    fn new(test: &str) -> Setup {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("tb-launch-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["bin", "home", "tb", "work/proj"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let telchar = root.join("bin/telchar");
        fs::write(&telchar, TELCHAR).unwrap();
        fs::set_permissions(&telchar, fs::Permissions::from_mode(0o755)).unwrap();
        Setup { root }
    }

    fn run(&self, args: &[&str], version: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tailbus"))
            .args(args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .env("HOME", self.root.join("home"))
            .env("TAILBUS_HOME", self.root.join("tb"))
            .env("FAKE_VERSION", version)
            .current_dir(self.root.join("work/proj"))
            .output()
            .unwrap()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn this_tailbus() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_tailbus"))
        .canonicalize()
        .unwrap()
}

#[test]
fn a_named_telchar_starts_under_the_name_with_this_tailbus_and_its_args() {
    let s = Setup::new("named");
    let out = s.run(&["@api", "telchar", "--model", "x y"], "1.0.0");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("AGENT=api\n"), "{text}");
    assert!(
        text.contains(&format!("BIN={}\n", this_tailbus().display())),
        "{text}"
    );
    assert!(text.contains("ARGS=--model x y\n"), "{text}");
}

#[test]
fn telchar_alone_starts_under_the_folders_name() {
    let s = Setup::new("default");
    let out = s.run(&["telchar"], "1.2.0");
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("AGENT=proj\n"), "{}", stdout(&out));
}

#[test]
fn a_telchar_before_one_point_oh_is_refused() {
    let s = Setup::new("old");
    let out = s.run(&["@api", "telchar"], "0.9.4");
    assert!(!out.status.success());
    assert!(stdout(&out).is_empty(), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains("tailbus @api telchar needs Telchar 1.0.0 or later; this is 0.9.4"),
        "{err}"
    );
    let unnamed = s.run(&["telchar"], "1.0.0-rc.1");
    assert!(
        stderr(&unnamed)
            .contains("tailbus telchar needs Telchar 1.0.0 or later; this is 1.0.0-rc.1"),
        "{}",
        stderr(&unnamed)
    );
}

#[test]
fn stopping_an_agent_with_no_headless_service_says_so_and_fails() {
    let s = Setup::new("stop");
    let out = s.run(&["@api", "--stop"], "1.0.0");
    assert!(!out.status.success());
    let err = stderr(&out);
    // Linux without a systemd user session can't have one either.
    assert!(
        err.contains("api has no headless service here") || err.contains("systemd user session"),
        "{err}"
    );
}

#[test]
fn another_flag_after_a_name_is_refused() {
    let s = Setup::new("flag");
    let out = s.run(&["@api", "--headless"], "1.0.0");
    assert!(!out.status.success());
    assert!(stderr(&out).contains("only --stop can"), "{}", stderr(&out));
}

#![cfg(unix)]
//! `tailbus @NAME opencode`, run against a stand-in `opencode` on PATH that
//! prints its arguments and the config tailbus gives it. Regression tests
//! from the #62 review (O11a, O11c).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

const OPENCODE: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
    echo "opencode v${FAKE_VERSION:-2.3.2}"
    exit ${FAKE_VERSION_EXIT:-0}
fi
echo "ARGS=$*"
echo "CLI=$OPENCODE_CLI_CONFIG_CONTENT"
"#;

struct Setup {
    root: PathBuf,
}

impl Setup {
    fn new(test: &str, home: &str) -> Setup {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("tbr-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["bin", "home", home, "work/proj"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let app = root.join("bin/opencode");
        fs::write(&app, OPENCODE).unwrap();
        fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
        Setup { root }
    }

    fn run(&self, home: &str, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tailbus"));
        cmd.args(args)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .env("HOME", self.root.join("home"))
            .env("TAILBUS_HOME", self.root.join(home))
            .current_dir(self.root.join("work/proj"));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// O11a: a new-enough opencode whose `--version` exits non-zero isn't
/// reported as too old; the message says the version command failed.
#[test]
fn a_failing_version_command_isnt_reported_as_too_old() {
    let s = Setup::new("o11a", "tb");
    let out = s.run("tb", &["@x", "opencode"], &[("FAKE_VERSION_EXIT", "1")]);
    let err = text(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(
        !err.contains("or later; this is 2.3.2"),
        "misleading message for a failed --version: {err}"
    );
    assert!(err.contains("--version` failed"), "{err}");
}

/// O11c: a state folder with `#` or `%` in its path still gives a plugin
/// URL that names it (`#` would start a fragment; `%xx` would be decoded).
#[test]
fn the_plugin_url_encodes_hash_and_percent() {
    let home = "tb#1%41";
    let s = Setup::new("o11c", home);
    let out = s.run(home, &["@x", "opencode"], &[]);
    let o = text(&out.stdout);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let cli = o
        .lines()
        .find_map(|l| l.strip_prefix("CLI="))
        .expect("CLI line");
    let v: serde_json::Value = serde_json::from_str(cli).unwrap();
    let url = v["plugins"][0].as_str().unwrap().to_string();
    assert!(url.starts_with("file://"), "{url}");
    assert!(
        !url.contains('#') && !url.contains("%41"),
        "unencoded # or % in the plugin URL: {url}"
    );
}

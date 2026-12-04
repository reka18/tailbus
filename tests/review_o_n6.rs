#![cfg(unix)]
// These run `--team`, which only a build with the `team` feature takes.
#![cfg(feature = "team")]
//! Regression tests from the review of #68, O-N6 and O-N10: `tailbus @name
//! claude` against a stand-in `claude` on PATH that prints its team
//! variable and its arguments.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const CLAUDE: &str = "#!/bin/sh\necho \"TEAM=$TAILBUS_TEAM\"\necho \"ARGS=$*\"\n";

fn setup(test: &str) -> PathBuf {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("tb-review-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for dir in ["bin", "home", "tb", "work"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let claude = root.join("bin/claude");
    fs::write(&claude, CLAUDE).unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    root
}

fn run(root: &Path, args: &[&str], team_env: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tailbus"));
    cmd.args(args)
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root.join("home"))
        .env("TAILBUS_HOME", root.join("tb"))
        .current_dir(root.join("work"));
    if let Some(v) = team_env {
        cmd.env("TAILBUS_TEAM", v);
    }
    cmd.output().unwrap()
}

/// A session started without --team inside a --team session's shell, which
/// has TAILBUS_TEAM=1, doesn't inherit it.
#[test]
fn o_n6_a_session_started_without_team_doesnt_inherit_it() {
    let root = setup("n6");
    let out = run(&root, &["@child", "claude"], Some("1"));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = fs::remove_dir_all(&root);
    assert!(stdout.contains("TEAM=\n"), "{stdout}");
}

/// `--team` as the app's own argument, such as a prompt's text, passes
/// through and isn't taken as tailbus's flag.
#[test]
fn o_n10_team_as_a_prompt_value_is_passed_through() {
    let root = setup("n10");
    let out = run(&root, &["@api", "claude", "-p", "--team"], None);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = fs::remove_dir_all(&root);
    assert!(
        stdout.contains("ARGS=-p --team") && stdout.contains("TEAM=\n"),
        "{stdout}"
    );
}

/// `--team` is refused when the plugin's team hook isn't installed.
#[test]
fn team_is_refused_without_the_team_hook() {
    let root = setup("nohook");
    let out = run(&root, &["@api", "claude", "--team"], None);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = fs::remove_dir_all(&root);
    assert!(!out.status.success(), "{stdout}");
    assert!(stderr.contains("team hook"), "{stderr}");
}

/// With the plugin's team hook installed, `--team` starts the session
/// with TAILBUS_TEAM=1, taking the flag out of the app's arguments.
#[test]
fn team_starts_once_the_plugin_has_the_hook() {
    let root = setup("hook");
    // What `setup claude` writes: the plugin's hooks, with the team hook.
    let hooks = root.join("home/.local/share/tailbus/claude/tailbus/hooks");
    fs::create_dir_all(&hooks).unwrap();
    fs::write(
        hooks.join("hooks.json"),
        r#"{"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "tailbus",
            "args": ["hook", "team"], "timeout": 10, "onFailure": "block"}]}]}}"#,
    )
    .unwrap();
    let out = run(&root, &["@api", "claude", "--team", "--resume", "x"], None);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let _ = fs::remove_dir_all(&root);
    assert!(stdout.contains("TEAM=1\n"), "{stdout} {stderr}");
    assert!(stdout.contains("ARGS=--resume x"), "{stdout}");
}

/// `--team` won't start in the home folder, which holds everything.
#[test]
fn team_is_refused_in_the_home_folder() {
    let root = setup("homedir");
    let hooks = root.join("home/.local/share/tailbus/claude/tailbus/hooks");
    fs::create_dir_all(&hooks).unwrap();
    fs::write(
        hooks.join("hooks.json"),
        r#"{"hooks": {"PreToolUse": [{"hooks": [{"args": ["hook", "team"]}]}]}}"#,
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tailbus"))
        .args(["@api", "claude", "--team"])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root.join("home"))
        .env("TAILBUS_HOME", root.join("tb"))
        .current_dir(root.join("home"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let _ = fs::remove_dir_all(&root);
    assert!(!out.status.success());
    assert!(stderr.contains("home folder"), "{stderr}");
}

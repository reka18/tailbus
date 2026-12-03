//! Runs the native plugins' regression tests (tests/native/*.mjs) with
//! Node, which loads each plugin's real source with its host mocked. Node
//! 22.6 or later strips the TypeScript types itself. Without `node` on
//! PATH, each test says so and passes, so a machine without Node can still
//! run the rest of the suite.
use std::path::Path;
use std::process::Command;

fn run(name: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/native");
    let out = match Command::new("node")
        .arg("--no-warnings")
        .arg(dir.join(format!("{name}.mjs")))
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            eprintln!("skipping tests/native/{name}.mjs: can't run node: {e}");
            return;
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "tests/native/{name}.mjs failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// opencode: a turn's end and its dialogs count after leaving its session.
#[test]
fn m1_opencode_turn_end_off_screen() {
    run("M1");
}

/// opencode: no wake from the home screen, and no session created.
#[test]
fn m2_opencode_holds_on_home() {
    run("M2");
}

/// pi and omp: a held wake waits while a dialog is open.
#[test]
fn m3_pi_omp_hold_in_dialogs() {
    run("M3");
}

/// A failed send keeps the wake and tries again.
#[test]
fn m4_failed_send_is_retried() {
    run("M4");
}

/// A missing tailbus doesn't crash the app, and a dead helper restarts.
#[test]
fn m5_helper_errors_and_restarts() {
    run("M5");
}

/// pi and omp: an old helper's exit doesn't orphan the new one.
#[test]
fn s3_old_helper_exit_doesnt_orphan_new() {
    run("S3");
}

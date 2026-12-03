#![cfg(unix)]
//! M7 (#62 review): a program named `pi` that isn't pi (Debian's prints the
//! digits of pi) and has no version. `tailbus setup pi` refuses it, saying
//! it printed no version; `setup all` skips such a program with a note
//! (src/setup.rs, `not_the_app`), which this can't run here, since `setup
//! all` installs the bus as a service first.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn setup_pi_refuses_a_pi_that_prints_no_version() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("tb-native-setup-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for d in ["bin", "home", "tb"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let pi = root.join("bin/pi");
    fs::write(&pi, "#!/bin/sh\necho 3.14159265358979\n").unwrap();
    fs::set_permissions(&pi, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tailbus"))
        .args(["setup", "pi"])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root.join("home"))
        .env("TAILBUS_HOME", root.join("tb"))
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&root);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "setup pi passed an unrelated `pi`");
    assert!(stderr.contains("didn't say which it is"), "{stderr}");
}

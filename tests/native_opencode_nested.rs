#![cfg(unix)]
//! S9 (#62 review): `tailbus @b opencode` started from a shell inside an
//! earlier `tailbus @a opencode` inherits OPENCODE_CLI_CONFIG_CONTENT; it
//! must still load one tailbus plugin (one helper), and the plugin's
//! file:// URL must survive a `#` in the state path.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const OPENCODE: &str = "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 2.3.2; exit 0; fi\nprintf '%s\\n' \"$OPENCODE_CLI_CONFIG_CONTENT\"\n";

fn setup(name: &str) -> PathBuf {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("tb-review-s9-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for d in ["bin", "home", "tb#1", "work"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    let oc = root.join("bin/opencode");
    fs::write(&oc, OPENCODE).unwrap();
    fs::set_permissions(&oc, fs::Permissions::from_mode(0o755)).unwrap();
    root
}

fn launch(root: &Path, agent: &str, home: &str, inherited: Option<&str>) -> serde_json::Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tailbus"));
    cmd.args([format!("@{agent}"), "opencode".into()])
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root.join("home"))
        .env("TAILBUS_HOME", root.join(home))
        .current_dir(root.join("work"));
    if let Some(v) = inherited {
        cmd.env("OPENCODE_CLI_CONFIG_CONTENT", v);
    }
    let out = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "launch failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(text.trim()).unwrap()
}

fn tailbus_plugins(cfg: &serde_json::Value) -> Vec<String> {
    cfg["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str())
        .filter(|p| p.contains("/native/"))
        .map(str::to_string)
        .collect()
}

#[test]
fn a_launch_inside_a_launch_loads_one_tailbus_plugin() {
    let root = setup("nest");
    fs::create_dir_all(root.join("tb")).unwrap();
    let outer = launch(&root, "a", "tb", None);
    let inner = launch(&root, "b", "tb", Some(&outer.to_string()));
    let _ = fs::remove_dir_all(&root);
    let plugins = tailbus_plugins(&inner);
    assert_eq!(
        plugins.len(),
        1,
        "two tailbus plugins, so two helpers: {plugins:?}"
    );
}

#[test]
fn the_plugin_url_survives_a_hash_in_the_state_path() {
    let root = setup("hash");
    let cfg = launch(&root, "a", "tb#1", None);
    let _ = fs::remove_dir_all(&root);
    let url = tailbus_plugins(&cfg).pop().unwrap();
    assert!(!url.contains('#'), "file:// URL not percent-encoded: {url}");
}

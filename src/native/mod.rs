//! `tailbus @name opencode|pi|omp [args…]`: apps that load code of their
//! own, so tailbus writes a plugin or extension for the launch and the app
//! loads it. The plugin wakes an idle session for a message from inside
//! the app, with the app's own API for starting a turn, with no terminal
//! between the user and the app.
//!
//! Each launch gets its own folder in the state folder, `native/<pid>`,
//! named for the process the app runs as (tailbus execs into it, so the
//! pid stays the same). The next launch sweeps the folders of processes
//! that have gone. Nothing is written to the user's own config: the app is
//! given tailbus's MCP server and the plugin for that launch only.
//!
//! The plugin runs `tailbus hook native` beside it ([`watch`]), which
//! watches the bus and decides when to wake the session, by the same rules
//! as the tailbus terminal: one prompt per message, only while the session
//! is idle and no prompt of the app's is open, and not again until the
//! turn it started ends.

pub mod watch;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::config::{APP_NAME, Paths, app};
use crate::keepout::KeepOut;
use crate::launch::AppKind;
use crate::util;

const OPENCODE_TUI: &str = include_str!("opencode/tui.ts");
const PI_EXTENSION: &str = include_str!("pi/tailbus.ts");
const OMP_EXTENSION: &str = include_str!("omp/index.ts");

/// How long one MCP tool call may run: `msg_wait` waits up to 600 seconds.
const TOOL_TIMEOUT_SECS: u64 = 660;

fn var(name: &str) -> String {
    format!("{}_{name}", app().env[0])
}

/// The app's arguments, and the variables to start it with.
pub type Start = (Vec<OsString>, Vec<(String, OsString)>);

/// What the launch needs to know of itself to write the app's files.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The tailbus the app runs: its MCP server and `hook native`.
    pub bin: PathBuf,
    /// The variables tailbus's MCP server needs, which some apps start it
    /// without.
    pub server_env: Vec<(String, String)>,
}

/// Writes the app's plugin or extension into a folder of this launch's,
/// and returns the arguments and environment to start the app with.
pub fn prepare(app_kind: AppKind, name: Option<String>, args: &[OsString]) -> Result<Start> {
    let paths = Paths::find()?;
    paths.make_state_dir()?;
    paths.check_socket()?;
    let agent = match name {
        Some(n) => n,
        None => util::derive_agent_name(&env::current_dir()?),
    };
    let pid = std::process::id();
    let root = paths.state.join("native");
    sweep(&root);
    let dir = root.join(pid.to_string());
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let bin = crate::setup::installed_exe(&paths)
        .or_else(|_| env::current_exe())
        .context("finding the tailbus binary the app runs")?;
    let session = format!("native-{pid}-{}", util::new_id());
    let mut server_env = vec![
        (var("AGENT"), agent.clone()),
        (var("SESSION"), session.clone()),
        (var("BIN"), bin.to_string_lossy().into_owned()),
    ];
    for key in [
        var("HOME"),
        "XDG_STATE_HOME".into(),
        "XDG_CONFIG_HOME".into(),
    ] {
        if let Some(v) = env::var_os(&key).filter(|v| !v.is_empty()) {
            server_env.push((key, v.to_string_lossy().into_owned()));
        }
    }
    let plan = Plan { bin, server_env };
    let mut env: Vec<(String, OsString)> = plan
        .server_env
        .iter()
        .map(|(k, v)| (k.clone(), OsString::from(v)))
        .collect();
    let mut out_args: Vec<OsString> = Vec::new();
    match app_kind {
        AppKind::Opencode => {
            check_opencode_args(args)?;
            let plugin = dir.join("opencode");
            fs::create_dir_all(&plugin)?;
            write(&plugin.join("tui.ts"), &script(OPENCODE_TUI))?;
            write(
                &plugin.join("package.json"),
                &serde_json::to_string_pretty(&opencode_package())?,
            )?;
            let config = opencode_config(
                &plan,
                env::var("OPENCODE_CONFIG_CONTENT").ok().as_deref(),
                &KeepOut::find()?,
            )?;
            let cli = opencode_cli_config(
                &plugin,
                env::var("OPENCODE_CLI_CONFIG_CONTENT").ok().as_deref(),
            )?;
            env.push(("OPENCODE_CONFIG_CONTENT".into(), config.to_string().into()));
            env.push(("OPENCODE_CLI_CONFIG_CONTENT".into(), cli.to_string().into()));
            if !args.iter().any(|a| a == "--standalone") {
                out_args.push("--standalone".into());
            }
        }
        AppKind::Pi => {
            let file = dir.join("tailbus.ts");
            write(&file, &script(PI_EXTENSION))?;
            out_args.push("-e".into());
            out_args.push(file.into_os_string());
        }
        AppKind::Omp => {
            let package = dir.join("omp");
            fs::create_dir_all(&package)?;
            write(&package.join("index.ts"), &script(OMP_EXTENSION))?;
            write(
                &package.join("package.json"),
                &serde_json::to_string_pretty(&omp_package())?,
            )?;
            write(
                &package.join("mcp.json"),
                &serde_json::to_string_pretty(&omp_mcp(&plan))?,
            )?;
            out_args.push("-e".into());
            out_args.push(package.into_os_string());
        }
        other => bail!("{} isn't started with a plugin", other.title()),
    }
    out_args.extend(args.iter().cloned());
    Ok((out_args, env))
}

/// A plugin's source, with the variables' prefix filled in.
fn script(text: &str) -> String {
    text.replace("__PREFIX__", app().env[0])
}

fn write(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Removes the folders of launches whose process has gone.
fn sweep(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<i32>().ok())
        else {
            continue;
        };
        if !alive(pid) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// opencode's `--server` connects to a server tailbus's settings never
/// reach, so a launch on the bus can't take it.
fn check_opencode_args(args: &[OsString]) -> Result<()> {
    let server = args.iter().any(|a| {
        let a = a.to_string_lossy();
        a == "--server" || a.starts_with("--server=")
    });
    if server {
        bail!(
            "{APP_NAME} starts opencode with a server of its own (--standalone), so it can give \
             it {APP_NAME}'s MCP server and plugin; --server would connect to one they never \
             reach. Start opencode plainly to use --server"
        );
    }
    Ok(())
}

/// The MCP server's command and environment, in opencode's config form.
fn opencode_server(plan: &Plan) -> Value {
    let environment: serde_json::Map<String, Value> = plan
        .server_env
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    json!({
        "type": "local",
        "command": [plan.bin.to_string_lossy(), "mcp"],
        "environment": environment,
        "timeout": { "execution": TOOL_TIMEOUT_SECS * 1000 },
    })
}

/// `OPENCODE_CONFIG_CONTENT`: the user's own, if they set one, with
/// tailbus's MCP server added, and the permission rules that keep the
/// session out of tailbus's own folders after the user's, so they decide.
/// opencode enforces them itself, in every mode, `--auto` too.
fn opencode_config(plan: &Plan, user: Option<&str>, keep: &KeepOut) -> Result<Value> {
    let mut config = crate::keepout::add_rules(user, "OPENCODE_CONFIG_CONTENT", keep.rules())?;
    let mcp = object_at(&mut config, "mcp");
    let servers = object_at(mcp, "servers");
    servers[APP_NAME.to_string()] = opencode_server(plan);
    Ok(config)
}

/// `OPENCODE_CLI_CONFIG_CONTENT`: the user's own, if they set one, with
/// tailbus's plugin added to its `plugins`.
fn opencode_cli_config(plugin: &Path, user: Option<&str>) -> Result<Value> {
    let mut config = parse_object(user, "OPENCODE_CLI_CONFIG_CONTENT")?;
    let root = config.as_object_mut().expect("an object");
    let plugins = root
        .entry("plugins")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !plugins.is_array() {
        bail!("OPENCODE_CLI_CONFIG_CONTENT's plugins isn't a list");
    }
    let plugins = plugins.as_array_mut().expect("checked");
    // A launch started from a shell inside another tailbus opencode inherits
    // that launch's plugin: drop it, so one helper wakes this session.
    plugins.retain(|p| !p.as_str().is_some_and(is_native_plugin));
    plugins.push(Value::String(file_url(plugin)));
    Ok(config)
}

/// A `file://` URL for a path, percent-encoding everything but unreserved
/// characters and `/`, so a `#`, `?`, `%` or space in it survives.
fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                url.push(*byte as char)
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// Whether a plugin entry is the opencode plugin of a tailbus launch:
/// `file://…/native/<pid>/opencode`, as `file_url` writes it.
fn is_native_plugin(entry: &str) -> bool {
    let Some(path) = entry.strip_prefix("file://") else {
        return false;
    };
    let mut parts = path.rsplit('/');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some("opencode"), Some(pid), Some("native"))
            if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
    )
}

fn opencode_package() -> Value {
    json!({
        "name": format!("{APP_NAME}-opencode"),
        "version": env!("CARGO_PKG_VERSION"),
        "type": "module",
        "exports": { "./tui": "./tui.ts" },
    })
}

fn omp_package() -> Value {
    json!({
        "name": format!("{APP_NAME}-omp"),
        "version": env!("CARGO_PKG_VERSION"),
        "type": "module",
        "omp": { "extensions": ["./index.ts"] },
    })
}

/// The `mcp.json` beside omp's extension: tailbus's MCP server, with this
/// session's variables. omp's session starts it as a child of its own, one
/// per launch, and it exits with the session.
fn omp_mcp(plan: &Plan) -> Value {
    let env: serde_json::Map<String, Value> = plan
        .server_env
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let mut servers = serde_json::Map::new();
    servers.insert(
        APP_NAME.to_string(),
        json!({
            "command": plan.bin.to_string_lossy(),
            "args": ["mcp"],
            "env": env,
            "timeout": TOOL_TIMEOUT_SECS * 1000,
        }),
    );
    json!({ "mcpServers": servers })
}

fn parse_object(text: Option<&str>, what: &str) -> Result<Value> {
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Ok(json!({}));
    };
    let value: Value =
        serde_json::from_str(text).with_context(|| format!("reading {what}, which you set"))?;
    if !value.is_object() {
        bail!("{what}, which you set, isn't a JSON object");
    }
    Ok(value)
}

/// The object at `key` in `value`, made one if it's missing or isn't one.
fn object_at<'a>(value: &'a mut Value, key: &str) -> &'a mut Value {
    let map = value.as_object_mut().expect("an object");
    let slot = map.entry(key).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    slot
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_plugin_url_encodes_what_a_url_would_cut() {
        let url = file_url(Path::new("/tmp/a b#c?d%e/native/9/opencode"));
        assert_eq!(url, "file:///tmp/a%20b%23c%3Fd%25e/native/9/opencode");
    }

    #[test]
    fn only_tailbus_native_plugins_are_dropped_from_inherited_config() {
        assert!(is_native_plugin("file:///s/tailbus/native/123/opencode"));
        assert!(is_native_plugin("file:///s/tb%231/native/7/opencode"));
        assert!(!is_native_plugin("file:///home/me/plugins/opencode"));
        assert!(!is_native_plugin("file:///s/native/abc/opencode"));
        assert!(!is_native_plugin("some-npm-plugin"));
        let cfg = opencode_cli_config(
            Path::new("/s/native/2/opencode"),
            Some(r#"{"plugins":["file:///s/native/1/opencode","mine"]}"#),
        )
        .unwrap();
        assert_eq!(
            cfg["plugins"],
            serde_json::json!(["mine", "file:///s/native/2/opencode"])
        );
    }
    use super::*;

    fn plan() -> Plan {
        Plan {
            bin: PathBuf::from("/opt/tb/bin/tailbus"),
            server_env: vec![
                (var("AGENT"), "api".into()),
                (var("SESSION"), "native-1-x".into()),
            ],
        }
    }

    fn keep() -> KeepOut {
        let paths = Paths {
            state: PathBuf::from("/s/tailbus"),
            config: PathBuf::from("/c/tailbus/config.toml"),
        };
        KeepOut::new(&paths, None, None)
    }

    #[test]
    fn opencode_gets_rules_keeping_it_out_of_tailbus_folders_after_the_users() {
        let user = r#"{"permissions":[{"action":"read","resource":"*","effect":"allow"}]}"#;
        let c = opencode_config(&plan(), Some(user), &keep()).unwrap();
        let rules = c["permissions"].as_array().unwrap();
        assert_eq!(rules[0]["resource"], "*", "the user's own first");
        let has = |action: &str, resource: &str, effect: &str| {
            rules.iter().any(|r| {
                r["action"] == action && r["resource"] == resource && r["effect"] == effect
            })
        };
        assert!(has("read", "/s/tailbus/*", "deny"));
        assert!(has("*", "/c/tailbus/*", "deny"));
        assert!(has("shell", "*/s/tailbus*", "deny"));
        assert!(has("read", "/s/tailbus/attachments/*", "allow"));
        let bad = r#"{"permissions":{"read":"deny"}}"#;
        assert!(opencode_config(&plan(), Some(bad), &keep()).is_err());
    }

    #[test]
    fn opencode_gets_the_mcp_server_with_the_sessions_variables() {
        let c = opencode_config(&plan(), None, &keep()).unwrap();
        let s = &c["mcp"]["servers"][APP_NAME.to_string()];
        assert_eq!(s["type"], "local");
        assert_eq!(s["command"][0], "/opt/tb/bin/tailbus");
        assert_eq!(s["command"][1], "mcp");
        assert_eq!(s["environment"][var("AGENT")], "api");
        assert_eq!(s["environment"][var("SESSION")], "native-1-x");
        assert_eq!(s["timeout"]["execution"], 660_000);
    }

    #[test]
    fn opencode_keeps_the_users_own_config_content() {
        let user = r#"{"model":"x/y","mcp":{"servers":{"mine":{"type":"remote"}}}}"#;
        let c = opencode_config(&plan(), Some(user), &keep()).unwrap();
        assert_eq!(c["model"], "x/y");
        assert_eq!(c["mcp"]["servers"]["mine"]["type"], "remote");
        assert!(c["mcp"]["servers"][APP_NAME.to_string()].is_object());
        assert!(opencode_config(&plan(), Some("[1]"), &keep()).is_err());
        assert!(opencode_config(&plan(), Some("{oops"), &keep()).is_err());
    }

    #[test]
    fn opencode_gets_the_plugin_after_the_users_own() {
        let dir = Path::new("/s/native/9/opencode");
        let c = opencode_cli_config(dir, None).unwrap();
        assert_eq!(c["plugins"][0], "file:///s/native/9/opencode");
        let c = opencode_cli_config(dir, Some(r#"{"plugins":["mine"]}"#)).unwrap();
        assert_eq!(c["plugins"][0], "mine");
        assert_eq!(c["plugins"][1], "file:///s/native/9/opencode");
        assert!(opencode_cli_config(dir, Some(r#"{"plugins":"x"}"#)).is_err());
    }

    #[test]
    fn opencode_refuses_a_server_of_the_users() {
        let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(check_opencode_args(&args(&["--server", "http://x"])).is_err());
        assert!(check_opencode_args(&args(&["--server=http://x"])).is_err());
        assert!(check_opencode_args(&args(&["-c", "--auto"])).is_ok());
    }

    #[test]
    fn omp_gets_an_mcp_json_beside_its_extension() {
        let m = omp_mcp(&plan());
        let s = &m["mcpServers"][APP_NAME.to_string()];
        assert_eq!(s["command"], "/opt/tb/bin/tailbus");
        assert_eq!(s["args"][0], "mcp");
        assert_eq!(s["env"][var("SESSION")], "native-1-x");
        assert_eq!(omp_package()["omp"]["extensions"][0], "./index.ts");
    }

    #[test]
    fn the_plugins_get_the_variables_prefix() {
        for text in [OPENCODE_TUI, PI_EXTENSION, OMP_EXTENSION] {
            assert!(text.contains("__PREFIX__"));
            let out = script(text);
            assert!(!out.contains("__PREFIX__"));
            assert!(out.contains(&format!("{}_BIN", app().env[0])));
        }
    }

    #[test]
    fn a_gone_launchs_folder_is_swept_and_a_live_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(std::process::id().to_string());
        let gone = dir.path().join("999999999");
        let other = dir.path().join("notes");
        for d in [&live, &gone, &other] {
            fs::create_dir_all(d).unwrap();
        }
        sweep(dir.path());
        assert!(live.exists() && other.exists());
        assert!(!gone.exists());
    }
}

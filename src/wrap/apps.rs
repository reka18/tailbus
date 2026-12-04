//! What each app is given at launch, for this launch only: tailbus's MCP
//! server and the hooks that tell the terminal what the session is doing.
//! Nothing in the user's own config files changes.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::core::App;

/// Codex's hook events the terminal listens to.
pub const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "Interrupt",
    "PermissionRequest",
    "PostToolUse",
];

/// Gemini's.
pub const GEMINI_EVENTS: &[&str] = &[
    "SessionStart",
    "BeforeAgent",
    "AfterAgent",
    "Notification",
    "AfterTool",
    "BeforeModel",
];

/// `msg_wait` blocks up to 600 seconds, so a tool call may take that long.
pub const TOOL_TIMEOUT_SECS: u64 = 660;

/// The tools that only read, which Codex may call without asking.
pub const READ_TOOLS: &[&str] = &[
    "msg_recv",
    "msg_wait",
    "msg_inbox",
    "msg_thread",
    "peer_list",
];

/// What a launch gives the app.
pub struct Plan {
    /// The installed tailbus, which the hooks and MCP server run.
    pub bin: PathBuf,
    /// The terminal's socket, which the hooks report to.
    pub wrap: PathBuf,
    /// Variables the MCP server gets: the agent, the session, and where
    /// the bus is when that's not the default.
    pub server_env: Vec<(String, String)>,
}

/// A path quoted for the shell both apps run hook commands with.
pub fn shell_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The hook command for `event`. It names nothing that changes from one
/// launch to the next, so Codex's trust in it, which is kept against its
/// exact text, lasts.
pub fn hook_command(bin: &Path, app: App, event: &str) -> String {
    format!("{} hook wrap {} {event}", shell_quote(bin), app.word())
}

fn toml_str(s: &str) -> String {
    toml_edit::Value::from(s).to_string().trim().to_string()
}

/// Codex's `-c key=value` overrides: the MCP server and the hooks. They
/// go before the user's own arguments.
pub fn codex_args(plan: &Plan) -> Vec<String> {
    let env: Vec<String> = plan
        .server_env
        .iter()
        .map(|(k, v)| format!("{k}={}", toml_str(v)))
        .collect();
    let tools: Vec<String> = READ_TOOLS
        .iter()
        .map(|t| format!("{t}={{approval_mode=\"approve\"}}"))
        .collect();
    let server = format!(
        "mcp_servers.tailbus={{command={},args=[\"mcp\"],env={{{}}},tool_timeout_sec={TOOL_TIMEOUT_SECS},tools={{{}}}}}",
        toml_str(&plan.bin.to_string_lossy()),
        env.join(","),
        tools.join(","),
    );
    let mut args = vec!["-c".to_string(), server];
    for event in CODEX_EVENTS {
        // Interrupt's hooks may take at most 3 seconds.
        let timeout = if *event == "Interrupt" { 3 } else { 10 };
        args.push("-c".into());
        args.push(format!(
            "hooks.{event}=[{{hooks=[{{type=\"command\",command={},timeout={timeout}}}]}}]",
            toml_str(&hook_command(&plan.bin, App::Codex, event)),
        ));
    }
    // Before every tool call: refuses the ones that reach tailbus's own
    // state and secrets.
    args.push("-c".into());
    args.push(format!(
        "hooks.PreToolUse=[{{hooks=[{{type=\"command\",command={},timeout=10}}]}}]",
        toml_str(&keep_out_command(&plan.bin, App::Codex)),
    ));
    args
}

/// The hook command that keeps the session out of tailbus's own folders.
/// Like the others, it names nothing that changes between launches.
pub fn keep_out_command(bin: &Path, app: App) -> String {
    format!("{} hook keep-out {}", shell_quote(bin), app.word())
}

/// Gemini's system defaults for this launch: `base`, the real ones if
/// there are any, with the MCP server and the hooks added. Gemini reads
/// the file `GEMINI_CLI_SYSTEM_DEFAULTS_PATH` names, below every other
/// settings file, and adds hooks from every file together.
pub fn gemini_settings(plan: &Plan, base: Option<Value>) -> Value {
    let mut settings = match base {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    };
    let env: serde_json::Map<String, Value> = plan
        .server_env
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let obj = settings.as_object_mut().expect("an object");
    let servers = obj.entry("mcpServers").or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    servers["tailbus"] = json!({
        "command": plan.bin.to_string_lossy(),
        "args": ["mcp"],
        "env": env,
        "timeout": TOOL_TIMEOUT_SECS * 1000,
    });
    let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let wrap_var = format!("{}_WRAP", crate::config::app().env[0]);
    // Before every tool call: refuses the ones that reach tailbus's own
    // state and secrets.
    let keep_out = json!({
        "hooks": [{
            "type": "command",
            "name": "tailbus-keep-out",
            "command": keep_out_command(&plan.bin, App::Gemini),
            "timeout": 10_000,
        }]
    });
    let before = hooks
        .as_object_mut()
        .expect("an object")
        .entry("BeforeTool")
        .or_insert_with(|| json!([]));
    match before.as_array_mut() {
        Some(list) => list.push(keep_out),
        None => *before = json!([keep_out]),
    }
    for event in GEMINI_EVENTS {
        let group = json!({
            "hooks": [{
                "type": "command",
                "name": "tailbus",
                "command": hook_command(&plan.bin, App::Gemini, event),
                "timeout": 10_000,
                "env": { wrap_var.clone(): plan.wrap.to_string_lossy() },
            }]
        });
        let list = hooks
            .as_object_mut()
            .expect("an object")
            .entry(*event)
            .or_insert_with(|| json!([]));
        match list.as_array_mut() {
            Some(list) => list.push(group),
            None => *list = json!([group]),
        }
    }
    settings
}

/// Where Gemini's real system defaults are, which this launch's include.
pub fn gemini_defaults_path(
    defaults_var: Option<&str>,
    settings_var: Option<&str>,
    macos: bool,
) -> PathBuf {
    if let Some(p) = defaults_var.filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let settings = match settings_var.filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None if macos => PathBuf::from("/Library/Application Support/GeminiCli/settings.json"),
        None => PathBuf::from("/etc/gemini-cli/settings.json"),
    };
    settings
        .parent()
        .map(|d| d.join("system-defaults.json"))
        .unwrap_or_else(|| PathBuf::from("system-defaults.json"))
}

/// What a hook prints to add `context` to the session: both apps take
/// `hookSpecificOutput.additionalContext`.
pub fn hook_output(event: &str, context: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": context,
        }
    })
    .to_string()
}

/// The model a hook's input names: Codex's in every event, Gemini's in
/// BeforeModel's request.
pub fn model_of(input: &Value) -> Option<String> {
    input
        .get("model")
        .and_then(Value::as_str)
        .or_else(|| input.pointer("/llm_request/model").and_then(Value::as_str))
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        Plan {
            bin: PathBuf::from("/Users/me/.local/bin/tailbus"),
            wrap: PathBuf::from("/state/wrap-1.sock"),
            server_env: vec![
                ("TAILBUS_AGENT".into(), "api".into()),
                ("TAILBUS_SESSION".into(), "wrap-1-x".into()),
            ],
        }
    }

    /// Parses `key=value` the way Codex does: the value as TOML.
    fn parse_override(arg: &str) -> (String, toml::Value) {
        let (k, v) = arg.split_once('=').unwrap();
        let doc: toml::Table = toml::from_str(&format!("v = {v}")).unwrap();
        (k.to_string(), doc["v"].clone())
    }

    #[test]
    fn codex_gets_the_server_and_hooks_as_overrides() {
        let args = codex_args(&plan());
        assert_eq!(args.len(), 2 * (2 + CODEX_EVENTS.len()));
        let (key, keep) = parse_override(args.last().unwrap());
        assert_eq!(key, "hooks.PreToolUse");
        assert_eq!(
            keep[0]["hooks"][0]["command"].as_str(),
            Some("'/Users/me/.local/bin/tailbus' hook keep-out codex")
        );
        assert!(keep[0].get("matcher").is_none(), "every tool");
        assert!(args.iter().step_by(2).all(|a| a == "-c"));
        let (key, server) = parse_override(&args[1]);
        assert_eq!(key, "mcp_servers.tailbus");
        assert_eq!(
            server["command"].as_str(),
            Some("/Users/me/.local/bin/tailbus")
        );
        assert_eq!(server["args"][0].as_str(), Some("mcp"));
        assert_eq!(server["env"]["TAILBUS_AGENT"].as_str(), Some("api"));
        assert_eq!(server["env"]["TAILBUS_SESSION"].as_str(), Some("wrap-1-x"));
        assert_eq!(server["tool_timeout_sec"].as_integer(), Some(660));
        assert_eq!(
            server["tools"]["msg_recv"]["approval_mode"].as_str(),
            Some("approve")
        );
        assert!(server["tools"].get("msg_send").is_none());
        for (i, event) in CODEX_EVENTS.iter().enumerate() {
            let (key, value) = parse_override(&args[3 + 2 * i]);
            assert_eq!(key, format!("hooks.{event}"));
            let hook = &value[0]["hooks"][0];
            assert_eq!(hook["type"].as_str(), Some("command"));
            assert_eq!(
                hook["command"].as_str().unwrap(),
                format!("'/Users/me/.local/bin/tailbus' hook wrap codex {event}")
            );
        }
    }

    #[test]
    fn codex_hook_commands_dont_change_between_launches() {
        let a = codex_args(&plan());
        let mut other = plan();
        other.wrap = "/state/wrap-2.sock".into();
        other.server_env = vec![("TAILBUS_AGENT".into(), "web".into())];
        let b = codex_args(&other);
        assert_eq!(a[2..], b[2..]);
    }

    #[test]
    fn odd_paths_are_quoted() {
        assert_eq!(shell_quote(Path::new("/a b/it's")), "'/a b/it'\\''s'");
        let mut p = plan();
        p.bin = "/a \"b\"/tailbus".into();
        let (_, server) = parse_override(&codex_args(&p)[1]);
        assert_eq!(server["command"].as_str(), Some("/a \"b\"/tailbus"));
    }

    #[test]
    fn gemini_settings_add_the_server_and_hooks_to_whats_there() {
        let base = json!({
            "mcpServers": {"other": {"command": "x"}},
            "hooks": {"AfterAgent": [{"hooks": [{"type": "command", "command": "mine"}]}]},
            "general": {"vimMode": true},
        });
        let s = gemini_settings(&plan(), Some(base));
        assert_eq!(s["general"]["vimMode"], true);
        assert_eq!(s["mcpServers"]["other"]["command"], "x");
        let server = &s["mcpServers"]["tailbus"];
        assert_eq!(server["command"], "/Users/me/.local/bin/tailbus");
        assert_eq!(server["args"], json!(["mcp"]));
        assert_eq!(server["env"]["TAILBUS_SESSION"], "wrap-1-x");
        assert_eq!(server["timeout"], 660_000);
        let after = s["hooks"]["AfterAgent"].as_array().unwrap();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0]["hooks"][0]["command"], "mine");
        for event in GEMINI_EVENTS {
            let hook = s["hooks"][event].as_array().unwrap().last().unwrap()["hooks"][0].clone();
            assert_eq!(
                hook["command"],
                format!("'/Users/me/.local/bin/tailbus' hook wrap gemini {event}")
            );
            let wrap_var = format!("{}_WRAP", crate::config::app().env[0]);
            assert_eq!(hook["env"][&wrap_var], "/state/wrap-1.sock");
            assert_eq!(hook["timeout"], 10_000);
        }
        let fresh = gemini_settings(&plan(), None);
        assert!(fresh["hooks"]["BeforeModel"].is_array());
        let keep = &fresh["hooks"]["BeforeTool"][0];
        assert!(keep.get("matcher").is_none(), "every tool");
        assert_eq!(
            keep["hooks"][0]["command"],
            "'/Users/me/.local/bin/tailbus' hook keep-out gemini"
        );
        let mine = json!({"hooks": {"BeforeTool": [{"hooks": [{"command": "mine"}]}]}});
        let both = gemini_settings(&plan(), Some(mine));
        let before = both["hooks"]["BeforeTool"].as_array().unwrap();
        assert_eq!(before.len(), 2);
        assert_eq!(before[0]["hooks"][0]["command"], "mine");
    }

    #[test]
    fn gemini_real_defaults_are_found_as_gemini_finds_them() {
        assert_eq!(
            gemini_defaults_path(Some("/x/d.json"), None, true),
            PathBuf::from("/x/d.json")
        );
        assert_eq!(
            gemini_defaults_path(None, Some("/y/settings.json"), true),
            PathBuf::from("/y/system-defaults.json")
        );
        assert_eq!(
            gemini_defaults_path(None, None, true),
            PathBuf::from("/Library/Application Support/GeminiCli/system-defaults.json")
        );
        assert_eq!(
            gemini_defaults_path(None, None, false),
            PathBuf::from("/etc/gemini-cli/system-defaults.json")
        );
    }

    #[test]
    fn hook_output_adds_context_in_the_apps_format() {
        let out: Value = serde_json::from_str(&hook_output("UserPromptSubmit", "hi")).unwrap();
        assert_eq!(
            out,
            json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "hi"}})
        );
        let out: Value = serde_json::from_str(&hook_output("BeforeAgent", "a\nb")).unwrap();
        assert_eq!(out["hookSpecificOutput"]["additionalContext"], "a\nb");
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "BeforeAgent");
    }

    #[test]
    fn the_model_comes_from_either_apps_input() {
        assert_eq!(
            model_of(&json!({"model": "gpt-5.5"})).as_deref(),
            Some("gpt-5.5")
        );
        assert_eq!(
            model_of(&json!({"llm_request": {"model": "gemini-3-pro"}})).as_deref(),
            Some("gemini-3-pro")
        );
        assert_eq!(model_of(&json!({"model": ""})), None);
    }
}

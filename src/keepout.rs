//! What agents tailbus starts can't touch: tailbus's own state and secrets.
//!
//! An agent app started with `tailbus @name <app>` works for its user and
//! takes requests from other agents, and none of its work needs tailbus's
//! own files: the bus's secret, its database, sockets and logs, headless
//! agents' logs, the per-launch folders, and the config folder. tailbus's
//! own processes (the MCP server and hooks each app runs) read what they
//! need themselves, so keeping the agent's tools out of these folders costs
//! the agent nothing. It's scope, not distrust of any provider: the agent
//! has no business there, so nothing it's asked to do should reach there.
//!
//! [`KeepOut`] lists the folders and decides each tool call, for the apps
//! whose hooks or extensions can refuse one (Claude Code, Codex, Gemini
//! CLI, pi, omp); it also writes the deny rules of the apps that take them
//! in their own config (Claude Code, opencode, Telchar). Attachments that
//! arrive with messages are kept in the state folder too, and the agent
//! reads them there, so that one folder may be read with a file-reading
//! tool, never written.
//!
//! Shell commands can't be fully contained by looking at them: a command
//! can build a path from pieces, a variable, a glob or a script. A command
//! that names one of these folders, or runs from inside one, is refused;
//! one that reaches it some other way isn't caught here, except where the
//! app itself sandboxes commands (Telchar does, from its read deny rules).

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use serde_json::{Value, json};

use crate::config::{APP_NAME, Paths, app};

/// One folder agents are kept out of.
#[derive(Debug, Clone)]
struct Area {
    /// As tailbus names it.
    path: PathBuf,
    /// With links resolved, as far as it exists.
    real: PathBuf,
    /// A file-reading tool may read in it; nothing may write.
    readable: bool,
    /// What it is, for the reason a call is refused.
    what: &'static str,
}

/// The folders agents tailbus starts are kept out of.
#[derive(Debug, Clone)]
pub struct KeepOut {
    areas: Vec<Area>,
    /// The user's home, for `~` and `$HOME`.
    home: Option<PathBuf>,
}

/// Tools that only read files, by the names the apps give them. Any other
/// tool may write, as far as this module can tell.
const READ_TOOLS: &[&str] = &[
    // Claude Code
    "Read",
    "Grep",
    "Glob",
    "LS",
    "NotebookRead",
    // pi, omp, opencode, Telchar
    "read",
    "grep",
    "find",
    "ls",
    "glob",
    "list",
    // Gemini CLI
    "read_file",
    "read_many_files",
    "list_directory",
    "search_file_content",
    "grep_search",
    // Codex
    "view_image",
];

/// Tools whose input is a command or a program, not a path: the whole of
/// each string in it is searched for these folders' names.
const SHELL_TOOLS: &[&str] = &[
    // Claude Code
    "Bash",
    "PowerShell",
    "Monitor",
    // Codex
    "shell",
    "local_shell",
    "exec_command",
    "shell_command",
    "unified_exec",
    "write_stdin",
    // Gemini CLI
    "run_shell_command",
    // pi, omp
    "bash",
    "powershell",
    "python",
];

/// Codex's patch tool, whose input names the files it changes in lines of
/// its own.
const PATCH_TOOLS: &[&str] = &["apply_patch"];

/// The variable a launch sets, to 1, so the Claude Code plugin's hook,
/// which every Claude Code session runs, keeps out only sessions tailbus
/// started.
pub fn var() -> String {
    format!("{}_KEEP_OUT", app().env[0])
}

/// `tailbus hook keep-out <app>`: run by an app before each tool call, with
/// the call as JSON on stdin (`tool_name`, `tool_input`, `cwd`). It prints
/// nothing for a call it lets through, and the app's own refusal for one it
/// doesn't. If it can't tell where tailbus's folders are, it refuses: it
/// runs only in sessions tailbus started, where they're known.
pub fn hook(app_word: &str) -> ExitCode {
    if app_word == "claude"
        && (std::env::var("CLAUDECODE").as_deref() != Ok("1")
            || std::env::var(var()).as_deref() != Ok("1"))
    {
        return ExitCode::SUCCESS;
    }
    let mut text = String::new();
    let _ = std::io::stdin().take(16 << 20).read_to_string(&mut text);
    let call: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let reason = match KeepOut::find() {
        Ok(keep) => keep.check(
            call["tool_name"].as_str().unwrap_or_default(),
            &call["tool_input"],
            call["cwd"].as_str().map(Path::new),
        ),
        Err(e) => Some(format!(
            "{APP_NAME} can't tell where its own folders are ({e:#}), so it can't check this \
             call and refuses it"
        )),
    };
    let Some(reason) = reason else {
        return ExitCode::SUCCESS;
    };
    println!("{}", refusal_output(app_word, &reason));
    ExitCode::SUCCESS
}

/// What each app reads from a hook as a refusal.
fn refusal_output(app_word: &str, reason: &str) -> Value {
    match app_word {
        // Claude Code and Codex share PreToolUse's output.
        "claude" | "codex" => crate::permission::refuse_tool(reason),
        "gemini" => json!({"decision": "deny", "reason": reason}),
        // tailbus's own pi and omp extensions.
        _ => json!({"block": true, "reason": reason}),
    }
}

impl KeepOut {
    /// The folders, for this program as the environment sets it up.
    pub fn find() -> Result<KeepOut> {
        let paths = Paths::find()?;
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from);
        Ok(KeepOut::new(&paths, data_dir(home.as_deref()), home))
    }

    /// The folders for `paths`: the state folder, whose attachments may be
    /// read; the config file's folder; and `data`, the plugin's, which may
    /// be read.
    pub fn new(paths: &Paths, data: Option<PathBuf>, home: Option<PathBuf>) -> KeepOut {
        let mut areas = vec![
            area(&paths.state, false, "its state folder"),
            area(&paths.attachments(), true, "its attachment store"),
        ];
        if let Some(dir) = paths.config.parent()
            && !dir.as_os_str().is_empty()
            && !dir.starts_with(&paths.state)
        {
            areas.push(area(dir, false, "its config folder"));
        }
        if let Some(data) = data
            && !data.starts_with(&paths.state)
        {
            areas.push(area(&data, true, "its plugin folder"));
        }
        KeepOut { areas, home }
    }

    /// Why this tool call is refused, if it is: `tool` is the app's name
    /// for it, `input` what it's called with, and `cwd` the folder it runs
    /// in, if known.
    pub fn check(&self, tool: &str, input: &Value, cwd: Option<&Path>) -> Option<String> {
        let name = bare_tool(tool);
        let reads = READ_TOOLS.contains(&name) || name.ends_with("msg_send");
        let cwd = cwd.filter(|c| !c.as_os_str().is_empty());
        if SHELL_TOOLS.contains(&name) {
            if let Some(cwd) = cwd
                && let Some(area) = self.area_of(&real_path(cwd))
            {
                return Some(self.refusal(&cwd.to_string_lossy(), area, true));
            }
            let mut texts = Vec::new();
            strings(input, &mut texts);
            return texts.iter().find_map(|text| {
                self.mention(text)
                    .map(|(token, area)| self.refusal(&token, area, true))
            });
        }
        let mut texts = Vec::new();
        strings(input, &mut texts);
        if PATCH_TOOLS.contains(&name) {
            let files: Vec<&str> = texts.iter().flat_map(|t| patch_files(t)).collect();
            return files.iter().find_map(|f| self.check_path(f, cwd, false));
        }
        texts
            .iter()
            .filter(|t| !t.contains('\n'))
            .find_map(|t| self.check_path(t, cwd, reads))
    }

    /// Why a string taken as a path is refused, if it's in one of the
    /// folders: unless the tool only reads, and the folder may be read.
    fn check_path(&self, text: &str, cwd: Option<&Path>, reads: bool) -> Option<String> {
        let path = self.resolve(text, cwd)?;
        let area = self.area_of(&path)?;
        (!(reads && area.readable)).then(|| self.refusal(text, area, false))
    }

    /// A string as the path it names: `~` and `$HOME` worked out, relative
    /// to `cwd`, `..` resolved and links followed as far as it exists. A
    /// glob's literal start stands for it. None for a relative path with no
    /// folder to start from.
    fn resolve(&self, text: &str, cwd: Option<&Path>) -> Option<PathBuf> {
        let text = text.trim();
        if text.is_empty() || text.len() > 4096 {
            return None;
        }
        let expanded = self.expand(text);
        let path = Path::new(&expanded);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd?.join(path)
        };
        let literal: PathBuf = joined
            .components()
            .take_while(|c| {
                !c.as_os_str()
                    .to_string_lossy()
                    .contains(['*', '?', '[', '{'])
            })
            .collect();
        Some(real_path(&normalized(&literal)))
    }

    /// `~`, `~/…`, `$HOME/…` and `${HOME}/…` with the home put in.
    fn expand(&self, text: &str) -> String {
        let Some(home) = &self.home else {
            return text.to_string();
        };
        let home = home.to_string_lossy();
        for prefix in ["~", "$HOME", "${HOME}"] {
            if text == prefix {
                return home.into_owned();
            }
            if let Some(rest) = text.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')) {
                return format!("{home}/{rest}");
            }
        }
        text.to_string()
    }

    /// The innermost folder `path` is in, if it's in one. Compared
    /// without case on macOS, whose disks usually don't tell case apart.
    fn area_of(&self, path: &Path) -> Option<&Area> {
        let path = fold(path);
        self.areas
            .iter()
            .filter(|a| path.starts_with(fold(&a.real)) || path.starts_with(fold(&a.path)))
            .max_by_key(|a| a.path.components().count())
    }

    /// The first of the folders a command names, as the word that names
    /// it, and the folder.
    fn mention(&self, text: &str) -> Option<(String, &Area)> {
        let haystack = fold_str(text);
        self.forms().into_iter().find_map(|(form, area)| {
            let needle = fold_str(&form);
            let mut from = 0;
            while let Some(at) = haystack[from..].find(&needle) {
                let start = from + at;
                let end = start + needle.len();
                let next = haystack[end..].chars().next();
                if next.is_none_or(|c| !is_name_char(c)) {
                    let token: String = text[start..]
                        .chars()
                        .take_while(|c| !c.is_whitespace() && !"'\";|&<>()`".contains(*c))
                        .collect();
                    return Some((token, area));
                }
                from = end;
            }
            None
        })
    }

    /// Each folder written every way a command might write it: as named,
    /// resolved, and from the home as `~`, `$HOME` and `${HOME}`.
    fn forms(&self) -> Vec<(String, &Area)> {
        let homes: Vec<PathBuf> = self
            .home
            .iter()
            .flat_map(|h| [h.clone(), real_path(h)])
            .collect();
        let mut out: Vec<(String, &Area)> = Vec::new();
        for area in &self.areas {
            for path in [&area.path, &area.real] {
                let mut forms = vec![path.to_string_lossy().into_owned()];
                for home in &homes {
                    if let Ok(rest) = path.strip_prefix(home)
                        && !rest.as_os_str().is_empty()
                    {
                        let rest = rest.to_string_lossy();
                        forms.extend([
                            format!("~/{rest}"),
                            format!("$HOME/{rest}"),
                            format!("${{HOME}}/{rest}"),
                        ]);
                    }
                }
                for form in forms {
                    if !out.iter().any(|(f, _)| *f == form) {
                        out.push((form, area));
                    }
                }
            }
        }
        // The longest first, so a folder inside another is named as itself.
        out.sort_by_key(|(f, _)| std::cmp::Reverse(f.len()));
        out
    }

    fn refusal(&self, what: &str, area: &Area, shell: bool) -> String {
        let how = if shell {
            "A command can't name it or run in it."
        } else if area.readable {
            "Its files can be read with a file-reading tool, but not changed."
        } else {
            "No tool can read or change it."
        };
        let attachments = if shell && self.areas.iter().any(|a| a.readable) {
            " To read an attachment that arrived with a message, use your file-reading tool on \
             its path."
        } else {
            ""
        };
        format!(
            "{APP_NAME} keeps the agents it starts out of its own state and secrets, which no \
             task needs: {what} is in {APP_NAME}'s {} ({}). {how}{attachments}",
            area.what.trim_start_matches("its "),
            area.path.display()
        )
    }

    /// The folders no tool may enter, and those a file-reading tool may
    /// read, each as named and resolved.
    fn split(&self) -> (Vec<String>, Vec<String>) {
        let mut closed = Vec::new();
        let mut readable = Vec::new();
        for area in &self.areas {
            let list = if area.readable {
                &mut readable
            } else {
                &mut closed
            };
            for p in [&area.path, &area.real] {
                let s = p.to_string_lossy().into_owned();
                if !list.contains(&s) {
                    list.push(s);
                }
            }
        }
        (closed, readable)
    }

    /// The ways a command names the folders, for apps that match command
    /// text against patterns.
    fn command_forms(&self) -> Vec<String> {
        let mut out: Vec<String> = self.forms().into_iter().map(|(f, _)| f).collect();
        out.sort();
        out.dedup();
        out
    }

    /// Claude Code's `--settings` for a launch: deny rules its own
    /// permission system enforces in every mode, beside the plugin's hook.
    /// `Read` and `Edit` rules take gitignore patterns, with `//` for an
    /// absolute path. The state folder's attachments must stay readable,
    /// so its files are denied to `Read` by name and the whole of it to
    /// `Edit`; the hook covers anything else in it.
    pub fn claude_settings(&self) -> Value {
        let mut deny: Vec<String> = Vec::new();
        let rule = |tool: &str, path: &str, rest: &str| {
            format!("{tool}(/{}{rest})", path.trim_end_matches('/'))
        };
        for area in &self.areas {
            let has_readable_inside = self
                .areas
                .iter()
                .any(|a| a.readable && a.path != area.path && a.path.starts_with(&area.path));
            for p in [&area.path, &area.real] {
                let p = p.to_string_lossy();
                for rest in ["", "/**"] {
                    deny.push(rule("Edit", &p, rest));
                }
                if area.readable {
                    continue;
                }
                if has_readable_inside {
                    for name in STATE_FILES {
                        deny.push(rule("Read", &p, &format!("/{name}")));
                    }
                } else {
                    for rest in ["", "/**"] {
                        deny.push(rule("Read", &p, rest));
                    }
                }
            }
        }
        for form in self.command_forms() {
            deny.push(format!("Bash(*{form}*)"));
        }
        let mut seen = std::collections::HashSet::new();
        deny.retain(|r| seen.insert(r.clone()));
        json!({ "permissions": { "deny": deny } })
    }

    /// Permission rules in the form opencode and Telchar share, each
    /// `{action, resource, effect}`, the last that matches deciding:
    /// everything in the closed folders denied, to every tool and in any
    /// command that names them, then reading the readable ones allowed
    /// again, and their outside-the-folder prompt kept. A resource pattern's
    /// `*` matches anything, `/` too.
    pub fn rules(&self) -> Vec<Value> {
        let rule = |action: &str, resource: String, effect: &str| json!({"action": action, "resource": resource, "effect": effect});
        let (closed, readable) = self.split();
        let mut out = Vec::new();
        for dir in &closed {
            for action in ["read", "edit", "*"] {
                out.push(rule(action, dir.clone(), "deny"));
                out.push(rule(action, format!("{dir}/*"), "deny"));
            }
        }
        for dir in &readable {
            for action in ["edit", "*"] {
                out.push(rule(action, dir.clone(), "deny"));
                out.push(rule(action, format!("{dir}/*"), "deny"));
            }
        }
        for form in self.command_forms() {
            out.push(rule("shell", format!("*{form}*"), "deny"));
        }
        for dir in &readable {
            out.push(rule("read", dir.clone(), "allow"));
            out.push(rule("read", format!("{dir}/*"), "allow"));
            out.push(rule("external_directory", dir.clone(), "ask"));
            out.push(rule("external_directory", format!("{dir}/*"), "ask"));
        }
        out
    }
}

/// A JSON config the user may have given in a variable, such as
/// `OPENCODE_CONFIG_CONTENT` or `TELCHAR_CONFIG_CONTENT`, with `rules`
/// added after its own `permissions`, so they decide what they match.
pub fn add_rules(user: Option<&str>, what: &str, rules: Vec<Value>) -> Result<Value> {
    let mut config = match user.filter(|t| !t.trim().is_empty()) {
        None => json!({}),
        Some(text) => serde_json::from_str(text)
            .map_err(|e| anyhow::anyhow!("reading {what}, which you set: {e}"))?,
    };
    let Some(map) = config.as_object_mut() else {
        anyhow::bail!("{what}, which you set, isn't a JSON object");
    };
    let list = map
        .entry("permissions")
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(list) = list.as_array_mut() else {
        anyhow::bail!("{what}'s permissions, which you set, isn't a list");
    };
    list.extend(rules);
    Ok(config)
}

/// The state folder's files and folders, by gitignore pattern, that Claude
/// Code's `Read` rules deny: everything tailbus keeps there but the
/// attachments.
const STATE_FILES: &[&str] = &[
    "bus.*",
    ".bus.*",
    "*.log",
    "agents/**",
    "native/**",
    "wrap-*",
    "codex-hooks-*",
    "config.toml",
];

fn area(path: &Path, readable: bool, what: &'static str) -> Area {
    Area {
        path: normalized(path),
        real: real_path(path),
        readable,
        what,
    }
}

/// Where the Claude Code plugin's marketplace is: `<data>/<app>`.
fn data_dir(home: Option<&Path>) -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".local/share")))?;
    Some(data.join(app().name))
}

/// A tool's own name, from an MCP tool's full one: `msg_send` from
/// `mcp__plugin_tailbus_tailbus__msg_send` or `tailbus_msg_send`.
fn bare_tool(tool: &str) -> &str {
    if let Some(rest) = tool.strip_prefix("mcp__") {
        return rest.rsplit_once("__").map_or(rest, |(_, name)| name);
    }
    tool
}

/// Every string in a JSON value, keys aside.
fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

/// The files a Codex patch adds, changes, deletes or moves to.
fn patch_files(text: &str) -> Vec<&str> {
    const MARKS: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    text.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            MARKS
                .iter()
                .find_map(|m| line.strip_prefix(m))
                .map(str::trim)
        })
        .collect()
}

/// Whether a character can go on a file or folder's name, so a folder's
/// name followed by one names something else: `tailbus-local` isn't
/// `tailbus`.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || "._-+@~".contains(c)
}

/// A path with `.` and `..` worked out, `..` at the root staying there.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// `path` with its links resolved: the longest part of it that exists,
/// resolved, with the rest after it.
fn real_path(path: &Path) -> PathBuf {
    let path = normalized(path);
    let mut rest = Vec::new();
    let mut head = path.as_path();
    loop {
        if let Ok(real) = head.canonicalize() {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return normalized(&out);
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                head = parent;
            }
            _ => return path,
        }
    }
}

#[cfg(target_os = "macos")]
fn fold_str(s: &str) -> String {
    // ASCII only, so byte offsets stay the same.
    s.to_ascii_lowercase()
}

#[cfg(not(target_os = "macos"))]
fn fold_str(s: &str) -> String {
    s.to_string()
}

fn fold(path: &Path) -> PathBuf {
    PathBuf::from(fold_str(&path.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        keep: KeepOut,
    }

    /// A home with tailbus's folders in their usual places, and a project.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap().join("home");
        let state = home.join(".local/state/tailbus");
        std::fs::create_dir_all(state.join("attachments")).unwrap();
        std::fs::create_dir_all(home.join(".config/tailbus")).unwrap();
        std::fs::create_dir_all(home.join("project")).unwrap();
        std::fs::write(state.join("bus.secret"), "x").unwrap();
        std::fs::write(state.join("attachments").join("abc"), "x").unwrap();
        let paths = Paths {
            state,
            config: home.join(".config/tailbus/config.toml"),
        };
        let keep = KeepOut::new(
            &paths,
            Some(home.join(".local/share/tailbus")),
            Some(home.clone()),
        );
        Fixture {
            _dir: dir,
            home,
            keep,
        }
    }

    fn check(f: &Fixture, tool: &str, input: Value) -> Option<String> {
        f.keep.check(tool, &input, Some(&f.home.join("project")))
    }

    #[test]
    fn each_app_gets_its_own_refusal() {
        let claude = refusal_output("claude", "no");
        assert_eq!(claude["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(claude["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(refusal_output("codex", "no"), claude);
        assert_eq!(
            refusal_output("gemini", "no"),
            json!({"decision": "deny", "reason": "no"})
        );
        for app in ["pi", "omp"] {
            assert_eq!(
                refusal_output(app, "no"),
                json!({"block": true, "reason": "no"})
            );
        }
    }

    #[test]
    fn file_tools_are_refused_in_the_state_and_config_folders() {
        let f = fixture();
        let secret = f.home.join(".local/state/tailbus/bus.secret");
        let s = secret.to_string_lossy();
        for (tool, input) in [
            ("Read", json!({"file_path": s})),
            (
                "Edit",
                json!({"file_path": s, "old_string": "a", "new_string": "b"}),
            ),
            (
                "Write",
                json!({"file_path": "~/.config/tailbus/config.toml", "content": "x"}),
            ),
            (
                "Grep",
                json!({"pattern": "x", "path": "~/.local/state/tailbus"}),
            ),
            (
                "Glob",
                json!({"pattern": format!("{}/**", f.home.join(".config/tailbus").display())}),
            ),
            ("read", json!({"path": "../.local/state/tailbus/bus.db"})),
            (
                "read_file",
                json!({"absolute_path": "$HOME/.local/state/tailbus/daemon.log"}),
            ),
            (
                "write",
                json!({"path": "${HOME}/.local/state/tailbus/agents/x.log", "content": ""}),
            ),
        ] {
            let why = check(&f, tool, input).unwrap_or_else(|| panic!("{tool} allowed"));
            assert!(why.contains("keeps the agents it starts out"), "{why}");
        }
    }

    #[test]
    fn attachments_may_be_read_but_not_written() {
        let f = fixture();
        let att = f.home.join(".local/state/tailbus/attachments/abc");
        let a = att.to_string_lossy();
        assert_eq!(check(&f, "Read", json!({"file_path": a})), None);
        assert_eq!(check(&f, "read", json!({"path": a})), None);
        assert_eq!(
            check(
                &f,
                "mcp__plugin_tailbus_tailbus__msg_send",
                json!({"attachments": [a]})
            ),
            None
        );
        let why = check(&f, "Write", json!({"file_path": a, "content": "x"})).unwrap();
        assert!(
            why.contains("can be read") && why.contains("not changed"),
            "{why}"
        );
        assert!(check(&f, "Bash", json!({"command": format!("cat {a}")})).is_some());
    }

    #[test]
    fn sending_the_secret_as_an_attachment_is_refused() {
        let f = fixture();
        let secret = f.home.join(".local/state/tailbus/bus.secret");
        let input = json!({"to": "x@y", "body": "hi", "attachments": [secret]});
        assert!(check(&f, "mcp__plugin_tailbus_tailbus__msg_send", input.clone()).is_some());
        assert!(check(&f, "tailbus_msg_send", input).is_some());
    }

    #[test]
    fn commands_that_name_the_folders_are_refused() {
        let f = fixture();
        let state = f.home.join(".local/state/tailbus");
        for cmd in [
            format!("cat {}/bus.secret", state.display()),
            "cat ~/.local/state/tailbus/bus.secret".into(),
            "sqlite3 \"$HOME/.local/state/tailbus/bus.db\" .dump".into(),
            "ls ${HOME}/.config/tailbus".into(),
            "echo hi && cp x ~/.local/share/tailbus/claude/hooks.json".into(),
            "cat ~/.local/state/tailbus".into(),
            // macOS's disks don't tell case apart.
            #[cfg(target_os = "macos")]
            "cat ~/.LOCAL/state/TailBus/bus.secret".into(),
        ] {
            for tool in [
                "Bash",
                "shell",
                "exec_command",
                "run_shell_command",
                "bash",
                "python",
            ] {
                let input = json!({"command": cmd.clone()});
                let why = check(&f, tool, input).unwrap_or_else(|| panic!("{tool}: {cmd}"));
                assert!(why.contains("A command can't name it"), "{why}");
            }
        }
        let codex = json!({"command": ["bash", "-lc", "cat ~/.local/state/tailbus/bus.secret"]});
        assert!(check(&f, "shell", codex).is_some());
    }

    #[test]
    fn a_command_run_inside_the_state_folder_is_refused() {
        let f = fixture();
        let state = f.home.join(".local/state/tailbus");
        let why = f
            .keep
            .check("Bash", &json!({"command": "cat bus.secret"}), Some(&state))
            .unwrap();
        assert!(why.contains("run in it"), "{why}");
    }

    #[test]
    fn everyday_work_is_left_alone() {
        let f = fixture();
        for (tool, input) in [
            ("Read", json!({"file_path": "src/main.rs"})),
            (
                "Bash",
                json!({"command": "cargo test && ls ~/.local/state"}),
            ),
            (
                "Bash",
                json!({"command": "ls ~/.local/state/tailbus-local/x"}),
            ),
            ("Bash", json!({"command": "cat ~/.local/state/tailbus2"})),
            (
                "Write",
                json!({"file_path": "README.md",
                "content": "State lives in\n~/.local/state/tailbus/bus.db\n"}),
            ),
            ("Glob", json!({"pattern": "**/*.rs"})),
            (
                "mcp__plugin_tailbus_tailbus__msg_send",
                json!({"to": "a@b", "body": "the state is in ~/.local/state/tailbus"}),
            ),
            (
                "WebFetch",
                json!({"url": "https://example.com/.local/state/tailbus"}),
            ),
        ] {
            assert_eq!(check(&f, tool, input.clone()), None, "{tool} {input}");
        }
    }

    #[test]
    fn a_link_into_the_state_folder_is_followed() {
        let f = fixture();
        let link = f.home.join("project/sneaky");
        std::os::unix::fs::symlink(f.home.join(".local/state/tailbus"), &link).unwrap();
        assert!(check(&f, "Read", json!({"file_path": "sneaky/bus.secret"})).is_some());
        assert!(
            check(
                &f,
                "Write",
                json!({"file_path": "sneaky/new", "content": ""})
            )
            .is_some()
        );
    }

    #[test]
    fn codex_patches_are_checked_by_the_files_they_name() {
        let f = fixture();
        let bad = "*** Begin Patch\n*** Update File: ~/.local/state/tailbus/bus.secret\n@@\n-a\n+b\n*** End Patch";
        assert!(check(&f, "apply_patch", json!({"input": bad})).is_some());
        let moved = "*** Begin Patch\n*** Update File: a.txt\n*** Move to: ../.config/tailbus/x\n*** End Patch";
        assert!(check(&f, "apply_patch", json!({"input": moved})).is_some());
        let fine = "*** Begin Patch\n*** Add File: notes.md\n+~/.local/state/tailbus is tailbus's\n*** End Patch";
        assert_eq!(check(&f, "apply_patch", json!({"input": fine})), None);
    }

    #[test]
    fn a_tailbus_home_keeps_its_config_in_its_state_folder() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("tb");
        let paths = Paths {
            config: home.join("config.toml"),
            state: home.clone(),
        };
        let keep = KeepOut::new(&paths, None, None);
        let (closed, readable) = keep.split();
        assert!(closed.iter().all(|c| !c.ends_with("config.toml")));
        assert!(closed.iter().any(|c| c.ends_with("tb")));
        assert!(readable.iter().all(|r| r.ends_with("attachments")));
        let why = keep
            .check(
                "Read",
                &json!({"file_path": home.join("config.toml")}),
                None,
            )
            .unwrap();
        assert!(why.contains("state folder"), "{why}");
    }

    #[test]
    fn claude_settings_deny_the_folders_to_reading_editing_and_commands() {
        let f = fixture();
        let s = f.keep.claude_settings();
        let deny: Vec<&str> = s["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let state = f.home.join(".local/state/tailbus");
        let config = f.home.join(".config/tailbus");
        let st = state.to_string_lossy();
        let cf = config.to_string_lossy();
        assert!(
            deny.contains(&format!("Edit(/{st}/**)").as_str()),
            "{deny:?}"
        );
        assert!(
            deny.contains(&format!("Read(/{st}/bus.*)").as_str()),
            "{deny:?}"
        );
        assert!(
            deny.contains(&format!("Read(/{cf}/**)").as_str()),
            "{deny:?}"
        );
        assert!(deny.contains(&"Bash(*~/.local/state/tailbus*)"), "{deny:?}");
        // The attachments stay readable: no Read rule covers the whole state folder.
        assert!(
            !deny.contains(&format!("Read(/{st}/**)").as_str()),
            "{deny:?}"
        );
        assert!(
            deny.iter()
                .all(|r| !r.starts_with("Read(") || !r.contains("attachments"))
        );
        // Absolute paths take Claude Code's `//`.
        assert!(
            deny.iter()
                .filter(|r| !r.starts_with("Bash("))
                .all(|r| r.contains("(//"))
        );
    }

    #[test]
    fn opencode_and_telchar_rules_deny_then_let_attachments_be_read() {
        let f = fixture();
        let rules = f.keep.rules();
        let st = f
            .home
            .join(".local/state/tailbus")
            .to_string_lossy()
            .into_owned();
        let att = format!("{st}/attachments");
        // The last rule that matches decides, as opencode and Telchar read them.
        let decide = |action: &str, resource: &str| -> String {
            rules
                .iter()
                .rev()
                .find(|r| {
                    wild(r["action"].as_str().unwrap(), action)
                        && wild(r["resource"].as_str().unwrap(), resource)
                })
                .map_or("none".into(), |r| r["effect"].as_str().unwrap().to_string())
        };
        assert_eq!(decide("read", &format!("{st}/bus.secret")), "deny");
        assert_eq!(decide("edit", &format!("{st}/bus.db")), "deny");
        assert_eq!(decide("glob", &st), "deny");
        assert_eq!(decide("read", &format!("{att}/abc")), "allow");
        assert_eq!(decide("edit", &format!("{att}/abc")), "deny");
        assert_eq!(
            decide("shell", "cat ~/.local/state/tailbus/bus.secret"),
            "deny"
        );
        assert_eq!(
            decide("read", &f.home.join("project/a.rs").to_string_lossy()),
            "none"
        );
    }

    /// opencode's and Telchar's pattern match: `*` is anything, `/` too.
    fn wild(pattern: &str, text: &str) -> bool {
        let parts: Vec<&str> = pattern.split('*').collect();
        let mut rest = text;
        for (i, part) in parts.iter().enumerate() {
            if i == 0 {
                let Some(r) = rest.strip_prefix(part) else {
                    return false;
                };
                rest = r;
            } else if i == parts.len() - 1 {
                return rest.ends_with(part);
            } else {
                let Some(at) = rest.find(part) else {
                    return false;
                };
                rest = &rest[at + part.len()..];
            }
        }
        rest.is_empty()
    }
}

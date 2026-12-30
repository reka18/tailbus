//! `tailbus setup` and `tailbus service`: wiring tailbus into Claude Code,
//! checking the other agent apps,
//! and running the daemon as a service: a launchd agent on macOS, a
//! systemd user unit on Linux.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::config::{APP_NAME, Paths, app, env_var};
use crate::local::{self, Hello, Request};

/// The wait hook's timeout. Claude Code enforces it on `asyncRewake` hooks,
/// and once it passes an idle session can't be woken until its next turn.
const WAIT_HOOK_TIMEOUT_SECS: u64 = 7 * 86_400;
/// How long launchd gives a job to stop, unless it says otherwise.
const LAUNCHD_EXIT_TIMEOUT: u64 = 20;

fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .context("HOME is not set")
}

/// Whether a binary at `path` is an installed copy of this program: named
/// as the program, and outside any build directory. A `.new` waiting to be
/// moved into place, a `.prev` kept to go back to, or a `target/` build
/// isn't, and a path to one written into the plugin or a service would
/// break when it's moved, replaced or cleaned.
pub(crate) fn is_installed(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == app().name)
        && !path.components().any(|c| c.as_os_str() == "target")
}

/// A Homebrew install's binary by the path that survives upgrades. A binary
/// run from `<prefix>/bin`, which links into the version's own folder
/// (`<prefix>/Cellar/<name>/<version>/bin/<name>`), is reported by that
/// folder, which `brew upgrade` and `brew cleanup` remove. The services and
/// the plugin must run `<prefix>/opt/<name>/bin/<name>` instead, the link
/// Homebrew keeps pointed at the current version.
pub(crate) fn homebrew_stable(exe: PathBuf) -> PathBuf {
    let name = app().name;
    let parts: Vec<_> = exe.components().collect();
    let n = parts.len();
    if n >= 5
        && parts[n - 1].as_os_str() == name
        && parts[n - 2].as_os_str() == "bin"
        && parts[n - 4].as_os_str() == name
        && parts[n - 5].as_os_str() == "Cellar"
    {
        let prefix: PathBuf = parts[..n - 5].iter().collect();
        let stable = prefix.join("opt").join(name).join("bin").join(name);
        if stable.is_file() {
            return stable;
        }
    }
    exe
}

/// The binary the daemon's service runs, from its systemd unit or launchd
/// plist, if one is installed.
fn service_exe(paths: &Paths) -> Option<PathBuf> {
    if let Ok(unit) = unit_path(&daemon_unit(paths))
        && let Ok(text) = fs::read_to_string(unit)
        && let Some(exe) = unit_exe(&text)
    {
        return Some(exe);
    }
    let plist = fs::read_to_string(plist_path(&daemon_label(paths)).ok()?).ok()?;
    plist_exe(&plist)
}

/// The program a unit's `ExecStart` runs: its first word, quoted as setup
/// writes it or not.
fn unit_exe(text: &str) -> Option<PathBuf> {
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("ExecStart="))?
        .trim();
    let first = match line.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => line.split_whitespace().next()?,
    };
    (!first.is_empty()).then(|| PathBuf::from(first.replace("\\\\", "\\")))
}

/// The program a plist's `ProgramArguments` runs: its first string.
fn plist_exe(text: &str) -> Option<PathBuf> {
    let after = text.split("<key>ProgramArguments</key>").nth(1)?;
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")?;
    let raw = &after[start..start + end];
    let unxml = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    Some(PathBuf::from(unxml))
}

/// The installed binary: this one if it is, or else the one the daemon's
/// service runs, or the program in `~/.local/bin` or `~/.cargo/bin`.
/// Everything setup writes, the plugin and the services, runs this path, so
/// a binary run from where it waits or is built writes the one in place.
pub fn installed_exe(paths: &Paths) -> Result<PathBuf> {
    let exe = env::current_exe()?;
    let exe = homebrew_stable(exe.canonicalize().unwrap_or(exe));
    let home = home().ok();
    installed_from(&exe, service_exe(paths), home.as_deref())
}

fn installed_from(exe: &Path, service: Option<PathBuf>, home: Option<&Path>) -> Result<PathBuf> {
    if is_installed(exe) {
        return Ok(exe.to_path_buf());
    }
    let name = app().name;
    let candidates = service.into_iter().chain(home.into_iter().flat_map(|h| {
        [
            h.join(".local/bin").join(name),
            h.join(".cargo/bin").join(name),
        ]
    }));
    for candidate in candidates {
        if is_installed(&candidate) && candidate.is_file() {
            eprintln!(
                "Note: {} isn't where {APP_NAME} is installed, so what setup writes runs {}.",
                exe.display(),
                candidate.display()
            );
            return Ok(candidate);
        }
    }
    bail!(
        "{} isn't an installed {APP_NAME}, and there's none to point at instead: install it \
         as ~/.local/bin/{name} (or with `cargo install --path .`), then run setup from there, \
         so the plugin and services run a binary that stays put",
        exe.display()
    )
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

fn pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default() + "\n"
}

/// Writes the Claude Code plugin: the MCP server, and the hooks that push
/// messages into sessions. It lives in a local marketplace, so Claude Code
/// loads it in place.
pub fn claude(paths: &Paths, install: bool) -> Result<()> {
    let exe = installed_exe(paths)?;
    let plugin = write_plugin(&exe)?;
    println!("Wrote the Claude Code plugin to {}", plugin.display());
    if let Some(gone) = remove_old_pipe_skill()? {
        println!(
            "Removed the /pipe skill an earlier version wrote, {}",
            gone.display()
        );
    }
    let (root, name) = (plugin_root()?, app().name);

    if !install {
        println!(
            "To install it:\n  claude plugin marketplace add {}\n  claude plugin install {APP_NAME}@{APP_NAME}",
            root.display()
        );
        return Ok(());
    }

    let claude = find_claude()?;
    let added = Command::new(&claude)
        .args(["plugin", "marketplace", "add"])
        .arg(&root)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {}", claude.display()))?;
    let said = String::from_utf8_lossy(&added.stdout).to_string()
        + &String::from_utf8_lossy(&added.stderr);
    if !added.status.success() && !said.contains("already") {
        bail!("`claude plugin marketplace add` failed: {}", said.trim());
    }
    let installed = Command::new(&claude)
        .args(["plugin", "install"])
        .arg(format!("{name}@{name}"))
        .stdin(Stdio::null())
        .output()?;
    let said = String::from_utf8_lossy(&installed.stdout).to_string()
        + &String::from_utf8_lossy(&installed.stderr);
    if !installed.status.success() && !said.contains("already") {
        bail!("`claude plugin install` failed: {}", said.trim());
    }
    println!(
        "Installed the {APP_NAME} plugin. Sessions started from now on load it. Restart \
         sessions that are already open: /reload-plugins rereads the plugin's files, but \
         keeps a {APP_NAME} server that's already running on the old version."
    );
    Ok(())
}

/// The end of the mark setup before 1.0 put on the personal `/pipe` skill
/// it wrote, `~/.claude/skills/pipe/SKILL.md`, so it can tell its own file
/// from a person's. For machines upgrading from 0.3; it can go after 1.0.
const OLD_PIPE_MARK_END: &str = "setup claude`, which rewrites this file. -->";

/// Removes the personal `/pipe` skill setup wrote before 1.0, which names
/// tools that no longer exist, when it carries setup's mark; a person's own
/// is left. Returns the file removed, if one was.
pub(crate) fn remove_old_pipe_skill() -> Result<Option<PathBuf>> {
    let config = env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(
            || home().map(|h| h.join(".claude")),
            |d| Ok(PathBuf::from(d)),
        )?;
    remove_old_pipe_skill_at(&config.join("skills/pipe/SKILL.md"))
}

fn remove_old_pipe_skill_at(path: &Path) -> Result<Option<PathBuf>> {
    match fs::read_to_string(path) {
        Ok(text) if text.contains(OLD_PIPE_MARK_END) => {
            fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
            // Its folder, if nothing else is in it.
            if let Some(dir) = path.parent() {
                let _ = fs::remove_dir(dir);
            }
            Ok(Some(path.to_path_buf()))
        }
        _ => Ok(None),
    }
}

/// Whether the installed Claude Code plugin has the team hook, which holds
/// a `--team` session to reading while a teammate's text is in its turn. A
/// plugin written before team mode doesn't, until `setup refresh`.
pub(crate) fn team_hook_installed() -> bool {
    let Ok(root) = plugin_root() else {
        return false;
    };
    let hooks = root.join(app().name).join("hooks/hooks.json");
    let Ok(text) = fs::read_to_string(hooks) else {
        return false;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    json["hooks"]["PreToolUse"]
        .as_array()
        .is_some_and(|entries| {
            entries.iter().any(|e| {
                e["hooks"].as_array().is_some_and(|hs| {
                    hs.iter().any(|h| {
                        h["args"] == serde_json::json!(["hook", "team"])
                            && h.get("matcher").is_none()
                    })
                }) && e.get("matcher").is_none()
            })
        })
}

/// The local marketplace the plugin lives in, which Claude Code loads in
/// place: `<data>/<app>/claude`.
pub(crate) fn plugin_root() -> Result<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(
            || home().map(|h| h.join(".local/share")),
            |d| Ok(PathBuf::from(d)),
        )?;
    Ok(data.join(app().name).join("claude"))
}

/// The plugin's folder in it.
pub(crate) fn plugin_dir() -> Result<PathBuf> {
    Ok(plugin_root()?.join(app().name))
}

/// Writes every file of the plugin, running `exe`: its marketplace entry,
/// manifest, MCP server, hooks and the skills. Returns its folder.
pub(crate) fn write_plugin(exe: &Path) -> Result<PathBuf> {
    write_plugin_at(&plugin_root()?, exe)
}

/// [`write_plugin`] into the marketplace at `root`.
fn write_plugin_at(root: &Path, exe: &Path) -> Result<PathBuf> {
    let exe = exe.to_string_lossy();
    let name = app().name;
    let plugin = root.join(name);
    let description = app().about;
    write(
        &root.join(".claude-plugin/marketplace.json"),
        &pretty(&json!({
            "name": name,
            "owner": {"name": "Skeptic Dog Software"},
            "plugins": [{"name": name, "source": format!("./{name}"), "description": description}]
        })),
    )?;
    write(
        &plugin.join(".claude-plugin/plugin.json"),
        &pretty(&json!({
            "name": name,
            "version": env!("CARGO_PKG_VERSION"),
            "description": description,
            "repository": env!("CARGO_PKG_REPOSITORY")
        })),
    )?;
    write(
        &plugin.join(".mcp.json"),
        &pretty(&json!({"mcpServers": {name: {"command": exe, "args": ["mcp"]}}})),
    )?;
    let wait = json!({
        "type": "command", "command": exe, "args": ["hook", "wait"],
        "asyncRewake": true, "timeout": WAIT_HOOK_TIMEOUT_SECS
    });
    // Fired after every tool call, so it doesn't hold the session up.
    let done = json!({
        "type": "command", "command": exe, "args": ["hook", "tool-done"],
        "async": true, "timeout": 10
    });
    write(
        &plugin.join("hooks/hooks.json"),
        &pretty(&json!({
            "description": format!("{name}: show messages from other agents, waking the session when it's idle"),
            "hooks": {
                "SessionStart": [{"hooks": [
                    {"type": "command", "command": exe, "args": ["hook", "session-start"], "timeout": 10},
                    wait.clone()
                ]}],
                "UserPromptSubmit": [{"hooks": [
                    {"type": "command", "command": exe, "args": ["hook", "prompt"], "timeout": 10}
                ]}],
                // Holds a --team session to reading while it serves a
                // teammate. Any other session returns at once.
                "PreToolUse": [{"hooks": [
                    {"type": "command", "command": exe, "args": ["hook", "team"], "timeout": 10,
                     "onFailure": "block"}
                ]}],
                "PostToolUse": [{"hooks": [done.clone()]}],
                "PostToolUseFailure": [{"hooks": [done]}],
                // Keeps the model peers see current (Claude Code 2.1.251+).
                "PostModelSwitch": [{"hooks": [
                    {"type": "command", "command": exe, "args": ["hook", "model-switch"],
                     "async": true, "timeout": 10}
                ]}],
                "Stop": [{"hooks": [wait]}]
            }
        })),
    )?;
    // The plugin's folder is all this binary's: a command an earlier
    // version wrote, such as /pipe, goes.
    match fs::remove_dir_all(plugin.join("commands")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).context("removing the plugin's old commands");
        }
        _ => {}
    }
    // The ACR method.
    write(
        &plugin.join("skills/acr/SKILL.md"),
        include_str!("../plugin/skills/acr/SKILL.md"),
    )?;
    // A lighter review: two fresh reviewers from different model families on the whole change.
    write(
        &plugin.join("skills/review/SKILL.md"),
        include_str!("../plugin/skills/review/SKILL.md"),
    )?;
    // Scores a finished review against defects known some other way.
    write(
        &plugin.join("skills/review-score/SKILL.md"),
        include_str!("../plugin/skills/review-score/SKILL.md"),
    )?;
    Ok(plugin)
}

/// The home variable a service is given: under the program's first
/// environment prefix, which is the one it writes.
fn home_var() -> String {
    format!("{}_HOME", app().env.first().copied().unwrap_or("TAILBUS"))
}

/// The agent apps `tailbus @NAME <app>` starts, in the order `setup all`
/// sets them up.
pub const APPS: [&str; 7] = [
    "claude", "codex", "gemini", "telchar", "opencode", "pi", "omp",
];

/// What `tailbus setup <app>` does for an app other than Claude Code: they
/// get the bus at each launch, so there's nothing to write. It checks the
/// app is there and new enough, and says how to start it and what it asks
/// the first time.
pub fn setup_app(name: &str) -> Result<()> {
    use crate::launch::AppKind;
    let app_kind = match AppKind::from_word(name) {
        Some(AppKind::Claude) | None => bail!(
            "{APP_NAME} can set up {}, not `{name}`",
            crate::launch::app_list()
        ),
        Some(app_kind) => app_kind,
    };
    let title = app_kind.title();
    let install = match app_kind.floor() {
        Some(floor) => format!("install {title} {floor} or later"),
        None => format!("install {title}"),
    };
    let program = find_program(name)
        .with_context(|| format!("can't find the `{name}` command; {install}"))?;
    crate::launch::check_floor(app_kind, &program, &format!("{APP_NAME} setup {name}"))?;
    let version = app_version(&program);
    println!(
        "Found {title}{} at {}.",
        version.map(|v| format!(" ({v})")).unwrap_or_default(),
        program.display()
    );
    println!("Start it on the bus with `{APP_NAME} @NAME {name}`.");
    match app_kind {
        AppKind::Codex => println!(
            "The first time, Codex asks you to review {APP_NAME}'s hooks: choose \"Trust all and continue\", or trust them later in /hooks."
        ),
        AppKind::Gemini => println!(
            "Gemini runs hooks only in folders it trusts, so trust the folders you start it in."
        ),
        AppKind::Opencode => println!(
            "{APP_NAME} starts it with --standalone, a server of its own for that launch, \
             so it can load {APP_NAME}'s plugin; your own `opencode` launches are unchanged."
        ),
        AppKind::Pi | AppKind::Omp => println!(
            "{APP_NAME} loads an extension of its own into it for that launch; your settings \
             and extensions are unchanged."
        ),
        AppKind::Claude | AppKind::Telchar => {}
    }
    Ok(())
}

/// The first line of an app's `--version` output, if it gives one.
fn app_version(program: &Path) -> Option<String> {
    let out = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?.trim();
    (out.status.success() && !line.is_empty()).then(|| line.to_string())
}

/// `tailbus setup all`: the daemon's service, then every agent app that's
/// installed. Apps that aren't are named, with the command for later. It
/// fails if no app is installed, or if any app's setup failed, after
/// trying the rest.
pub fn all(paths: &Paths) -> Result<()> {
    service_install(paths)?;
    let (mut found, mut missing, mut skipped, mut failed) = (0, Vec::new(), Vec::new(), Vec::new());
    for name in APPS {
        if find_program(name).is_none() {
            missing.push(name);
            continue;
        }
        // A program of the same name that isn't the app (Debian's `pi`
        // prints the digits of pi) is passed over with a note, not a
        // failure. A real app below its floor still fails.
        if let Some(why) = not_the_app(name) {
            println!("{APP_NAME} setup all: skipping `{name}`: {why}");
            skipped.push(name);
            continue;
        }
        found += 1;
        let done = if name == "claude" {
            claude(paths, true)
        } else {
            setup_app(name)
        };
        if let Err(e) = done {
            eprintln!("{APP_NAME} setup {name}: {e:#}");
            failed.push(name);
        }
    }
    if !missing.is_empty() {
        println!(
            "Not installed: {}. Install one later, then run `{APP_NAME} setup <app>`.",
            missing.join(", ")
        );
    }
    if !skipped.is_empty() {
        println!(
            "Skipped: {}. If one of them is the app, run `{APP_NAME} setup <app>` to see why.",
            skipped.join(", ")
        );
    }
    if found == 0 {
        bail!(
            "the bus is running, but no agent app is installed: install Claude Code, Codex, Gemini CLI, Telchar, opencode, pi or omp, then run `{APP_NAME} setup <app>`"
        );
    }
    if !failed.is_empty() {
        bail!("setup failed for {}", failed.join(", "));
    }
    Ok(())
}

/// Why the program called `name` on this machine looks like something other
/// than that app: its `--version` ran and printed no version at all. `None`
/// when it is the app, or when that can't be told; then setup checks it.
fn not_the_app(name: &str) -> Option<String> {
    let app_kind = crate::launch::AppKind::from_word(name)?;
    let program = find_program(name)?;
    match crate::launch::floor_status(app_kind, &program).ok()? {
        crate::launch::Floor::NoVersion(text) => Some(format!(
            "`{} --version` printed no version ({text:?}), so it doesn't look like {}",
            program.display(),
            app_kind.title()
        )),
        _ => None,
    }
}

pub fn find_claude() -> Result<PathBuf> {
    find_program("claude")
        .context("can't find the `claude` command; install Claude Code, or use --no-install")
}

/// Finds a command: on `PATH`, then in `~/.local/bin`, then in Homebrew's
/// `bin`, which a shell started without a login `PATH` misses.
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let on_path = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    let local = home().ok().map(|h| h.join(".local/bin"));
    on_path
        .into_iter()
        .chain(local)
        .chain([PathBuf::from("/opt/homebrew/bin")])
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn plist_path(label: &str) -> Result<PathBuf> {
    Ok(home()?
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist")))
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn launchctl(args: &[&str]) -> Result<std::process::Output> {
    Ok(Command::new("launchctl")
        .args(args)
        .stdin(Stdio::null())
        .output()?)
}

/// Which service manager runs tailbus here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Manager {
    Launchd,
    Systemd,
}

fn manager(what: &str, instead: &str) -> Result<Manager> {
    if cfg!(target_os = "macos") {
        return Ok(Manager::Launchd);
    }
    let systemd = Command::new("systemctl")
        .args(["--user", "--version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if systemd {
        return Ok(Manager::Systemd);
    }
    bail!(
        "`{what}` needs launchd or a systemd user session; elsewhere, run `{instead}` under your service manager"
    )
}

fn systemctl(args: &[&str]) -> Result<()> {
    let out = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("running systemctl")?;
    if !out.status.success() {
        bail!(
            "systemctl --user {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// A systemd user unit that runs this binary and restarts it if it stops.
struct UserUnit<'a> {
    name: &'a str,
    description: &'a str,
    args: &'a [&'a str],
    /// A unit it needs running first.
    after: Option<&'a str>,
}

fn unit_path(name: &str) -> Result<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(
            || home().map(|h| h.join(".config")),
            |d| Ok(PathBuf::from(d)),
        )?;
    Ok(config.join("systemd/user").join(format!("{name}.service")))
}

impl UserUnit<'_> {
    fn text(&self, exe: &Path) -> String {
        let after = match self.after {
            Some(unit) => format!("After={unit}.service\nRequires={unit}.service\n"),
            None => "After=network-online.target\n".to_string(),
        };
        let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let command: Vec<String> = std::iter::once(exe.to_string_lossy().into_owned())
            .chain(self.args.iter().map(|a| a.to_string()))
            .map(|a| quoted(&a))
            .collect();
        let home_env = env_var("HOME")
            .map(|h| format!("Environment={}\n", quoted(&format!("{}={h}", home_var()))))
            .unwrap_or_default();
        format!(
            "[Unit]\nDescription={}\n{after}\n[Service]\nExecStart={}\n{home_env}Restart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
            self.description,
            command.join(" ")
        )
    }

    /// Writes the unit, running `exe`, and starts it, replacing a running
    /// one.
    fn start(&self, exe: &Path) -> Result<String> {
        write(&unit_path(self.name)?, &self.text(exe))?;
        start_unit(self.name)
    }
}

/// Starts a systemd user unit already written, replacing a running one.
/// Returns where it runs.
fn start_unit(name: &str) -> Result<String> {
    let unit = format!("{name}.service");
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", &unit])?;
    systemctl(&["restart", &unit])?;
    Ok(format!("systemd --user {unit}"))
}

/// Stops a systemd user unit and removes it. Returns its path.
fn stop_unit(name: &str) -> Result<PathBuf> {
    let _ = systemctl(&["disable", "--now", &format!("{name}.service")]);
    let path = unit_path(name)?;
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let _ = systemctl(&["daemon-reload"]);
    Ok(path)
}

/// Without linger, a user's services stop when they log out.
fn linger_hint() {
    let user = env::var("USER").unwrap_or_default();
    let shown = Command::new("loginctl")
        .args(["show-user", &user, "-p", "Linger"])
        .stdin(Stdio::null())
        .output();
    if shown.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "Linger=no") {
        println!(
            "It runs while you're logged in. To keep it running after you log out: \
             sudo loginctl enable-linger {user}"
        );
    }
}

/// What tells this home's services from the default home's: nothing for
/// the default, or a short hash of this home's folder, so a second home on
/// the same machine, such as a test's, never replaces the first one's
/// daemon.
fn instance(paths: &Paths) -> Option<String> {
    if Paths::default_state().ok().as_deref() == Some(paths.state.as_path()) {
        return None;
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(paths.state.as_os_str().as_encoded_bytes());
    Some(digest.iter().take(4).map(|b| format!("{b:02x}")).collect())
}

fn daemon_label(paths: &Paths) -> String {
    match instance(paths) {
        Some(i) => format!("{}.{i}", app().label),
        None => app().label.to_string(),
    }
}

fn daemon_unit(paths: &Paths) -> String {
    match instance(paths) {
        Some(i) => format!("{}-{i}", app().name),
        None => app().name.to_string(),
    }
}

/// A launchd agent that runs this binary at login and restarts it if it
/// stops.
struct LaunchAgent<'a> {
    label: &'a str,
    args: &'a [&'a str],
    log: &'a Path,
    /// The fewest seconds between starts.
    throttle: u32,
    /// How long it gets to stop before launchd kills it, if not launchd's
    /// default.
    exit_timeout: Option<u64>,
}

impl LaunchAgent<'_> {
    fn plist(&self, exe: &Path) -> String {
        let mut env_vars = String::from(
            "        <key>PATH</key><string>/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin</string>\n",
        );
        if let Some(home) = env_var("HOME") {
            env_vars.push_str(&format!(
                "        <key>{}</key><string>{}</string>\n",
                home_var(),
                xml(&home)
            ));
        }
        let args: String = self
            .args
            .iter()
            .map(|a| format!("        <string>{}</string>\n", xml(a)))
            .collect();
        let exit_timeout = self
            .exit_timeout
            .map(|s| format!("    <key>ExitTimeOut</key><integer>{s}</integer>\n"))
            .unwrap_or_default();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
{args}    </array>
    <key>EnvironmentVariables</key>
    <dict>
{env_vars}    </dict>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>ThrottleInterval</key><integer>{throttle}</integer>
{exit_timeout}    <key>StandardOutPath</key><string>{log}</string>
    <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
            label = xml(self.label),
            exe = xml(&exe.to_string_lossy()),
            throttle = self.throttle,
            log = xml(&self.log.to_string_lossy()),
        )
    }

    /// Writes the plist and starts the job, replacing a running one.
    /// Returns the launchd domain it's in.
    fn start(&self, exe: &Path) -> Result<String> {
        let path = plist_path(self.label)?;
        write(&path, &self.plist(exe))?;
        load_plist(self.label, &path, self.exit_timeout)
    }
}

/// Loads a launchd agent's plist, already written, replacing a running
/// job. `exit_timeout` is the job's, if not launchd's default. Returns the
/// launchd domain it's in.
fn load_plist(label: &str, path: &Path, exit_timeout: Option<u64>) -> Result<String> {
    let path_str = path.to_string_lossy().to_string();
    // A GUI session's domain when there is one; over ssh with nobody
    // logged in at the screen, the user domain.
    for domain in domains() {
        let booted = launchctl(&["bootout", &format!("{domain}/{label}")])?;
        // A job on its way out can't be replaced until it's gone, which
        // can take as long as launchd gives it.
        let wait = match booted.status.success() {
            true => exit_timeout.unwrap_or(LAUNCHD_EXIT_TIMEOUT) + 5,
            false => 0,
        };
        let until = Instant::now() + Duration::from_secs(wait);
        loop {
            let out = launchctl(&["bootstrap", &domain, &path_str])?;
            if out.status.success() {
                return Ok(domain);
            }
            if Instant::now() >= until {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
    bail!("launchctl couldn't load {}", path.display())
}

fn domains() -> [String; 2] {
    let uid = unsafe { libc::getuid() };
    [format!("gui/{uid}"), format!("user/{uid}")]
}

/// Stops a launchd agent and removes its plist. Returns the plist's path.
fn stop_launch_agent(label: &str) -> Result<PathBuf> {
    for domain in domains() {
        let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);
    }
    let path = plist_path(label)?;
    if path.exists() {
        fs::remove_file(&path)?;
    }
    Ok(path)
}

/// Loads the config as the daemon would, before the service replaces a
/// running daemon: a config the daemon would refuse is reported here, in
/// the terminal, and the running daemon is left as it is, not swapped for
/// one that won't start and that launchd or systemd keeps restarting.
pub fn check_config(paths: &Paths) -> Result<()> {
    crate::config::Config::load(&paths.config)
        .map(drop)
        .with_context(|| {
            format!(
                "the daemon wouldn't start with this config, so the running one is left as it is; \
             fix {} and run this again",
                paths.config.display()
            )
        })
}

/// Runs the daemon as a service that starts at login and restarts if it
/// stops. Running it again replaces the running daemon, for upgrades.
pub fn service_install(paths: &Paths) -> Result<()> {
    check_config(paths)?;
    let manager = manager(
        &format!("{APP_NAME} service"),
        &format!("{APP_NAME} daemon"),
    )?;
    paths.make_state_dir()?;
    let exe = installed_exe(paths)?;
    let (label, unit) = (daemon_label(paths), daemon_unit(paths));
    let job = match manager {
        Manager::Launchd => {
            let domain = LaunchAgent {
                label: &label,
                args: &["daemon"],
                log: &paths.log(),
                throttle: 10,
                exit_timeout: None,
            }
            .start(&exe)?;
            format!("launchd {domain}/{label}")
        }
        Manager::Systemd => UserUnit {
            name: &unit,
            description: &format!("{APP_NAME}: {}", app().about),
            args: &["daemon"],
            after: None,
        }
        .start(&exe)?,
    };
    let log = match manager {
        Manager::Launchd => paths.log().display().to_string(),
        Manager::Systemd => format!("journalctl --user -u {unit}"),
    };
    let socket = paths.socket();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match local::call::<Hello>(&socket, &Request::Hello) {
            Ok(hello) => {
                let on = if hello.machine.is_empty() {
                    "waiting for Tailscale".to_string()
                } else {
                    format!("on {}, owned by {}", hello.machine, hello.owner)
                };
                println!("{APP_NAME} {} is running {on} ({job}).", hello.version);
                println!("Log: {log}");
                if manager == Manager::Systemd {
                    linger_hint();
                }
                return Ok(());
            }
            Err(e) if Instant::now() >= until => {
                bail!("{job} started the daemon, but it isn't answering ({e:#}). See {log}");
            }
            Err(_) => thread::sleep(Duration::from_millis(250)),
        }
    }
}

pub fn service_uninstall(paths: &Paths) -> Result<()> {
    let path = match manager(
        &format!("{APP_NAME} service"),
        &format!("{APP_NAME} daemon"),
    )? {
        Manager::Launchd => stop_launch_agent(&daemon_label(paths))?,
        Manager::Systemd => stop_unit(&daemon_unit(paths))?,
    };
    println!(
        "Stopped the {APP_NAME} daemon and removed {}.",
        path.display()
    );
    Ok(())
}

pub(crate) fn read_config(paths: &Paths) -> Result<toml_edit::DocumentMut> {
    let text = match fs::read_to_string(&paths.config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", paths.config.display())),
    };
    text.parse()
        .with_context(|| format!("in {}", paths.config.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_setup_writes_runs_the_installed_binary_not_a_waiting_or_built_one() {
        let name = app().name;
        let dir = std::env::temp_dir().join(format!("tb-installed-{}", crate::util::new_id()));
        let bin = dir.join(".local/bin");
        fs::create_dir_all(&bin).unwrap();
        let installed = bin.join(name);
        fs::write(&installed, "").unwrap();
        // The installed one itself.
        assert_eq!(
            installed_from(&installed, None, Some(&dir)).unwrap(),
            installed
        );
        // One waiting to be moved in, one kept to go back to, and a build all
        // write the installed one.
        for waiting in [
            bin.join(format!("{name}.new")),
            bin.join(format!("{name}.prev")),
            dir.join(format!("src/target/release/{name}")),
        ] {
            assert_eq!(
                installed_from(&waiting, None, Some(&dir)).unwrap(),
                installed
            );
        }
        // The service's binary wins over ~/.local/bin.
        let service = dir.join(format!("opt/{name}"));
        fs::create_dir_all(service.parent().unwrap()).unwrap();
        fs::write(&service, "").unwrap();
        let waiting = bin.join(format!("{name}.new"));
        assert_eq!(
            installed_from(&waiting, Some(service.clone()), Some(&dir)).unwrap(),
            service
        );
        // With none installed, it says so rather than write a path that moves.
        let e = installed_from(&waiting, None, Some(&dir.join("elsewhere"))).unwrap_err();
        assert!(format!("{e:#}").contains("isn't an installed"), "{e:#}");
    }

    #[test]
    fn the_plugin_drops_commands_an_earlier_version_wrote() {
        let root = std::env::temp_dir().join(format!("tb-plugin-{}", crate::util::new_id()));
        let exe = Path::new("/opt/bin/tailbus");
        // None there yet isn't an error.
        let plugin = write_plugin_at(&root, exe).unwrap();
        assert!(plugin.join("hooks/hooks.json").is_file());
        let old = plugin.join("commands/pipe.md");
        write(&old, "the old /pipe").unwrap();
        write_plugin_at(&root, exe).unwrap();
        assert!(!plugin.join("commands").exists(), "commands/ is gone");
        assert!(plugin.join("skills/review/SKILL.md").is_file());
        let hooks = fs::read_to_string(plugin.join("hooks/hooks.json")).unwrap();
        assert!(!hooks.contains("subagent"), "{hooks}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_the_pipe_skill_setup_wrote_is_removed() {
        let dir = std::env::temp_dir().join(format!("tb-pipe-{}", crate::util::new_id()));
        let ours = dir.join("ours/pipe/SKILL.md");
        write(
            &ours,
            "---\nname: pipe\n---\n<!-- Installed by `tailbus setup claude`, which rewrites this file. -->\nbody\n",
        )
        .unwrap();
        assert_eq!(remove_old_pipe_skill_at(&ours).unwrap(), Some(ours.clone()));
        assert!(
            !ours.parent().unwrap().exists(),
            "its empty folder goes too"
        );
        let theirs = dir.join("theirs/pipe/SKILL.md");
        write(&theirs, "---\nname: pipe\n---\nmy own /pipe\n").unwrap();
        assert_eq!(remove_old_pipe_skill_at(&theirs).unwrap(), None);
        assert!(theirs.is_file(), "a person's own is left");
        assert_eq!(
            remove_old_pipe_skill_at(&dir.join("absent/SKILL.md")).unwrap(),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_homebrew_install_runs_the_link_that_survives_upgrades() {
        let name = app().name;
        let prefix = std::env::temp_dir().join(format!("tb-brew-{}", crate::util::new_id()));
        let keg = prefix.join(format!("Cellar/{name}/0.2.3/bin/{name}"));
        fs::create_dir_all(keg.parent().unwrap()).unwrap();
        fs::write(&keg, "").unwrap();
        // Without the opt link (not Homebrew after all), the path stays.
        assert_eq!(homebrew_stable(keg.clone()), keg);
        let opt = prefix.join(format!("opt/{name}"));
        fs::create_dir_all(opt.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(prefix.join(format!("Cellar/{name}/0.2.3")), &opt).unwrap();
        let stable = opt.join("bin").join(name);
        assert_eq!(homebrew_stable(keg.clone()), stable);
        // And what setup writes is that link, not the version's folder.
        assert_eq!(
            installed_from(&homebrew_stable(keg), None, None).unwrap(),
            stable
        );
        // Anything else is left alone.
        let other = prefix.join(format!("bin/{name}"));
        assert_eq!(homebrew_stable(other.clone()), other);
        fs::remove_dir_all(&prefix).unwrap();
    }

    #[test]
    fn the_services_binary_is_read_from_its_unit_or_plist() {
        let unit = UserUnit {
            name: "x",
            description: "x",
            args: &["daemon"],
            after: None,
        }
        .text(Path::new("/home/me/.local/bin/my app"));
        assert_eq!(
            unit_exe(&unit),
            Some(PathBuf::from("/home/me/.local/bin/my app"))
        );
        assert_eq!(
            unit_exe("ExecStart=/usr/bin/x daemon\n"),
            Some(PathBuf::from("/usr/bin/x"))
        );
        let log = PathBuf::from("/tmp/log");
        let plist = LaunchAgent {
            label: "l",
            args: &["daemon"],
            log: &log,
            throttle: 10,
            exit_timeout: None,
        }
        .plist(Path::new("/Users/me/.local/bin/a&b"));
        assert_eq!(
            plist_exe(&plist),
            Some(PathBuf::from("/Users/me/.local/bin/a&b"))
        );
    }

    #[test]
    fn a_second_home_names_its_services_apart_from_the_default() {
        let default = Paths {
            state: Paths::default_state().unwrap(),
            config: PathBuf::from("/c/config.toml"),
        };
        // Named after the program: tailbus here, tailbus in tailbus.
        let (label, name) = (app().label, app().name);
        assert_eq!(daemon_label(&default), label);
        assert_eq!(daemon_unit(&default), name);

        let other = Paths {
            state: PathBuf::from("/tmp/a-test-home"),
            config: PathBuf::from("/tmp/a-test-home/config.toml"),
        };
        let label = daemon_label(&other);
        assert!(label.starts_with(&format!("{}.", app().label)), "{label}");
        assert_ne!(label, daemon_label(&default));
        assert!(daemon_unit(&other).starts_with(&format!("{name}-")));
        assert_ne!(daemon_unit(&other), daemon_unit(&default));
        // The same home always gets the same names.
        assert_eq!(label, daemon_label(&other));
    }

    #[test]
    fn a_config_the_daemon_would_refuse_is_caught_before_the_service_is_touched() {
        let dir = std::env::temp_dir().join(format!("tb-check-{}", crate::util::new_id()));
        fs::create_dir_all(&dir).unwrap();
        let paths = Paths {
            state: dir.clone(),
            config: dir.join("config.toml"),
        };
        // No config at all is fine, and so is a good one.
        check_config(&paths).unwrap();
        fs::write(&paths.config, "handoff_limit_exempt = [\"my-worker\"]\n").unwrap();
        check_config(&paths).unwrap();
        // A bad exempt name, a name with its machine, a key nothing reads,
        // and broken TOML are each reported, and say the running daemon is
        // left alone.
        for (text, says) in [
            (
                "handoff_limit_exempt = [\"Worker\"]\n",
                "isn't a valid agent name",
            ),
            (
                "handoff_limit_exempt = [\"w@box\"]\n",
                "names are this machine's agents, without the machine part",
            ),
            ("handof_limit = 3\n", "isn't a setting"),
            ("handoff_limit = [\n", "config.toml"),
        ] {
            fs::write(&paths.config, text).unwrap();
            let e = format!("{:#}", check_config(&paths).unwrap_err());
            assert!(e.contains(says), "{text}: {e}");
            assert!(e.contains("the running one is left as it is"), "{e}");
        }
        // service_install checks first, before it looks for launchd or
        // systemd, so this never reaches either.
        let e = format!("{:#}", service_install(&paths).unwrap_err());
        assert!(e.contains("the running one is left as it is"), "{e}");
        fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod setup_app_tests {
    use super::*;

    #[test]
    fn setup_refuses_an_app_it_doesnt_know() {
        let e = setup_app("grok").unwrap_err().to_string();
        assert!(
            e.contains("claude, codex, gemini, telchar, opencode, pi or omp"),
            "{e}"
        );
        assert!(e.contains("`grok`"), "{e}");
    }

    #[test]
    fn every_app_setup_knows_is_one_tailbus_can_start() {
        for name in APPS {
            assert!(crate::launch::AppKind::from_word(name).is_some(), "{name}");
        }
    }
}

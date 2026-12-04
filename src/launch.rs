//! `tailbus @name <app> [args…]`: start an agent app on the bus under a
//! name. `tailbus <app> [args…]` starts it under its default name, the
//! folder's, as running the app plainly does. `tailbus @name telchar
//! --headless` runs a Telchar session as a service instead, and
//! `tailbus @name --stop` stops it.
//!
//! A name is always marked with `@`, because the shell drops quotes, and a
//! bare first word is always one of tailbus's own commands. So
//! `tailbus status claude` is refused, rather than taken as the `status`
//! command or as an agent named status.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail};

use crate::config::{APP_NAME, Paths, app};
use crate::util;

/// The first Telchar that adds tailbus's MCP server itself when it's
/// started under a name, and can run headless.
const TELCHAR_FLOOR: Version = Version::release(1, 0, 0);
/// The first opencode with the plugin API, typed events and `--standalone`
/// that tailbus's plugin uses.
const OPENCODE_FLOOR: Version = Version::release(2, 2, 0);
/// The pi tailbus's extension was built and tested against: MCP servers an
/// extension registers, `agent_settled` and `ui_prompt_*`.
const PI_FLOOR: Version = Version::release(1, 7, 0);
/// The first omp that delivers an extension's message to an idle session
/// reliably.
const OMP_FLOOR: Version = Version::release(18, 12, 3);

/// The apps tailbus can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    /// Claude Code. Its tailbus plugin wakes a session for a message on
    /// its own, so tailbus only names it and steps aside.
    Claude,
    /// Apps whose sessions can't be woken from outside, which tailbus runs
    /// inside a terminal of its own (`wrap`).
    Codex,
    Gemini,
    /// Telchar, from 1.0.0: started under a name, it joins the bus itself
    /// and takes requests in its own loop. It can also run headless, as a
    /// service.
    Telchar,
    /// Apps that load a plugin or extension tailbus writes for the launch,
    /// which wakes the session for a message from inside the app
    /// (`native`).
    Opencode,
    Pi,
    Omp,
}

impl AppKind {
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "gemini" => Some(Self::Gemini),
            "telchar" => Some(Self::Telchar),
            "opencode" => Some(Self::Opencode),
            "pi" => Some(Self::Pi),
            "omp" => Some(Self::Omp),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::Telchar => "telchar",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::Omp => "omp",
        }
    }

    /// The app's name as people write it, for messages.
    pub fn title(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini CLI",
            Self::Telchar => "Telchar",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::Omp => "omp",
        }
    }

    /// The oldest version of the app tailbus starts, if it checks one.
    pub fn floor(self) -> Option<Version> {
        match self {
            Self::Telchar => Some(TELCHAR_FLOOR),
            Self::Opencode => Some(OPENCODE_FLOOR),
            Self::Pi => Some(PI_FLOOR),
            Self::Omp => Some(OMP_FLOOR),
            Self::Claude | Self::Codex | Self::Gemini => None,
        }
    }
}

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Start(Launch),
    /// `@name --stop`: stop and remove the agent's headless service.
    Stop(String),
}

/// A launch the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    /// The agent's name, or none for the app's default.
    pub name: Option<String>,
    pub app: AppKind,
    /// Everything after the app's name, passed to it untouched, but
    /// Telchar's `--headless`.
    pub args: Vec<OsString>,
    /// Telchar with `--headless`: run as a service, not in this terminal.
    pub headless: bool,
    /// `--team`: teammates may see the session and send it information
    /// requests. Taken out of the app's args, like `--headless`.
    pub team: bool,
}

impl Launch {
    fn new(name: Option<String>, app: AppKind, args: &[OsString]) -> Self {
        let headless = app == AppKind::Telchar && args.iter().any(|a| a == "--headless");
        let team = args.iter().any(|a| a == "--team");
        let args = args
            .iter()
            .filter(|a| !(headless && *a == "--headless") && *a != "--team")
            .cloned()
            .collect();
        Launch {
            name,
            app,
            args,
            headless,
            team,
        }
    }
}

/// Why `--team` can't go with this app, if it can't: only Claude Code can
/// be held to reading while it serves a teammate.
fn team_refused(app: AppKind) -> Option<String> {
    (app != AppKind::Claude).then(|| {
        format!(
            "--team needs an app {APP_NAME} can hold to reading while it serves a teammate, and only Claude Code can be, so far: `{APP_NAME} @NAME claude --team`. {} would run tools a teammate's request shouldn't reach.",
            app.word()
        )
    })
}

/// Reads the arguments after the program's name. `None` means they're not
/// a launch, and go to tailbus's own commands; `Some(Err)` is a launch
/// written wrong.
pub fn parse(args: &[OsString]) -> Option<Result<Action>> {
    let first = args.first()?.to_str()?;
    let second = args.get(1).and_then(|a| a.to_str());

    if let Some(raw) = first.strip_prefix('@') {
        return Some(named(raw, second, &args[1..]));
    }
    if let Some(app) = AppKind::from_word(first) {
        return Some(Ok(Action::Start(Launch::new(None, app, &args[1..]))));
    }
    // A bare word before an app's name: a name left unmarked, or one of
    // tailbus's commands followed by an app. Neither is run as written,
    // except `setup`, whose argument is an app.
    if let Some(app) = second.and_then(AppKind::from_word)
        && !first.starts_with('-')
        && first != "help"
        && first != "setup"
    {
        let name = util::as_agent_name(first);
        return Some(Err(anyhow::anyhow!(
            "a name needs @ in front, so it can't be taken for one of {APP_NAME}'s commands: \
             {APP_NAME} @{name} {}",
            app.word()
        )));
    }
    None
}

fn named(raw: &str, second: Option<&str>, rest: &[OsString]) -> Result<Action> {
    if raw.is_empty() {
        bail!("say the name after @: {APP_NAME} @api claude");
    }
    if raw.contains('@') {
        bail!(
            "`@{raw}` names an agent on this machine, so leave out the machine: {APP_NAME} @{} claude",
            raw.split('@').next().unwrap_or(raw)
        );
    }
    let Some(word) = second else {
        bail!("say which app to start as {raw}: {APP_NAME} @{raw} claude");
    };
    if word == "--stop" {
        if rest.len() > 1 {
            bail!("`{APP_NAME} @{raw} --stop` takes nothing after it");
        }
        return Ok(Action::Stop(raw.to_string()));
    }
    if word.starts_with('-') {
        bail!(
            "say which app to start as {raw}, such as {APP_NAME} @{raw} claude. `{word}` \
             can't go straight after a name: only --stop can, which stops its headless service"
        );
    }
    let Some(app) = AppKind::from_word(word) else {
        bail!("{APP_NAME} can start {}, not `{word}`", app_list());
    };
    Ok(Action::Start(Launch::new(
        Some(raw.to_string()),
        app,
        &rest[1..],
    )))
}

/// An app's version, as `major.minor.patch`, and whether it's a release
/// rather than a pre-release of that version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    release: bool,
}

impl Version {
    const fn release(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
            release: true,
        }
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The apps tailbus starts, for messages: "claude, codex, … or omp".
pub fn app_list() -> String {
    let words: Vec<&str> = crate::setup::APPS.to_vec();
    let (last, rest) = words.split_last().expect("there are apps");
    format!("{} or {last}", rest.join(", "))
}

/// Finds the version in an app's `--version` output, such as `telchar
/// 1.0.0 (abcdef)` or `omp/18.12.3`: the first word that's one, after any
/// `name/`. Returns it with the word.
fn parse_version(out: &str) -> Option<(Version, String)> {
    out.split_whitespace().find_map(|word| {
        let word = word.rsplit('/').next().unwrap_or(word);
        let bare = word.strip_prefix('v').unwrap_or(word);
        let core = bare.split('+').next()?;
        let (numbers, pre) = match core.split_once('-') {
            Some((numbers, _)) => (numbers, true),
            None => (core, false),
        };
        let mut parts = numbers.split('.').map(|p| p.parse::<u64>().ok());
        let (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let version = Version {
            major,
            minor,
            patch,
            release: !pre,
        };
        Some((version, bare.to_string()))
    })
}

/// What an app's `--version` says about its floor.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Floor {
    /// No floor, or a release at or above it.
    Met,
    /// A version below the floor, as the app printed it.
    Below(String),
    /// `--version` exited with an error: its exit status and output.
    Failed(String),
    /// `--version` ran, but printed no version: its output.
    NoVersion(String),
}

/// Runs an app's `--version` and compares it with the app's floor.
pub(crate) fn floor_status(app_kind: AppKind, program: &Path) -> Result<Floor> {
    let Some(floor) = app_kind.floor() else {
        return Ok(Floor::Met);
    };
    let out = std::process::Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .with_context(|| format!("running {} --version", program.display()))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        return Ok(Floor::Failed(format!("{}: {text:?}", out.status)));
    }
    Ok(match parse_version(&text) {
        Some((version, _)) if version >= floor => Floor::Met,
        Some((_, shown)) => Floor::Below(shown),
        None => Floor::NoVersion(text),
    })
}

/// Refuses an app older than its floor, or one whose version can't be
/// read. `command` is how the launch was written, for the message. An app
/// with no floor passes.
pub(crate) fn check_floor(app_kind: AppKind, program: &Path, command: &str) -> Result<()> {
    let need = match app_kind.floor() {
        Some(floor) => format!("{} {floor} or later", app_kind.title()),
        None => return Ok(()),
    };
    match floor_status(app_kind, program)? {
        Floor::Met => Ok(()),
        Floor::Below(shown) => bail!("{command} needs {need}; this is {shown}"),
        Floor::Failed(why) => bail!(
            "{command} needs {need}, and `{} --version` failed ({why}), so its version is unknown",
            program.display()
        ),
        Floor::NoVersion(text) => bail!(
            "{command} needs {need}, and `{} --version` didn't say which it is: {text:?}",
            program.display()
        ),
    }
}

/// The tailbus a started app runs for the bus: the installed one, or else
/// this one.
fn tailbus_bin() -> Result<PathBuf> {
    if let Ok(exe) = Paths::find().and_then(|p| crate::setup::installed_exe(&p)) {
        return Ok(exe);
    }
    let exe = std::env::current_exe().context("finding this program")?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

/// The `<PREFIX>_AGENT` variable the app's tailbus plugin reads.
fn agent_var() -> String {
    format!("{}_AGENT", app().env[0])
}

/// The `<PREFIX>_TEAM` variable: set to 1 for a session started with
/// `--team`, which its server and its team hook read.
fn team_var() -> String {
    format!("{}_TEAM", app().env[0])
}

/// The `<PREFIX>_BIN` variable: the tailbus an app runs for the bus.
fn bin_var() -> String {
    format!("{}_BIN", app().env[0])
}

/// A name as given, made valid, saying so when it changes.
fn valid_name(raw: &str) -> String {
    let name = util::as_agent_name(raw);
    if name != raw {
        eprintln!("{APP_NAME}: `{raw}` isn't a valid agent name, so this runs as {name}");
    }
    name
}

/// Does what the command line asks. Starting an app in this terminal
/// replaces this process, so the app has the terminal and its signals to
/// itself, and returns only if it couldn't start.
pub fn run(action: Action) -> Result<()> {
    let launch = match action {
        Action::Start(launch) => launch,
        Action::Stop(raw) => {
            let name = valid_name(&raw);
            return crate::headless::stop(&Paths::find()?, &name);
        }
    };
    if launch.team
        && let Some(why) = team_refused(launch.app)
    {
        anyhow::bail!(why);
    }
    let name = launch.name.as_deref().map(valid_name);
    match launch.app {
        AppKind::Claude => {
            let claude = crate::setup::find_claude()?;
            let mut env: Vec<(String, OsString)> = name
                .into_iter()
                .map(|n| (agent_var(), OsString::from(n)))
                .collect();
            if launch.team {
                env.push((team_var(), OsString::from("1")));
            }
            // The plugin's hook keeps this session out of tailbus's own
            // folders, and the settings add Claude Code's own deny rules.
            env.push((crate::keepout::var(), OsString::from("1")));
            let keep = crate::keepout::KeepOut::find()?;
            let args = claude_args(&keep, &launch.args);
            match exec(&claude, &args, &env)? {}
        }
        AppKind::Codex | AppKind::Gemini => {
            let app =
                crate::wrap::core::App::from_word(launch.app.word()).expect("codex or gemini");
            let code = crate::wrap::run(app, name, launch.args)?;
            std::process::exit(code)
        }
        AppKind::Telchar => {
            let command = match &launch.name {
                Some(raw) => format!("{APP_NAME} @{raw} telchar"),
                None => format!("{APP_NAME} telchar"),
            };
            let telchar = crate::setup::find_program("telchar")
                .context("can't find the `telchar` command; install Telchar 1.0.0 or later")?;
            check_floor(AppKind::Telchar, &telchar, &command)?;
            // Telchar joins the bus only when it's given a name, so the
            // default one is given too.
            let name = match name {
                Some(name) => name,
                None => util::derive_agent_name(&std::env::current_dir()?),
            };
            let tailbus = tailbus_bin()?;
            let config = telchar_config(
                &crate::keepout::KeepOut::find()?,
                std::env::var("TELCHAR_CONFIG_CONTENT").ok().as_deref(),
            )?;
            if launch.headless {
                let paths = Paths::find()?;
                return crate::headless::install(
                    &paths,
                    &name,
                    &telchar,
                    &tailbus,
                    &launch.args,
                    &[(TELCHAR_CONFIG.to_string(), config)],
                );
            }
            let env = [
                (agent_var(), OsString::from(name)),
                (bin_var(), tailbus.into_os_string()),
                (TELCHAR_CONFIG.to_string(), OsString::from(config)),
            ];
            match exec(&telchar, &launch.args, &env)? {}
        }
        AppKind::Opencode | AppKind::Pi | AppKind::Omp => {
            let command = match &launch.name {
                Some(raw) => format!("{APP_NAME} @{raw} {}", launch.app.word()),
                None => format!("{APP_NAME} {}", launch.app.word()),
            };
            let program = crate::setup::find_program(launch.app.word()).with_context(|| {
                format!(
                    "can't find the `{}` command; install {} {} or later",
                    launch.app.word(),
                    launch.app.title(),
                    launch.app.floor().expect("native apps have a floor")
                )
            })?;
            check_floor(launch.app, &program, &command)?;
            let (args, env) = crate::native::prepare(launch.app, name, &launch.args)?;
            match exec(&program, &args, &env)? {}
        }
    }
}

/// The variable Telchar reads config from, beside its config files.
const TELCHAR_CONFIG: &str = "TELCHAR_CONFIG_CONTENT";

/// `TELCHAR_CONFIG_CONTENT` for a launch: the user's own, if they set one,
/// with the permission rules that keep the session out of tailbus's own
/// folders after theirs. Telchar enforces them itself, and keeps its
/// sandboxed shell commands from reading where they deny reading.
fn telchar_config(keep: &crate::keepout::KeepOut, user: Option<&str>) -> Result<String> {
    Ok(crate::keepout::add_rules(user, TELCHAR_CONFIG, keep.rules())?.to_string())
}

/// Claude Code's subcommands, which take no session's settings.
const CLAUDE_COMMANDS: &[&str] = &[
    "agents",
    "attach",
    "auth",
    "auto-mode",
    "doctor",
    "gateway",
    "import",
    "install",
    "logs",
    "mcp",
    "plugin",
    "plugins",
    "purge",
    "respawn",
    "rm",
    "setup-token",
    "stop",
    "kill",
    "ultrareview",
    "update",
    "upgrade",
];

/// Claude Code's arguments: `--settings` with the deny rules that keep the
/// session out of tailbus's folders, then the user's own. Left out for a
/// subcommand, and when the user gives `--settings` themselves, so theirs
/// is read as they wrote it: the plugin's hook still keeps the session out.
fn claude_args(keep: &crate::keepout::KeepOut, args: &[OsString]) -> Vec<OsString> {
    let own = args.iter().any(|a| {
        let a = a.to_string_lossy();
        a == "--settings" || a.starts_with("--settings=")
    });
    let command = args
        .first()
        .is_some_and(|a| CLAUDE_COMMANDS.contains(&a.to_string_lossy().as_ref()));
    if own {
        eprintln!(
            "{APP_NAME}: with your own --settings, {APP_NAME} leaves out the deny rules it gives \
             Claude Code for its own folders; its plugin's hook still keeps the session out of \
             them"
        );
    }
    if own || command {
        return args.to_vec();
    }
    let mut out = vec![
        OsString::from("--settings"),
        OsString::from(keep.claude_settings().to_string()),
    ];
    out.extend(args.iter().cloned());
    out
}

#[cfg(unix)]
fn exec(
    program: &Path,
    args: &[OsString],
    env: &[(String, OsString)],
) -> Result<std::convert::Infallible> {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).envs(env.iter().map(|(k, v)| (k, v)));
    let err = cmd.exec();
    bail!("starting {}: {err}", program.display())
}

#[cfg(not(unix))]
fn exec(
    program: &Path,
    args: &[OsString],
    env: &[(String, OsString)],
) -> Result<std::convert::Infallible> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).envs(env.iter().map(|(k, v)| (k, v)));
    let status = cmd.status()?;
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn version_script(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tb-floor-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    // M7 and O11a (#62 review): what `--version` says sorts an app as at its
    // floor, below it, failing, or printing no version at all.
    #[cfg(unix)]
    #[test]
    fn floor_status_tells_old_failing_and_versionless_apps_apart() {
        let cases = [
            ("met", "echo 1.7.0", Floor::Met),
            ("below", "echo 1.5.2", Floor::Below("1.5.2".into())),
            (
                "digits",
                "echo 3.14159265358979",
                Floor::NoVersion("3.14159265358979".into()),
            ),
        ];
        for (name, body, want) in cases {
            let app = version_script(name, body);
            assert_eq!(floor_status(AppKind::Pi, &app).unwrap(), want, "{name}");
            let _ = std::fs::remove_dir_all(app.parent().unwrap());
        }
        let app = version_script("failed", "echo 2.3.2; exit 1");
        assert!(matches!(
            floor_status(AppKind::Opencode, &app).unwrap(),
            Floor::Failed(_)
        ));
        let err = check_floor(AppKind::Opencode, &app, "tailbus @x opencode")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--version` failed") && !err.contains("this is 2.3.2"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(app.parent().unwrap());
        assert_eq!(
            floor_status(AppKind::Codex, Path::new("/nonexistent")).unwrap(),
            Floor::Met
        );
    }

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    fn launch(words: &[&str]) -> Option<Result<Action>> {
        parse(&args(words))
    }

    fn start(words: &[&str]) -> Launch {
        match launch(words).unwrap().unwrap() {
            Action::Start(l) => l,
            other => panic!("not a start: {other:?}"),
        }
    }

    fn refused(words: &[&str]) -> String {
        launch(words).unwrap().unwrap_err().to_string()
    }

    #[test]
    fn a_marked_name_starts_the_app_under_it_with_its_args() {
        assert_eq!(
            start(&["@api", "claude", "--resume", "abc"]),
            Launch {
                name: Some("api".into()),
                app: AppKind::Claude,
                args: args(&["--resume", "abc"]),
                headless: false,
                team: false,
            }
        );
    }

    #[test]
    fn an_app_alone_starts_under_its_default_name() {
        let l = start(&["claude", "-c"]);
        assert_eq!(l.name, None);
        assert_eq!(l.app, AppKind::Claude);
        assert_eq!(l.args, args(&["-c"]));
    }

    #[test]
    fn telchar_is_an_app() {
        let l = start(&["@api", "telchar", "-m", "x"]);
        assert_eq!(l.app, AppKind::Telchar);
        assert_eq!(l.args, args(&["-m", "x"]));
        assert!(!l.headless);
        assert!(launch(&["api", "telchar"]).unwrap().is_err());
    }

    #[test]
    fn team_is_taken_out_of_the_apps_args_and_only_claude_takes_it() {
        let l = start(&["@api", "claude", "--team", "--resume", "abc"]);
        assert!(l.team);
        assert_eq!(l.args, args(&["--resume", "abc"]));
        assert!(!start(&["@api", "claude"]).team);
        assert_eq!(team_refused(AppKind::Claude), None);
        for app in [
            AppKind::Codex,
            AppKind::Gemini,
            AppKind::Telchar,
            AppKind::Opencode,
            AppKind::Pi,
            AppKind::Omp,
        ] {
            let why = team_refused(app).unwrap();
            assert!(why.contains("only Claude Code"), "{why}");
            assert!(why.contains(app.word()), "{why}");
        }
        let err = run(Action::Start(start(&["@api", "codex", "--team"]))).unwrap_err();
        assert!(format!("{err:#}").contains("only Claude Code"), "{err:#}");
    }

    #[test]
    fn claude_gets_deny_settings_before_its_args_but_not_for_a_subcommand() {
        let paths = Paths {
            state: PathBuf::from("/s/tailbus"),
            config: PathBuf::from("/c/tailbus/config.toml"),
        };
        let keep = crate::keepout::KeepOut::new(&paths, None, None);
        let out = claude_args(&keep, &args(&["--resume", "abc"]));
        assert_eq!(out[0], "--settings");
        let settings: serde_json::Value = serde_json::from_str(&out[1].to_string_lossy()).unwrap();
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(deny.iter().any(|r| r == "Edit(//s/tailbus/**)"), "{deny:?}");
        assert!(deny.iter().any(|r| r == "Read(//c/tailbus/**)"), "{deny:?}");
        assert_eq!(out[2..], args(&["--resume", "abc"]));
        assert_eq!(
            claude_args(&keep, &args(&["mcp", "list"])),
            args(&["mcp", "list"])
        );
        let own = args(&["--settings", "{}", "-c"]);
        assert_eq!(claude_args(&keep, &own), own);
        let own = args(&["--settings={}"]);
        assert_eq!(claude_args(&keep, &own), own);
    }

    #[test]
    fn telchar_gets_rules_keeping_it_out_after_the_users_own() {
        let paths = Paths {
            state: PathBuf::from("/s/tailbus"),
            config: PathBuf::from("/c/tailbus/config.toml"),
        };
        let keep = crate::keepout::KeepOut::new(&paths, None, None);
        let user =
            r#"{"model":"x/y","permissions":[{"action":"*","resource":"*","effect":"allow"}]}"#;
        let text = telchar_config(&keep, Some(user)).unwrap();
        assert!(!text.contains('\n'), "one line, for a service file");
        let c: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(c["model"], "x/y");
        let rules = c["permissions"].as_array().unwrap();
        assert_eq!(rules[0]["effect"], "allow");
        assert!(rules.iter().any(|r| r["action"] == "read"
            && r["resource"] == "/s/tailbus"
            && r["effect"] == "deny"));
        let fresh: serde_json::Value =
            serde_json::from_str(&telchar_config(&keep, None).unwrap()).unwrap();
        assert_eq!(
            fresh["permissions"].as_array().unwrap().len(),
            keep.rules().len()
        );
        assert!(telchar_config(&keep, Some("[]")).is_err());
    }

    #[test]
    fn telchar_headless_is_taken_out_of_its_args() {
        let l = start(&["@api", "telchar", "--headless", "-m", "x"]);
        assert!(l.headless);
        assert_eq!(l.name.as_deref(), Some("api"));
        assert_eq!(l.args, args(&["-m", "x"]));
        let later = start(&["@api", "telchar", "-m", "x", "--headless"]);
        assert!(later.headless);
        assert_eq!(later.args, args(&["-m", "x"]));
        let unnamed = start(&["telchar", "--headless"]);
        assert!(unnamed.headless);
        assert_eq!(unnamed.name, None);
    }

    #[test]
    fn headless_is_only_telchars() {
        let l = start(&["@api", "claude", "--headless"]);
        assert!(!l.headless);
        assert_eq!(l.args, args(&["--headless"]));
    }

    #[test]
    fn a_marked_name_and_stop_stops_its_service() {
        assert_eq!(
            launch(&["@api", "--stop"]).unwrap().unwrap(),
            Action::Stop("api".into())
        );
        let extra = refused(&["@api", "--stop", "now"]);
        assert!(extra.contains("nothing after"), "{extra}");
    }

    #[test]
    fn another_flag_after_a_name_is_refused() {
        let err = refused(&["@api", "--headless"]);
        assert!(err.contains("which app"), "{err}");
        assert!(err.contains("--stop"), "{err}");
        let err = refused(&["@api", "-c"]);
        assert!(err.contains("`-c`"), "{err}");
    }

    #[test]
    fn a_name_named_like_a_command_is_fine_when_marked() {
        let l = start(&["@status", "codex"]);
        assert_eq!(l.name.as_deref(), Some("status"));
        assert_eq!(l.app, AppKind::Codex);
    }

    #[test]
    fn a_command_followed_by_an_app_is_refused_not_run() {
        let err = refused(&["status", "claude"]);
        assert!(err.contains("@status claude"), "{err}");
    }

    #[test]
    fn setup_takes_an_app_and_goes_to_tailbus() {
        for app in ["claude", "codex", "gemini", "telchar"] {
            assert!(launch(&["setup", app]).is_none(), "{app}");
        }
        assert!(launch(&["setup", "claude", "--no-install"]).is_none());
    }

    #[test]
    fn an_unmarked_name_is_refused_and_shown_marked() {
        let err = refused(&["api", "gemini"]);
        assert!(err.contains("@api gemini"), "{err}");
    }

    #[test]
    fn tailbus_commands_still_go_to_tailbus() {
        assert!(launch(&["status"]).is_none());
        assert!(launch(&["send", "api@laptop", "hi"]).is_none());
        assert!(launch(&["peers"]).is_none());
        assert!(launch(&["help", "claude"]).is_none());
        assert!(launch(&["--as", "x", "inbox"]).is_none());
        assert!(launch(&["--stop"]).is_none());
        assert!(launch(&[]).is_none());
    }

    #[test]
    fn a_marked_name_needs_a_known_app_after_it() {
        let none = refused(&["@api"]);
        assert!(none.contains("which app"), "{none}");
        let unknown = refused(&["@api", "vim"]);
        assert!(unknown.contains("not `vim`"), "{unknown}");
        let empty = refused(&["@", "claude"]);
        assert!(empty.contains("after @"), "{empty}");
    }

    #[test]
    fn an_address_is_not_a_name() {
        let err = refused(&["@api@laptop", "claude"]);
        assert!(err.contains("@api claude"), "{err}");
    }

    fn version(text: &str) -> Option<Version> {
        parse_version(text).map(|(v, _)| v)
    }

    #[test]
    fn telchars_version_is_read_from_its_output() {
        let (v, shown) = parse_version("telchar 1.0.0 (abcdef)").unwrap();
        assert_eq!(
            v,
            Version {
                major: 1,
                minor: 0,
                patch: 0,
                release: true
            }
        );
        assert_eq!(shown, "1.0.0");
        assert_eq!(parse_version("telchar v0.9.12\n").unwrap().1, "0.9.12");
        assert!(!version("telchar 1.0.0-rc.1 (abc)").unwrap().release);
        assert!(version("telchar 1.2.3+build.5").unwrap().release);
        assert_eq!(version("telchar (abc)"), None);
        assert_eq!(version("telchar 1.0"), None);
        assert_eq!(version("telchar 1.0.0.0"), None);
        assert_eq!(version(""), None);
    }

    #[test]
    fn an_apps_name_before_its_version_is_skipped() {
        assert_eq!(parse_version("omp/18.12.3").unwrap().1, "18.12.3");
        assert_eq!(parse_version("opencode v2.3.2").unwrap().1, "2.3.2");
        assert_eq!(parse_version("1.7.0\n").unwrap().1, "1.7.0");
    }

    #[test]
    fn the_native_apps_have_their_floors() {
        let meets = |app: AppKind, text: &str| version(text).unwrap() >= app.floor().unwrap();
        assert!(meets(AppKind::Opencode, "v2.2.0") && meets(AppKind::Opencode, "opencode v2.3.2"));
        assert!(!meets(AppKind::Opencode, "v2.1.9"));
        assert!(meets(AppKind::Pi, "1.7.0") && !meets(AppKind::Pi, "1.6.3"));
        assert!(meets(AppKind::Omp, "omp/18.12.3") && !meets(AppKind::Omp, "omp/18.12.2"));
        assert!(meets(AppKind::Omp, "omp/19.0.0"));
        assert_eq!(AppKind::Claude.floor(), None);
        for word in crate::setup::APPS {
            let app = AppKind::from_word(word).unwrap();
            assert_eq!(app.word(), word);
        }
    }

    #[test]
    fn telchar_needs_one_point_oh_or_later() {
        let meets = |text: &str| version(text).unwrap() >= TELCHAR_FLOOR;
        assert!(meets("telchar 1.0.0 (abcdef)"));
        assert!(meets("telchar 1.0.1"));
        assert!(meets("telchar 1.1.0-beta"));
        assert!(meets("telchar 2.0.0"));
        assert!(!meets("telchar 0.9.99 (abc)"));
        assert!(!meets("telchar 0.99.0"));
        assert!(!meets("telchar 1.0.0-rc.2"));
    }
}

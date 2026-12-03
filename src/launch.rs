//! `tailbus @name <app> [args…]`: start an agent app on the bus under a
//! name. `tailbus <app> [args…]` starts it under its default name, the
//! folder's, as running the app plainly does.
//!
//! A name is always marked with `@`, because the shell drops quotes, and a
//! bare first word is always one of tailbus's own commands. So
//! `tailbus status claude` is refused, rather than taken as the `status`
//! command or as an agent named status.

use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::config::{APP_NAME, app};
use crate::util;

/// The apps tailbus can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    /// Claude Code. Its tailbus plugin wakes a session for a message on
    /// its own, so tailbus only names it and steps aside.
    Claude,
    /// Apps whose sessions can't be woken from outside, which tailbus will
    /// run inside a terminal of its own. Not yet built.
    Codex,
    Gemini,
    /// Telchar, whose open sessions take bus requests through its relay.
    /// Starting one already shared and relayed to is not yet built.
    Telchar,
}

impl AppKind {
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "gemini" => Some(Self::Gemini),
            "telchar" => Some(Self::Telchar),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::Telchar => "telchar",
        }
    }
}

/// A launch the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    /// The agent's name, or none for the app's default.
    pub name: Option<String>,
    pub app: AppKind,
    /// Everything after the app's name, passed to it untouched.
    pub args: Vec<OsString>,
}

/// Reads the arguments after the program's name. `None` means they're not
/// a launch, and go to tailbus's own commands; `Some(Err)` is a launch
/// written wrong.
pub fn parse(args: &[OsString]) -> Option<Result<Launch>> {
    let first = args.first()?.to_str()?;
    let second = args.get(1).and_then(|a| a.to_str());

    if let Some(raw) = first.strip_prefix('@') {
        return Some(named(raw, second, &args[1..]));
    }
    if let Some(app) = AppKind::from_word(first) {
        return Some(Ok(Launch {
            name: None,
            app,
            args: args[1..].to_vec(),
        }));
    }
    // A bare word before an app's name: a name left unmarked, or one of
    // tailbus's commands followed by an app. Neither is run as written.
    if let Some(app) = second.and_then(AppKind::from_word)
        && !first.starts_with('-')
        && first != "help"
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

fn named(raw: &str, second: Option<&str>, rest: &[OsString]) -> Result<Launch> {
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
    let Some(app) = AppKind::from_word(word) else {
        bail!("{APP_NAME} can start claude, codex, gemini or telchar, not `{word}`");
    };
    Ok(Launch {
        name: Some(raw.to_string()),
        app,
        args: rest[1..].to_vec(),
    })
}

/// The `<PREFIX>_AGENT` variable the app's tailbus plugin reads.
fn agent_var() -> String {
    format!("{}_AGENT", app().env[0])
}

/// Starts the app, replacing this process, so the app has the terminal
/// and its signals to itself. Returns only if it couldn't start.
pub fn run(launch: Launch) -> Result<std::convert::Infallible> {
    let name = launch.name.as_deref().map(|raw| {
        let name = util::as_agent_name(raw);
        if name != raw {
            eprintln!("{APP_NAME}: `{raw}` isn't a valid agent name, so this runs as {name}");
        }
        name
    });
    match launch.app {
        AppKind::Claude => {
            let claude = crate::setup::find_claude()?;
            exec(&claude, &launch.args, name.as_deref())
        }
        app @ (AppKind::Codex | AppKind::Gemini) => bail!(
            "{APP_NAME} can't start {} yet: its sessions can't be woken for a message from \
             outside, so {APP_NAME} will run it inside a terminal of its own, which isn't built",
            app.word()
        ),
        AppKind::Telchar => bail!(
            "{APP_NAME} can't start telchar yet: until it can, share the session with \
             `/bus share NAME` and relay to it with a bridge (Telchar's docs, \"tailbus\")"
        ),
    }
}

#[cfg(unix)]
fn exec(
    program: &PathBuf,
    args: &[OsString],
    name: Option<&str>,
) -> Result<std::convert::Infallible> {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    if let Some(name) = name {
        cmd.env(agent_var(), name);
    }
    let err = cmd.exec();
    bail!("starting {}: {err}", program.display())
}

#[cfg(not(unix))]
fn exec(
    program: &PathBuf,
    args: &[OsString],
    name: Option<&str>,
) -> Result<std::convert::Infallible> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    if let Some(name) = name {
        cmd.env(agent_var(), name);
    }
    let status = cmd.status()?;
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    fn launch(words: &[&str]) -> Option<Result<Launch>> {
        parse(&args(words))
    }

    #[test]
    fn a_marked_name_starts_the_app_under_it_with_its_args() {
        let l = launch(&["@api", "claude", "--resume", "abc"])
            .unwrap()
            .unwrap();
        assert_eq!(
            l,
            Launch {
                name: Some("api".into()),
                app: AppKind::Claude,
                args: args(&["--resume", "abc"]),
            }
        );
    }

    #[test]
    fn an_app_alone_starts_under_its_default_name() {
        let l = launch(&["claude", "-c"]).unwrap().unwrap();
        assert_eq!(l.name, None);
        assert_eq!(l.app, AppKind::Claude);
        assert_eq!(l.args, args(&["-c"]));
    }

    #[test]
    fn telchar_is_an_app() {
        let l = launch(&["@api", "telchar"]).unwrap().unwrap();
        assert_eq!(l.app, AppKind::Telchar);
        assert!(launch(&["api", "telchar"]).unwrap().is_err());
    }

    #[test]
    fn a_name_named_like_a_command_is_fine_when_marked() {
        let l = launch(&["@status", "codex"]).unwrap().unwrap();
        assert_eq!(l.name.as_deref(), Some("status"));
        assert_eq!(l.app, AppKind::Codex);
    }

    #[test]
    fn a_command_followed_by_an_app_is_refused_not_run() {
        let err = launch(&["status", "claude"])
            .unwrap()
            .unwrap_err()
            .to_string();
        assert!(err.contains("@status claude"), "{err}");
    }

    #[test]
    fn an_unmarked_name_is_refused_and_shown_marked() {
        let err = launch(&["api", "gemini"]).unwrap().unwrap_err().to_string();
        assert!(err.contains("@api gemini"), "{err}");
    }

    #[test]
    fn tailbus_commands_still_go_to_tailbus() {
        assert!(launch(&["status"]).is_none());
        assert!(launch(&["send", "api@laptop", "hi"]).is_none());
        assert!(launch(&["peers"]).is_none());
        assert!(launch(&["help", "claude"]).is_none());
        assert!(launch(&["--as", "x", "inbox"]).is_none());
        assert!(launch(&[]).is_none());
    }

    #[test]
    fn a_marked_name_needs_a_known_app_after_it() {
        let none = launch(&["@api"]).unwrap().unwrap_err().to_string();
        assert!(none.contains("which app"), "{none}");
        let unknown = launch(&["@api", "vim"]).unwrap().unwrap_err().to_string();
        assert!(unknown.contains("not `vim`"), "{unknown}");
        let empty = launch(&["@", "claude"]).unwrap().unwrap_err().to_string();
        assert!(empty.contains("after @"), "{empty}");
    }

    #[test]
    fn an_address_is_not_a_name() {
        let err = launch(&["@api@laptop", "claude"])
            .unwrap()
            .unwrap_err()
            .to_string();
        assert!(err.contains("@api claude"), "{err}");
    }
}

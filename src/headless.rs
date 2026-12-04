//! Headless agents: `tailbus @name telchar --headless` runs a Telchar
//! session with no terminal as a service of its own, a launchd agent on
//! macOS or a systemd user unit on Linux, so it takes bus requests and
//! restarts if it stops. `tailbus @name --stop` stops and removes it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::{APP_NAME, Paths, app, env_var};
use crate::local::{self, Request};
use crate::proto::AgentList;
use crate::setup::{self, Manager};

/// The fewest seconds between a headless session's starts.
const THROTTLE_SECS: u32 = 10;
/// How long `install` waits for the session to hold its name.
const UP_WAIT: Duration = Duration::from_secs(20);

/// What a headless agent's service runs.
pub struct Service<'a> {
    pub name: &'a str,
    /// The app's binary, run directly.
    pub program: &'a Path,
    /// Its arguments, `--headless` first.
    pub args: &'a [String],
    pub workdir: &'a Path,
    /// Its environment, name and value.
    pub env: &'a [(String, String)],
    pub log: &'a Path,
}

/// The launchd label of an agent's headless service.
pub fn label(paths: &Paths, name: &str) -> String {
    format!("{}.agent.{name}", setup::daemon_label(paths))
}

/// The systemd user unit of an agent's headless service, without
/// `.service`.
pub fn unit(paths: &Paths, name: &str) -> String {
    format!("{}-agent-{name}", setup::daemon_unit(paths))
}

/// Where an agent's headless service writes its output.
pub fn log_path(paths: &Paths, name: &str) -> PathBuf {
    paths.state.join("agents").join(format!("{name}.log"))
}

impl Service<'_> {
    /// The launchd plist that runs it.
    pub fn plist(&self, label: &str) -> String {
        let x = setup::xml;
        let args: String = std::iter::once(self.program.to_string_lossy().into_owned())
            .chain(self.args.iter().cloned())
            .map(|a| format!("        <string>{}</string>\n", x(&a)))
            .collect();
        let env: String = self
            .env
            .iter()
            .map(|(k, v)| format!("        <key>{}</key><string>{}</string>\n", x(k), x(v)))
            .collect();
        let log = x(&self.log.to_string_lossy());
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>WorkingDirectory</key><string>{workdir}</string>
    <key>EnvironmentVariables</key>
    <dict>
{env}    </dict>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>ThrottleInterval</key><integer>{THROTTLE_SECS}</integer>
    <key>StandardOutPath</key><string>{log}</string>
    <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
            label = x(label),
            workdir = x(&self.workdir.to_string_lossy()),
        )
    }

    /// The systemd user unit that runs it. `after` is the daemon's unit.
    pub fn unit(&self, after: &str) -> String {
        // systemd expands `%` specifiers everywhere, and `$` variables on
        // the command line.
        let pct = |s: &str| s.replace('%', "%%");
        let quoted =
            |s: &str| format!("\"{}\"", pct(&s.replace('\\', "\\\\").replace('"', "\\\"")));
        let command: Vec<String> = std::iter::once(self.program.to_string_lossy().into_owned())
            .chain(self.args.iter().cloned())
            .map(|a| quoted(&a.replace('$', "$$")))
            .collect();
        let env: String = self
            .env
            .iter()
            .map(|(k, v)| format!("Environment={}\n", quoted(&format!("{k}={v}"))))
            .collect();
        let log = pct(&self.log.to_string_lossy());
        format!(
            "[Unit]\nDescription={APP_NAME} agent {name}: {app} --headless\nAfter=network-online.target {after}.service\n\n\
             [Service]\nExecStart={command}\nWorkingDirectory={workdir}\n{env}\
             StandardOutput=append:{log}\nStandardError=append:{log}\n\
             Restart=always\nRestartSec={THROTTLE_SECS}\n\n\
             [Install]\nWantedBy=default.target\n",
            name = self.name,
            app = self
                .program
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            command = command.join(" "),
            workdir = pct(&self.workdir.to_string_lossy()),
        )
    }
}

/// The `PATH` a headless session runs with: the folders of the app and of
/// tailbus first, then the usual ones, each once.
pub fn service_path(program: &Path, tailbus: &Path, home: Option<&Path>) -> String {
    let mut dirs: Vec<String> = Vec::new();
    let found = [program.parent(), tailbus.parent()]
        .into_iter()
        .flatten()
        .map(Path::to_path_buf);
    let local = home.map(|h| h.join(".local/bin"));
    let usual = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ]
    .map(PathBuf::from);
    for dir in found.chain(local).chain(usual) {
        let dir = dir.to_string_lossy().into_owned();
        if !dir.is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.join(":")
}

fn manager_for(what: &str) -> Result<Manager> {
    setup::manager(what, "telchar --headless")
}

/// The service file of an agent's headless service.
fn service_file(manager: Manager, paths: &Paths, name: &str) -> Result<PathBuf> {
    match manager {
        Manager::Launchd => setup::plist_path(&label(paths, name)),
        Manager::Systemd => setup::unit_path(&unit(paths, name)),
    }
}

/// Where an agent's headless service is loaded, if it is.
fn job(manager: Manager, paths: &Paths, name: &str) -> Option<String> {
    match manager {
        Manager::Launchd => {
            let label = label(paths, name);
            setup::domains().into_iter().find_map(|domain| {
                let job = format!("{domain}/{label}");
                let out = setup::launchctl(&["print", &job]).ok()?;
                out.status.success().then_some(job)
            })
        }
        Manager::Systemd => {
            let unit = format!("{}.service", unit(paths, name));
            setup::systemctl(&["is-active", "--quiet", &unit])
                .ok()
                .map(|()| format!("systemd --user {unit}"))
        }
    }
}

fn holds(paths: &Paths, name: &str) -> Result<bool> {
    let list: AgentList = local::call(&paths.socket(), &Request::Agents)?;
    Ok(list.agents.iter().any(|a| a.name == name && a.live))
}

/// Writes and starts `name`'s headless service, running `program` with
/// `--headless` and `args` in the current folder, replacing one already
/// there. Refuses if a live session that isn't that service holds the
/// name.
pub fn install(
    paths: &Paths,
    name: &str,
    program: &Path,
    tailbus: &Path,
    args: &[OsString],
    extra_env: &[(String, String)],
) -> Result<()> {
    let command = format!("{APP_NAME} @{name} telchar --headless");
    let manager = manager_for(&command)?;
    let workdir = std::env::current_dir()
        .and_then(|d| d.canonicalize())
        .context("reading the current folder")?;
    let mut service_args = vec!["--headless".to_string()];
    for arg in args {
        let Some(arg) = arg.to_str() else {
            bail!("{command} takes only UTF-8 arguments, not {arg:?}");
        };
        service_args.push(arg.to_string());
    }
    let lines = [workdir.to_string_lossy().into_owned()]
        .into_iter()
        .chain(service_args.iter().cloned());
    for text in lines {
        if text.contains('\n') {
            bail!("{command} can't put a line break in a service: {text:?}");
        }
    }

    let file = service_file(manager, paths, name)?;
    let replacing = file.exists();
    let held = holds(paths, name).with_context(|| {
        format!(
            "checking whether {name} is free. Is the {APP_NAME} daemon running? \
             ({APP_NAME} service install)"
        )
    })?;
    if held && job(manager, paths, name).is_none() {
        bail!(
            "{name} is held by a live session, so it can't start headless too: end that \
             session first, or choose another name"
        );
    }

    let home = setup::home().ok();
    let prefix = app().env[0];
    let mut env = vec![
        (format!("{prefix}_AGENT"), name.to_string()),
        (
            format!("{prefix}_BIN"),
            tailbus.to_string_lossy().into_owned(),
        ),
        (
            "PATH".to_string(),
            service_path(program, tailbus, home.as_deref()),
        ),
    ];
    if let Some(home) = &home {
        env.push(("HOME".to_string(), home.to_string_lossy().into_owned()));
    }
    // A tailbus home of its own, so the session reaches the same daemon.
    if let Some(tb_home) = env_var("HOME") {
        env.push((setup::home_var(), tb_home));
    }
    // Such as the config that keeps the session out of tailbus's folders.
    env.extend(extra_env.iter().cloned());
    paths.make_state_dir()?;
    let log = log_path(paths, name);
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let service = Service {
        name,
        program,
        args: &service_args,
        workdir: &workdir,
        env: &env,
        log: &log,
    };
    if replacing {
        println!("Replacing {name}'s headless service.");
    }
    let job = match manager {
        Manager::Launchd => {
            let label = label(paths, name);
            setup::write(&file, &service.plist(&label))?;
            let domain = setup::load_plist(&label, &file, None)?;
            format!("launchd {domain}/{label}")
        }
        Manager::Systemd => {
            let unit = unit(paths, name);
            setup::write(&file, &service.unit(&setup::daemon_unit(paths)))?;
            setup::start_unit(&unit)?
        }
    };
    let stop = format!("{APP_NAME} @{name} --stop");
    let until = Instant::now() + UP_WAIT;
    loop {
        if holds(paths, name).unwrap_or(false) {
            break;
        }
        if Instant::now() >= until {
            bail!(
                "{job} started {name} headless, but it isn't on the bus after {} seconds. \
                 See {}; stop it with {stop}",
                UP_WAIT.as_secs(),
                log.display()
            );
        }
        thread::sleep(Duration::from_millis(250));
    }
    println!(
        "{name} is running as a headless Telchar session in {} ({job}).",
        workdir.display()
    );
    println!("Service: {}", file.display());
    println!("Log: {}", log.display());
    println!("Stop it: {stop}");
    if manager == Manager::Systemd {
        setup::linger_hint();
    }
    Ok(())
}

/// Stops `name`'s headless service and removes it. Its queue and history
/// stay.
pub fn stop(paths: &Paths, name: &str) -> Result<()> {
    let manager = manager_for(&format!("{APP_NAME} @{name} --stop"))?;
    let file = service_file(manager, paths, name)?;
    if !file.exists() && job(manager, paths, name).is_none() {
        bail!("{name} has no headless service here, so there's nothing to stop");
    }
    let removed = match manager {
        Manager::Launchd => setup::stop_launch_agent(&label(paths, name))?,
        Manager::Systemd => setup::stop_unit(&unit(paths, name))?,
    };
    println!(
        "Stopped {name}'s headless service and removed {}. Its queue and history stay.",
        removed.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Vec<(String, String)> {
        vec![
            ("TAILBUS_AGENT".into(), "api".into()),
            ("TAILBUS_BIN".into(), "/Users/me/.local/bin/tailbus".into()),
            ("PATH".into(), "/opt/telchar/bin:/usr/bin".into()),
            ("HOME".into(), "/Users/me".into()),
        ]
    }

    fn service<'a>(
        args: &'a [String],
        env: &'a [(String, String)],
        workdir: &'a Path,
    ) -> Service<'a> {
        Service {
            name: "api",
            program: Path::new("/opt/telchar/bin/telchar"),
            args,
            workdir,
            env,
            log: Path::new("/state/agents/api.log"),
        }
    }

    #[test]
    fn the_plist_runs_telchar_headless_in_the_folder_with_the_agents_env() {
        let args = vec!["--headless".to_string(), "--model".into(), "a&b".into()];
        let env = env();
        let workdir = Path::new("/work/my repo");
        let plist = service(&args, &env, workdir).plist("com.example.tailbus.agent.api");
        assert!(plist.contains("<key>Label</key><string>com.example.tailbus.agent.api</string>"));
        assert!(plist.contains(
            "    <array>\n        <string>/opt/telchar/bin/telchar</string>\n        \
             <string>--headless</string>\n        <string>--model</string>\n        \
             <string>a&amp;b</string>\n    </array>"
        ));
        assert!(plist.contains("<key>WorkingDirectory</key><string>/work/my repo</string>"));
        assert!(plist.contains("<key>TAILBUS_AGENT</key><string>api</string>"));
        assert!(
            plist.contains("<key>TAILBUS_BIN</key><string>/Users/me/.local/bin/tailbus</string>")
        );
        assert!(plist.contains("<key>PATH</key><string>/opt/telchar/bin:/usr/bin</string>"));
        assert!(plist.contains("<key>HOME</key><string>/Users/me</string>"));
        assert!(plist.contains("<key>KeepAlive</key><true/>"));
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        assert!(plist.contains("<key>ThrottleInterval</key><integer>10</integer>"));
        assert!(plist.contains("<key>StandardOutPath</key><string>/state/agents/api.log</string>"));
        assert!(
            plist.contains("<key>StandardErrorPath</key><string>/state/agents/api.log</string>")
        );
    }

    #[test]
    fn the_unit_runs_telchar_headless_in_the_folder_with_the_agents_env() {
        let args = vec!["--headless".to_string(), "50%".into(), "$X \"q\"".into()];
        let env = env();
        let workdir = Path::new("/work/my repo");
        let unit = service(&args, &env, workdir).unit("tailbus");
        assert!(unit.contains(
            "ExecStart=\"/opt/telchar/bin/telchar\" \"--headless\" \"50%%\" \"$$X \\\"q\\\"\"\n"
        ));
        assert!(unit.contains("WorkingDirectory=/work/my repo\n"));
        assert!(unit.contains("Environment=\"TAILBUS_AGENT=api\"\n"));
        assert!(unit.contains("Environment=\"TAILBUS_BIN=/Users/me/.local/bin/tailbus\"\n"));
        assert!(unit.contains("Environment=\"PATH=/opt/telchar/bin:/usr/bin\"\n"));
        assert!(unit.contains("Environment=\"HOME=/Users/me\"\n"));
        assert!(unit.contains("StandardOutput=append:/state/agents/api.log\n"));
        assert!(unit.contains("StandardError=append:/state/agents/api.log\n"));
        assert!(unit.contains("Restart=always\nRestartSec=10\n"));
        assert!(unit.contains("After=network-online.target tailbus.service\n"));
        assert!(unit.contains("WantedBy=default.target\n"));
    }

    #[test]
    fn an_agents_service_and_log_are_named_for_it() {
        let paths = Paths {
            state: Paths::default_state().unwrap(),
            config: PathBuf::from("/nowhere/config.toml"),
        };
        assert_eq!(label(&paths, "api"), format!("{}.agent.api", app().label));
        assert_eq!(unit(&paths, "api"), format!("{}-agent-api", app().name));
        assert_eq!(
            log_path(&paths, "api"),
            paths.state.join("agents").join("api.log")
        );
    }

    #[test]
    fn the_path_puts_the_apps_and_tailbuss_folders_first_once_each() {
        let path = service_path(
            Path::new("/opt/homebrew/bin/telchar"),
            Path::new("/Users/me/.local/bin/tailbus"),
            Some(Path::new("/Users/me")),
        );
        assert_eq!(
            path,
            "/opt/homebrew/bin:/Users/me/.local/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }
}

//! Keeping what setup wrote current with the binary that runs it.
//!
//! Setup writes files once: the Claude Code plugin, the `/pipe` skill and
//! bridges' tables. A newer binary brings newer versions of each, so what
//! it owns outright it rewrites when the daemon starts, and what holds a
//! person's choices too, the config, `setup refresh` brings up to date,
//! backing it up first and saying what it changed.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::config::{APP_NAME, Paths};
use crate::setup;

const VERSION: &str = env!("CARGO_PKG_VERSION");

// ------------------------------------------------------------ owned files

/// The files setup writes that hold nothing of a person's, which this
/// binary rewrites when they aren't its own version: the plugin (when it's
/// installed) and the `/pipe` skill (when setup wrote it). Each line
/// says what was rewritten, or with `apply` false, what's due. `exe` is the
/// installed binary the plugin runs; without one, the plugin isn't touched.
pub fn owned(paths: &Paths, exe: Option<&Path>, apply: bool) -> Result<Vec<String>> {
    let mut out = Vec::new();
    // The plugin and the /pipe skill are the user's, not an instance's: a
    // second home, a test's say, leaves them to the default one.
    let per_user = Paths::default_state().ok().as_deref() == Some(paths.state.as_path());
    let plugin = setup::plugin_dir()?;
    let manifest = plugin.join(".claude-plugin/plugin.json");
    if let Some(text) = per_user
        .then(|| fs::read_to_string(&manifest).ok())
        .flatten()
    {
        let was = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["version"].as_str().map(str::to_string))
            .unwrap_or_else(|| "an unknown version".to_string());
        let runs = fs::read_to_string(plugin.join(".mcp.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| {
                v["mcpServers"][crate::config::app().name]["command"]
                    .as_str()
                    .map(PathBuf::from)
            });
        let moved = exe.is_some_and(|e| runs.as_deref() != Some(e));
        if was != VERSION || moved {
            let why = if was != VERSION {
                format!("from {was}")
            } else {
                format!(
                    "running {}",
                    runs.map(|r| r.display().to_string()).unwrap_or_default()
                )
            };
            match (apply, exe) {
                (true, Some(exe)) => {
                    setup::write_plugin(exe)?;
                    out.push(format!(
                        "rewrote the Claude Code plugin ({why}) as {VERSION}, running {}; \
                         sessions load it when they restart",
                        exe.display()
                    ));
                }
                (true, None) => out.push(format!(
                    "the Claude Code plugin is {why}, but this isn't an installed {APP_NAME}, so \
                     it was left as it is"
                )),
                (false, _) => out.push(format!("the Claude Code plugin is {why}")),
            }
        }
    }
    let pipe = setup::pipe_skill_path()?;
    if per_user && setup::pipe_skill_state(&pipe) == (setup::PipeSkill::Ours { current: false }) {
        if apply {
            setup::write_pipe_skill(&pipe)?;
            out.push(format!("rewrote the /pipe skill, {}", pipe.display()));
        } else {
            out.push(format!(
                "the /pipe skill, {}, is another version's",
                pipe.display()
            ));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- bridges

/// What a config still has of the bridges 1.0 removed: one line per
/// `[bridges.*]` table, saying it no longer runs and what to do instead.
/// The daemon ignores the tables, so they never stop it.
pub fn bridges(doc: &toml_edit::DocumentMut) -> Vec<String> {
    let Some(tables) = doc.get("bridges").and_then(|b| b.as_table_like()) else {
        return Vec::new();
    };
    tables
        .iter()
        .map(|(agent, item)| {
            let kind = item
                .get("kind")
                .and_then(|k| k.as_str())
                .map_or(String::new(), |k| format!(" (kind = \"{k}\")"));
            format!(
                "[bridges.{agent}]{kind} no longer runs: {APP_NAME} 1.0 removed bridges. Start \
                 the agent as a session instead, such as `{APP_NAME} @{agent} telchar \
                 --headless`, then delete the table"
            )
        })
        .collect()
}

// ---------------------------------------------------------------- refresh

/// What's out of date here: the owned files the daemon would rewrite. Then
/// notes: tables of the removed bridges still in the config.
pub fn due(paths: &Paths) -> (Vec<String>, Vec<String>) {
    let mut due = Vec::new();
    let mut notes = Vec::new();
    if let Ok(doc) = setup::read_config(paths) {
        notes.extend(bridges(&doc));
    }
    let exe = std::env::current_exe()
        .ok()
        .map(setup::homebrew_stable)
        .filter(|e| setup::is_installed(e));
    if let Ok(lines) = owned(paths, exe.as_deref(), false) {
        due.extend(lines);
    }
    (due, notes)
}

/// What the daemon does as it starts: rewrites the owned files that are
/// another version's, and says what `setup refresh` would change and which
/// removed bridges the config still has. Nothing, for a daemon run from a
/// build rather than where it's installed.
pub fn at_start(paths: &Paths) -> Vec<String> {
    let Some(exe) = std::env::current_exe()
        .ok()
        .map(setup::homebrew_stable)
        .filter(|e| setup::is_installed(e))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match owned(paths, Some(&exe), true) {
        Ok(lines) => out.extend(lines),
        Err(e) => out.push(format!("couldn't refresh what setup wrote: {e:#}")),
    }
    let (due, notes) = due(paths);
    if !due.is_empty() {
        out.push(format!(
            "run `{APP_NAME} setup refresh`: {}",
            due.join("; ")
        ));
    }
    out.extend(notes);
    out
}

/// `setup refresh`: brings what setup wrote here up to this version, and
/// warns of tables of the removed bridges still in the config, which it
/// leaves for a person to delete. Running it again changes nothing.
pub fn run(paths: &Paths) -> Result<()> {
    let mut said: Vec<String> = Vec::new();
    let doc = setup::read_config(paths)?;
    let warnings = bridges(&doc);
    let exe = match setup::installed_exe(paths) {
        Ok(exe) => Some(exe),
        Err(e) => {
            said.push(format!("left the plugin as it is: {e:#}"));
            None
        }
    };
    said.extend(owned(paths, exe.as_deref(), true)?);
    let nothing = said.is_empty();
    for line in &said {
        println!("{line}.");
    }
    for line in &warnings {
        println!("Warning: {line}.");
    }
    if nothing {
        println!("Everything setup wrote here is this version's: nothing to refresh.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Paths {
        let dir = std::env::temp_dir().join(format!("tb-refresh-{}", crate::util::new_id()));
        fs::create_dir_all(&dir).unwrap();
        Paths {
            state: dir.join("state"),
            config: dir.join("config.toml"),
        }
    }

    // A table of a removed bridge isn't passed over in silence, whatever
    // its kind, and it's only warned of: the config still loads.
    #[test]
    fn refresh_warns_of_every_bridge_table_left_in_the_config() {
        for kind in ["claude", "telchar", "codesmith", "pi", "omp"] {
            let text = format!("[bridges.x]\nkind = \"{kind}\"\ncommand = \"{kind}\"\n");
            let doc: toml_edit::DocumentMut = text.parse().unwrap();
            let said = bridges(&doc);
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(
                said[0].contains("[bridges.x]") && said[0].contains(kind),
                "refresh said nothing about kind = \"{kind}\": {said:?}"
            );
            let p = paths();
            fs::write(&p.config, &text).unwrap();
            assert!(crate::config::Config::load(&p.config).is_ok());
            let (_, notes) = due(&p);
            assert_eq!(notes, said);
        }
        // One written out in full, with no kind, too.
        let doc: toml_edit::DocumentMut = "[other]\nkeep = true\n\n[bridges.mine]\n\
                                           command = \"/usr/local/bin/my-agent\"\n"
            .parse()
            .unwrap();
        let said = bridges(&doc);
        assert_eq!(said.len(), 1);
        assert!(
            said[0].contains("[bridges.mine] no longer runs"),
            "{said:?}"
        );
        let none: toml_edit::DocumentMut = "[other]\nkeep = true\n".parse().unwrap();
        assert!(bridges(&none).is_empty());
    }
}

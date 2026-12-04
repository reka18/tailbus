//! Which agent a client of the daemon's socket is.
//!
//! The socket lets in only the daemon's own user, but every process of that
//! user's could reach it, any agent's tools among them. So each request also
//! carries a token, and the daemon serves only what the token allows:
//!
//! - an agent's token acts as that agent and no other: its messages, its
//!   sends, its session, its own part of a thread;
//! - the owner's token, which a person at the terminal uses, does
//!   everything, including adding, removing and moving agents.
//!
//! Tokens are made from one secret, a `0600` file in the state directory
//! that the daemon makes when it starts. A client that can read it can make
//! any token, so it's the file to keep from agents' tools.
//! Each connection is one client: the first token it uses is the only one
//! it can use.
//!
//! So the owner's token alone doesn't make a client the owner. The daemon
//! asks the kernel which process opened the connection, and walks up its
//! parents: a process inside a live agent session (the session's app, or
//! anything it started) gets only that agent's authority, whichever token
//! it signs with. A person's terminal, outside every session, keeps the
//! owner's. That covers an agent's own commands, not a process of the
//! same user outside every session's process tree.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

use crate::config::APP_NAME;
use crate::local::Request;

/// The secret's file, in the state directory.
pub const SECRET_FILE: &str = "bus.secret";

/// What the secret's file holds: this many random bytes, in hex.
const SECRET_BYTES: usize = 32;

/// What a client is: the owner, or one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Owner,
    Agent(String),
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Scope::Owner => f.write_str("the owner"),
            Scope::Agent(name) => f.write_str(name),
        }
    }
}

/// The bus's secret, which every token is made from.
#[derive(Clone)]
pub struct Secret([u8; SECRET_BYTES]);

/// Where the secret is kept in the state directory `state`.
pub fn secret_path(state: &Path) -> PathBuf {
    state.join(SECRET_FILE)
}

impl Secret {
    /// The secret in `state`, made now if there's none. Only the daemon
    /// makes it, as it starts.
    pub fn load_or_make(state: &Path) -> Result<Secret> {
        let path = secret_path(state);
        if let Some(secret) = Secret::read_file(&path)? {
            // Kept to its owner, however it got looser.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("securing {}", path.display()))?;
            return Ok(secret);
        }
        let mut bytes = [0u8; SECRET_BYTES];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .context("reading /dev/urandom")?;
        // Written whole beside it, then linked into place, so nobody reads
        // half of one, and of two made at once only one is kept.
        let tmp = state.join(format!(".{SECRET_FILE}-{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(hex(&bytes).as_bytes())?;
        file.sync_all()?;
        let linked = fs::hard_link(&tmp, &path);
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => Ok(Secret(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Secret::read_file(&path)?.with_context(|| format!("reading {}", path.display()))
            }
            Err(e) => Err(e).with_context(|| format!("creating {}", path.display())),
        }
    }

    /// The secret in `state`, if it's there and can be read: what a client
    /// signs its requests with.
    pub fn read(state: &Path) -> Option<Secret> {
        Secret::read_file(&secret_path(state)).ok().flatten()
    }

    fn read_file(path: &Path) -> Result<Option<Secret>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let bytes = unhex(text.trim())
            .filter(|b| b.len() == SECRET_BYTES)
            .ok_or_else(|| {
                anyhow!(
                    "{} isn't a {APP_NAME} secret: delete it and restart the daemon",
                    path.display()
                )
            })?;
        let mut secret = [0u8; SECRET_BYTES];
        secret.copy_from_slice(&bytes);
        Ok(Some(Secret(secret)))
    }

    /// The token for `scope`.
    pub fn token(&self, scope: &Scope) -> String {
        match scope {
            Scope::Owner => format!("owner:{}", hex(&self.mac(b"owner"))),
            Scope::Agent(name) => {
                let mac = self.mac(format!("agent\0{name}").as_bytes());
                format!("agent:{name}:{}", hex(&mac))
            }
        }
    }

    /// What `token` is, if it's one of this secret's.
    pub fn scope_of(&self, token: &str) -> Option<Scope> {
        let scope = match token.split(':').collect::<Vec<_>>()[..] {
            ["owner", _] => Scope::Owner,
            ["agent", name, _] if crate::util::valid_name(name) => Scope::Agent(name.to_string()),
            _ => return None,
        };
        same(self.token(&scope).as_bytes(), token.as_bytes()).then_some(scope)
    }

    /// HMAC-SHA256 of `msg` under the secret.
    fn mac(&self, msg: &[u8]) -> [u8; 32] {
        const BLOCK: usize = 64;
        let mut key = [0u8; BLOCK];
        key[..SECRET_BYTES].copy_from_slice(&self.0);
        let pad = |byte: u8| key.map(|k| k ^ byte);
        let inner = Sha256::new()
            .chain_update(pad(0x36))
            .chain_update(msg)
            .finalize();
        Sha256::new()
            .chain_update(pad(0x5c))
            .chain_update(inner)
            .finalize()
            .into()
    }
}

/// Whether `a` and `b` are equal, taking as long whichever byte differs.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The scope a client signs `req` with: the agent it acts as, or the owner
/// for what acts as no agent. None for what needs no token.
pub fn scope_for(req: &Request) -> Option<Scope> {
    if needs_no_token(req) {
        return None;
    }
    Some(match req.agent() {
        Some(agent) => Scope::Agent(agent.to_string()),
        None => Scope::Owner,
    })
}

/// Requests anyone let in may make: the daemon's version, and `Confirm`,
/// which means something only inside a request already let in.
fn needs_no_token(req: &Request) -> bool {
    matches!(req, Request::Hello | Request::Confirm)
}

/// What the daemon says to a client that sent no token.
pub fn no_token() -> String {
    format!(
        "this client sent no token, and the {APP_NAME} daemon now needs one, to know which \
         agent it is. Either it's an older {APP_NAME} than the daemon ({}), or it can't read \
         the bus's secret file. Restart the agent's session to load the installed binary",
        env!("CARGO_PKG_VERSION")
    )
}

/// Where a client runs, which says whose authority it may have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Around {
    /// Outside every agent's session, as a person's terminal is.
    Nobody,
    /// Inside this agent's session: its app's process, or one it started.
    Session(String),
    /// The kernel didn't say which process it is.
    Unknown,
}

/// Lets in `req`, signed with `token`, on a connection already tied to
/// `bound`: returns who's asking, or None for what needs no token. The
/// first token a connection uses ties it to that client.
///
/// The owner's token counts as the owner's only from outside every agent's
/// session (`around`, asked only then). From inside one it counts as that
/// agent's, so a command an agent's session runs as the user has only that
/// agent's authority, whatever it read to sign with.
pub fn admit(
    secret: &Secret,
    token: Option<&str>,
    req: &Request,
    bound: &mut Option<Scope>,
    around: impl FnOnce() -> Around,
) -> Result<Option<Scope>> {
    if needs_no_token(req) {
        return Ok(None);
    }
    let Some(token) = token else {
        bail!("{}", no_token());
    };
    let Some(mut scope) = secret.scope_of(token) else {
        bail!(
            "this client's token isn't this bus's: it was made with another secret. Restart \
             the client"
        );
    };
    let mut inside = None;
    if scope == Scope::Owner {
        match around() {
            Around::Nobody => {}
            Around::Session(agent) => {
                scope = Scope::Agent(agent.clone());
                inside = Some(agent);
            }
            Around::Unknown => bail!(
                "the {APP_NAME} daemon can't tell which process this client is, so it can't \
                 act as the bus's owner"
            ),
        }
    }
    if let Some(was) = bound.as_ref().filter(|b| **b != scope) {
        bail!("this connection is {was}'s: {scope} needs one of its own");
    }
    allowed(&scope, req).map_err(|e| match &inside {
        Some(agent) => anyhow!(
            "{e}. This command runs inside {agent}'s session, so it has only {agent}'s \
             authority. Run it in a terminal of your own"
        ),
        None => e,
    })?;
    *bound = Some(scope.clone());
    Ok(Some(scope))
}

/// Which agent's session, if any, process `pid` runs in: the agent whose
/// app process (a key of `sessions`) is `pid` or one of its ancestors.
pub fn session_around(pid: Option<u32>, sessions: &HashMap<u32, String>) -> Around {
    let Some(mut pid) = pid else {
        return Around::Unknown;
    };
    // A chain this long is a loop, or something else gone wrong.
    for _ in 0..256 {
        if let Some(agent) = sessions.get(&pid) {
            return Around::Session(agent.clone());
        }
        match parent_pid(pid) {
            Some(parent) if parent > 1 && parent != pid => pid = parent,
            _ => return Around::Nobody,
        }
    }
    Around::Unknown
}

/// The parent of process `pid`, if it's still there.
#[cfg(target_os = "macos")]
pub fn parent_pid(pid: u32) -> Option<u32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    (got == size).then_some(info.pbi_ppid)
}

/// The parent of process `pid`, if it's still there.
#[cfg(not(target_os = "macos"))]
pub fn parent_pid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the command's name, which can hold anything, in parentheses:
    // the state, then the parent.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Whether `scope` may make `req`. An agent acts only as itself, sees only
/// its own part of a thread (the daemon cuts it to that), and can't change
/// agents or read the bus's events.
pub fn allowed(scope: &Scope, req: &Request) -> Result<()> {
    let Scope::Agent(me) = scope else {
        return Ok(());
    };
    if let Some(agent) = req.agent() {
        if agent != me {
            bail!("this client is {me}'s: it can't act as {agent}");
        }
        return Ok(());
    }
    let owners = match req {
        Request::AgentAdd { .. } | Request::AgentRemove { .. } | Request::AgentMove { .. } => {
            "change agents"
        }
        Request::Tail { .. } => "read the bus's events",
        _ => return Ok(()),
    };
    bail!("only the bus's owner can {owners}; this client is {me}'s")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::new_id;

    fn dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tb-auth-{}", &new_id()[16..]));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_secret_is_made_once_private_and_kept() {
        let dir = dir();
        let made = Secret::load_or_make(&dir).unwrap();
        let path = secret_path(&dir);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Loosened, it's tightened again; it stays the same secret.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let again = Secret::load_or_make(&dir).unwrap();
        assert_eq!(made.0, again.0);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(Secret::read(&dir).unwrap().0, made.0);
        // Nothing left beside it.
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [SECRET_FILE]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_secret_is_an_error_not_a_new_one() {
        let dir = dir();
        fs::write(secret_path(&dir), "not hex").unwrap();
        let e = format!("{:#}", Secret::load_or_make(&dir).err().unwrap());
        assert!(e.contains("isn't a"), "{e}");
        assert!(Secret::read(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_token_names_one_scope_of_one_secret() {
        let (dir, other) = (dir(), dir());
        let (s, t) = (
            Secret::load_or_make(&dir).unwrap(),
            Secret::load_or_make(&other).unwrap(),
        );
        let api = Scope::Agent("api".into());
        let tok = s.token(&api);
        assert_eq!(s.scope_of(&tok), Some(api.clone()));
        assert_eq!(s.scope_of(&s.token(&Scope::Owner)), Some(Scope::Owner));
        // Another secret's, or with its name changed, or cut: nothing.
        assert_eq!(t.scope_of(&tok), None);
        assert_eq!(s.scope_of(&tok.replace("agent:api:", "agent:web:")), None);
        assert_eq!(s.scope_of(&tok[..tok.len() - 1]), None);
        assert_eq!(
            s.scope_of(&tok.replace("agent:api:", "owner:")),
            None,
            "an agent's MAC isn't the owner's"
        );
        assert_eq!(s.scope_of(""), None);
        assert_eq!(s.scope_of("agent:API:00"), None);
        for d in [dir, other] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_process_is_inside_the_session_of_its_nearest_agent_ancestor() {
        let me = std::process::id();
        let parent = std::os::unix::process::parent_id();
        assert_eq!(parent_pid(me), Some(parent));
        // A child of this process, two steps below this process's parent.
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let kid = child.id();
        let sessions = |pairs: &[(u32, &str)]| -> HashMap<u32, String> {
            pairs.iter().map(|(p, a)| (*p, a.to_string())).collect()
        };
        let around = |map: &HashMap<u32, String>| session_around(Some(kid), map);
        assert_eq!(around(&sessions(&[])), Around::Nobody);
        assert_eq!(
            around(&sessions(&[(parent, "api")])),
            Around::Session("api".into())
        );
        // The nearest one wins.
        assert_eq!(
            around(&sessions(&[(parent, "api"), (me, "web")])),
            Around::Session("web".into())
        );
        assert_eq!(
            around(&sessions(&[(kid, "sim"), (me, "web")])),
            Around::Session("sim".into())
        );
        // Process 1 is everyone's ancestor, so it's never taken as one.
        assert_eq!(around(&sessions(&[(1, "api")])), Around::Nobody);
        assert_eq!(session_around(None, &sessions(&[])), Around::Unknown);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_owners_token_counts_as_the_owners_only_outside_every_session() {
        let dir = dir();
        let s = Secret::load_or_make(&dir).unwrap();
        let owner = s.token(&Scope::Owner);
        let rm = Request::AgentRemove { name: "web".into() };
        let as_owner = |req: &Request, around: Around| {
            let mut bound = None;
            admit(&s, Some(&owner), req, &mut bound, || around).map(|_| bound)
        };
        assert_eq!(as_owner(&rm, Around::Nobody).unwrap(), Some(Scope::Owner));
        let e = as_owner(&rm, Around::Session("api".into())).unwrap_err();
        assert!(e.to_string().contains("inside api's session"), "{e}");
        assert!(as_owner(&rm, Around::Unknown).is_err());
        // Inside a session, it acts as that agent and no other.
        let inbox = |agent: &str| Request::Inbox {
            agent: agent.into(),
        };
        assert_eq!(
            as_owner(&inbox("api"), Around::Session("api".into())).unwrap(),
            Some(Scope::Agent("api".into()))
        );
        assert!(as_owner(&inbox("web"), Around::Session("api".into())).is_err());
        // An agent's own token is never asked about, nor widened.
        let mut bound = None;
        let api = s.token(&Scope::Agent("api".into()));
        let asked = std::cell::Cell::new(false);
        let got = admit(&s, Some(&api), &inbox("api"), &mut bound, || {
            asked.set(true);
            Around::Nobody
        });
        assert_eq!(got.unwrap(), Some(Scope::Agent("api".into())));
        assert!(!asked.get());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 1: a 20-byte key of 0x0b, which HMAC pads with zeros
        // just as a 32-byte secret ending in 12 zeros is.
        let mut key = [0u8; 32];
        key[..20].fill(0x0b);
        let mac = hex(&Secret(key).mac(b"Hi There"));
        assert_eq!(
            mac,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }
}

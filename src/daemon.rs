//! `tailbus daemon`: one per machine. Owns the database and serves the local
//! API on a Unix socket, the API between machines on the tailnet address,
//! and the forwarder.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::ask;
use crate::auth::{self, Scope, Secret};
use crate::bus::{Bus, Claim, Draft, Handoff, Waited};
use crate::config::APP_NAME;
use crate::config::{Config, Paths};
use crate::local::{
    self, AgentStatus, Awaited, Events, Held, Hello, Item, Messages, Request, Status, Thread,
    Verdict, Waiting, Waits, Woken,
};
use crate::net;
use crate::permission;
use crate::proto::MAX_BATCH;
use crate::store::{Incoming, Store};
use crate::util::{now_ms, valid_name};

/// How long a client has to confirm it took the messages it was given.
const CONFIRM_WITHIN: Duration = Duration::from_secs(30);
/// The longest `recv --wait`.
const MAX_WAIT: u64 = 3600;
/// The longest a blocking call waits.
const MAX_CALL_WAIT: u64 = 7 * 86_400;
/// The longest a permission prompt waits for an alert's answer: the
/// permission hook's own timeout.
const MAX_PERMISSION_WAIT: Duration = Duration::from_secs(86_400);
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How often the daemon's own log is looked at, to be cut back.
const LOG_TRIM_EVERY: Duration = Duration::from_secs(3600);

pub fn run(paths: &Paths) -> Result<()> {
    crate::util::append_to_logs();
    paths.make_state_dir()?;
    let cfg = Config::load(&paths.config)?;
    let socket = paths.socket();
    if UnixStream::connect(&socket).is_ok() {
        bail!(
            "a {APP_NAME} daemon is already running on {}",
            socket.display()
        );
    }
    // Before anything is opened: a local bus with no owner can't start.
    let network = crate::network::open(&cfg)?;
    let _ = fs::remove_file(&socket);
    let store = Store::open(&paths.db())?;
    let bus = Bus::start(cfg, network, store, paths.attachments());
    {
        // launchd's log for the daemon, which nothing else cuts back.
        let (bus, log) = (bus.clone(), paths.log());
        thread::spawn(move || {
            loop {
                if matches!(
                    crate::util::trim_log(&log, crate::util::LOG_MAX, crate::util::LOG_KEEP),
                    Ok(true)
                ) {
                    bus.event(format!("cut {} back to its last lines", log.display()));
                }
                thread::sleep(LOG_TRIM_EVERY);
            }
        });
    }
    {
        // What setup wrote, kept to this version: the owned files rewritten,
        // and what `setup refresh` or an update would change said.
        let (bus, paths) = (bus.clone(), paths.clone());
        thread::spawn(move || {
            for line in crate::refresh::at_start(&paths) {
                bus.event(line);
            }
        });
    }
    // What every client's token is made from: before the socket opens, so
    // no client finds a socket and no secret.
    let secret = Arc::new(Secret::load_or_make(&paths.state)?);
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("listening on {}", socket.display()))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    // Doors: agents in other accounts. One that can't open says why, and
    // the bus runs without it.
    for door in crate::door::configured(&bus.cfg) {
        let opened = door.map_err(anyhow::Error::msg).and_then(|d| {
            let name = d.name.clone();
            crate::door::open(&bus, d).with_context(|| format!("door {name}"))
        });
        if let Err(e) = opened {
            bus.event(format!("{e:#}; that door stays shut"));
        }
    }

    let local = if bus.remote() { "" } else { ", local only" };
    match bus.refresh_status() {
        Ok(s) => bus.event(format!(
            "{APP_NAME} {VERSION} up on {} ({}){local}",
            s.machine, s.owner
        )),
        Err(e) => bus.event(format!(
            "{APP_NAME} {VERSION} up; waiting for its network: {e:#}"
        )),
    }
    if bus.remote() {
        let bus = bus.clone();
        thread::spawn(move || net::serve(bus));
    } else {
        *bus.listening.lock().unwrap_or_else(|e| e.into_inner()) =
            Err("this bus is local, so it doesn't listen for other machines".into());
    }
    {
        // Also what prunes old messages, so a local bus runs it too, with
        // nothing to forward.
        let bus = bus.clone();
        thread::spawn(move || net::forward(bus));
    }

    let me = unsafe { libc::geteuid() };
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        // The socket is 0600 already; this also turns away root's processes.
        if peer_uid(&stream).ok() != Some(me) {
            continue;
        }
        let (bus, secret) = (bus.clone(), secret.clone());
        thread::spawn(move || {
            let _ = serve_conn(&bus, stream, &secret);
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.uid)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let (mut uid, mut gid) = (0, 0);
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// The process that opened `stream`, if the kernel says.
#[cfg(target_os = "linux")]
pub(crate) fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    (rc == 0 && cred.pid > 0).then_some(cred.pid as u32)
}

/// The process that opened `stream`, if the kernel says.
#[cfg(target_os = "macos")]
pub(crate) fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid as u32)
}

/// Elsewhere the kernel isn't asked, and nothing is let in as the owner.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn peer_pid(_stream: &UnixStream) -> Option<u32> {
    None
}

struct Conn {
    reader: BufReader<UnixStream>,
    out: UnixStream,
}

impl Conn {
    fn write<T: Serialize>(&mut self, data: &T) -> io::Result<()> {
        let mut line = local::ok_line(data);
        line.push('\n');
        self.out.write_all(line.as_bytes())
    }

    fn write_err(&mut self, e: &anyhow::Error) -> io::Result<()> {
        let mut line = local::err_line(e);
        line.push('\n');
        self.out.write_all(line.as_bytes())
    }

    fn read(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        Ok((self.reader.read_line(&mut line)? > 0).then_some(line))
    }

    /// Whether the client has hung up. Clients send nothing while waiting
    /// for a reply, so anything readable means end of file.
    fn gone(&self) -> bool {
        if !self.reader.buffer().is_empty() {
            return false;
        }
        let mut b = [0u8; 1];
        let n = unsafe {
            libc::recv(
                self.reader.get_ref().as_raw_fd(),
                b.as_mut_ptr().cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        match n {
            0 => true,
            n if n > 0 => false,
            _ => io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock,
        }
    }

    /// Hands over messages `take` reserved: sends them, records them
    /// delivered once the client confirms, and frees them either way.
    fn hand_over(
        &mut self,
        bus: &Bus,
        agent: &str,
        session: &str,
        reply: impl Serialize,
        found: &[Incoming],
        how: Handoff,
    ) -> Result<()> {
        let handed = self.try_hand_over(bus, agent, session, reply, found, how);
        bus.unreserve(found);
        handed
    }

    fn try_hand_over(
        &mut self,
        bus: &Bus,
        agent: &str,
        session: &str,
        reply: impl Serialize,
        found: &[Incoming],
        how: Handoff,
    ) -> Result<()> {
        self.write(&reply)?;
        if found.is_empty() {
            return Ok(());
        }
        self.reader
            .get_ref()
            .set_read_timeout(Some(CONFIRM_WITHIN))?;
        let line = self.read();
        self.reader.get_ref().set_read_timeout(None)?;
        let confirmed = matches!(
            line.ok()
                .flatten()
                .map(|l| serde_json::from_str::<Request>(&l)),
            Some(Ok(Request::Confirm))
        );
        if confirmed {
            bus.deliver(agent, found, session, how)?;
            self.write(&serde_json::json!({}))?;
        }
        Ok(())
    }
}

fn items(bus: &Bus, found: &[Incoming]) -> Vec<Item> {
    let mut items: Vec<Item> = found.iter().cloned().map(Item::from).collect();
    for item in &mut items {
        bus.locate(item);
    }
    items
}

/// Waits for the reply to `id`, for a blocking call on this connection, and
/// hands it over.
fn await_reply(bus: &Bus, conn: &mut Conn, agent: &str, id: &str, wait_secs: u64) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(wait_secs.min(MAX_CALL_WAIT));
    let mut acked = None;
    let got = bus.wait_until(
        deadline,
        || bus.check_awaited(agent, id, &mut acked),
        || conn.gone(),
    );
    let got = got.inspect_err(|_| bus.stop_awaiting(id))?;
    let gone = conn.gone();
    let Some(got) = got else {
        bus.stop_awaiting(id);
        return if gone {
            Ok(())
        } else {
            Ok(conn.write(&Awaited::TimedOut)?)
        };
    };
    let written = conn.write(&got);
    if let (Ok(()), Awaited::Reply { item }) = (&written, &got) {
        let reply = item.msg.id.clone();
        // In a statement of its own, so the lock is let go before `deliver`.
        let found = bus.db().incoming(&reply)?;
        if let Some(found) = found {
            bus.deliver(agent, &[found], "cli", Handoff::Free)?;
        }
        bus.ack(agent, &reply)?;
    }
    bus.stop_awaiting(id);
    Ok(written?)
}

/// Serves a connection on the daemon's socket: each request as its token
/// allows.
pub(crate) fn serve_conn(bus: &Bus, stream: UnixStream, secret: &Secret) -> Result<()> {
    serve_conn_as(bus, stream, Gate::Socket(secret))
}

/// Serves a connection through `door`'s door: only what the door allows,
/// as its agent.
pub(crate) fn serve_door(bus: &Bus, stream: UnixStream, door: &str) -> Result<()> {
    serve_conn_as(bus, stream, Gate::Door(door))
}

/// How a connection came in, which says who it is.
enum Gate<'a> {
    /// The daemon's socket: its tokens say.
    Socket(&'a Secret),
    /// A door: it's the door's agent.
    Door(&'a str),
}

/// A request line: the request, and the token it was signed with.
fn parse(line: &str) -> Result<(Request, Option<String>)> {
    let mut value: serde_json::Value = serde_json::from_str(line)?;
    let token = value
        .as_object_mut()
        .and_then(|fields| fields.remove("token"))
        .and_then(|t| t.as_str().map(str::to_string));
    Ok((serde_json::from_value(value)?, token))
}

fn serve_conn_as(bus: &Bus, stream: UnixStream, gate: Gate) -> Result<()> {
    // The process on the other end, as the kernel says: what tells a
    // person's command from one an agent's session ran.
    let peer = peer_pid(&stream);
    let mut conn = Conn {
        reader: BufReader::new(stream.try_clone()?),
        out: stream,
    };
    // Who this connection is, from its first token.
    let mut bound = None;
    while let Some(line) = conn.read()? {
        let (req, token) = match parse(&line) {
            Ok(r) => r,
            Err(e) => {
                conn.write_err(&anyhow::anyhow!("bad request: {e}"))?;
                continue;
            }
        };
        let served = match gate {
            Gate::Socket(secret) => {
                let inside = || auth::session_around(peer, &bus.session_pids());
                auth::admit(secret, token.as_deref(), &req, &mut bound, inside)
                    .and_then(|scope| crate::door::check_main(bus, &req).map(|()| scope))
                    .and_then(|scope| match (scope, req) {
                        // An agent sees only its own part of a thread.
                        (Some(Scope::Agent(agent)), Request::Thread { id, .. }) => {
                            Ok(conn.write(&Thread {
                                entries: bus.thread_of(&agent, &id)?,
                            })?)
                        }
                        (_, req) => serve_one(bus, &mut conn, req),
                    })
            }
            Gate::Door(door) => crate::door::check(bus, door, req).and_then(|req| match req {
                Request::Thread { id, .. } => Ok(conn.write(&Thread {
                    entries: bus.thread_of(door, &id)?,
                })?),
                req => serve_one(bus, &mut conn, req),
            }),
        };
        if let Err(e) = served {
            conn.write_err(&e)?;
        }
    }
    Ok(())
}

fn check_name(agent: &str) -> Result<()> {
    if !valid_name(agent) {
        bail!("{agent:?} isn't a valid agent name: use lowercase letters, digits and hyphens");
    }
    Ok(())
}

fn serve_one(bus: &Bus, conn: &mut Conn, req: Request) -> Result<()> {
    match req {
        Request::Hello => {
            // Answers even before Tailscale is ready, with no names yet.
            let me = bus.me().ok();
            conn.write(&Hello {
                machine: me.as_ref().map(|m| m.machine.clone()).unwrap_or_default(),
                owner: me.map(|m| m.owner).unwrap_or_default(),
                version: VERSION.into(),
            })?;
        }
        Request::Hold {
            agent,
            session,
            app,
            client_pid,
            billing,
            model,
            team,
        } => match bus.hold(
            &agent,
            &Claim {
                session: &session,
                app: app.as_deref(),
                client_pid,
                billing: billing.as_ref(),
                model: model.as_deref(),
                team,
            },
        )? {
            Err(reason) => conn.write(&Held {
                held: false,
                reason: Some(reason),
            })?,
            Ok(token) => {
                conn.write(&Held {
                    held: true,
                    reason: None,
                })?;
                // Held for as long as the session keeps this connection.
                while matches!(conn.read(), Ok(Some(_))) {}
                bus.release(&agent, token);
            }
        },
        Request::Send {
            agent,
            to,
            body,
            reply_to,
            expects_reply,
            ext,
        } => {
            let draft = Draft {
                reply_to,
                expects_reply,
                ext,
                awaited: false,
            };
            let sent = bus.send_draft(&agent, &to, body, draft)?;
            conn.write(&sent)?;
        }
        Request::Call {
            agent,
            to,
            body,
            reply_to,
            expects_reply,
            ext,
            wait_secs,
        } => {
            let draft = Draft {
                reply_to,
                expects_reply,
                ext,
                awaited: wait_secs.is_some(),
            };
            let sent = bus.send_draft(&agent, &to, body, draft)?;
            let id = sent.id.clone();
            conn.write(&sent)?;
            if let Some(wait_secs) = wait_secs {
                await_reply(bus, conn, &agent, &id, wait_secs)?;
            }
        }
        Request::Progress {
            agent,
            reply_to,
            body,
        } => {
            let draft = Draft {
                reply_to: Some(reply_to),
                expects_reply: Some(false),
                ext: Some(Box::new(crate::proto::Extras {
                    progress: true,
                    ..Default::default()
                })),
                awaited: false,
            };
            let sent = bus.send_draft(&agent, "", body, draft)?;
            conn.write(&sent)?;
        }
        Request::Await {
            agent,
            id,
            wait_secs,
        } => {
            // Only its own message: waiting holds the reply back from its
            // sessions.
            bus.own_outgoing(&agent, &id)?;
            bus.start_awaiting(&id);
            await_reply(bus, conn, &agent, &id, wait_secs)?;
        }
        Request::Cancel { agent, run_id } => conn.write(&bus.cancel_run(&agent, &run_id)?)?,
        Request::Recv {
            agent,
            session,
            max,
            wait_secs,
        } => {
            check_name(&agent)?;
            bus.db().agent_live(&agent, None, now_ms())?;
            let max = max.clamp(1, 100);
            // An agent session's handoffs count toward the limit; the CLI's
            // and a door's don't.
            let how = if session == "cli" || session.starts_with(crate::door::DOOR_SESSION) {
                Handoff::Free
            } else {
                Handoff::Tool
            };
            let paused = || match how {
                Handoff::Free => None,
                _ => bus.paused(&agent),
            };
            let mut note = paused();
            let found = if note.is_some() {
                Vec::new()
            } else if wait_secs == 0 {
                bus.take(&agent, &session, max, false)?
            } else {
                let deadline = Instant::now() + Duration::from_secs(wait_secs.min(MAX_WAIT));
                bus.receiving(&agent, 1);
                let got = bus.wait_until(
                    deadline,
                    || {
                        if let Some(why) = paused() {
                            return Ok(Some(Err(why)));
                        }
                        let found = bus.take(&agent, &session, max, false)?;
                        Ok((!found.is_empty()).then_some(Ok(found)))
                    },
                    || conn.gone(),
                );
                bus.receiving(&agent, -1);
                match got? {
                    Some(Ok(found)) => found,
                    Some(Err(why)) => {
                        note = Some(why);
                        Vec::new()
                    }
                    None => Vec::new(),
                }
            };
            let reply = Messages {
                messages: items(bus, &found),
                paused: note,
            };
            conn.hand_over(bus, &agent, &session, reply, &found, how)?;
        }
        Request::Wait {
            agent,
            session,
            client_pid,
            model,
        } => {
            if let Some(seen) = model {
                bus.saw_model(&agent, &session, client_pid, seen);
            }
            let (token, session) = match bus.add_waiter(&agent, &session, client_pid)? {
                Ok(granted) => granted,
                Err(reason) => return Ok(conn.write(&Woken::Refused { reason })?),
            };
            // Waits start at session start and after every turn.
            bus.turn_ended(&agent)?;
            let waited = bus.wait_as_waiter(&agent, &session, token, || conn.gone());
            let result = match waited {
                Ok(Some(Waited::Messages(found))) => {
                    let reply = Woken::Messages {
                        messages: items(bus, &found),
                    };
                    conn.hand_over(bus, &agent, &session, reply, &found, Handoff::Wake)
                }
                Ok(Some(Waited::Replaced)) => Ok(conn.write(&Woken::Replaced)?),
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            };
            bus.remove_waiter(&agent, token);
            result?;
        }
        Request::Turn {
            agent,
            session,
            client_pid,
            typed,
            model,
        } => {
            check_name(&agent)?;
            if let Some(seen) = model {
                bus.saw_model(&agent, &session, client_pid, seen);
            }
            let Some(session) = bus.turn(&agent, &session, client_pid, typed) else {
                return Ok(conn.write(&Messages::default())?);
            };
            // What's waiting comes along with the turn, unless the agent is
            // paused. A turn the user started counts for nothing; a woken
            // one was counted when it was woken.
            let found = if bus.paused(&agent).is_some() {
                Vec::new()
            } else {
                bus.take(&agent, &session, MAX_BATCH, false)?
            };
            let reply = Messages {
                messages: items(bus, &found),
                paused: None,
            };
            conn.hand_over(bus, &agent, &session, reply, &found, Handoff::Free)?;
        }
        Request::Permission {
            agent,
            session: _,
            tool,
            input,
            cwd,
            suggestions,
            unattended,
        } => {
            check_name(&agent)?;
            if permission::ANSWERED_AT_TERMINAL.contains(&tool.as_str()) {
                return Ok(conn.write(&Verdict::default())?);
            }
            let key = serde_json::to_string(&input)?;
            let id = bus.perm_open(&agent, &tool, &key);
            let asked = Asked {
                agent: &agent,
                tool: &tool,
                input: &input,
                cwd: &cwd,
                suggestions: &suggestions,
                unattended,
            };
            let verdict = permission(bus, conn, &id, &asked);
            bus.perm_close(&id);
            conn.write(&Verdict { output: verdict? })?;
        }
        Request::ToolDone {
            agent,
            tool,
            input,
            session,
            client_pid,
            model,
        } => {
            check_name(&agent)?;
            if let Some(seen) = model {
                bus.saw_model(&agent, &session, client_pid, seen);
            }
            bus.tool_done(&agent, &tool, &serde_json::to_string(&input)?);
            conn.write(&serde_json::json!({}))?;
        }
        Request::Model {
            agent,
            session,
            client_pid,
            model,
        } => {
            check_name(&agent)?;
            bus.saw_model(&agent, &session, client_pid, model);
            conn.write(&serde_json::json!({}))?;
        }
        Request::TeamTool {
            agent,
            tool,
            input,
            cwd,
        } => {
            check_name(&agent)?;
            let refused = bus.team_tool_refused(&agent, &tool, &input, &cwd)?;
            conn.write(&Verdict {
                output: refused.map(|why| permission::refuse_tool(&why)),
            })?;
        }
        Request::Pending {
            agent,
            session,
            known,
            wait_secs,
        } => {
            check_name(&agent)?;
            let ids = |found: &[Incoming]| -> Vec<Waits> {
                found
                    .iter()
                    .map(|m| Waits {
                        id: m.msg.id.clone(),
                        from: m.msg.from.clone(),
                    })
                    .collect()
            };
            let deadline = Instant::now() + Duration::from_secs(wait_secs.min(MAX_WAIT));
            let changed = bus.wait_until(
                deadline,
                || {
                    let now = ids(&bus.waking(&agent, &session)?);
                    let same =
                        now.len() == known.len() && now.iter().zip(&known).all(|(w, k)| &w.id == k);
                    Ok((!same).then_some(now))
                },
                || conn.gone(),
            )?;
            let messages = match changed {
                Some(now) => now,
                None => ids(&bus.waking(&agent, &session)?),
            };
            conn.write(&Waiting { messages })?;
        }
        Request::TurnEnded { agent } => {
            check_name(&agent)?;
            bus.turn_ended(&agent)?;
            conn.write(&serde_json::json!({}))?;
        }
        Request::Confirm => bail!("there's nothing to confirm"),
        Request::Ack { agent, id } => {
            check_name(&agent)?;
            bus.ack(&agent, &id)?;
            conn.write(&serde_json::json!({}))?;
        }
        Request::Inbox { agent } => {
            check_name(&agent)?;
            conn.write(&bus.inbox(&agent)?)?;
        }
        // Only the owner gets here for another agent's part, or with no
        // agent for the whole thread: an agent's own client is answered
        // before this, with its own part.
        Request::Thread { id, agent } => {
            let entries = match agent {
                Some(agent) => bus.thread_of(&agent, &id)?,
                None => bus.thread(&id)?,
            };
            conn.write(&Thread { entries })?;
        }
        Request::AgentAdd { name } => {
            check_name(&name)?;
            let added = bus.db().add_agent(&name, now_ms())?;
            if added {
                bus.event(format!("{name}: subscribed"));
            }
            conn.write(&serde_json::json!({ "added": added }))?;
        }
        Request::AgentRemove { name } => {
            check_name(&name)?;
            let stale = bus.remove_agent(&name)?;
            conn.write(&serde_json::json!({ "stale": stale }))?;
        }
        Request::AgentMove { from, to } => {
            check_name(&from)?;
            check_name(&to)?;
            conn.write(&bus.move_agent(&from, &to)?)?;
        }
        Request::Agents => conn.write(&bus.agent_list()?)?,
        Request::Peers => conn.write(&bus.peers()?)?,
        Request::Status => conn.write(&status(bus)?)?,
        Request::Tail { after } => {
            let deadline = Instant::now() + Duration::from_secs(25);
            let events = bus
                .wait_until(
                    deadline,
                    || {
                        let events = bus.events_after(after);
                        Ok((!events.is_empty()).then_some(events))
                    },
                    || conn.gone(),
                )?
                .unwrap_or_default();
            conn.write(&Events { events })?;
        }
    }
    Ok(())
}

struct Asked<'a> {
    agent: &'a str,
    tool: &'a str,
    input: &'a serde_json::Value,
    cwd: &'a str,
    suggestions: &'a serde_json::Value,
    unattended: bool,
}

/// Holds a permission prompt until the user answers it, on a Mac or at the
/// terminal. Returns what the hook prints, if the answer came from an
/// alert.
fn permission(
    bus: &Bus,
    conn: &Conn,
    id: &str,
    asked: &Asked,
) -> Result<Option<serde_json::Value>> {
    let agent = asked.agent;
    let woken_by = bus.woken_by(agent);
    // In a turn the user started, they're likely at the terminal: give
    // them a while to answer there first.
    if !asked.unattended && woken_by.is_none() {
        let wait = Duration::from_secs(bus.cfg.ask_after_secs);
        bus.wait_until(
            Instant::now() + wait,
            || Ok(bus.perm_done(id).then_some(())),
            || conn.gone(),
        )?;
        if bus.perm_done(id) {
            bus.event(format!(
                "{agent}: {} was answered at its terminal",
                asked.tool
            ));
        }
        if bus.perm_done(id) || conn.gone() {
            return Ok(None);
        }
    }
    let me = bus.me()?;
    let rules = permission::session_rules(asked.tool, asked.input, asked.suggestions);
    let prompt = permission::prompt(&permission::Request {
        agent: &format!("{agent}@{}", me.machine),
        tool: asked.tool,
        input: asked.input,
        cwd: asked.cwd,
        woken_by: woken_by.as_deref(),
        rules: &rules,
    });
    let (ask_id, shown) = ask::ask(bus, prompt)?;
    if shown == 0 {
        ask::close(bus, &ask_id);
        bus.event(format!(
            "{agent}: no Mac could show the permission alert for {}",
            asked.tool
        ));
        return Ok(None);
    }
    bus.event(format!(
        "{agent}: asking you, on {shown} Mac(s), to allow {}",
        asked.tool
    ));
    let answer = bus.wait_until(
        Instant::now() + MAX_PERMISSION_WAIT,
        || {
            if bus.perm_done(id) {
                return Ok(Some(None));
            }
            Ok(ask::answer(bus, &ask_id).map(Some))
        },
        || conn.gone(),
    )?;
    ask::close(bus, &ask_id);
    let Some(Some(answer)) = answer else {
        if bus.perm_done(id) {
            bus.event(format!(
                "{agent}: {} was answered at its terminal; alert withdrawn",
                asked.tool
            ));
        }
        return Ok(None);
    };
    let tool = asked.tool;
    let what = match answer.choice {
        permission::ALLOW => format!("allowed {tool}"),
        permission::ALLOW_FOR_SESSION => format!("allowed {tool} for the session"),
        permission::DENY => format!("denied {tool}"),
        // The dialog's buttons are the ones above; anything else is a deny.
        _ => format!("denied {tool}"),
    };
    bus.event(format!("{agent}: you {what}, from {}", answer.machine));
    Ok(Some(permission::decision(
        answer.choice,
        &answer.machine,
        &rules,
    )))
}

fn status(bus: &Bus) -> Result<Status> {
    let me = bus.me();
    let listening = bus.listening.lock().unwrap().clone();
    let (open, queued) = bus.db().counts()?;
    let agents = match bus.agent_list() {
        Ok(list) => list
            .agents
            .into_iter()
            .map(|a| AgentStatus {
                open: open.get(&a.name).copied().unwrap_or(0),
                paused: bus.paused(&a.name).is_some(),
                live: a.live,
                app: a.app,
                name: a.name,
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    let problem = match (&me, &listening) {
        (Err(e), _) => Some(format!("{e:#}")),
        (_, Err(why)) => Some(why.clone()),
        _ => None,
    };
    Ok(Status {
        machine: me.as_ref().ok().map(|m| m.machine.clone()),
        owner: me.as_ref().ok().map(|m| m.owner.clone()),
        listening: listening.ok().map(|a| a.to_string()),
        problem,
        agents,
        queued,
        version: VERSION.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::new_id;
    use serde_json::{Value, json};
    use std::path::PathBuf;

    /// A bus served on a socket of its own, with its secret beside it.
    struct Rig {
        bus: Arc<Bus>,
        dir: PathBuf,
        socket: PathBuf,
        secret: Secret,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn rig() -> Rig {
        let dir = std::env::temp_dir().join(format!("tb-auth-{}", &new_id()[16..]));
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let socket = dir.join("bus.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let secret = Secret::load_or_make(&dir).unwrap();
        let bus = crate::bus::tests::bus();
        {
            let (bus, secret) = (bus.clone(), Arc::new(secret.clone()));
            thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (bus, secret) = (bus.clone(), secret.clone());
                    thread::spawn(move || {
                        let _ = serve_conn(&bus, stream, &secret);
                    });
                }
            });
        }
        Rig {
            bus,
            dir,
            socket,
            secret,
        }
    }

    /// A raw connection, which signs nothing itself.
    struct Raw {
        out: UnixStream,
        lines: std::io::Lines<BufReader<UnixStream>>,
    }

    impl Raw {
        /// Sends `req` with `token`, if any, and reads the reply.
        fn call(&mut self, mut req: Value, token: Option<&str>) -> Value {
            if let Some(token) = token {
                req["token"] = token.into();
            }
            writeln!(self.out, "{req}").unwrap();
            let line = self.lines.next().expect("a reply").unwrap();
            serde_json::from_str(&line).unwrap()
        }
    }

    impl Rig {
        fn raw(&self) -> Raw {
            let out = UnixStream::connect(&self.socket).unwrap();
            out.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            Raw {
                lines: BufReader::new(out.try_clone().unwrap()).lines(),
                out,
            }
        }

        fn token(&self, agent: &str) -> String {
            self.secret.token(&Scope::Agent(agent.into()))
        }

        fn owner(&self) -> String {
            self.secret.token(&Scope::Owner)
        }

        /// One request on a fresh connection.
        fn call(&self, req: Value, token: Option<&str>) -> Value {
            self.raw().call(req, token)
        }

        /// A request from `from` to `to`, here.
        fn ask(&self, from: &str, to: &str) -> String {
            self.bus.send(from, to, "hi".into(), None, None).unwrap().id
        }
    }

    fn refused(reply: &Value, says: &str) {
        assert_eq!(reply["ok"], false, "{reply}");
        let e = reply["error"].as_str().unwrap_or_default();
        assert!(e.contains(says), "{e}");
    }

    fn ok(reply: &Value) -> &Value {
        assert_eq!(reply["ok"], true, "{reply}");
        &reply["data"]
    }

    /// Every request that acts as `api`, or reads its messages, about
    /// message `id`.
    fn as_api(id: &str) -> Vec<Value> {
        vec![
            json!({ "op": "hold", "agent": "api", "session": "s", "app": null, "client_pid": 1 }),
            json!({ "op": "send", "agent": "api", "to": "web", "body": "hi", "reply_to": null }),
            json!({ "op": "call", "agent": "api", "to": "web", "body": "hi", "wait_secs": 1 }),
            json!({ "op": "await", "agent": "api", "id": id, "wait_secs": 1 }),
            json!({ "op": "cancel", "agent": "api", "run_id": id }),
            json!({ "op": "recv", "agent": "api", "session": "s", "max": 5, "wait_secs": 0 }),
            json!({ "op": "wait", "agent": "api", "session": "s", "client_pid": 1 }),
            json!({ "op": "turn", "agent": "api", "session": "s", "client_pid": 1, "typed": true }),
            json!({ "op": "permission", "agent": "api", "session": "s", "tool": "Bash", "input": {} }),
            json!({ "op": "tool_done", "agent": "api", "tool": "Bash", "input": {} }),
            json!({ "op": "progress", "agent": "api", "reply_to": id, "body": "half" }),
            json!({ "op": "ack", "agent": "api", "id": id }),
            json!({ "op": "inbox", "agent": "api" }),
            json!({ "op": "pending", "agent": "api", "session": "s", "wait_secs": 0 }),
            json!({ "op": "turn_ended", "agent": "api" }),
        ]
    }

    #[test]
    fn every_request_for_an_agent_needs_a_token_and_the_agents_own() {
        let r = rig();
        let id = r.ask("web", "api");
        let eve = r.token("eve");
        for req in as_api(&id) {
            refused(&r.call(req.clone(), None), "sent no token");
            refused(&r.call(req.clone(), Some(&eve)), "it can't act as api");
            refused(
                &r.call(req.clone(), Some("agent:api:00")),
                "isn't this bus's",
            );
        }
        // Nothing was taken or answered on api's behalf.
        let inbox = r.bus.inbox("api").unwrap();
        assert_eq!(inbox.incoming.len(), 1);
        assert_eq!(inbox.incoming[0].state, "new");
        assert!(inbox.outgoing.is_empty());
    }

    #[test]
    fn a_token_made_with_another_secret_is_refused() {
        let (r, other) = (rig(), rig());
        let id = r.ask("web", "api");
        let theirs = other.token("api");
        for req in as_api(&id) {
            refused(&r.call(req, Some(&theirs)), "isn't this bus's");
        }
        refused(
            &r.call(json!({ "op": "agents" }), Some(&other.owner())),
            "isn't this bus's",
        );
    }

    #[test]
    fn a_terminal_watches_what_may_wake_its_session_without_taking_it() {
        let r = rig();
        let api = r.token("api");
        let pending = |known: Value, wait: u64| {
            let req = json!({ "op": "pending", "agent": "api", "session": "s", "known": known, "wait_secs": wait });
            ok(&r.call(req, Some(&api))).clone()
        };
        // Nothing waiting, nothing changing: the wait runs out.
        let started = Instant::now();
        assert_eq!(pending(json!([]), 1)["messages"], json!([]));
        assert!(started.elapsed() >= Duration::from_secs(1));
        let id = r.ask("web", "api");
        let got = pending(json!([]), 30);
        assert_eq!(got["messages"], json!([{ "id": id, "from": "web@here" }]));
        // Unchanged since: the same list after the wait, and still not taken.
        assert_eq!(pending(json!([id]), 0)["messages"][0]["id"], id.as_str());
        assert_eq!(r.bus.inbox("api").unwrap().incoming[0].state, "new");
        // Once the session takes it, it no longer waits.
        let mut c = r.raw();
        let req = json!({ "op": "recv", "agent": "api", "session": "s", "max": 5, "wait_secs": 0 });
        ok(&c.call(req, Some(&api)));
        ok(&c.call(json!({ "op": "confirm" }), None));
        assert_eq!(pending(json!([id]), 30)["messages"], json!([]));
        ok(&r.call(json!({ "op": "turn_ended", "agent": "api" }), Some(&api)));
    }

    #[test]
    fn an_agent_takes_reads_and_answers_its_own_messages() {
        let r = rig();
        let id = r.ask("web", "api");
        let api = r.token("api");
        let inbox = ok(&r.call(json!({ "op": "inbox", "agent": "api" }), Some(&api))).clone();
        assert_eq!(inbox["incoming"][0]["id"], id.as_str());
        let mut c = r.raw();
        let got = c.call(
            json!({ "op": "recv", "agent": "api", "session": "s", "max": 5, "wait_secs": 0 }),
            Some(&api),
        );
        assert_eq!(ok(&got)["messages"][0]["id"], id.as_str());
        // The handoff's confirm needs no token of its own.
        ok(&c.call(json!({ "op": "confirm" }), None));
        let sent = ok(&r.call(
            json!({ "op": "send", "agent": "api", "to": "", "body": "done", "reply_to": id }),
            Some(&api),
        ))
        .clone();
        assert_eq!(sent["kind"], "response");
        assert_eq!(r.bus.inbox("api").unwrap().incoming.len(), 0);
        // web's own token reads the answer.
        let web = r.token("web");
        let got = ok(&r.call(
            json!({ "op": "recv", "agent": "web", "session": "w", "max": 5, "wait_secs": 0 }),
            Some(&web),
        ))
        .clone();
        assert_eq!(got["messages"][0]["body"], "done");
    }

    #[test]
    fn an_agent_sees_only_its_own_part_of_a_thread() {
        let r = rig();
        let id = r.ask("web", "api");
        let thread = json!({ "op": "thread", "id": id });
        refused(&r.call(thread.clone(), None), "sent no token");
        refused(
            &r.call(thread.clone(), Some(&r.token("eve"))),
            "eve has no message",
        );
        for who in ["api", "web"] {
            let got = ok(&r.call(thread.clone(), Some(&r.token(who)))).clone();
            assert_eq!(got["entries"].as_array().unwrap().len(), 1, "{got}");
        }
        ok(&r.call(thread, Some(&r.owner())));
    }

    /// Thread reads made for an agent, on every way a client asks: each
    /// returns only that agent's part.
    #[test]
    fn a_thread_read_made_for_an_agent_returns_only_its_part() {
        let r = rig();
        r.bus.db().add_agent("other", 1).unwrap();
        // web asked other something, then asks api about it, in reply.
        let side = r
            .bus
            .send("web", "other", "between us".into(), None, None)
            .unwrap()
            .id;
        let id = r
            .bus
            .send("web", "api", "q".into(), Some(side.clone()), Some(true))
            .unwrap()
            .id;
        let ids = |got: &Value| -> Vec<String> {
            got["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_str().unwrap().to_string())
                .collect()
        };
        let api = r.token("api");
        // The MCP server's and `tailbus thread --as api`'s request.
        let mine = json!({ "op": "thread", "id": side, "agent": "api" });
        assert_eq!(ids(ok(&r.call(mine.clone(), Some(&api)))), [id.as_str()]);
        // An old client's, with no agent named: the token says whose.
        let old = json!({ "op": "thread", "id": side });
        assert_eq!(ids(ok(&r.call(old.clone(), Some(&api)))), [id.as_str()]);
        // Naming another agent with api's token: refused.
        refused(
            &r.call(
                json!({ "op": "thread", "id": side, "agent": "other" }),
                Some(&api),
            ),
            "it can't act as other",
        );
        // The owner asking for api's part gets only that; for the whole
        // thread, all of it.
        assert_eq!(ids(ok(&r.call(mine, Some(&r.owner())))), [id.as_str()]);
        assert_eq!(ids(ok(&r.call(old, Some(&r.owner())))).len(), 2);
        // The MCP server's client signs as its agent, never as the owner.
        let client = |req: &Request| -> Result<Value> {
            local::Client::connect_as(&r.socket, "api")?.call(req)
        };
        let got = client(&Request::Thread {
            id: side.clone(),
            agent: None,
        })
        .unwrap();
        assert_eq!(ids(&got), [id.as_str()]);
        assert!(client(&Request::Agents).is_ok());
        let e = client(&Request::AgentRemove { name: "web".into() }).unwrap_err();
        assert!(e.to_string().contains("only the bus's owner"), "{e}");
    }

    /// The test's process runs inside `agent`'s session while the result
    /// lives: its parent is taken as the session's app.
    fn inside_a_session(r: &Rig, agent: &str) -> u64 {
        let claim = crate::bus::Claim {
            session: "s-inside",
            client_pid: std::os::unix::process::parent_id(),
            ..Default::default()
        };
        r.bus.hold(agent, &claim).unwrap().unwrap()
    }

    #[test]
    fn the_owners_token_from_inside_an_agents_session_is_only_that_agents() {
        let r = rig();
        r.bus.db().add_agent("web", 1).unwrap();
        r.bus.db().add_agent("other", 1).unwrap();
        let id = r.ask("web", "api");
        let side = r.ask("web", "other");
        let owner = r.owner();
        let held = inside_a_session(&r, "api");
        // No owner-only action: not changing agents, not the events.
        for req in [
            json!({ "op": "agent_add", "name": "new" }),
            json!({ "op": "agent_remove", "name": "web" }),
            json!({ "op": "agent_move", "from": "web", "to": "www" }),
            json!({ "op": "tail", "after": 0 }),
        ] {
            refused(&r.call(req, Some(&owner)), "inside api's session");
        }
        // Not acting as another agent, nor reading another's messages.
        refused(
            &r.call(json!({ "op": "inbox", "agent": "web" }), Some(&owner)),
            "it can't act as web",
        );
        // A whole thread is cut to api's part, and one it isn't in is gone.
        let got = ok(&r.call(json!({ "op": "thread", "id": id }), Some(&owner))).clone();
        assert_eq!(got["entries"].as_array().unwrap().len(), 1);
        refused(
            &r.call(json!({ "op": "thread", "id": side }), Some(&owner)),
            "api has no message",
        );
        // What api may do itself still works.
        ok(&r.call(json!({ "op": "agents" }), Some(&owner)));
        ok(&r.call(json!({ "op": "inbox", "agent": "api" }), Some(&owner)));
        let names: Vec<String> = r
            .bus
            .db()
            .agents()
            .unwrap()
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert!(names.contains(&"web".to_string()), "{names:?}");
        // Once that session ends, the same command is a person's again.
        r.bus.release("api", held);
        ok(&r.call(json!({ "op": "agent_add", "name": "new" }), Some(&owner)));
        let whole = ok(&r.call(json!({ "op": "thread", "id": side }), Some(&owner))).clone();
        assert_eq!(whole["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_person_outside_every_session_keeps_the_owners_authority() {
        let r = rig();
        r.bus.db().add_agent("web", 1).unwrap();
        // Sessions here, none of them around this process.
        for (agent, pid) in [("api", 1), ("web", u32::MAX - 7)] {
            let claim = crate::bus::Claim {
                session: agent,
                client_pid: pid,
                ..Default::default()
            };
            r.bus.hold(agent, &claim).unwrap().unwrap();
        }
        let owner = r.owner();
        ok(&r.call(json!({ "op": "agent_add", "name": "new" }), Some(&owner)));
        ok(&r.call(
            json!({ "op": "agent_move", "from": "new", "to": "newer" }),
            Some(&owner),
        ));
        ok(&r.call(
            json!({ "op": "agent_remove", "name": "newer" }),
            Some(&owner),
        ));
        ok(&r.call(json!({ "op": "inbox", "agent": "web" }), Some(&owner)));
        let id = r.ask("web", "api");
        ok(&r.call(json!({ "op": "thread", "id": id }), Some(&owner)));
    }

    #[test]
    fn only_the_owner_changes_agents_or_reads_the_bus_events() {
        let r = rig();
        let api = r.token("api");
        for req in [
            json!({ "op": "agent_add", "name": "api" }),
            json!({ "op": "agent_remove", "name": "web" }),
            json!({ "op": "agent_move", "from": "web", "to": "api" }),
            json!({ "op": "tail", "after": 0 }),
        ] {
            refused(&r.call(req.clone(), None), "sent no token");
            refused(&r.call(req, Some(&api)), "only the bus's owner");
        }
        let added = ok(&r.call(
            json!({ "op": "agent_add", "name": "web" }),
            Some(&r.owner()),
        ))
        .clone();
        assert_eq!(added["added"], true);
        // The owner acts as any agent, as a person at the terminal does.
        ok(&r.call(json!({ "op": "inbox", "agent": "web" }), Some(&r.owner())));
        // Listing agents and machines reads no messages: any agent may.
        for req in [json!({ "op": "agents" }), json!({ "op": "status" })] {
            refused(&r.call(req.clone(), None), "sent no token");
            ok(&r.call(req, Some(&api)));
        }
    }

    #[test]
    fn hello_needs_no_token() {
        let r = rig();
        let hello = ok(&r.call(json!({ "op": "hello" }), None)).clone();
        assert_eq!(hello["version"], VERSION);
    }

    #[test]
    fn a_connection_is_the_first_client_it_names() {
        let r = rig();
        let mut c = r.raw();
        let (api, web) = (r.token("api"), r.token("web"));
        ok(&c.call(json!({ "op": "inbox", "agent": "api" }), Some(&api)));
        refused(
            &c.call(json!({ "op": "inbox", "agent": "web" }), Some(&web)),
            "this connection is api's",
        );
        refused(
            &c.call(json!({ "op": "agents" }), Some(&r.owner())),
            "this connection is api's",
        );
        ok(&c.call(json!({ "op": "inbox", "agent": "api" }), Some(&api)));
    }

    #[test]
    fn an_agent_can_wait_only_on_its_own_messages() {
        let r = rig();
        // web asks api; api can't wait on, or cancel, web's message.
        let id = r.ask("web", "api");
        let api = r.token("api");
        refused(
            &r.call(
                json!({ "op": "await", "agent": "api", "id": id, "wait_secs": 1 }),
                Some(&api),
            ),
            "api sent no message",
        );
        refused(
            &r.call(
                json!({ "op": "cancel", "agent": "api", "run_id": id }),
                Some(&api),
            ),
            "api has no run",
        );
        // web can wait on its own.
        let got = ok(&r.call(
            json!({ "op": "await", "agent": "web", "id": id, "wait_secs": 1 }),
            Some(&r.token("web")),
        ))
        .clone();
        assert_eq!(got["kind"], "timed_out", "{got}");
    }

    #[test]
    fn the_client_signs_each_request_as_the_agent_it_acts_as() {
        let r = rig();
        let id = r.ask("web", "api");
        let inbox: local::Inbox = local::call(
            &r.socket,
            &Request::Inbox {
                agent: "api".into(),
            },
        )
        .unwrap();
        assert_eq!(inbox.incoming[0].msg.id, id);
        // As the owner, for what acts as no agent.
        let _: serde_json::Value =
            local::call(&r.socket, &Request::AgentAdd { name: "web".into() }).unwrap();
        // Without the secret, it signs nothing, and is refused.
        fs::remove_file(auth::secret_path(&r.dir)).unwrap();
        let e = local::call::<local::Inbox>(
            &r.socket,
            &Request::Inbox {
                agent: "api".into(),
            },
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("sent no token"), "{e:#}");
    }
}

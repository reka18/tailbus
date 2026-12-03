//! The local API: JSON lines over the daemon's Unix socket, used by the CLI,
//! the MCP server and the hooks.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::auth::Secret;
use crate::config::APP_NAME;
use crate::proto::{AgentList, Message};
use crate::store::{Incoming, Outgoing};

/// How `tailbus bridge` sessions' names start. Like the CLI's, their
/// handoffs don't count toward the limit: nobody can type in a bridge's
/// session to clear it, and a bridge only ever sends responses.
pub const BRIDGE_SESSION: &str = "bridge-";

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Hello,
    /// Claims `agent` for a session. The reply says whether it was granted;
    /// then the connection stays open for as long as the session lives.
    Hold {
        agent: String,
        session: String,
        app: Option<String>,
        /// The agent app's process, which owns the session.
        client_pid: u32,
        /// The client the session is a worker for, from `ACRBUS_CLIENT`.
        #[serde(default)]
        client: Option<String>,
        /// How the session is billed, from `claude auth status`.
        #[serde(default)]
        billing: Option<crate::proto::Billing>,
        /// The model it runs, when it's known at the start, as a bridge's
        /// is. Hooks report a Claude Code session's later.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Started with `--team`: teammates may see it and send it
        /// information requests.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        team: bool,
    },
    Send {
        agent: String,
        to: String,
        body: String,
        reply_to: Option<String>,
        /// Whether it asks for an answer. Left out: a new message does and
        /// a reply doesn't.
        #[serde(default)]
        expects_reply: Option<bool>,
        /// A `/pipe` step.
        #[serde(default)]
        pipe: Option<crate::proto::Pipe>,
        /// A bridge's result and attachments. An older daemon drops these,
        /// which costs the detail and not the reply.
        #[serde(default)]
        ext: Option<Box<crate::proto::Extras>>,
    },
    /// Sends a message that may carry extras, which an older daemon turns
    /// down instead of dropping them. With `wait_secs`, a second reply on
    /// this connection is an `Awaited`.
    Call {
        agent: String,
        to: String,
        body: String,
        #[serde(default)]
        reply_to: Option<String>,
        #[serde(default)]
        expects_reply: Option<bool>,
        #[serde(default)]
        ext: Option<Box<crate::proto::Extras>>,
        #[serde(default)]
        wait_secs: Option<u64>,
    },
    /// Waits for the reply to a message already sent, as a blocking call
    /// does after a daemon restart. The reply is an `Awaited`.
    Await {
        agent: String,
        id: String,
        wait_secs: u64,
    },
    /// Asks the bridge running one of this agent's runs to cancel it. The
    /// reply is a `Sent`.
    Cancel {
        agent: String,
        run_id: String,
    },
    /// Takes messages, waiting up to `wait_secs` for one. A reply with
    /// messages must be followed by `Confirm` before they count as delivered.
    Recv {
        agent: String,
        session: String,
        max: usize,
        wait_secs: u64,
    },
    /// The push adapter's wait: blocks until a message arrives, or another
    /// waiter for the agent replaces this one.
    Wait {
        agent: String,
        session: String,
        client_pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<Seen>,
    },
    /// A turn is starting in a session, either from a prompt its user typed
    /// or from a wake. The reply hands over what's waiting, which must be
    /// confirmed like `Recv`.
    Turn {
        agent: String,
        session: String,
        client_pid: u32,
        typed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<Seen>,
    },
    /// The permission hook's prompt: held until the user answers an alert
    /// on one of their Macs, or answers at the terminal. The reply is a
    /// `Verdict`.
    Permission {
        agent: String,
        session: String,
        tool: String,
        input: serde_json::Value,
        #[serde(default)]
        cwd: String,
        /// Claude Code's suggested permission updates.
        #[serde(default)]
        suggestions: serde_json::Value,
        /// A session nobody's attending, such as `claude -p`.
        #[serde(default)]
        unattended: bool,
    },
    /// A tool call ran, so any prompt for it was answered at the terminal.
    ToolDone {
        agent: String,
        tool: String,
        input: serde_json::Value,
        #[serde(default)]
        session: String,
        #[serde(default)]
        client_pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<Seen>,
    },
    /// A session's model, from a hook or the `model_set` tool: at session
    /// start, or after a switch.
    Model {
        agent: String,
        session: String,
        client_pid: u32,
        model: Seen,
    },
    /// The subagent hook: whether a session may start another subagent. The
    /// reply is a `Verdict`, with the hook's refusal if it may not.
    Subagent {
        agent: String,
        /// The session's transcript, beside which its subagents' are kept.
        transcript: String,
        /// The tool call that would start it.
        #[serde(default)]
        tool_use_id: String,
    },
    /// The team hook, before each tool call of a `--team` session: whether
    /// it may make the call while it serves a teammate's request. The reply
    /// is a `Verdict`, with the hook's refusal if it may not.
    TeamTool {
        agent: String,
        tool: String,
        #[serde(default)]
        input: serde_json::Value,
        /// The session's folder, which it may read in.
        #[serde(default)]
        cwd: String,
    },
    /// A session asking its user to let it act on a teammate's request:
    /// Allow or Reject on the user's Macs. Waits up to `wait_secs` for the
    /// click. The reply is a `TeamApproval`.
    TeamApprove {
        agent: String,
        /// The teammate's request.
        request: String,
        /// What the session would do, for the dialog.
        action: String,
        #[serde(default)]
        wait_secs: Option<u64>,
    },
    /// The owner's pending approvals, here and on their other machines:
    /// a `Vec<Approval>`.
    Approvals,
    /// The owner's answer to approval `id`, wherever it's held. The reply
    /// is a `String` saying what happened.
    ApprovalAnswer {
        id: String,
        allow: bool,
        /// The approval's code, typed by the person at the terminal.
        #[serde(default)]
        code: String,
    },
    /// A thread as `agent` sees it: its own part, which also notes any
    /// teammate's text it reads. The reply is a `Thread`.
    AgentThread {
        agent: String,
        id: String,
    },
    /// A tailbus terminal's watch on its session: returns the IDs of the
    /// messages that may wake `session` once they differ from `known`, or
    /// when `wait_secs` pass. Takes nothing: the session takes them itself.
    /// The reply is a `Waiting`.
    Pending {
        agent: String,
        session: String,
        #[serde(default)]
        known: Vec<String>,
        wait_secs: u64,
    },
    /// A tailbus terminal saw a turn of `agent`'s session end, as Claude
    /// Code's `wait` hook tells by starting again.
    TurnEnded {
        agent: String,
    },
    /// The messages just received were handed on.
    Confirm,
    /// A progress note on a request `agent` was sent and hasn't answered.
    /// Its own request, so a daemon too old to know it says no rather than
    /// taking it as the answer.
    Progress {
        agent: String,
        reply_to: String,
        body: String,
    },
    Ack {
        agent: String,
        id: String,
    },
    Inbox {
        agent: String,
    },
    Thread {
        id: String,
    },
    AgentAdd {
        name: String,
    },
    /// Removes an agent nobody holds; what was waiting for it goes stale.
    /// The reply is `{"stale": n}`.
    AgentRemove {
        name: String,
    },
    /// Moves an agent nobody holds to a new name, taking its messages with
    /// it. The reply is a `Moved`.
    AgentMove {
        from: String,
        to: String,
    },
    Agents,
    Peers,
    Status,
    /// Events after `after`, waiting a while for one.
    Tail {
        after: u64,
    },
}

impl Request {
    /// The agent a request acts as, or reads the messages of. None for
    /// what's no one agent's.
    pub fn agent(&self) -> Option<&str> {
        match self {
            Request::Hold { agent, .. }
            | Request::Send { agent, .. }
            | Request::Call { agent, .. }
            | Request::Await { agent, .. }
            | Request::Cancel { agent, .. }
            | Request::Recv { agent, .. }
            | Request::Wait { agent, .. }
            | Request::Turn { agent, .. }
            | Request::Permission { agent, .. }
            | Request::ToolDone { agent, .. }
            | Request::Model { agent, .. }
            | Request::Subagent { agent, .. }
            | Request::TeamTool { agent, .. }
            | Request::TeamApprove { agent, .. }
            | Request::AgentThread { agent, .. }
            | Request::Pending { agent, .. }
            | Request::TurnEnded { agent }
            | Request::Progress { agent, .. }
            | Request::Ack { agent, .. }
            | Request::Inbox { agent } => Some(agent),
            Request::Hello
            | Request::Approvals
            | Request::ApprovalAnswer { .. }
            | Request::Confirm
            | Request::Thread { .. }
            | Request::AgentAdd { .. }
            | Request::AgentRemove { .. }
            | Request::AgentMove { .. }
            | Request::Agents
            | Request::Peers
            | Request::Status
            | Request::Tail { .. } => None,
        }
    }
}

/// What moving an agent did: how many messages were waiting, and what in
/// config still names the old name.
#[derive(Debug, Serialize, Deserialize)]
pub struct Moved {
    pub waiting: usize,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// The daemon's answer was no, as opposed to there being no answer.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

#[derive(Serialize, Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default)]
    data: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub fn ok_line<T: Serialize>(data: &T) -> String {
    let reply = Reply {
        ok: true,
        data: serde_json::to_value(data).unwrap_or_default(),
        error: None,
    };
    serde_json::to_string(&reply).unwrap_or_default()
}

pub fn err_line(error: &anyhow::Error) -> String {
    let reply = Reply {
        ok: false,
        data: serde_json::Value::Null,
        error: Some(format!("{error:#}")),
    };
    serde_json::to_string(&reply).unwrap_or_default()
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    pub machine: String,
    pub owner: String,
    pub version: String,
}

/// A model a hook saw a session run, and when: a switch at the time it was
/// reported, a transcript's at its last reply. A newer sighting wins, so a
/// transcript's last reply can't undo a switch made since.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub model: String,
    /// Unix milliseconds.
    pub at: i64,
}

/// Where a session's request to act on a teammate's request stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamApproval {
    /// Its owner allowed it: it may act on the request.
    Approved,
    /// Its owner rejected it, and the teammate was told.
    Rejected,
    /// Unanswered so far: approval `id`, which every surface shows.
    Waiting { id: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Held {
    pub held: bool,
    /// Why not, when it wasn't.
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Sent {
    pub id: String,
    pub to: String,
    /// `request`, `response` or `notice`.
    #[serde(default)]
    pub kind: String,
    pub state: String,
    /// For example, that the recipient hasn't had a session in a long time.
    #[serde(default)]
    pub warning: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Messages {
    pub messages: Vec<Item>,
    /// Why there are none, when the agent is paused by the handoff limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
}

/// The answer to `Pending`: what may wake the session now, oldest first.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Waiting {
    pub messages: Vec<Waits>,
}

/// One message that may wake a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waits {
    pub id: String,
    /// Its sender, `name@machine`.
    pub from: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Woken {
    Messages {
        messages: Vec<Item>,
    },
    /// A newer waiter took over.
    Replaced,
    /// Another live session holds the agent.
    Refused {
        reason: String,
    },
}

/// How a blocking call's wait came out.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Awaited {
    Reply {
        item: Box<Item>,
    },
    /// It can't be delivered.
    Undelivered {
        why: String,
    },
    /// Its recipient marked it handled without answering.
    Unanswered,
    TimedOut,
}

/// The answer to a `Permission` request.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Verdict {
    /// What the hook prints, or nothing when the prompt was settled at the
    /// terminal or no alert could be shown.
    #[serde(default)]
    pub output: Option<serde_json::Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Inbox {
    pub machine: String,
    /// Messages to you not yet acknowledged.
    pub incoming: Vec<Item>,
    /// Your messages queued here, awaiting a reply, or recently failed.
    pub outgoing: Vec<Item>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Thread {
    pub entries: Vec<Item>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Peers {
    pub here: AgentList,
    pub machines: Vec<PeerMachine>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PeerMachine {
    pub machine: String,
    pub online: bool,
    /// The teammate who owns it, when its owner is named in `team`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Set when the machine's bus answered.
    #[serde(default)]
    pub agents: Option<AgentList>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub machine: Option<String>,
    pub owner: Option<String>,
    /// The tailnet address the bus listens on, if it's listening.
    pub listening: Option<String>,
    /// Why it isn't, if it isn't.
    pub problem: Option<String>,
    pub agents: Vec<AgentStatus>,
    pub queued: usize,
    pub version: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentStatus {
    pub name: String,
    pub live: bool,
    pub app: Option<String>,
    pub open: usize,
    /// Held back by the handoff limit.
    #[serde(default)]
    pub paused: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Events {
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub at: i64,
    pub text: String,
}

/// A message as the local API shows it, sent or received.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    #[serde(flatten)]
    pub msg: Message,
    pub incoming: bool,
    /// Received: `new`, `pending` or `acknowledged`. Sent: its delivery state.
    pub state: String,
    /// Received: the Tailscale login that owns the sending machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Sent: why it failed, or why it's still queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Sent and still open: the latest progress note on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
}

/// A progress note's time and text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    pub at: i64,
    pub body: String,
}

impl From<Incoming> for Item {
    fn from(m: Incoming) -> Item {
        let state = if m.acked_at.is_some() {
            "acknowledged"
        } else if m.delivered_at.is_some() {
            "pending"
        } else {
            "new"
        };
        Item {
            msg: m.msg,
            incoming: true,
            state: state.into(),
            owner: Some(m.owner),
            note: None,
            progress: None,
        }
    }
}

impl From<Outgoing> for Item {
    fn from(m: Outgoing) -> Item {
        Item {
            msg: m.msg,
            incoming: false,
            state: m.state.as_str().into(),
            owner: None,
            note: m.error,
            progress: None,
        }
    }
}

/// A connection to the daemon. Each request goes signed as the agent it
/// acts as, or as the owner, with the bus's secret from beside the socket.
/// Without the secret it goes unsigned, which only an older daemon takes.
pub struct Client {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    secret: Option<Secret>,
}

impl Client {
    pub fn connect(socket: &Path) -> Result<Client> {
        let stream = UnixStream::connect(socket).map_err(|e| {
            anyhow!(
                "the {APP_NAME} daemon isn't running ({e} at {}). Start it with \
                 `{APP_NAME} service install`, or run `{APP_NAME} daemon`.",
                socket.display()
            )
        })?;
        Ok(Client {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            secret: socket
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .and_then(Secret::read),
        })
    }

    /// The underlying socket, for shutting the connection down from
    /// another thread.
    pub fn socket(&self) -> Result<UnixStream> {
        Ok(self.writer.try_clone()?)
    }

    pub fn send(&mut self, req: &Request) -> Result<()> {
        let mut value = serde_json::to_value(req)?;
        let token = self
            .secret
            .as_ref()
            .zip(crate::auth::scope_for(req))
            .map(|(secret, scope)| secret.token(&scope));
        if let (Some(token), Some(fields)) = (token, value.as_object_mut()) {
            fields.insert("token".into(), token.into());
        }
        let mut line = serde_json::to_string(&value)?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .with_context(|| format!("writing to the {APP_NAME} daemon"))
    }

    /// Reads the next reply. A dropped connection is an error.
    pub fn reply<T: DeserializeOwned>(&mut self) -> Result<T> {
        let mut line = String::new();
        if self
            .reader
            .read_line(&mut line)
            .with_context(|| format!("reading from the {APP_NAME} daemon"))?
            == 0
        {
            bail!("the {APP_NAME} daemon closed the connection");
        }
        let reply: Reply = serde_json::from_str(&line).context("reading the daemon's reply")?;
        if !reply.ok {
            let why = reply.error.unwrap_or_else(|| "unknown error".into());
            return Err(Refused(why).into());
        }
        Ok(serde_json::from_value(reply.data)?)
    }

    pub fn call<T: DeserializeOwned>(&mut self, req: &Request) -> Result<T> {
        self.send(req)?;
        self.reply()
    }

    /// Blocks until the daemon closes the connection.
    pub fn wait_closed(&mut self) {
        let mut line = String::new();
        while matches!(self.reader.read_line(&mut line), Ok(n) if n > 0) {
            line.clear();
        }
    }
}

/// One request on a fresh connection.
pub fn call<T: DeserializeOwned>(socket: &Path, req: &Request) -> Result<T> {
    Client::connect(socket)?.call(req)
}

/// `Recv` or `Turn`, confirming the hand-off of whatever arrives.
pub fn recv(client: &mut Client, req: &Request) -> Result<Messages> {
    let got: Messages = client.call(req)?;
    if !got.messages.is_empty() {
        client.call::<serde_json::Value>(&Request::Confirm)?;
    }
    Ok(got)
}

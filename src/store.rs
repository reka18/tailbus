//! The bus's SQLite database: each local agent's queue, the outbox and sent
//! history, and receipts owed to other machines.
//!
//! The queue works like a Redis stream with one consumer group per agent.
//! A message handed to a session stays pending until it's acknowledged, and
//! messages pending with a session that has ended are handed out again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::proto::{Message, Receipt, SendState};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS agents (
    name       TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    app        TEXT,
    last_live  INTEGER
);
CREATE TABLE IF NOT EXISTS inbox (
    seq           INTEGER PRIMARY KEY AUTOINCREMENT,
    id            TEXT NOT NULL UNIQUE,
    agent         TEXT NOT NULL,
    sender        TEXT NOT NULL,
    recipient     TEXT NOT NULL,
    owner         TEXT NOT NULL,
    body          TEXT NOT NULL,
    reply_to      TEXT,
    expects_reply INTEGER NOT NULL,
    wakes         INTEGER NOT NULL DEFAULT 1,
    created_at    INTEGER NOT NULL,
    stored_at     INTEGER NOT NULL,
    delivered_at  INTEGER,
    session       TEXT,
    acked_at      INTEGER,
    attended      INTEGER NOT NULL DEFAULT 0,
    ext           TEXT
);
CREATE INDEX IF NOT EXISTS inbox_open ON inbox (agent, acked_at, seq);
CREATE INDEX IF NOT EXISTS inbox_reply ON inbox (reply_to);
CREATE TABLE IF NOT EXISTS sent (
    id            TEXT PRIMARY KEY,
    agent         TEXT NOT NULL,
    sender        TEXT NOT NULL,
    recipient     TEXT NOT NULL,
    body          TEXT NOT NULL,
    reply_to      TEXT,
    expects_reply INTEGER NOT NULL,
    created_at    INTEGER NOT NULL,
    state         TEXT NOT NULL,
    error         TEXT,
    attempts      INTEGER NOT NULL DEFAULT 0,
    next_try      INTEGER NOT NULL DEFAULT 0,
    updated_at    INTEGER NOT NULL,
    attended      INTEGER NOT NULL DEFAULT 0,
    ext           TEXT
);
CREATE INDEX IF NOT EXISTS sent_due ON sent (state, next_try);
CREATE INDEX IF NOT EXISTS sent_agent ON sent (agent, created_at);
CREATE TABLE IF NOT EXISTS receipts (
    seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    machine  TEXT NOT NULL,
    id       TEXT NOT NULL,
    state    TEXT NOT NULL,
    at       INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_try INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS formerly (
    name TEXT PRIMARY KEY,
    now  TEXT NOT NULL,
    at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS approvals (
    id          TEXT PRIMARY KEY,
    agent       TEXT NOT NULL,
    request     TEXT NOT NULL,
    teammate    TEXT NOT NULL,
    asked       TEXT NOT NULL,
    action      TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    code        TEXT NOT NULL DEFAULT '',
    allowed     INTEGER,
    answered_by TEXT,
    answered_at INTEGER
);
CREATE INDEX IF NOT EXISTS approvals_request ON approvals (request);
";

pub struct Store {
    db: Connection,
}

/// A message in a local agent's queue.
#[derive(Debug, Clone)]
pub struct Incoming {
    pub msg: Message,
    /// Who owns the sending machine: a Tailscale login, or a local bus's
    /// `owner`.
    pub owner: String,
    pub delivered_at: Option<i64>,
    /// The session it was last handed to.
    pub session: Option<String>,
    pub acked_at: Option<i64>,
    /// Whether it may wake an idle session: it's a request, or it answers
    /// one of the recipient's requests. Anything else waits for the
    /// session's next turn.
    pub wakes: bool,
    /// When its sender cancelled it, if it's a request they did.
    pub cancelled_at: Option<i64>,
}

/// A message a local agent sent.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub msg: Message,
    pub state: SendState,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AgentRow {
    pub name: String,
    pub app: Option<String>,
    pub last_live: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Stored {
    New,
    Duplicate,
    UnknownAgent,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Acked {
    /// Newly acknowledged; the sender gets a receipt.
    Now {
        sender: String,
    },
    Already,
    NotFound,
}

pub struct Due<T> {
    pub item: T,
    pub attempts: u32,
}

/// A receipt waiting to go to `machine`.
pub struct OwedReceipt {
    pub seq: i64,
    pub machine: String,
    pub receipt: Receipt,
}

/// A message in a thread, from whichever side this machine saw it.
pub enum ThreadEntry {
    In(Incoming),
    Out(Outgoing),
}

impl ThreadEntry {
    pub fn msg(&self) -> &Message {
        match self {
            ThreadEntry::In(m) => &m.msg,
            ThreadEntry::Out(m) => &m.msg,
        }
    }
}

// Columns added later go at the end of each list, so earlier indexes hold.
const INCOMING: &str = "id, sender, recipient, body, reply_to, expects_reply, created_at, \
                        owner, delivered_at, session, acked_at, wakes, attended, ext, \
                        cancelled_at";
const OUTGOING: &str = "id, sender, recipient, body, reply_to, expects_reply, created_at, \
                        state, error, attended, ext";

/// A message from a row, with its `attended` and `ext` columns at `extra`
/// and the one after.
fn message(r: &Row, extra: usize) -> rusqlite::Result<Message> {
    let ext: Option<String> = r.get(extra + 1)?;
    Ok(Message {
        id: r.get(0)?,
        from: r.get(1)?,
        to: r.get(2)?,
        body: r.get(3)?,
        reply_to: r.get(4)?,
        expects_reply: r.get(5)?,
        created_at: r.get(6)?,
        attended: r.get(extra)?,
        ext: ext.and_then(|e| serde_json::from_str(&e).ok()),
    })
}

fn ext_column(msg: &Message) -> Option<String> {
    msg.ext.as_ref().and_then(|e| serde_json::to_string(e).ok())
}

fn incoming(r: &Row) -> rusqlite::Result<Incoming> {
    Ok(Incoming {
        msg: message(r, 12)?,
        owner: r.get(7)?,
        delivered_at: r.get(8)?,
        session: r.get(9)?,
        acked_at: r.get(10)?,
        wakes: r.get(11)?,
        cancelled_at: r.get(14)?,
    })
}

fn outgoing(r: &Row) -> rusqlite::Result<Outgoing> {
    Ok(Outgoing {
        msg: message(r, 9)?,
        state: SendState::parse(&r.get::<_, String>(7)?),
        error: r.get(8)?,
    })
}

/// The machine part of `name@machine`.
pub fn machine_part(addr: &str) -> &str {
    addr.rsplit_once('@').map_or("", |(_, m)| m)
}

/// The name part of `name@machine`.
/// `addr` with its name part replaced by `name`.
fn readdressed(addr: &str, name: &str) -> String {
    match addr.find('@') {
        Some(i) => format!("{name}{}", &addr[i..]),
        None => name.to_string(),
    }
}

pub fn name_part(addr: &str) -> &str {
    addr.split_once('@').map_or(addr, |(n, _)| n)
}

/// Why a message is stale when its recipient's machine gave up on it.
pub const GAVE_UP: &str = "the recipient's machine gave up waiting for it to be answered";

/// Why a message is stale when no session of its agent took it within
/// `hours`.
pub fn never_taken(hours: u32) -> String {
    let unit = if hours == 1 { "hour" } else { "hours" };
    format!("never delivered: no session took it within {hours} {unit}")
}

/// Why a request is stale when a session of its agent took it but no reply
/// came within `hours` of its sending.
pub fn not_answered(hours: u32) -> String {
    let unit = if hours == 1 { "hour" } else { "hours" };
    format!("{NOT_ANSWERED} no reply within {hours} {unit}")
}

/// How `not_answered` starts, so a waiting call can tell it apart.
pub const NOT_ANSWERED: &str = "not answered:";

/// Whether a message expires when no session takes it in time: a request,
/// or a notice. Responses, progress notes, asks, answers and cancels keep
/// flowing to a sender that may still be waiting on them.
pub fn expires_untaken(msg: &Message) -> bool {
    matches!(msg.kind(), "request" | "notice")
}

/// SQLite's `auto_vacuum = INCREMENTAL`.
const INCREMENTAL: i64 = 2;
/// The most a WAL file keeps once it's emptied, in bytes.
const WAL_LIMIT: i64 = 1 << 20;

impl Store {
    /// Opens the database, creating it readable by this user only.
    pub fn open(path: &Path) -> Result<Store> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("creating {}", path.display()))?;
        let db = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Store::init(db)
    }

    #[cfg(test)]
    pub fn memory() -> Store {
        Store::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn init(db: Connection) -> Result<Store> {
        // Pages that pruning frees go back to the system, a few at a time.
        // A database from before this takes it on with one VACUUM, which
        // only this daemon could be holding up.
        let vacuum: i64 = db.pragma_query_value(None, "auto_vacuum", |r| r.get(0))?;
        if vacuum != INCREMENTAL {
            db.pragma_update(None, "auto_vacuum", INCREMENTAL)?;
            let _ = db.execute_batch("VACUUM");
        }
        db.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        // The WAL is cut back to this when it's emptied, so it can't stay large.
        db.pragma_update(None, "journal_size_limit", WAL_LIMIT)?;
        // FULL, so an acknowledged store survives a crash or power loss.
        db.pragma_update(None, "synchronous", "FULL")?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(SCHEMA)?;
        // Columns added after 0.1.0. Queues from then are all requests, so
        // their messages wake.
        for (table, column, kind) in [
            ("inbox", "wakes", "INTEGER NOT NULL DEFAULT 1"),
            ("inbox", "attended", "INTEGER NOT NULL DEFAULT 0"),
            ("sent", "attended", "INTEGER NOT NULL DEFAULT 0"),
            ("inbox", "ext", "TEXT"),
            ("sent", "ext", "TEXT"),
            ("inbox", "stale_at", "INTEGER"),
            ("agents", "session", "TEXT"),
            ("inbox", "cancelled_at", "INTEGER"),
            ("receipts", "undelivered_hours", "INTEGER"),
            ("receipts", "unanswered_hours", "INTEGER"),
        ] {
            let has = db
                .prepare(&format!(
                    "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}'"
                ))?
                .exists([])?;
            if !has {
                db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
            }
        }
        Ok(Store { db })
    }

    // Agents.

    /// Subscribes `name`. Returns whether it's new.
    pub fn add_agent(&self, name: &str, now: i64) -> Result<bool> {
        self.reclaim(name)?;
        let n = self.db.execute(
            "INSERT OR IGNORE INTO agents (name, created_at) VALUES (?1, ?2)",
            params![name, now],
        )?;
        Ok(n == 1)
    }

    /// Removes an agent. Its waiting messages go stale at once, and each
    /// one's ID and sender come back, so they can be told. None if there's
    /// no such agent. Its other rows go by the usual retention.
    pub fn remove_agent(&self, name: &str, now: i64) -> Result<Option<Vec<(String, String)>>> {
        if !self.has_agent(name)? {
            return Ok(None);
        }
        let mut stmt = self.db.prepare(
            "SELECT id, sender FROM inbox
             WHERE agent = ?1 AND acked_at IS NULL AND stale_at IS NULL",
        )?;
        let waiting = stmt
            .query_map([name], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        self.db.execute(
            "UPDATE inbox SET stale_at = ?2, acked_at = ?2
             WHERE agent = ?1 AND acked_at IS NULL AND stale_at IS NULL",
            params![name, now],
        )?;
        self.db
            .execute("DELETE FROM agents WHERE name = ?1", [name])?;
        Ok(Some(waiting))
    }

    pub fn has_agent(&self, name: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT 1 FROM agents WHERE name = ?1", [name], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Records that `name` is in use now, subscribing it if needed.
    pub fn agent_live(&self, name: &str, app: Option<&str>, now: i64) -> Result<()> {
        self.agent_held(name, app, None, now)
    }

    /// Records that a session holds `name` now, subscribing it if needed,
    /// and which session, when that's known.
    pub fn agent_held(
        &self,
        name: &str,
        app: Option<&str>,
        session: Option<&str>,
        now: i64,
    ) -> Result<()> {
        self.reclaim(name)?;
        self.db.execute(
            "INSERT INTO agents (name, created_at, app, last_live, session)
             VALUES (?1, ?2, ?3, ?2, ?4)
             ON CONFLICT (name) DO UPDATE
             SET app = coalesce(excluded.app, app), last_live = excluded.last_live,
                 session = coalesce(excluded.session, session)",
            params![name, now, app, session],
        )?;
        Ok(())
    }

    /// A name an agent moved away from is free again once it's used.
    fn reclaim(&self, name: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM formerly WHERE name = ?1", [name])?;
        Ok(())
    }

    /// The other names a session held before `name`.
    pub fn names_of_session(&self, session: &str, name: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .db
            .prepare("SELECT name FROM agents WHERE session = ?1 AND name != ?2 ORDER BY name")?;
        let rows = stmt.query_map([session, name], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What the agent once called `name` is called now, if it moved.
    pub fn now_called(&self, name: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT now FROM formerly WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Moves agent `from` to the name `to`, subscribing `to` if needed. Its
    /// queue, its history and the requests it's awaiting answers to go with
    /// it, readdressed, and `from` is no longer an agent here. Messages that
    /// still come for `from`, such as replies, go to `to` until the name is
    /// used again or the retention passes. Returns how many messages were
    /// waiting, or None if there's no agent `from`.
    pub fn move_agent(&mut self, from: &str, to: &str, now: i64) -> Result<Option<usize>> {
        let tx = self.db.transaction()?;
        let has = tx
            .query_row("SELECT 1 FROM agents WHERE name = ?1", [from], |_| Ok(()))
            .optional()?
            .is_some();
        if !has {
            return Ok(None);
        }
        let waiting: i64 = tx.query_row(
            "SELECT count(*) FROM inbox WHERE agent = ?1 AND acked_at IS NULL",
            [from],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO agents (name, created_at, app, last_live, session)
             SELECT ?2, created_at, app, last_live, session FROM agents WHERE name = ?1",
            params![from, to],
        )?;
        tx.execute(
            "UPDATE approvals SET agent = ?2 WHERE agent = ?1",
            params![from, to],
        )?;
        // An address keeps its machine and takes the new name.
        tx.execute(
            "UPDATE inbox SET agent = ?2, recipient = CASE
                 WHEN instr(recipient, '@') > 0 THEN ?2 || substr(recipient, instr(recipient, '@'))
                 ELSE ?2 END
             WHERE agent = ?1",
            params![from, to],
        )?;
        tx.execute(
            "UPDATE sent SET agent = ?2, sender = CASE
                 WHEN instr(sender, '@') > 0 THEN ?2 || substr(sender, instr(sender, '@'))
                 ELSE ?2 END
             WHERE agent = ?1",
            params![from, to],
        )?;
        tx.execute("DELETE FROM agents WHERE name = ?1", [from])?;
        // Older names follow, and a name moved back to is its own again.
        tx.execute(
            "UPDATE formerly SET now = ?2 WHERE now = ?1",
            params![from, to],
        )?;
        tx.execute("DELETE FROM formerly WHERE name = ?1", [to])?;
        tx.execute(
            "INSERT OR REPLACE INTO formerly (name, now, at) VALUES (?1, ?2, ?3)",
            params![from, to, now],
        )?;
        tx.commit()?;
        Ok(Some(waiting as usize))
    }

    /// Keeps a new approval, pending.
    pub fn add_approval(&self, a: &crate::proto::Approval) -> Result<()> {
        self.db.execute(
            "INSERT INTO approvals (id, agent, request, teammate, asked, action, created_at, code)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                a.id,
                a.agent,
                a.request,
                a.teammate,
                a.asked,
                a.action,
                a.created_at,
                a.code
            ],
        )?;
        Ok(())
    }

    /// An approval kept here, and its answer once there is one: true for
    /// Allow.
    pub fn approval(
        &self,
        id: &str,
        machine: &str,
    ) -> Result<Option<(crate::proto::Approval, Option<bool>)>> {
        self.approvals_where("id = ?1", id, machine)
            .map(|mut v| v.pop())
    }

    /// The newest approval for teammate's request `request`.
    pub fn approval_for(
        &self,
        request: &str,
        machine: &str,
    ) -> Result<Option<(crate::proto::Approval, Option<bool>)>> {
        self.approvals_where("request = ?1", request, machine)
            .map(|mut v| v.pop())
    }

    /// The approvals kept here that nobody has answered, oldest first.
    pub fn pending_approvals(&self, machine: &str) -> Result<Vec<crate::proto::Approval>> {
        Ok(self
            .approvals_where("allowed IS NULL AND ?1 = ?1", "", machine)?
            .into_iter()
            .map(|(a, _)| a)
            .collect())
    }

    fn approvals_where(
        &self,
        clause: &str,
        arg: &str,
        machine: &str,
    ) -> Result<Vec<(crate::proto::Approval, Option<bool>)>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT id, agent, request, teammate, asked, action, created_at, allowed, code
             FROM approvals WHERE {clause} ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([arg], |r| {
            Ok((
                crate::proto::Approval {
                    id: r.get(0)?,
                    machine: machine.to_string(),
                    agent: r.get(1)?,
                    request: r.get(2)?,
                    teammate: r.get(3)?,
                    asked: r.get(4)?,
                    action: r.get(5)?,
                    created_at: r.get(6)?,
                    code: r.get(8)?,
                },
                r.get::<_, Option<bool>>(7)?,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records the owner's answer, if nobody answered first: true when this
    /// one counts.
    pub fn answer_approval(&self, id: &str, allow: bool, by: &str, now: i64) -> Result<bool> {
        let n = self.db.execute(
            "UPDATE approvals SET allowed = ?2, answered_by = ?3, answered_at = ?4
             WHERE id = ?1 AND allowed IS NULL",
            params![id, allow, by, now],
        )?;
        Ok(n == 1)
    }

    /// Whether the owner allowed `agent` to act on teammate `login`'s
    /// request `request`: all three must match, so an Allow can't be
    /// carried to another agent or a reused ID from someone else.
    pub fn approved(&self, agent: &str, request: &str, login: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare(
                "SELECT 1 FROM approvals
                 WHERE agent = ?1 AND request = ?2 AND teammate = ?3 AND allowed = 1",
            )?
            .exists(params![agent, request, login])?)
    }

    pub fn agents(&self) -> Result<Vec<AgentRow>> {
        let mut stmt = self
            .db
            .prepare("SELECT name, app, last_live FROM agents ORDER BY name")?;
        let rows = stmt.query_map([], |r| {
            Ok(AgentRow {
                name: r.get(0)?,
                app: r.get(1)?,
                last_live: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // The queue.

    /// Appends a message to `agent`'s queue. A message seen before is
    /// left as it is.
    pub fn store_incoming(&self, msg: &Message, owner: &str, now: i64) -> Result<Stored> {
        let mut agent = name_part(&msg.to).to_string();
        let mut recipient = msg.to.clone();
        if !self.has_agent(&agent)? {
            // Its agent may have moved to another name.
            let current = match self.now_called(&agent)? {
                Some(current) if self.has_agent(&current)? => current,
                _ => return Ok(Stored::UnknownAgent),
            };
            recipient = readdressed(&msg.to, &current);
            agent = current;
        }
        // The recipient's own messages are in this machine's sent history,
        // so whether a reply answers one of its requests is known here.
        // A cancel wakes too: the session may be at work on the request.
        let wakes = msg.expects_reply
            || msg.cancel().is_some()
            || match &msg.reply_to {
                Some(r) => self
                    .db
                    .prepare("SELECT 1 FROM sent WHERE id = ?1 AND agent = ?2 AND expects_reply")?
                    .exists(params![r, agent])?,
                None => false,
            };
        let n = self.db.execute(
            "INSERT OR IGNORE INTO inbox
             (id, agent, sender, recipient, owner, body, reply_to, expects_reply, wakes,
              created_at, stored_at, attended, ext)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                msg.id,
                agent,
                msg.from,
                recipient,
                owner,
                msg.body,
                msg.reply_to,
                msg.expects_reply,
                wakes,
                msg.created_at,
                now,
                msg.attended,
                ext_column(msg)
            ],
        )?;
        Ok(if n == 1 {
            Stored::New
        } else {
            Stored::Duplicate
        })
    }

    /// The messages `session` may take from `agent`'s queue, oldest first:
    /// ones never handed out, and ones pending with a session that isn't
    /// in `live`.
    pub fn takeable(
        &self,
        agent: &str,
        session: &str,
        live: &HashSet<String>,
        max: usize,
    ) -> Result<Vec<Incoming>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {INCOMING} FROM inbox WHERE agent = ?1 AND acked_at IS NULL ORDER BY seq"
        ))?;
        let mut out = Vec::new();
        for row in stmt.query_map([agent], incoming)? {
            let row = row?;
            let free = match &row.session {
                None => true,
                Some(s) => s != session && !live.contains(s),
            };
            if free {
                out.push(row);
                if out.len() == max {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Records that `session` took these messages. Returns the ones handed
    /// out for the first time, whose senders get a receipt.
    pub fn mark_delivered(
        &mut self,
        ids: &[String],
        session: &str,
        now: i64,
    ) -> Result<Vec<Message>> {
        let tx = self.db.transaction()?;
        let mut first = Vec::new();
        for id in ids {
            let row = tx
                .query_row(
                    &format!("SELECT {INCOMING} FROM inbox WHERE id = ?1 AND acked_at IS NULL"),
                    [id],
                    incoming,
                )
                .optional()?;
            let Some(row) = row else { continue };
            tx.execute(
                "UPDATE inbox SET delivered_at = coalesce(delivered_at, ?2), session = ?3
                 WHERE id = ?1",
                params![id, now, session],
            )?;
            if row.delivered_at.is_none() {
                first.push(row.msg);
            }
        }
        tx.commit()?;
        Ok(first)
    }

    /// The answer `agent` got to its message `id`, if it has one. A
    /// progress note or an ask on it isn't one.
    pub fn reply_for(&self, agent: &str, id: &str) -> Result<Option<Incoming>> {
        Ok(self
            .replies(agent, id)?
            .into_iter()
            .find(|m| !m.msg.is_update()))
    }

    /// The latest progress note `agent` got on its message `id`.
    pub fn latest_progress(&self, agent: &str, id: &str) -> Result<Option<Incoming>> {
        Ok(self
            .replies(agent, id)?
            .into_iter()
            .rev()
            .find(|m| m.msg.is_progress()))
    }

    /// Everything `agent` got that answers or updates its message `id`,
    /// oldest first.
    fn replies(&self, agent: &str, id: &str) -> Result<Vec<Incoming>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {INCOMING} FROM inbox WHERE agent = ?1 AND reply_to = ?2 ORDER BY seq"
        ))?;
        let rows = stmt.query_map([agent, id], incoming)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn incoming(&self, id: &str) -> Result<Option<Incoming>> {
        Ok(self
            .db
            .query_row(
                &format!("SELECT {INCOMING} FROM inbox WHERE id = ?1"),
                [id],
                incoming,
            )
            .optional()?)
    }

    /// `agent`'s messages that aren't acknowledged yet.
    pub fn open_incoming(&self, agent: &str) -> Result<Vec<Incoming>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {INCOMING} FROM inbox WHERE agent = ?1 AND acked_at IS NULL ORDER BY seq"
        ))?;
        let rows = stmt.query_map([agent], incoming)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn ack(&self, agent: &str, id: &str, now: i64) -> Result<Acked> {
        let row: Option<(String, Option<i64>)> = self
            .db
            .query_row(
                "SELECT sender, acked_at FROM inbox WHERE id = ?1 AND agent = ?2",
                params![id, agent],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Ok(Acked::NotFound),
            Some((_, Some(_))) => Ok(Acked::Already),
            Some((sender, None)) => {
                self.db.execute(
                    "UPDATE inbox SET acked_at = ?2, delivered_at = coalesce(delivered_at, ?2)
                     WHERE id = ?1",
                    params![id, now],
                )?;
                Ok(Acked::Now { sender })
            }
        }
    }

    /// Marks request `id` cancelled by its sender, and so handled.
    pub fn cancel_incoming(&self, id: &str, now: i64) -> Result<()> {
        self.db.execute(
            "UPDATE inbox SET cancelled_at = ?2, acked_at = coalesce(acked_at, ?2),
                 delivered_at = coalesce(delivered_at, ?2)
             WHERE id = ?1",
            params![id, now],
        )?;
        Ok(())
    }

    /// Marks handled the messages handed to `agent` that ask for nothing
    /// back, once the turn they arrived in is over. Returns each one's ID
    /// and sender, for receipts.
    pub fn ack_responses(&self, agent: &str, now: i64) -> Result<Vec<(String, String)>> {
        let mut stmt = self.db.prepare(
            "SELECT id, sender FROM inbox
             WHERE agent = ?1 AND acked_at IS NULL AND delivered_at IS NOT NULL
               AND NOT expects_reply",
        )?;
        let rows = stmt
            .query_map([agent], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        for (id, _) in &rows {
            self.db.execute(
                "UPDATE inbox SET acked_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
        }
        Ok(rows)
    }

    // The outbox and sent history.

    pub fn record_sent(&self, msg: &Message, state: SendState, now: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO sent
             (id, agent, sender, recipient, body, reply_to, expects_reply, created_at, state,
              updated_at, attended, ext)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                msg.id,
                name_part(&msg.from),
                msg.from,
                msg.to,
                msg.body,
                msg.reply_to,
                msg.expects_reply,
                msg.created_at,
                state.as_str(),
                now,
                msg.attended,
                ext_column(msg)
            ],
        )?;
        Ok(())
    }

    /// Replaces a queued message's text and extras, as when its attachments
    /// can't go.
    pub fn rewrite_sent(&self, msg: &Message, now: i64) -> Result<()> {
        self.db.execute(
            "UPDATE sent SET body = ?2, ext = ?3, next_try = ?4, updated_at = ?4 WHERE id = ?1",
            params![msg.id, msg.body, ext_column(msg), now],
        )?;
        Ok(())
    }

    /// The hashes of attachments messages here still need: open ones, and
    /// ones still on their way out.
    pub fn attachments_in_use(&self) -> Result<HashSet<String>> {
        let mut used = HashSet::new();
        for query in [
            "SELECT ext FROM inbox WHERE acked_at IS NULL AND ext IS NOT NULL",
            "SELECT ext FROM sent WHERE state = 'queued' AND ext IS NOT NULL",
        ] {
            let mut stmt = self.db.prepare(query)?;
            for ext in stmt.query_map([], |r| r.get::<_, String>(0))? {
                if let Ok(ext) = serde_json::from_str::<crate::proto::Extras>(&ext?) {
                    used.extend(ext.attachments.into_iter().map(|a| a.sha256));
                }
            }
        }
        Ok(used)
    }

    pub fn outgoing(&self, id: &str) -> Result<Option<Outgoing>> {
        Ok(self
            .db
            .query_row(
                &format!("SELECT {OUTGOING} FROM sent WHERE id = ?1"),
                [id],
                outgoing,
            )
            .optional()?)
    }

    /// Queued messages whose next try is due, oldest first.
    pub fn due_sends(&self, now: i64, limit: usize) -> Result<Vec<Due<Message>>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {OUTGOING}, attempts FROM sent
             WHERE state = 'queued' AND next_try <= ?1 ORDER BY created_at LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![now, limit as i64], |r| {
            Ok(Due {
                item: message(r, 9)?,
                attempts: r.get(11)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_send_state(
        &self,
        id: &str,
        state: SendState,
        error: Option<&str>,
        now: i64,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE sent SET state = ?2, error = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, state.as_str(), error, now],
        )?;
        Ok(())
    }

    pub fn retry_send(&self, id: &str, next_try: i64, error: &str) -> Result<()> {
        self.db.execute(
            "UPDATE sent SET attempts = attempts + 1, next_try = ?2, error = ?3 WHERE id = ?1",
            params![id, next_try, error],
        )?;
        Ok(())
    }

    /// Makes everything waiting for `machine` due now, for when it comes
    /// back online.
    pub fn retry_machine_now(&self, machine: &str) -> Result<usize> {
        let pattern = format!("%@{machine}");
        let a = self.db.execute(
            "UPDATE sent SET next_try = 0 WHERE state = 'queued' AND next_try > 0 AND recipient LIKE ?1",
            [&pattern],
        )?;
        let b = self.db.execute(
            "UPDATE receipts SET next_try = 0 WHERE next_try > 0 AND machine = ?1",
            [machine],
        )?;
        Ok(a + b)
    }

    /// When the next queued message or receipt is due, if any.
    pub fn next_due(&self) -> Result<Option<i64>> {
        Ok(self.db.query_row(
            "SELECT min(t) FROM (
                SELECT min(next_try) AS t FROM sent WHERE state = 'queued'
                UNION ALL SELECT min(next_try) FROM receipts)",
            [],
            |r| r.get(0),
        )?)
    }

    /// What `agent` is still owed: messages queued here, messages that
    /// expect a reply and haven't had one, and failures since `since`. A
    /// cancel whose request is closed (answered, handled, cancelled or
    /// expired) owes nothing more, whether or not its recipient ever
    /// confirms it: an agent that never comes back never will.
    pub fn open_outgoing(&self, agent: &str, since: i64) -> Result<Vec<Outgoing>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {OUTGOING} FROM sent WHERE agent = ?1 AND (
                state = 'queued'
                OR (expects_reply AND state IN ('stored', 'delivered')
                    AND NOT (json_extract(ext, '$.cancel') IS NOT NULL
                        AND EXISTS (SELECT 1 FROM sent r WHERE r.id = sent.reply_to
                            AND r.state IN ('acknowledged', 'failed', 'stale'))))
                OR (state IN ('failed', 'stale') AND updated_at >= ?2))
             ORDER BY created_at"
        ))?;
        let rows = stmt.query_map(params![agent, since], outgoing)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Applies a receipt from `machine`, if it's for a message sent there
    /// and moves it forward.
    pub fn apply_receipt(&self, machine: &str, receipt: &Receipt, now: i64) -> Result<bool> {
        let Some(sent) = self.outgoing(&receipt.id)? else {
            return Ok(false);
        };
        if machine_part(&sent.msg.to) != machine
            || sent.state == SendState::Failed
            || sent.state >= receipt.state
            || sent.state == SendState::Stale
            || !matches!(
                receipt.state,
                SendState::Delivered | SendState::Acknowledged | SendState::Stale
            )
        {
            return Ok(false);
        }
        // A recipient giving up can't undo an answer.
        if receipt.state == SendState::Stale && sent.state == SendState::Acknowledged {
            return Ok(false);
        }
        let why = (receipt.state == SendState::Stale).then(|| {
            match (receipt.undelivered_hours, receipt.unanswered_hours) {
                (Some(hours), _) => never_taken(hours),
                (None, Some(hours)) => not_answered(hours),
                (None, None) => GAVE_UP.to_string(),
            }
        });
        self.set_send_state(&receipt.id, receipt.state, why.as_deref(), now)?;
        Ok(true)
    }

    /// Makes stale the messages here that nobody acknowledged or answered,
    /// stored before `before`. They leave every queue, as if acknowledged,
    /// and evaporate later. Returns each one's ID and sender, so they can be
    /// told.
    pub fn expire_incoming(&self, before: i64, now: i64) -> Result<Vec<(String, String)>> {
        let mut stmt = self.db.prepare(
            "SELECT id, sender FROM inbox
             WHERE acked_at IS NULL AND stale_at IS NULL AND stored_at < ?1",
        )?;
        let gone = stmt
            .query_map([before], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        self.db.execute(
            "UPDATE inbox SET stale_at = ?2, acked_at = ?2
             WHERE acked_at IS NULL AND stale_at IS NULL AND stored_at < ?1",
            params![before, now],
        )?;
        Ok(gone)
    }

    /// Moves message `id`'s sending and storing back to `at`, here and in
    /// the sent history, as if it had waited since.
    #[cfg(test)]
    pub fn backdate(&self, id: &str, at: i64) {
        self.db
            .execute(
                "UPDATE inbox SET created_at = ?2, stored_at = ?2 WHERE id = ?1",
                params![id, at],
            )
            .unwrap();
        self.db
            .execute(
                "UPDATE sent SET created_at = ?2 WHERE id = ?1",
                params![id, at],
            )
            .unwrap();
    }

    /// Makes stale what has waited here too long, for `agent` or for every
    /// agent, sent or stored before `before`: requests and notices no
    /// session has taken, and requests a session took but nobody answered
    /// whose session no longer holds them (it isn't one of the `held`
    /// agent and session pairs). Spares those in `keep` (being handed over
    /// right now). They leave the queue as if acknowledged, and evaporate
    /// later. Returns them, so the requests' senders can be told; a taken
    /// one has its `delivered_at`.
    pub fn expire_overdue(
        &self,
        agent: Option<&str>,
        before: i64,
        held: &HashSet<(String, String)>,
        keep: &HashSet<String>,
        now: i64,
    ) -> Result<Vec<Incoming>> {
        // The older of when it was sent and when it got here: a sender's
        // clock running ahead can't keep a message longer.
        let mut stmt = self.db.prepare(&format!(
            "SELECT {INCOMING}, agent FROM inbox
             WHERE (?1 IS NULL OR agent = ?1) AND acked_at IS NULL AND stale_at IS NULL
               AND min(created_at, stored_at) < ?2
             ORDER BY seq"
        ))?;
        let gone = stmt
            .query_map(params![agent, before], |r| {
                Ok((incoming(r)?, r.get::<_, String>(15)?))
            })?
            .collect::<rusqlite::Result<Vec<(Incoming, String)>>>()?
            .into_iter()
            .filter(|(m, agent)| {
                let overdue = match (&m.delivered_at, &m.session) {
                    (None, _) => expires_untaken(&m.msg),
                    // A delivered notice is done once its turn ends, and
                    // anything else on a request still has someone waiting.
                    (Some(_), session) => {
                        m.msg.kind() == "request"
                            && !session
                                .as_ref()
                                .is_some_and(|s| held.contains(&(agent.clone(), s.clone())))
                    }
                };
                overdue && !keep.contains(&m.msg.id)
            })
            .map(|(m, _)| m)
            .collect::<Vec<_>>();
        for m in &gone {
            self.db.execute(
                "UPDATE inbox SET stale_at = ?2, acked_at = ?2
                 WHERE id = ?1 AND acked_at IS NULL AND stale_at IS NULL",
                params![m.msg.id, now],
            )?;
        }
        Ok(gone)
    }

    /// Whether request `id`, here for one of this machine's agents, expired
    /// with nobody answering it, so its sender has been told not to wait.
    pub fn expired_request(&self, id: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT stale_at IS NOT NULL AND cancelled_at IS NULL FROM inbox WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// Makes stale the requests still in this machine's outbox, sent before
    /// `before`: their recipient's bus would expire them on arrival, so
    /// they stop being retried and their senders hear now. Returns how many.
    pub fn expire_unsent_requests(&self, before: i64, why: &str, now: i64) -> Result<usize> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {OUTGOING} FROM sent
             WHERE state = 'queued' AND expects_reply AND created_at < ?1"
        ))?;
        let ids = stmt
            .query_map([before], outgoing)?
            .collect::<rusqlite::Result<Vec<Outgoing>>>()?
            .into_iter()
            .filter(|o| o.msg.kind() == "request")
            .map(|o| o.msg.id)
            .collect::<Vec<_>>();
        for id in &ids {
            self.db.execute(
                "UPDATE sent SET state = 'stale', error = ?2, updated_at = ?3
                 WHERE id = ?1 AND state = 'queued'",
                params![id, why, now],
            )?;
        }
        Ok(ids.len())
    }

    /// Makes stale the messages from here that never reached their machine,
    /// sent before `undelivered`, and those that reached it but were never
    /// answered, sent before `unanswered`. Whoever's waiting on one hears.
    /// Returns how many.
    pub fn expire_outgoing(&self, undelivered: i64, unanswered: i64, now: i64) -> Result<usize> {
        let days = |ms: i64| (now - ms) / 86_400_000;
        let mut n = self.db.execute(
            "UPDATE sent SET state = 'stale', error = ?2, updated_at = ?3
             WHERE state = 'queued' AND created_at < ?1",
            params![
                undelivered,
                format!("it couldn't be delivered in {} days", days(undelivered)),
                now
            ],
        )?;
        n += self.db.execute(
            "UPDATE sent SET state = 'stale', error = ?2, updated_at = ?3
             WHERE state IN ('stored', 'delivered') AND created_at < ?1",
            params![
                unanswered,
                format!("it went unanswered for {} days", days(unanswered)),
                now
            ],
        )?;
        Ok(n)
    }

    // Receipts owed to other machines.

    pub fn queue_receipt(&self, machine: &str, receipt: &Receipt) -> Result<()> {
        self.db.execute(
            "INSERT INTO receipts (machine, id, state, at, undelivered_hours, unanswered_hours)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                machine,
                receipt.id,
                receipt.state.as_str(),
                receipt.at,
                receipt.undelivered_hours,
                receipt.unanswered_hours
            ],
        )?;
        Ok(())
    }

    pub fn due_receipts(&self, now: i64, limit: usize) -> Result<Vec<Due<OwedReceipt>>> {
        let mut stmt = self.db.prepare(
            "SELECT seq, machine, id, state, at, attempts, undelivered_hours, unanswered_hours
             FROM receipts
             WHERE next_try <= ?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![now, limit as i64], |r| {
            Ok(Due {
                item: OwedReceipt {
                    seq: r.get(0)?,
                    machine: r.get(1)?,
                    receipt: Receipt {
                        id: r.get(2)?,
                        state: SendState::parse(&r.get::<_, String>(3)?),
                        at: r.get(4)?,
                        undelivered_hours: r.get(6)?,
                        unanswered_hours: r.get(7)?,
                    },
                },
                attempts: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn drop_receipt(&self, seq: i64) -> Result<()> {
        self.db
            .execute("DELETE FROM receipts WHERE seq = ?1", [seq])?;
        Ok(())
    }

    pub fn retry_receipt(&self, seq: i64, next_try: i64) -> Result<()> {
        self.db.execute(
            "UPDATE receipts SET attempts = attempts + 1, next_try = ?2 WHERE seq = ?1",
            params![seq, next_try],
        )?;
        Ok(())
    }

    // Threads, housekeeping.

    /// Every message this machine has seen in the thread containing `id`,
    /// oldest first.
    pub fn thread(&self, id: &str) -> Result<Vec<ThreadEntry>> {
        let mut parent: HashMap<String, Option<String>> = HashMap::new();
        for table in ["inbox", "sent"] {
            let mut stmt = self
                .db
                .prepare(&format!("SELECT id, reply_to FROM {table}"))?;
            for row in stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
                let (id, reply_to): (String, Option<String>) = row?;
                parent.insert(id, reply_to);
            }
        }
        if !parent.contains_key(id) {
            return Ok(Vec::new());
        }
        let mut root = id.to_string();
        let mut seen = HashSet::new();
        while let Some(Some(up)) = parent.get(&root) {
            if !parent.contains_key(up) || !seen.insert(root.clone()) {
                break;
            }
            root = up.clone();
        }
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for (child, up) in &parent {
            if let Some(up) = up {
                children
                    .entry(up.as_str())
                    .or_default()
                    .push(child.as_str());
            }
        }
        let mut members = HashSet::new();
        let mut todo = VecDeque::from([root.as_str()]);
        while let Some(next) = todo.pop_front() {
            if members.insert(next.to_string()) {
                todo.extend(children.get(next).into_iter().flatten());
            }
        }
        let mut out = Vec::new();
        for id in members {
            if let Some(m) = self.incoming(&id)? {
                out.push(ThreadEntry::In(m));
            } else if let Some(m) = self.outgoing(&id)? {
                out.push(ThreadEntry::Out(m));
            }
        }
        out.sort_by(|a, b| {
            (a.msg().created_at, &a.msg().id).cmp(&(b.msg().created_at, &b.msg().id))
        });
        Ok(out)
    }

    /// Deletes acknowledged and failed messages, stuck receipts and moved
    /// agents' old names from before `before`, and stale messages that went
    /// stale before `stale_before`. Messages that aren't acknowledged are
    /// kept however old, until they go stale.
    pub fn prune(&self, before: i64, stale_before: i64) -> Result<usize> {
        let mut n = self.db.execute(
            "DELETE FROM inbox WHERE acked_at IS NOT NULL AND acked_at < ?1",
            [before],
        )?;
        n += self.db.execute(
            "DELETE FROM inbox WHERE stale_at IS NOT NULL AND stale_at < ?1",
            [stale_before],
        )?;
        n += self.db.execute(
            "DELETE FROM sent WHERE state IN ('acknowledged', 'failed') AND updated_at < ?1",
            [before],
        )?;
        n += self.db.execute(
            "DELETE FROM sent WHERE state = 'stale' AND updated_at < ?1",
            [stale_before],
        )?;
        n += self
            .db
            .execute("DELETE FROM receipts WHERE at < ?1", [before])?;
        // An approval goes with its request, so a reused request ID can't
        // find an old Allow.
        n += self.db.execute(
            "DELETE FROM approvals WHERE request NOT IN (SELECT id FROM inbox)",
            [],
        )?;
        // A moved agent's old name stops leading to it once nothing could
        // still be answering it.
        n += self
            .db
            .execute("DELETE FROM formerly WHERE at < ?1", [before])?;
        if n > 0 {
            // It frees a page each step, so it's stepped to the end.
            let mut vacuum = self.db.prepare("PRAGMA incremental_vacuum")?;
            let mut steps = vacuum.query([])?;
            while steps.next()?.is_some() {}
        }
        // Folds the WAL into the database and empties it, unless a reader
        // is in the way, and then it's next time.
        let _ = self
            .db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        Ok(n)
    }

    /// Unacknowledged messages per local agent, and queued outgoing ones.
    pub fn counts(&self) -> Result<(HashMap<String, usize>, usize)> {
        let mut stmt = self
            .db
            .prepare("SELECT agent, count(*) FROM inbox WHERE acked_at IS NULL GROUP BY agent")?;
        let open = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))?
            .collect::<rusqlite::Result<_>>()?;
        let queued: i64 = self.db.query_row(
            "SELECT count(*) FROM sent WHERE state = 'queued'",
            [],
            |r| r.get(0),
        )?;
        Ok((open, queued as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, from: &str, to: &str, reply_to: Option<&str>) -> Message {
        Message {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            body: format!("body of {id}"),
            reply_to: reply_to.map(Into::into),
            expects_reply: false,
            created_at: 1000,
            attended: false,
            ext: None,
        }
    }

    fn ids(rows: &[Incoming]) -> Vec<&str> {
        rows.iter().map(|r| r.msg.id.as_str()).collect()
    }

    #[test]
    fn queues_need_a_subscribed_agent_and_drop_duplicates() {
        let s = Store::memory();
        let m = msg("a", "x@there", "sim@here", None);
        assert_eq!(s.store_incoming(&m, "o", 1).unwrap(), Stored::UnknownAgent);
        assert!(s.add_agent("sim", 1).unwrap());
        assert!(!s.add_agent("sim", 2).unwrap());
        assert_eq!(s.store_incoming(&m, "o", 1).unwrap(), Stored::New);
        assert_eq!(s.store_incoming(&m, "o", 2).unwrap(), Stored::Duplicate);
        assert_eq!(s.open_incoming("sim").unwrap().len(), 1);
    }

    #[test]
    fn pending_messages_go_back_out_when_their_session_ends() {
        let mut s = Store::memory();
        s.add_agent("sim", 1).unwrap();
        for id in ["a", "b", "c"] {
            s.store_incoming(&msg(id, "x@there", "sim@here", None), "o", 1)
                .unwrap();
        }
        let mut live = HashSet::from(["s1".to_string()]);
        let got = s.takeable("sim", "s1", &live, 2).unwrap();
        assert_eq!(ids(&got), ["a", "b"]);
        let first = s
            .mark_delivered(&["a".into(), "b".into()], "s1", 5)
            .unwrap();
        assert_eq!(first.len(), 2);

        // The same session doesn't get them twice; another live one doesn't
        // get them at all.
        assert_eq!(ids(&s.takeable("sim", "s1", &live, 10).unwrap()), ["c"]);
        live.insert("s2".into());
        assert_eq!(ids(&s.takeable("sim", "s2", &live, 10).unwrap()), ["c"]);

        // Once s1 is gone, its pending messages are free again, but they
        // were delivered already, so no second receipt.
        live.remove("s1");
        assert_eq!(
            ids(&s.takeable("sim", "s2", &live, 10).unwrap()),
            ["a", "b", "c"]
        );
        let first = s
            .mark_delivered(&["a".into(), "c".into()], "s2", 6)
            .unwrap();
        assert_eq!(
            first.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["c"]
        );

        assert_eq!(
            s.ack("sim", "a", 7).unwrap(),
            Acked::Now {
                sender: "x@there".into()
            }
        );
        assert_eq!(s.ack("sim", "a", 8).unwrap(), Acked::Already);
        assert_eq!(s.ack("other", "b", 8).unwrap(), Acked::NotFound);
        assert_eq!(ids(&s.takeable("sim", "s3", &live, 10).unwrap()), ["b"]);
    }

    #[test]
    fn sends_retry_and_receipts_only_move_forward() {
        let s = Store::memory();
        let m = msg("a", "api@here", "sim@there", None);
        s.record_sent(&m, SendState::Queued, 1).unwrap();
        assert_eq!(s.due_sends(1, 10).unwrap().len(), 1);
        s.retry_send("a", 500, "timed out").unwrap();
        assert!(s.due_sends(100, 10).unwrap().is_empty());
        assert_eq!(s.next_due().unwrap(), Some(500));
        let due = s.due_sends(500, 10).unwrap();
        assert_eq!(due[0].attempts, 1);
        s.retry_machine_now("there").unwrap();
        assert_eq!(s.next_due().unwrap(), Some(0));

        s.set_send_state("a", SendState::Stored, None, 2).unwrap();
        let delivered = Receipt {
            id: "a".into(),
            state: SendState::Delivered,
            at: 3,
            undelivered_hours: None,
            unanswered_hours: None,
        };
        // Only the recipient's machine can send a receipt.
        assert!(!s.apply_receipt("elsewhere", &delivered, 3).unwrap());
        assert!(s.apply_receipt("there", &delivered, 3).unwrap());
        assert!(!s.apply_receipt("there", &delivered, 3).unwrap());
        let acked = Receipt {
            state: SendState::Acknowledged,
            ..delivered.clone()
        };
        assert!(s.apply_receipt("there", &acked, 4).unwrap());
        assert!(!s.apply_receipt("there", &delivered, 5).unwrap());
        assert_eq!(
            s.outgoing("a").unwrap().unwrap().state,
            SendState::Acknowledged
        );
    }

    #[test]
    fn a_cancel_owes_nothing_once_its_request_is_closed() {
        let s = Store::memory();
        let mut request = msg("r", "api@here", "gone@there", None);
        request.expects_reply = true;
        s.record_sent(&request, SendState::Stored, 1).unwrap();
        let mut cancel = msg("c", "api@here", "gone@there", Some("r"));
        cancel.expects_reply = true;
        cancel.ext = Some(Box::new(crate::proto::Extras {
            cancel: Some("r".into()),
            ..crate::proto::Extras::default()
        }));
        s.record_sent(&cancel, SendState::Stored, 2).unwrap();
        let ids = |s: &Store| -> Vec<String> {
            s.open_outgoing("api", 0)
                .unwrap()
                .into_iter()
                .map(|o| o.msg.id)
                .collect()
        };
        // While the request is open, so is its cancel.
        assert_eq!(ids(&s), ["r", "c"]);
        // The recipient's bus marks the request handled when it takes the
        // cancel; the cancel itself is never answered.
        s.set_send_state("r", SendState::Acknowledged, None, 3)
            .unwrap();
        assert_eq!(ids(&s), Vec::<String>::new());
        // An ordinary reply-expecting message to the same request stays.
        let mut follow = msg("f", "api@here", "gone@there", Some("r"));
        follow.expects_reply = true;
        s.record_sent(&follow, SendState::Stored, 4).unwrap();
        assert_eq!(ids(&s), ["f"]);
    }

    #[test]
    fn open_outgoing_lists_what_is_still_owed() {
        let s = Store::memory();
        let mut asks = msg("a", "api@here", "sim@there", None);
        asks.expects_reply = true;
        s.record_sent(&asks, SendState::Stored, 1).unwrap();
        s.record_sent(
            &msg("b", "api@here", "sim@there", None),
            SendState::Stored,
            1,
        )
        .unwrap();
        s.record_sent(
            &msg("c", "api@here", "sim@there", None),
            SendState::Queued,
            1,
        )
        .unwrap();
        let open = s.open_outgoing("api", 0).unwrap();
        let ids: Vec<_> = open.iter().map(|o| o.msg.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        s.set_send_state("a", SendState::Acknowledged, None, 2)
            .unwrap();
        assert_eq!(s.open_outgoing("api", 0).unwrap().len(), 1);
    }

    #[test]
    fn threads_follow_replies_both_ways() {
        let s = Store::memory();
        s.add_agent("api", 1).unwrap();
        let mut a = msg("a", "api@here", "sim@there", None);
        let mut b = msg("b", "sim@there", "api@here", Some("a"));
        let mut c = msg("c", "api@here", "sim@there", Some("b"));
        let mut d = msg("d", "api@here", "sim@there", None);
        for (m, t) in [(&mut a, 1), (&mut b, 2), (&mut c, 3), (&mut d, 4)] {
            m.created_at = t;
        }
        s.record_sent(&a, SendState::Stored, 1).unwrap();
        s.store_incoming(&b, "o", 2).unwrap();
        s.record_sent(&c, SendState::Stored, 3).unwrap();
        s.record_sent(&d, SendState::Stored, 4).unwrap();
        let thread: Vec<_> = s
            .thread("b")
            .unwrap()
            .iter()
            .map(|e| e.msg().id.clone())
            .collect();
        assert_eq!(thread, ["a", "b", "c"]);
        assert!(s.thread("zzz").unwrap().is_empty());
    }

    #[test]
    fn only_requests_and_answers_to_requests_wake() {
        let s = Store::memory();
        s.add_agent("api", 1).unwrap();
        let mut ask = msg("q", "api@here", "sim@there", None);
        ask.expects_reply = true;
        s.record_sent(&ask, SendState::Stored, 1).unwrap();
        s.record_sent(
            &msg("n", "api@here", "sim@there", None),
            SendState::Stored,
            1,
        )
        .unwrap();
        // An answer to api's request wakes it; a reply to its notice doesn't.
        for m in [
            msg("a", "sim@there", "api@here", Some("q")),
            msg("b", "sim@there", "api@here", Some("n")),
        ] {
            s.store_incoming(&m, "o", 2).unwrap();
        }
        // A new request wakes it; a new notice doesn't.
        let mut req = msg("c", "sim@there", "api@here", None);
        req.expects_reply = true;
        s.store_incoming(&req, "o", 2).unwrap();
        s.store_incoming(&msg("d", "sim@there", "api@here", None), "o", 2)
            .unwrap();
        let wakes: Vec<_> = s
            .open_incoming("api")
            .unwrap()
            .into_iter()
            .map(|m| (m.msg.id, m.wakes))
            .collect();
        assert_eq!(
            wakes,
            [
                ("a".to_string(), true),
                ("b".to_string(), false),
                ("c".to_string(), true),
                ("d".to_string(), false)
            ]
        );
    }

    #[test]
    fn responses_are_handled_once_delivered() {
        let mut s = Store::memory();
        s.add_agent("api", 1).unwrap();
        let mut req = msg("a", "sim@there", "api@here", None);
        req.expects_reply = true;
        s.store_incoming(&req, "o", 1).unwrap();
        for m in [
            msg("b", "sim@there", "api@here", Some("x")),
            msg("c", "sim@there", "api@here", Some("y")),
        ] {
            s.store_incoming(&m, "o", 1).unwrap();
        }
        s.mark_delivered(&["a".into(), "b".into()], "s1", 2)
            .unwrap();
        // The request waits for an answer; the response not yet handed out
        // waits too.
        assert_eq!(
            s.ack_responses("api", 3).unwrap(),
            [("b".to_string(), "sim@there".to_string())]
        );
        assert_eq!(ids(&s.open_incoming("api").unwrap()), ["a", "c"]);
    }

    #[test]
    fn older_databases_gain_the_new_columns() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE inbox (
                seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
                agent TEXT NOT NULL, sender TEXT NOT NULL, recipient TEXT NOT NULL,
                owner TEXT NOT NULL, body TEXT NOT NULL, reply_to TEXT,
                expects_reply INTEGER NOT NULL, created_at INTEGER NOT NULL,
                stored_at INTEGER NOT NULL, delivered_at INTEGER, session TEXT,
                acked_at INTEGER);
             CREATE TABLE sent (
                id TEXT PRIMARY KEY, agent TEXT NOT NULL, sender TEXT NOT NULL,
                recipient TEXT NOT NULL, body TEXT NOT NULL, reply_to TEXT,
                expects_reply INTEGER NOT NULL, created_at INTEGER NOT NULL,
                state TEXT NOT NULL, error TEXT, attempts INTEGER NOT NULL DEFAULT 0,
                next_try INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL);
             INSERT INTO inbox (id, agent, sender, recipient, owner, body, expects_reply,
                                created_at, stored_at)
             VALUES ('a', 'api', 'x@t', 'api@h', 'o', 'hi', 0, 1, 1);
             INSERT INTO sent (id, agent, sender, recipient, body, expects_reply, created_at,
                               state, updated_at)
             VALUES ('b', 'api', 'api@h', 'x@t', 'hi', 0, 1, 'queued', 1);",
        )
        .unwrap();
        let s = Store::init(db).unwrap();
        let old = &s.open_incoming("api").unwrap()[0];
        assert!(old.wakes && !old.msg.attended);
        let due = s.due_sends(10, 10).unwrap();
        assert_eq!(due[0].item.id, "b");
        assert!(!due[0].item.attended);
    }

    #[test]
    fn keeps_attended_and_extras_both_ways() {
        let s = Store::memory();
        s.add_agent("sim", 1).unwrap();
        let mut m = msg("a", "x@t", "sim@h", None);
        m.attended = true;
        m.ext = Some(Box::new(crate::proto::Extras {
            progress: true,
            ..Default::default()
        }));
        s.store_incoming(&m, "o", 1).unwrap();
        assert_eq!(s.open_incoming("sim").unwrap()[0].msg, m);
        s.record_sent(&m, SendState::Queued, 1).unwrap();
        assert_eq!(s.outgoing("a").unwrap().unwrap().msg, m);
        assert_eq!(s.due_sends(10, 10).unwrap()[0].item, m);
    }

    #[test]
    fn a_database_gives_back_what_pruning_frees() {
        let dir = std::env::temp_dir().join(format!("tb-db-{}", &crate::util::new_id()[14..]));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bus.db");
        // One from before, which never gave anything back.
        let old = Connection::open(&path).unwrap();
        old.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (1);")
            .unwrap();
        drop(old);
        let s = Store::open(&path).unwrap();
        let mode: i64 =
            s.db.pragma_query_value(None, "auto_vacuum", |r| r.get(0))
                .unwrap();
        assert_eq!(mode, INCREMENTAL);
        s.add_agent("sim", 1).unwrap();
        let body = "x".repeat(4000);
        for n in 0..200 {
            let mut m = msg(&format!("m{n}"), "x@t", "sim@h", None);
            m.body = body.clone();
            s.store_incoming(&m, "o", 1).unwrap();
            s.ack("sim", &format!("m{n}"), 10).unwrap();
        }
        assert_eq!(s.prune(11, 0).unwrap(), 200);
        let free: i64 =
            s.db.pragma_query_value(None, "freelist_count", |r| r.get(0))
                .unwrap();
        assert_eq!(free, 0, "freed pages went back");
        let wal = std::fs::metadata(dir.join("bus.db-wal")).map_or(0, |m| m.len());
        assert_eq!(wal, 0, "the WAL was emptied");
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unanswered_messages_expire_and_say_who_sent_them() {
        let s = Store::memory();
        s.add_agent("sim", 1).unwrap();
        for (id, at) in [("old", 10), ("new", 100), ("done", 10)] {
            s.store_incoming(&msg(id, "x@t", "sim@h", None), "o", at)
                .unwrap();
        }
        s.ack("sim", "done", 20).unwrap();
        let gone = s.expire_incoming(50, 60).unwrap();
        assert_eq!(gone, [("old".to_string(), "x@t".to_string())]);
        assert_eq!(ids(&s.open_incoming("sim").unwrap()), ["new"]);
        assert!(s.expire_incoming(50, 70).unwrap().is_empty(), "stale once");
        // Kept while it's newly stale, then it evaporates.
        assert_eq!(s.prune(0, 60).unwrap(), 0);
        assert_eq!(s.prune(0, 61).unwrap(), 1);
    }

    #[test]
    fn sent_messages_expire_undelivered_or_unanswered() {
        let s = Store::memory();
        let at = |id: &str, created: i64| Message {
            created_at: created,
            ..msg(id, "me@here", "you@there", None)
        };
        for (id, created, state) in [
            ("queued", 10, SendState::Queued),
            ("stored", 10, SendState::Stored),
            ("answered", 10, SendState::Acknowledged),
            ("recent", 100, SendState::Queued),
        ] {
            s.record_sent(&at(id, created), state, created).unwrap();
        }
        let state = |id| s.outgoing(id).unwrap().unwrap().state;
        assert_eq!(s.expire_outgoing(50, 5, 200).unwrap(), 1);
        assert_eq!(state("queued"), SendState::Stale);
        assert_eq!(state("stored"), SendState::Stored, "it has longer");
        assert_eq!(state("recent"), SendState::Queued);
        assert_eq!(s.expire_outgoing(50, 50, 200).unwrap(), 1);
        assert_eq!(state("stored"), SendState::Stale);
        assert_eq!(state("answered"), SendState::Acknowledged);
        let why = s.outgoing("queued").unwrap().unwrap().error.unwrap();
        assert!(why.contains("delivered"), "{why}");
        // Stale evaporates on its own clock, finished ones on theirs.
        assert_eq!(s.prune(0, 201).unwrap(), 2);
        assert!(s.outgoing("queued").unwrap().is_none());
        assert!(s.outgoing("answered").unwrap().is_some());
    }

    #[test]
    fn a_recipient_that_gave_up_fails_the_message_unless_it_was_answered() {
        let s = Store::memory();
        let to_there = |id| msg(id, "me@here", "you@there", None);
        s.record_sent(&to_there("a"), SendState::Stored, 1).unwrap();
        s.record_sent(&to_there("b"), SendState::Acknowledged, 1)
            .unwrap();
        let stale = |id: &str| Receipt {
            id: id.into(),
            state: SendState::Stale,
            at: 5,
            undelivered_hours: None,
            unanswered_hours: None,
        };
        assert!(!s.apply_receipt("elsewhere", &stale("a"), 5).unwrap());
        assert!(s.apply_receipt("there", &stale("a"), 5).unwrap());
        let a = s.outgoing("a").unwrap().unwrap();
        assert_eq!(a.state, SendState::Stale);
        assert_eq!(a.error.as_deref(), Some(GAVE_UP));
        // Nothing moves a stale message on, and it can't undo an answer.
        let delivered = Receipt {
            state: SendState::Delivered,
            ..stale("a")
        };
        assert!(!s.apply_receipt("there", &delivered, 6).unwrap());
        assert!(!s.apply_receipt("there", &stale("b"), 5).unwrap());
        assert_eq!(
            s.outgoing("b").unwrap().unwrap().state,
            SendState::Acknowledged
        );
    }

    #[test]
    fn untaken_requests_and_notices_expire_and_the_rest_flow() {
        let mut s = Store::memory();
        s.add_agent("sim", 1).unwrap();
        let at = |id: &str, reply_to: Option<&str>, expects: bool, t: i64| Message {
            expects_reply: expects,
            created_at: t,
            ..msg(id, "api@box", "sim@here", reply_to)
        };
        let keep = HashSet::new();
        let held: HashSet<(String, String)> = [("sim".to_string(), "s1".to_string())].into();
        for m in [
            at("old-req", None, true, 10),
            at("old-notice", None, false, 10),
            at("old-reply", Some("x"), false, 10),
            at("new-req", None, true, 90),
            at("taken", None, true, 10),
            at("reserved", None, true, 10),
        ] {
            s.store_incoming(&m, "o", m.created_at).unwrap();
        }
        s.mark_delivered(&["taken".into()], "s1", 20).unwrap();
        let keep_reserved: HashSet<String> = ["reserved".to_string()].into();
        let gone = s
            .expire_overdue(Some("sim"), 50, &held, &keep_reserved, 60)
            .unwrap();
        assert_eq!(ids(&gone), ["old-req", "old-notice"]);
        // Gone from the queue, and only once.
        assert_eq!(
            ids(&s.open_incoming("sim").unwrap()),
            ["old-reply", "new-req", "taken", "reserved"]
        );
        assert!(s.expire_overdue(None, 50, &held, &keep, 60).unwrap().len() == 1);
        // Another agent's call leaves this one's queue alone.
        s.store_incoming(&at("later", None, true, 10), "o", 10)
            .unwrap();
        assert!(
            s.expire_overdue(Some("api"), 50, &held, &keep, 60)
                .unwrap()
                .is_empty()
        );
        // A sender's clock running ahead doesn't keep it: it got here early.
        s.store_incoming(&at("ahead", None, true, 1_000), "o", 10)
            .unwrap();
        let gone = s.expire_overdue(None, 50, &held, &keep, 60).unwrap();
        assert_eq!(ids(&gone), ["later", "ahead"]);
        assert!(!s.expired_request("taken").unwrap());
        assert!(s.expired_request("ahead").unwrap());
    }

    #[test]
    fn taken_requests_expire_unanswered_once_no_live_session_holds_them() {
        let mut s = Store::memory();
        s.add_agent("sim", 1).unwrap();
        let at = |id: &str, expects: bool, t: i64| Message {
            expects_reply: expects,
            created_at: t,
            ..msg(id, "api@box", "sim@here", None)
        };
        for m in [
            at("held", true, 10),
            at("ended", true, 10),
            at("fresh", true, 90),
            at("notice", false, 10),
            at("answered", true, 10),
        ] {
            s.store_incoming(&m, "o", m.created_at).unwrap();
        }
        s.mark_delivered(&["held".into()], "s-live", 20).unwrap();
        s.mark_delivered(
            &[
                "ended".into(),
                "fresh".into(),
                "notice".into(),
                "answered".into(),
            ],
            "s-gone",
            20,
        )
        .unwrap();
        s.ack("sim", "answered", 30).unwrap();
        // The live session is held under another agent's name: that's no
        // hold on sim's request.
        let other: HashSet<(String, String)> = [("api".to_string(), "s-live".to_string())].into();
        let held: HashSet<(String, String)> = [("sim".to_string(), "s-live".to_string())].into();
        let keep = HashSet::new();
        let gone = s.expire_overdue(Some("sim"), 50, &held, &keep, 60).unwrap();
        assert_eq!(ids(&gone), ["ended"]);
        assert!(gone[0].delivered_at.is_some());
        assert!(s.expired_request("ended").unwrap());
        assert!(!s.expired_request("answered").unwrap());
        // Once its session ends, the held one goes too; the fresh one, the
        // delivered notice and the answered one stay.
        let gone = s.expire_overdue(None, 50, &other, &keep, 60).unwrap();
        assert_eq!(ids(&gone), ["held"]);
        assert_eq!(ids(&s.open_incoming("sim").unwrap()), ["fresh", "notice"]);
    }

    #[test]
    fn requests_that_never_left_expire_with_the_reason_and_a_receipt_says_it() {
        let s = Store::memory();
        let at = |id: &str, expects: bool, t: i64| Message {
            expects_reply: expects,
            created_at: t,
            ..msg(id, "api@here", "sim@there", None)
        };
        s.record_sent(&at("old", true, 10), SendState::Queued, 10)
            .unwrap();
        s.record_sent(&at("notice", false, 10), SendState::Queued, 10)
            .unwrap();
        s.record_sent(&at("new", true, 90), SendState::Queued, 90)
            .unwrap();
        s.record_sent(&at("stored", true, 10), SendState::Stored, 10)
            .unwrap();
        let why = never_taken(24);
        assert_eq!(s.expire_unsent_requests(50, &why, 60).unwrap(), 1);
        let old = s.outgoing("old").unwrap().unwrap();
        assert_eq!(old.state, SendState::Stale);
        assert_eq!(
            old.error.as_deref(),
            Some("never delivered: no session took it within 24 hours")
        );
        for id in ["notice", "new"] {
            assert_eq!(s.outgoing(id).unwrap().unwrap().state, SendState::Queued);
        }
        // The recipient's bus says why it expired, and the sender words it.
        let receipt = Receipt {
            id: "stored".into(),
            state: SendState::Stale,
            at: 70,
            undelivered_hours: Some(1),
            unanswered_hours: None,
        };
        assert!(s.apply_receipt("there", &receipt, 70).unwrap());
        assert_eq!(
            s.outgoing("stored").unwrap().unwrap().error.as_deref(),
            Some("never delivered: no session took it within 1 hour")
        );
        // Owed receipts keep it through a restart's queue.
        s.queue_receipt("there", &receipt).unwrap();
        let owed = s.due_receipts(i64::MAX, 10).unwrap();
        assert_eq!(owed[0].item.receipt, receipt);
        // It travels only when set, and a receipt without it still reads.
        let plain: Receipt = serde_json::from_str(r#"{"id":"a","state":"stale","at":1}"#).unwrap();
        assert_eq!(plain.undelivered_hours, None);
        assert_eq!(plain.unanswered_hours, None);
        let plain = serde_json::to_string(&plain).unwrap();
        assert!(!plain.contains("undelivered") && !plain.contains("unanswered"));
    }

    #[test]
    fn a_receipt_says_a_taken_request_went_unanswered() {
        let s = Store::memory();
        let sent = msg("taken", "api@here", "sim@there", None);
        s.record_sent(&sent, SendState::Delivered, 10).unwrap();
        let receipt = Receipt {
            id: "taken".into(),
            state: SendState::Stale,
            at: 70,
            undelivered_hours: None,
            unanswered_hours: Some(24),
        };
        // It keeps its reason through a restart's queue of owed receipts.
        s.queue_receipt("there", &receipt).unwrap();
        let owed = s.due_receipts(i64::MAX, 10).unwrap();
        assert_eq!(owed[0].item.receipt, receipt);
        assert!(s.apply_receipt("there", &receipt, 70).unwrap());
        let out = s.outgoing("taken").unwrap().unwrap();
        assert_eq!(out.state, SendState::Stale);
        assert_eq!(
            out.error.as_deref(),
            Some("not answered: no reply within 24 hours")
        );
        assert!(not_answered(1).ends_with("within 1 hour"));
    }

    #[test]
    fn prunes_only_finished_messages() {
        let s = Store::memory();
        s.add_agent("sim", 1).unwrap();
        s.store_incoming(&msg("a", "x@t", "sim@h", None), "o", 1)
            .unwrap();
        s.store_incoming(&msg("b", "x@t", "sim@h", None), "o", 1)
            .unwrap();
        s.ack("sim", "a", 10).unwrap();
        assert_eq!(s.prune(5, 0).unwrap(), 0);
        assert_eq!(s.prune(11, 0).unwrap(), 1);
        assert_eq!(s.open_incoming("sim").unwrap().len(), 1);
    }
}

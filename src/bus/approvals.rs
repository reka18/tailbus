//! Team approvals: a session asking its owner to let it act on a
//! teammate's request.
//!
//! There's one record for each, kept in the store of the bus on the
//! session's machine, so a restart doesn't forget it. Only a person's
//! answer counts, and the first one closes the rest:
//!
//! - a click on the dialog on one of the owner's Macs, through the same
//!   asks as permission alerts;
//! - `tailbus approve <id>` or `tailbus reject <id>` at a terminal on any of
//!   the owner's machines, which needs a TTY and the approval's short code
//!   typed in, and reaches the machine holding it.
//!
//! Each of the owner's live Claude Code sessions (not door sessions) gets a
//! notice that an approval is waiting and how to answer it, with none of
//! the teammate's text. A session can't answer it. On Linux, `notify-send`
//! points at the CLI too, when it's there.
//!
//! Answers count only from the owner's own machines: the same Tailscale
//! owner, never a teammate's or one `allow` names. Any process running as
//! the owner can sign as the owner, so the code and the TTY are a person's
//! step, not a lock (#70).

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::{Bus, Draft, lock};
use crate::config::APP_NAME;
use crate::local::TeamApproval;
use crate::network::Whois;
use crate::proto::{Approval, ApprovalAnswer, ApprovalClose, Message};
use crate::util::{new_id, now_ms};

/// The first words of an approval's notice to a session, before its ID.
const NOTICE: &str = "Team approval ";

/// What a surface says about an approval, for the owner to judge.
pub fn describe(a: &Approval) -> String {
    format!(
        "{} asked {}@{}:\n\n{}\n\n{} would: {}",
        a.teammate, a.agent, a.machine, a.asked, a.agent, a.action
    )
}

/// A short code for a person to type: six letters and digits, without the
/// ones easy to misread.
fn new_code() -> String {
    const CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let id = new_id();
    id.bytes()
        .rev()
        .take(6)
        .map(|b| CHARS[b as usize % CHARS.len()] as char)
        .collect()
}

impl Bus {
    /// Whether a machine is one of this owner's own: the same Tailscale
    /// owner, which is a person's. `allow` doesn't count.
    pub fn same_owner(&self, who: &Whois) -> Result<bool> {
        let me = self.me()?;
        Ok(!me.owner.is_empty() && who.owner == me.owner && who.owner != crate::ask::TAGGED)
    }

    /// Asks `agent`'s owner whether it may act on teammate's request
    /// `request`, doing `action`, and waits up to `wait` for the answer.
    /// Called again for the same request, it waits on the same approval.
    pub fn team_approve(
        &self,
        agent: &str,
        request: &str,
        action: &str,
        wait: Duration,
    ) -> Result<TeamApproval> {
        let me = self.me()?;
        // An answered one stands, even once a Reject has answered the
        // request.
        let found = self
            .db()
            .approval_for(request, &me.machine)?
            .filter(|(a, _)| a.agent == agent);
        match found {
            Some((_, Some(true))) => return Ok(TeamApproval::Approved),
            Some((_, Some(false))) => return Ok(TeamApproval::Rejected),
            _ => {}
        }
        if !self.team_requests(agent)?.iter().any(|r| r == request) {
            bail!("{request} isn't an open teammate's request to {agent}");
        }
        let id = match found {
            Some((a, _)) => a.id,
            None => {
                let m = self
                    .db()
                    .incoming(request)?
                    .context("the request is gone")?;
                let approval = Approval {
                    id: new_id(),
                    machine: me.machine.clone(),
                    agent: agent.to_string(),
                    request: request.to_string(),
                    teammate: m.msg.team().unwrap_or_default().to_string(),
                    asked: crate::alert::clean(&m.msg.body, 600),
                    action: crate::alert::clean(action, 400),
                    created_at: now_ms(),
                    code: new_code(),
                };
                self.db().add_approval(&approval)?;
                self.event(format!(
                    "{agent}: asks its owner to act on {request} (approval {})",
                    approval.id
                ));
                self.show_approval(&approval);
                approval.id
            }
        };
        let deadline = Instant::now() + wait;
        loop {
            let found = self.db().approval(&id, &me.machine)?;
            match found {
                Some((_, Some(true))) => return Ok(TeamApproval::Approved),
                Some((_, Some(false))) => return Ok(TeamApproval::Rejected),
                _ if Instant::now() >= deadline => return Ok(TeamApproval::Waiting { id }),
                _ => thread::sleep(Duration::from_millis(250)),
            }
        }
    }

    /// Puts a new approval on every surface: a dialog on the owner's Macs,
    /// a notice in each live session here, a notification on Linux, and the
    /// same on the owner's other machines.
    fn show_approval(&self, a: &Approval) {
        if self.cfg.alerts {
            let prompt = crate::ask::Prompt {
                title: format!("{APP_NAME}: a teammate asks {} to act", a.agent),
                text: format!(
                    "{}\n\nAllow lets {} do it now, with your usual permissions.",
                    describe(a),
                    a.agent
                ),
                buttons: vec!["Reject".into(), "Allow".into()],
            };
            match crate::ask::ask(self, prompt) {
                Ok((ask, 0)) => crate::ask::close(self, &ask),
                Ok((ask, _)) => {
                    lock(&self.live)
                        .approval_dialogs
                        .insert(a.id.clone(), ask.clone());
                    if let Some(bus) = self.arc() {
                        let id = a.id.clone();
                        thread::spawn(move || bus.watch_dialog(&id, &ask));
                    }
                }
                Err(e) => self.event(format!("couldn't show approval {}: {e:#}", a.id)),
            }
        }
        self.show_approval_here(a);
        self.tell_other_machines(a.clone(), "/v1/approvals/show");
    }

    /// Waits for a click on approval `id`'s dialog, until someone answers
    /// it some other way.
    pub(super) fn watch_dialog(&self, id: &str, ask: &str) {
        let machine = match self.me() {
            Ok(me) => me.machine,
            Err(_) => return,
        };
        loop {
            if let Some(answer) = crate::ask::answer(self, ask) {
                let by = format!("the dialog on {}", answer.machine);
                if let Err(e) = self.answer_approval(id, answer.choice == 1, &by) {
                    self.event(format!("approval {id}: {e:#}"));
                }
                return;
            }
            let found = self.db().approval(id, &machine);
            match found {
                Ok(Some((_, None))) => thread::sleep(Duration::from_millis(500)),
                _ => return,
            }
        }
    }

    /// Tells this machine's people about approval `a`, held by `a.machine`:
    /// a notice in each live Claude Code session that isn't a door, with
    /// none of the teammate's text and nothing to answer, and a desktop
    /// notification on Linux.
    pub fn show_approval_here(&self, a: &Approval) {
        let me = match self.me() {
            Ok(me) => me,
            Err(_) => return,
        };
        let sessions: Vec<String> = lock(&self.live)
            .holders
            .iter()
            .filter(|(_, h)| {
                h.app.as_deref() == Some(crate::team::ENFORCING_APP)
                    && !h.session.starts_with(crate::door::DOOR_SESSION)
            })
            .map(|(name, _)| name.clone())
            .collect();
        let now = now_ms();
        for agent in sessions {
            let notice = Message {
                id: new_id(),
                from: format!("{APP_NAME}@{}", a.machine),
                to: format!("{agent}@{}", me.machine),
                body: format!(
                    "{NOTICE}{} is waiting for your user: {}@{} asks to act on a teammate's \
                     request. Tell your user. Only they can answer it: Allow or Reject on the \
                     dialog on their Mac, or `{APP_NAME} approve {}` (or reject) typed at a \
                     terminal on any of their machines, with the code it shows. You can't \
                     answer it.",
                    a.id, a.agent, a.machine, a.id
                ),
                reply_to: None,
                expects_reply: false,
                created_at: now,
                pipe: None,
                attended: false,
                ext: None,
            };
            if let Err(e) = self.db().store_incoming(&notice, &me.owner, now) {
                self.event(format!(
                    "couldn't tell {agent} about approval {}: {e:#}",
                    a.id
                ));
            }
        }
        self.notify();
        if cfg!(not(target_os = "macos"))
            && self.cfg.alerts
            && let Some(notify) = crate::setup::find_program("notify-send")
        {
            let _ = std::process::Command::new(notify)
                .arg(format!("{APP_NAME}: a teammate asks {} to act", a.agent))
                .arg(format!(
                    "{}\n\nIn a terminal: {APP_NAME} approve {id}  or  {APP_NAME} reject {id}\n\
                     Code: {code}",
                    describe(a),
                    id = a.id,
                    code = a.code
                ))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }

    /// Takes approval `id`'s notices off this machine's sessions.
    pub fn close_approval_here(&self, id: &str) {
        let Ok(agents) = self.db().agents() else {
            return;
        };
        let now = now_ms();
        let prefix = format!("{NOTICE}{id} ");
        for agent in agents {
            let Ok(open) = self.db().open_incoming(&agent.name) else {
                continue;
            };
            for m in open {
                let ours = crate::store::name_part(&m.msg.from) == APP_NAME.to_string()
                    && m.msg.body.starts_with(&prefix);
                if ours {
                    let _ = self.db().ack(&agent.name, &m.msg.id, now);
                }
            }
        }
        self.notify();
    }

    /// A person's answer to approval `id`, held here. False when someone
    /// answered first. Reject answers the teammate that the owner declined,
    /// if their request is still open.
    pub fn answer_approval(&self, id: &str, allow: bool, by: &str) -> Result<bool> {
        let me = self.me()?;
        let Some((a, _)) = self.db().approval(id, &me.machine)? else {
            bail!("there's no approval {id} on {}", me.machine);
        };
        if !self.db().answer_approval(id, allow, by, now_ms())? {
            return Ok(false);
        }
        let word = if allow { "allowed" } else { "rejected" };
        self.event(format!(
            "approval {id}: {word} by {by}, for {} on {}",
            a.agent, a.request
        ));
        if let Some(ask) = lock(&self.live).approval_dialogs.remove(id) {
            crate::ask::close(self, &ask);
        }
        self.close_approval_here(id);
        self.tell_other_machines(ApprovalClose { id: id.to_string() }, "/v1/approvals/close");
        if !allow {
            // Only once the rest is closed: a refusal that can't go doesn't
            // leave the approval showing.
            let open = self.db().incoming(&a.request)?.filter(|m| {
                m.acked_at.is_none() && m.cancelled_at.is_none() && m.msg.team().is_some()
            });
            if let Some(m) = open {
                let sent = self.send_draft(
                    &a.agent,
                    &m.msg.from,
                    format!(
                        "{}'s owner declined this request, so {} won't act on it.",
                        a.agent, a.agent
                    ),
                    Draft {
                        reply_to: Some(a.request.clone()),
                        ..Draft::default()
                    },
                );
                if let Err(e) = sent {
                    self.event(format!("approval {id}: couldn't tell the teammate: {e:#}"));
                }
            }
        }
        Ok(true)
    }

    /// Sends `body` to `path` on each of the owner's other machines that's
    /// online, in the background.
    fn tell_other_machines<T: serde::Serialize + Send + Clone + 'static>(
        &self,
        body: T,
        path: &str,
    ) {
        let (Ok(me), Ok(status)) = (self.me(), self.status()) else {
            return;
        };
        let port = self.cfg.port;
        for peer in status
            .peers
            .iter()
            .filter(|p| p.online && !me.owner.is_empty() && p.owner == me.owner)
        {
            let Some(ip) = peer.ipv4 else { continue };
            let (body, path) = (body.clone(), path.to_string());
            thread::spawn(move || {
                let http = crate::net::http_agent(Duration::from_secs(3), Duration::from_secs(5));
                let _ = crate::net::post::<_, serde_json::Value>(&http, ip, port, &path, &body);
            });
        }
    }

    /// The pending approvals held here.
    pub fn approvals_here(&self) -> Result<Vec<Approval>> {
        let me = self.me()?;
        self.db().pending_approvals(&me.machine)
    }

    /// The owner's pending approvals, here and on their other machines.
    pub fn approvals(&self) -> Result<Vec<Approval>> {
        let mut all = self.approvals_here()?;
        let me = self.me()?;
        let status = self.status()?;
        let port = self.cfg.port;
        let asks: Vec<_> = status
            .peers
            .iter()
            .filter(|p| p.online && !me.owner.is_empty() && p.owner == me.owner)
            .filter_map(|p| p.ipv4)
            .map(|ip| {
                thread::spawn(move || {
                    let http =
                        crate::net::http_agent(Duration::from_secs(2), Duration::from_secs(4));
                    crate::net::get::<Vec<Approval>>(&http, ip, port, "/v1/approvals")
                })
            })
            .collect();
        for ask in asks {
            if let Ok(Ok(list)) = ask.join() {
                all.extend(list);
            }
        }
        all.sort_by_key(|a| a.created_at);
        Ok(all)
    }

    /// A person's answer to approval `id` from the CLI here, with the code
    /// they typed, sent to the machine holding it.
    pub fn answer_from_cli(&self, id: &str, allow: bool, code: &str) -> Result<String> {
        let me = self.me()?;
        let here = self.db().approval(id, &me.machine)?;
        let held = match here {
            Some((a, _)) => {
                check_code(&a, code)?;
                me.machine.clone()
            }
            None => self
                .approvals()?
                .into_iter()
                .find(|a| a.id == id)
                .map(|a| a.machine)
                .with_context(|| {
                    format!("there's no pending approval {id}; `{APP_NAME} approvals` lists them")
                })?,
        };
        let counted = if held == me.machine {
            self.answer_approval(id, allow, &format!("{APP_NAME} on {}", me.machine))?
        } else {
            self.answer_elsewhere(&held, id, allow, code)?
        };
        let word = if allow { "Allowed" } else { "Rejected" };
        Ok(if counted {
            format!("{word} approval {id}.")
        } else {
            format!("Approval {id} was already answered.")
        })
    }

    /// Sends a person's answer to the machine holding the approval.
    fn answer_elsewhere(&self, machine: &str, id: &str, allow: bool, code: &str) -> Result<bool> {
        let status = self.status()?;
        let ip = status
            .peers
            .iter()
            .find(|p| p.machine == machine)
            .and_then(|p| p.ipv4)
            .with_context(|| format!("{machine} isn't reachable"))?;
        let http = crate::net::http_agent(Duration::from_secs(3), Duration::from_secs(5));
        let reply: serde_json::Value = crate::net::post(
            &http,
            ip,
            self.cfg.port,
            "/v1/approvals/answer",
            &ApprovalAnswer {
                id: id.to_string(),
                allow,
                code: code.to_string(),
            },
        )?;
        Ok(reply["counted"].as_bool().unwrap_or(false))
    }

    /// A person's answer to approval `id` from the CLI on another machine:
    /// counted only from the owner's own, with the approval's code.
    pub fn answer_from(&self, who: &Whois, answer: &ApprovalAnswer) -> Result<bool, String> {
        if !self.same_owner(who).map_err(|e| format!("{e:#}"))? {
            return Err(format!(
                "{} ({}) isn't one of this owner's machines, so it can't answer approvals",
                who.machine, who.owner
            ));
        }
        let me = self.me().map_err(|e| format!("{e:#}"))?;
        let found = self
            .db()
            .approval(&answer.id, &me.machine)
            .map_err(|e| format!("{e:#}"))?;
        let Some((a, _)) = found else {
            return Err(format!(
                "there's no approval {} on {}",
                answer.id, me.machine
            ));
        };
        check_code(&a, &answer.code).map_err(|e| format!("{e:#}"))?;
        self.answer_approval(
            &answer.id,
            answer.allow,
            &format!("{APP_NAME} on {}", who.machine),
        )
        .map_err(|e| format!("{e:#}"))
    }
}

/// Whether `typed` is approval `a`'s code, ignoring case and spaces.
fn check_code(a: &Approval, typed: &str) -> Result<()> {
    let typed: String = typed
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_uppercase();
    if a.code.is_empty() || typed != a.code {
        bail!("that isn't approval {}'s code", a.id);
    }
    Ok(())
}

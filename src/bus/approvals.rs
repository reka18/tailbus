//! Team approvals: a session asking its owner to let it act on a
//! teammate's request.
//!
//! There's one record for each, kept in the store of the bus on the
//! session's machine, so a restart doesn't forget it. Every surface the
//! owner has shows it, and the first answer counts; the others close:
//!
//! - `tailbus approvals`, `tailbus approve <id>` and `tailbus reject <id>`,
//!   on any of the owner's machines, which reach the machine holding it;
//! - a dialog on each of the owner's Macs, through the same asks as
//!   permission alerts;
//! - an ask (kind "ask") in each live Claude Code session of the owner's,
//!   which the session shows as a carousel and answers with `ask_answer`.
//!   Only a turn the user is in counts, so a session can't answer for them;
//! - on Linux, a desktop notification pointing at `tailbus approve`, when
//!   `notify-send` is there.
//!
//! Answers count only from the owner's own machines: the same Tailscale
//! owner, never a teammate's or one `allow` names.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::{Bus, Draft, lock};
use crate::config::APP_NAME;
use crate::local::{Sent, TeamApproval};
use crate::network::Whois;
use crate::proto::{
    Approval, ApprovalAnswer, ApprovalClose, AskPermission, Extras, Message, RunAnswer, RunAsk,
};
use crate::store::name_part;
use crate::util::{new_id, now_ms};

/// What an approval's ask in a session names as its resource, before the
/// approval's ID and the machine holding it.
const MARK: &str = "tailbus-approval:";
/// How long a session's ask for an approval stays answerable.
const ASK_FOR_MS: i64 = 86_400_000;

/// What a surface says about an approval, for the owner to judge.
pub fn describe(a: &Approval) -> String {
    format!(
        "{} asked {}@{}:\n\n{}\n\n{} would: {}",
        a.teammate, a.agent, a.machine, a.asked, a.agent, a.action
    )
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
        if !self.serving_team(agent)?.iter().any(|r| r == request) {
            bail!("{request} isn't a teammate's request you're serving");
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
                    teammate: m.msg.team().unwrap_or("a teammate").to_string(),
                    asked: crate::alert::clean(&m.msg.body, 600),
                    action: crate::alert::clean(action, 400),
                    created_at: now_ms(),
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
    /// an ask in each live session here, a notification on Linux, and the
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

    /// Shows approval `a`, held by `a.machine`, on this machine: an ask in
    /// each live Claude Code session, and a notification on Linux.
    pub fn show_approval_here(&self, a: &Approval) {
        let me = match self.me() {
            Ok(me) => me,
            Err(_) => return,
        };
        let sessions: Vec<String> = lock(&self.live)
            .holders
            .iter()
            .filter(|(_, h)| h.app.as_deref() == Some(crate::team::ENFORCING_APP))
            .map(|(name, _)| name.clone())
            .collect();
        let now = now_ms();
        for agent in sessions {
            let ask = Message {
                id: new_id(),
                from: format!("{APP_NAME}@{}", a.machine),
                to: format!("{agent}@{}", me.machine),
                body: format!(
                    "Approval {}: {}\n\nShow this to your user and send their answer with \
                     ask_answer: once allows it, reject refuses it. Never answer it yourself.",
                    a.id,
                    describe(a)
                ),
                reply_to: None,
                expects_reply: true,
                created_at: now,
                pipe: None,
                attended: false,
                ext: Some(Box::new(Extras {
                    ask: Some(Box::new(RunAsk {
                        expires_at: now + ASK_FOR_MS,
                        permission: Some(AskPermission {
                            action: format!("let {} act on a teammate's request", a.agent),
                            access: None,
                            resource: Some(format!("{MARK}{}@{}", a.id, a.machine)),
                            command: Some(a.action.clone()),
                            offer: vec!["once".into(), "reject".into()],
                        }),
                        questions: Vec::new(),
                    })),
                    ..Extras::default()
                })),
            };
            if let Err(e) = self.db().store_incoming(&ask, &me.owner, now) {
                self.event(format!("couldn't show approval {} to {agent}: {e:#}", a.id));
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
                    "{}\n\n{APP_NAME} approve {id}  or  {APP_NAME} reject {id}",
                    describe(a),
                    id = a.id
                ))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }

    /// Takes approval `id` off this machine's sessions: their asks for it
    /// are handled.
    pub fn close_approval_here(&self, id: &str) {
        let Ok(agents) = self.db().agents() else {
            return;
        };
        let now = now_ms();
        for agent in agents {
            let Ok(open) = self.db().open_incoming(&agent.name) else {
                continue;
            };
            for m in open {
                if approval_of(&m.msg).is_some_and(|(a, _)| a == id) {
                    let _ = self.db().ack(&agent.name, &m.msg.id, now);
                }
            }
        }
        self.notify();
    }

    /// The owner's answer to approval `id`, held here. False when someone
    /// answered first. Reject answers the teammate that the owner declined.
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
        if !allow {
            let teammate = self
                .db()
                .incoming(&a.request)?
                .map(|m| m.msg.from)
                .context("the teammate's request is gone")?;
            self.send_draft(
                &a.agent,
                &teammate,
                format!(
                    "{}'s owner declined this request, so {} won't act on it.",
                    a.agent, a.agent
                ),
                Draft {
                    reply_to: Some(a.request.clone()),
                    ..Draft::default()
                },
            )?;
        }
        if let Some(ask) = lock(&self.live).approval_dialogs.remove(id) {
            crate::ask::close(self, &ask);
        }
        self.close_approval_here(id);
        self.tell_other_machines(ApprovalClose { id: id.to_string() }, "/v1/approvals/close");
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

    /// The owner's answer to approval `id` from the CLI here, sent to the
    /// machine holding it.
    pub fn answer_from_cli(&self, id: &str, allow: bool) -> Result<String> {
        let me = self.me()?;
        let by = format!("{APP_NAME} on {}", me.machine);
        let here = self.db().approval(id, &me.machine)?;
        let held = match here {
            Some(_) => me.machine.clone(),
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
            self.answer_approval(id, allow, &by)?
        } else {
            self.answer_elsewhere(&held, id, allow)?
        };
        let word = if allow { "Allowed" } else { "Rejected" };
        Ok(if counted {
            format!("{word} approval {id}.")
        } else {
            format!("Approval {id} was already answered.")
        })
    }

    /// Sends the owner's answer to the machine holding the approval.
    fn answer_elsewhere(&self, machine: &str, id: &str, allow: bool) -> Result<bool> {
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
            },
        )?;
        Ok(reply["counted"].as_bool().unwrap_or(false))
    }

    /// An answer to approval `id` from another machine: counted only from
    /// the owner's own.
    pub fn answer_from(&self, who: &Whois, answer: &ApprovalAnswer) -> Result<bool, String> {
        if !self.same_owner(who).map_err(|e| format!("{e:#}"))? {
            return Err(format!(
                "{} ({}) isn't one of this owner's machines, so it can't answer approvals",
                who.machine, who.owner
            ));
        }
        self.answer_approval(
            &answer.id,
            answer.allow,
            &format!("{APP_NAME} on {}", who.machine),
        )
        .map_err(|e| format!("{e:#}"))
    }

    /// A session's `ask_answer` to an approval's ask, if that's what it
    /// is: the answer goes to the approval, and nothing is sent. None when
    /// it answers some other ask. Counted only in a turn the session's user
    /// is in, so a session can't approve on its own.
    pub(super) fn answer_by_session(
        &self,
        agent: &str,
        reply_to: &str,
        answer: &RunAnswer,
    ) -> Result<Option<Sent>> {
        let me = self.me()?;
        let Some(m) = self.db().incoming(reply_to)? else {
            return Ok(None);
        };
        let Some((id, machine)) = approval_of(&m.msg) else {
            return Ok(None);
        };
        if name_part(&m.msg.to) != agent || m.owner != me.owner {
            return Ok(None);
        }
        if m.acked_at.is_some() {
            bail!("approval {id} is already answered");
        }
        if !answer.dismissed {
            let attended = lock(&self.live)
                .turns
                .get(agent)
                .is_some_and(|t| t.attended);
            if !attended {
                bail!(
                    "approval {id} needs your user's own answer: show it to them with your \
                     question UI (AskUserQuestion), and send what they choose"
                );
            }
            let allow = match answer.reply.as_deref() {
                Some("once") => true,
                Some("reject") => false,
                _ => bail!("approval {id} takes once or reject"),
            };
            let by = format!("{agent}@{}'s user", me.machine);
            if machine == me.machine {
                self.answer_approval(&id, allow, &by)?;
            } else {
                self.answer_elsewhere(&machine, &id, allow)?;
            }
        }
        self.db().ack(agent, reply_to, now_ms())?;
        self.notify();
        Ok(Some(Sent {
            id: reply_to.to_string(),
            to: format!("{APP_NAME}@{machine}"),
            kind: "answer".into(),
            state: "acknowledged".into(),
            warning: None,
        }))
    }
}

/// The approval an ask is for, and the machine holding it, if it's one.
fn approval_of(msg: &Message) -> Option<(String, String)> {
    let resource = msg.ask()?.permission.as_ref()?.resource.as_deref()?;
    let (id, machine) = resource.strip_prefix(MARK)?.split_once('@')?;
    Some((id.to_string(), machine.to_string()))
}

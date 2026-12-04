//! What travels between machines: messages, receipts, and the bodies of the
//! HTTP API they ride on.

use serde::{Deserialize, Serialize};

/// The largest message body, in bytes.
pub const MAX_BODY: usize = 64 * 1024;
/// The most messages or receipts in one request.
pub const MAX_BATCH: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// A ULID.
    pub id: String,
    /// The sending agent, `name@machine`.
    pub from: String,
    /// The receiving agent, `name@machine`.
    pub to: String,
    pub body: String,
    /// The ID of the message this one answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// The sender is waiting on an answer.
    #[serde(default)]
    pub expects_reply: bool,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Set on the messages of a `/pipe`: which step of it this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipe: Option<Pipe>,
    /// Sent with the sender's user in the loop, as the sending bus saw it.
    /// A receiving bus believes it only from its owner's own machines.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attended: bool,
    /// What a message carries beside its text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext: Option<Box<Extras>>,
}

/// What travels beside a message's text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Extras {
    /// Files that go with it, already on the receiving bus when it arrives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    /// Cancels the sender's request with this ID: the session working on it
    /// is told to stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel: Option<String>,
    /// A progress note on a request its sender is still working on: it
    /// shows under the request, and doesn't answer it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub progress: bool,
    /// An agent working on a request asking the human behind it, on the
    /// request: like a progress note, it doesn't answer the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<Box<RunAsk>>,
    /// The human's answer to an ask, from the agent it was sent to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<RunAnswer>,
    /// The teammate it came from: their Tailscale login. Only the receiving
    /// bus sets it, from who Tailscale says sent it, and it overwrites
    /// whatever the sender put here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

/// What an agent working on a request asks the human behind it: a
/// permission, or a set of questions. It goes to the request's sender,
/// whose session shows it to its user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAsk {
    /// Unix milliseconds. An answer after it is dropped.
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<AskPermission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<AskQuestion>,
}

/// A permission a run asks for, with exactly what it would run or touch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskPermission {
    /// What kind of thing it is, such as `external_directory`.
    pub action: String,
    /// `read` or `write`, for a folder outside the run's project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The replies offered, from [`ASK_OFFERS`].
    pub offer: Vec<String>,
}

/// One question, in the shape a question carousel takes. The ask channel
/// calls `multiSelect` `multiple`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskQuestion {
    pub question: String,
    pub header: String,
    /// None means an answer in the user's own words only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskOption>,
    #[serde(default, rename = "multiSelect", alias = "multiple")]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// The replies a permission may offer: allow it once, allow it for the
/// rest of the asking session (or run), or reject it.
pub const ASK_OFFERS: [&str; 3] = ["once", "session", "reject"];
/// The /pipe question shape: a header of at most 12 characters, and 2 to 4
/// options.
pub const ASK_HEADER_MAX: usize = 12;
pub const ASK_OPTIONS: std::ops::RangeInclusive<usize> = 2..=4;

impl RunAsk {
    /// Whether it can be shown as it is: one permission offering only
    /// `once`, `session` and `reject`, or questions in the /pipe shape.
    pub fn check(&self) -> Result<(), String> {
        match (&self.permission, self.questions.is_empty()) {
            (Some(p), true) => {
                if p.action.trim().is_empty() {
                    return Err("a permission needs its action".into());
                }
                if p.offer.is_empty() || p.offer.iter().any(|o| !ASK_OFFERS.contains(&o.as_str())) {
                    return Err(
                        "a permission offers once, session or reject, and nothing else".into(),
                    );
                }
                Ok(())
            }
            (None, false) => {
                for (i, q) in self.questions.iter().enumerate() {
                    let n = i + 1;
                    if q.question.trim().is_empty() {
                        return Err(format!("question {n} has no text"));
                    }
                    if q.header.trim().is_empty() || q.header.chars().count() > ASK_HEADER_MAX {
                        return Err(format!(
                            "question {n} needs a header of 1 to {ASK_HEADER_MAX} characters"
                        ));
                    }
                    if !q.options.is_empty() && !ASK_OPTIONS.contains(&q.options.len()) {
                        return Err(format!("question {n} needs 2 to 4 options, or none"));
                    }
                    if q.options.iter().any(|o| o.label.trim().is_empty()) {
                        return Err(format!("an option of question {n} has no label"));
                    }
                }
                Ok(())
            }
            _ => Err("an ask is a permission or questions, one or the other".into()),
        }
    }
}

/// The human's answer to an ask: exactly one of a permission's reply, an
/// answer to each question, or dismissed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAnswer {
    /// For a permission: one of its offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// For questions: one list per question, in order. An answer in the
    /// user's own words is a one-item list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Vec<Vec<String>>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
}

impl RunAnswer {
    /// Whether it answers `ask`.
    pub fn check(&self, ask: &RunAsk) -> Result<(), String> {
        match (&self.reply, &self.answers, self.dismissed) {
            (None, None, true) => Ok(()),
            (Some(reply), None, false) => match &ask.permission {
                Some(p) if p.offer.contains(reply) => Ok(()),
                Some(p) => Err(format!(
                    "the reply is one of {}, not {reply:?}",
                    p.offer.join(" or ")
                )),
                None => Err("it asks questions, so it takes answers, not a reply".into()),
            },
            (None, Some(answers), false) => {
                if ask.permission.is_some() {
                    return Err(format!(
                        "it asks a permission, so it takes a reply: {}",
                        ask.permission
                            .as_ref()
                            .map_or(String::new(), |p| p.offer.join(" or "))
                    ));
                }
                if answers.len() != ask.questions.len() {
                    return Err(format!(
                        "it asks {} questions, so it takes {} lists of answers, one per question",
                        ask.questions.len(),
                        ask.questions.len()
                    ));
                }
                for (i, (a, q)) in answers.iter().zip(&ask.questions).enumerate() {
                    if a.is_empty() || a.iter().any(|t| t.trim().is_empty()) {
                        return Err(format!("question {}'s answer is empty", i + 1));
                    }
                    if a.len() > 1 && !q.multi_select {
                        return Err(format!("question {} takes one answer", i + 1));
                    }
                }
                Ok(())
            }
            _ => Err("an answer is a reply, answers, or dismissed: exactly one".into()),
        }
    }
}

/// A file held by its hash on each bus it reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    /// Where it is on this machine. The local bus sets it, and it never
    /// travels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// A `/pipe` message: a task handed to a worker, the worker's clarifying
/// questions and the user's answers, its plan and the user's approval, and
/// the worker's result. The hub can cancel the task at any point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pipe {
    pub stage: PipeStage,
    /// A task's model and effort for the remote work, if not the worker's
    /// own model and `xhigh`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// A task's cap on subagents running at once, from the hub's config. The
    /// hub's bus sets it, not the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_subagents: Option<u32>,
    /// The ID of the task a plan, an approval, a cancel or a result belongs
    /// to. The sending bus sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// A plan's contents, with the estimate the worker's bus made of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Box<Plan>>,
    /// On an approval, the tokens the task may use in all. On a "smaller
    /// plan" answer, `None`. The hub's bus sets it from the plan, not the
    /// agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<u64>,
    /// On a result, the tokens the task used, as tailbus counted them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<Used>,
}

impl Pipe {
    pub fn new(stage: PipeStage) -> Pipe {
        Pipe {
            stage,
            model: None,
            effort: None,
            max_subagents: None,
            task: None,
            plan: None,
            approved: None,
            used: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PipeStage {
    Task,
    Questions,
    Answers,
    Plan,
    Approval,
    Cancel,
    Result,
}

impl PipeStage {
    /// As it's serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            PipeStage::Task => "task",
            PipeStage::Questions => "questions",
            PipeStage::Answers => "answers",
            PipeStage::Plan => "plan",
            PipeStage::Approval => "approval",
            PipeStage::Cancel => "cancel",
            PipeStage::Result => "result",
        }
    }
}

/// What a worker means to run for a task, or for what's left of one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Subagents that research and build.
    pub researchers: u32,
    pub builders: u32,
    /// The ACR dimensions, one reviewer each per round.
    pub dimensions: Vec<String>,
    /// ACR's round cap, 1 to 3.
    pub rounds: u32,
    pub model: String,
    pub effort: String,
    /// What the task had used when the plan was made, counted by tailbus.
    #[serde(default)]
    pub used_so_far: u64,
    /// Set by the worker's bus, not the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<Estimate>,
}

/// A plan's tokens, from what earlier tasks used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Estimate {
    /// Every dimension confirmed in its first round.
    pub low: u64,
    /// As many rounds as earlier tasks took.
    pub expected: u64,
    /// Every dimension through every round and a verify-only round.
    pub worst: u64,
    /// What approving it allows the task in all: the worst case plus what
    /// the task had already used.
    pub budget: u64,
    /// What the figures come from.
    pub basis: String,
}

/// The tokens a task used, split as `tailbus usage` splits them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Used {
    pub session: u64,
    pub subagents: u64,
    pub subagent_count: u32,
}

impl Message {
    pub fn attachments(&self) -> &[Attachment] {
        self.ext.as_ref().map_or(&[], |e| &e.attachments)
    }

    /// Whether its meaning would change on a bus that dropped `ext`, so it
    /// has to go by a route an old bus turns down.
    pub fn needs_new_bus(&self) -> bool {
        self.ext.as_ref().is_some_and(|e| {
            e.cancel.is_some()
                || !e.attachments.is_empty()
                || e.progress
                || e.ask.is_some()
                || e.answer.is_some()
        })
    }

    /// A run's ask to the human behind a request.
    pub fn ask(&self) -> Option<&RunAsk> {
        self.ext.as_ref().and_then(|e| e.ask.as_deref())
    }

    /// An answer to an ask.
    pub fn answer(&self) -> Option<&RunAnswer> {
        self.ext.as_ref().and_then(|e| e.answer.as_ref())
    }

    /// The teammate it came from, when it came from one: see
    /// [`Extras::team`].
    pub fn team(&self) -> Option<&str> {
        self.ext.as_ref().and_then(|e| e.team.as_deref())
    }

    /// The request a cancel is for: its sender cancelling it.
    pub fn cancel(&self) -> Option<&str> {
        self.ext.as_ref().and_then(|e| e.cancel.as_deref())
    }

    /// Shows under a request without answering it: a progress note, or an
    /// ask.
    pub fn is_update(&self) -> bool {
        self.is_progress() || self.ask().is_some()
    }

    /// An update on a request, which doesn't answer it.
    pub fn is_progress(&self) -> bool {
        self.ext.as_ref().is_some_and(|e| e.progress)
    }

    /// What it is to its recipient: a request asks for an answer, and an
    /// ask on one of its requests asks for its user's, while a response (to
    /// one of the recipient's messages), a progress note on one of its
    /// requests, an answer to an ask, a cancel of a request it was sent,
    /// or a notice needs nothing back.
    pub fn kind(&self) -> &'static str {
        if self.is_progress() {
            "progress"
        } else if self.ask().is_some() {
            "ask"
        } else if self.answer().is_some() {
            "answer"
        } else if self.cancel().is_some() {
            "cancel"
        } else if self.expects_reply {
            "request"
        } else if self.reply_to.is_some() {
            "response"
        } else {
            "notice"
        }
    }
}

/// How far a sent message has got. States only move forward, except that
/// any state can become `Failed`, and any before `Acknowledged` can become
/// `Stale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendState {
    /// Still in this machine's outbox.
    Queued,
    /// The recipient's machine has it.
    Stored,
    /// A session of the recipient took it.
    Delivered,
    /// The recipient replied to it or marked it handled.
    Acknowledged,
    /// It can't be delivered, for example because there's no such agent.
    Failed,
    /// It expired, undelivered or unanswered after `retention_days`, and
    /// evaporates after `stale_days`. A recipient's bus says so with a
    /// receipt.
    Stale,
}

impl SendState {
    pub fn as_str(self) -> &'static str {
        match self {
            SendState::Queued => "queued",
            SendState::Stored => "stored",
            SendState::Delivered => "delivered",
            SendState::Acknowledged => "acknowledged",
            SendState::Failed => "failed",
            SendState::Stale => "stale",
        }
    }

    pub fn parse(s: &str) -> SendState {
        match s {
            "queued" => SendState::Queued,
            "stored" => SendState::Stored,
            "delivered" => SendState::Delivered,
            "acknowledged" => SendState::Acknowledged,
            "stale" => SendState::Stale,
            _ => SendState::Failed,
        }
    }
}

/// Tells a message's sender that it was delivered or acknowledged, or that
/// it went stale. Stale receipts go by `/v2/receipts`, which a bus that
/// can't read them doesn't have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub id: String,
    pub state: SendState,
    pub at: i64,
}

/// `POST /v1/messages`.
#[derive(Serialize, Deserialize)]
pub struct MessageBatch {
    pub messages: Vec<Message>,
}

/// The reply to `POST /v1/messages`: one result per message.
#[derive(Serialize, Deserialize)]
pub struct StoreResults {
    pub results: Vec<StoreResult>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StoreResult {
    pub id: String,
    pub status: StoreStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Whether the recipient has a live session, when stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<bool>,
    /// When the recipient last had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_live: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreStatus {
    /// Stored, or already stored before: the sender can stop retrying.
    Stored,
    UnknownAgent,
    /// Refused for good, for example for being too large.
    Rejected,
}

/// `POST /v1/receipts`.
#[derive(Serialize, Deserialize)]
pub struct ReceiptBatch {
    pub receipts: Vec<Receipt>,
}

/// `GET /v1/agents`, and the local `agent list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentList {
    pub machine: String,
    pub agents: Vec<AgentInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    /// A session holds the name right now.
    pub live: bool,
    /// The agent app of its latest session, as that app names itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// The model its live session runs, as the app reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// When a session last held the name, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_live: Option<i64>,
    /// The client its live session is a worker for: tagged for that client,
    /// and billed to an API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// How its live session is billed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<Billing>,
    /// Why its session's client tag didn't hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_refused: Option<String>,
}

/// How a session is billed, as `claude auth status` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Billing {
    /// `claude.ai`, `oauth_token`, `api_key`, `api_key_helper`,
    /// `third_party` or `none`.
    pub method: String,
    /// The subscription, on `claude.ai`, such as `max`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

impl Billing {
    /// Billed to an API key: Anthropic's, one from a helper script, or a
    /// cloud provider's. Not to a subscription.
    pub fn api_key(&self) -> bool {
        matches!(
            self.method.as_str(),
            "api_key" | "api_key_helper" | "third_party"
        )
    }
}

impl std::fmt::Display for Billing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.plan {
            // A client app's label names the provider: `bifrost (third party)`.
            Some(label) if self.method == "third_party" => write!(f, "{label} (third party)"),
            Some(plan) => write!(f, "{} ({plan})", self.method),
            None => write!(f, "{}", self.method),
        }
    }
}

/// `POST /v1/asks`: show the user a dialog for another of their machines.
/// The answer goes back with `nonce`, which only the asking bus knows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskShow {
    pub id: String,
    pub nonce: String,
    pub title: String,
    pub text: String,
    /// Left to right; the first is the "no" button.
    pub buttons: Vec<String>,
}

/// `POST /v1/answers`: which button the user clicked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskAnswer {
    pub id: String,
    pub nonce: String,
    pub choice: usize,
}

/// `POST /v1/asks/close`: the ask was answered elsewhere, or withdrawn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskClose {
    pub id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permission(offer: &[&str]) -> RunAsk {
        RunAsk {
            expires_at: 0,
            permission: Some(AskPermission {
                action: "external_directory".into(),
                access: Some("read".into()),
                resource: Some("/src/xyz/*".into()),
                command: Some("git -C ../xyz log -5".into()),
                offer: offer.iter().map(|o| o.to_string()).collect(),
            }),
            questions: Vec::new(),
        }
    }

    fn question(options: usize, multiple: bool) -> AskQuestion {
        AskQuestion {
            question: "Which branch?".into(),
            header: "Branch".into(),
            options: (0..options)
                .map(|i| AskOption {
                    label: format!("option {i}"),
                    description: String::new(),
                })
                .collect(),
            multi_select: multiple,
        }
    }

    #[test]
    fn an_ask_is_a_permission_for_this_run_or_questions_in_the_pipe_shape() {
        assert!(permission(&["once", "reject"]).check().is_ok());
        assert!(permission(&["once", "session", "reject"]).check().is_ok());
        assert!(permission(&["once", "always"]).check().is_err());
        assert!(permission(&[]).check().is_err());
        let questions = |qs: Vec<AskQuestion>| RunAsk {
            expires_at: 0,
            permission: None,
            questions: qs,
        };
        assert!(
            questions(vec![question(2, false), question(0, false)])
                .check()
                .is_ok()
        );
        assert!(questions(vec![question(1, false)]).check().is_err());
        assert!(questions(vec![question(5, false)]).check().is_err());
        let mut long = question(2, false);
        long.header = "Far too long a header".into();
        assert!(questions(vec![long]).check().is_err());
        assert!(questions(Vec::new()).check().is_err());
        let mut both = permission(&["once"]);
        both.questions.push(question(2, false));
        assert!(both.check().is_err());
        // The channel says `multiple`; the bus, like a carousel, `multiSelect`.
        let q: AskQuestion =
            serde_json::from_str(r#"{"question": "Which?", "header": "Pick", "multiple": true}"#)
                .unwrap();
        assert!(q.multi_select);
        assert!(
            serde_json::to_string(&q)
                .unwrap()
                .contains("\"multiSelect\":true")
        );
    }

    #[test]
    fn an_answer_has_to_fit_its_ask() {
        let ask = permission(&["once", "reject"]);
        let reply = |r: &str| RunAnswer {
            reply: Some(r.into()),
            ..RunAnswer::default()
        };
        assert!(reply("once").check(&ask).is_ok());
        assert!(reply("always").check(&ask).is_err());
        assert!(reply("session").check(&ask).is_err(), "not offered");
        let offered = permission(&["once", "session", "reject"]);
        assert!(reply("session").check(&offered).is_ok());
        let dismissed = RunAnswer {
            dismissed: true,
            ..RunAnswer::default()
        };
        assert!(dismissed.check(&ask).is_ok());
        assert!(RunAnswer::default().check(&ask).is_err(), "nothing at all");
        let two = RunAnswer {
            dismissed: true,
            ..reply("once")
        };
        assert!(two.check(&ask).is_err(), "more than one");

        let questions = RunAsk {
            expires_at: 0,
            permission: None,
            questions: vec![question(2, false), question(2, true)],
        };
        let answers = |a: Vec<Vec<&str>>| RunAnswer {
            answers: Some(
                a.into_iter()
                    .map(|l| l.into_iter().map(str::to_string).collect())
                    .collect(),
            ),
            ..RunAnswer::default()
        };
        assert!(
            answers(vec![vec!["option 0"], vec!["option 0", "mine"]])
                .check(&questions)
                .is_ok()
        );
        assert!(
            answers(vec![vec!["a", "b"], vec!["c"]])
                .check(&questions)
                .is_err()
        );
        assert!(answers(vec![vec!["a"]]).check(&questions).is_err());
        assert!(answers(vec![vec!["a"], vec![]]).check(&questions).is_err());
        assert!(reply("once").check(&questions).is_err());
        assert!(answers(vec![vec!["a"]]).check(&ask).is_err());
    }
}

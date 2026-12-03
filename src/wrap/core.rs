//! What a tailbus terminal knows of its session, and when it types a
//! prompt in: pure logic, driven by the app's hooks, the bytes passing
//! through and the clock, so it can be tested without a terminal.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::config::APP_NAME;
use crate::local::Waits;

/// How long the user must not have typed before a prompt is typed in.
pub const QUIET_KEYS: Duration = Duration::from_secs(3);
/// A turn with no output for this long is over: neither app runs a hook
/// when a turn ends in an error.
pub const SILENT_TURN: Duration = Duration::from_secs(20);
/// How long Codex's screen must be still before a session nobody has typed
/// in yet counts as idle. Codex runs its SessionStart hook only as the
/// first turn starts, so no hook says the session is ready.
pub const START_QUIET: Duration = Duration::from_secs(5);
/// A prompt typed in that starts no turn by then is given up on.
pub const NO_TURN: Duration = Duration::from_secs(30);
/// The longest line typed in, so neither app folds it into a paste marker.
pub const MAX_LINE: usize = 199;

/// The apps that run in a tailbus terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum App {
    Codex,
    Gemini,
}

impl App {
    pub fn word(self) -> &'static str {
        match self {
            App::Codex => "codex",
            App::Gemini => "gemini",
        }
    }

    pub fn from_word(word: &str) -> Option<App> {
        match word {
            "codex" => Some(App::Codex),
            "gemini" => Some(App::Gemini),
            _ => None,
        }
    }

    /// How long to wait between the paste and the Enter that sends it, so
    /// the app has taken the paste in first.
    pub fn enter_after(self) -> Duration {
        match self {
            App::Codex => Duration::from_millis(150),
            App::Gemini => Duration::from_millis(100),
        }
    }
}

/// What a hook event says about the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// A turn is starting.
    Busy,
    /// A turn ended, or the session is ready for its first.
    Idle,
    /// A permission prompt is open.
    DialogOpen,
    /// A tool ran, so its prompt, if any, was answered.
    DialogClosed,
    /// Nothing that changes the state.
    Other,
}

/// What `event` from `app`'s hooks means. `notification` is Gemini's
/// `notification_type`.
pub fn classify(app: App, event: &str, notification: Option<&str>) -> Signal {
    match (app, event) {
        // Codex runs SessionStart as the first turn starts.
        (App::Codex, "SessionStart" | "UserPromptSubmit") => Signal::Busy,
        (App::Codex, "Stop" | "Interrupt") => Signal::Idle,
        (App::Codex, "PermissionRequest") => Signal::DialogOpen,
        (App::Codex, "PostToolUse") => Signal::DialogClosed,
        // Gemini runs SessionStart as it starts, and after /clear.
        (App::Gemini, "SessionStart" | "AfterAgent") => Signal::Idle,
        (App::Gemini, "BeforeAgent") => Signal::Busy,
        (App::Gemini, "Notification") if notification == Some("ToolPermission") => {
            Signal::DialogOpen
        }
        (App::Gemini, "AfterTool") => Signal::DialogClosed,
        _ => Signal::Other,
    }
}

/// The events whose hook output can add what's waiting to the model's
/// context: a session starting, and a prompt the user typed.
pub fn adds_context(app: App, event: &str) -> bool {
    match app {
        App::Codex => matches!(event, "SessionStart" | "UserPromptSubmit"),
        App::Gemini => matches!(event, "SessionStart" | "BeforeAgent"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Launched, and no hook or quiet screen has said it's ready yet.
    Starting,
    Idle,
    Busy,
}

/// A prompt typed in, until the turn it starts ends.
#[derive(Debug, Clone, Copy)]
struct Nudge {
    at: Instant,
    started: bool,
}

/// What a hook event did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The user started the turn starting, not a prompt the terminal
    /// typed in.
    pub typed: bool,
    /// A turn just ended.
    pub ended: bool,
}

/// What the clock did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tick {
    /// The line to type in now.
    pub inject: Option<String>,
    /// A turn just ended, by going quiet.
    pub ended: bool,
}

#[derive(Debug)]
pub struct Core {
    phase: Phase,
    dialog: bool,
    started: Instant,
    last_key: Option<Instant>,
    last_output: Instant,
    /// Starting counts as idle once the screen is still.
    idle_when_quiet: bool,
    /// A turn with no output for `SILENT_TURN` counts as ended. Off for an
    /// app that says itself when every turn ends (`native`).
    silent_turns: bool,
    waiting: Vec<Waits>,
    /// Messages a prompt was typed in for, never typed in for again.
    injected: HashSet<String>,
    nudge: Option<Nudge>,
    model: Option<String>,
}

impl Core {
    pub fn new(now: Instant, idle_when_quiet: bool) -> Core {
        Core {
            phase: Phase::Starting,
            dialog: false,
            started: now,
            last_key: None,
            last_output: now,
            idle_when_quiet,
            silent_turns: true,
            waiting: Vec::new(),
            injected: HashSet::new(),
            nudge: None,
            model: None,
        }
    }

    /// For an app that runs tailbus's plugin or extension, which reports
    /// every turn's start and end, so a quiet turn is never taken for one
    /// that ended, and no keystrokes are seen.
    pub fn native(now: Instant) -> Core {
        Core {
            silent_turns: false,
            ..Core::new(now, false)
        }
    }

    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    #[cfg(test)]
    pub fn dialog(&self) -> bool {
        self.dialog
    }

    /// The model the hooks last named.
    #[cfg(test)]
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// Notes the model a hook named. Returns it when it's new, to report.
    pub fn set_model(&mut self, model: &str) -> Option<String> {
        let model = model.trim();
        if model.is_empty() || self.model.as_deref() == Some(model) {
            return None;
        }
        self.model = Some(model.to_string());
        self.model.clone()
    }

    /// The user typed.
    pub fn key(&mut self, now: Instant) {
        self.last_key = Some(now);
    }

    /// The app wrote to the screen.
    pub fn output(&mut self, now: Instant) {
        self.last_output = now;
    }

    /// The IDs of what may wake the session now, as the daemon last said.
    pub fn waiting_ids(&self) -> Vec<String> {
        self.waiting.iter().map(|w| w.id.clone()).collect()
    }

    /// What may wake the session now. Messages taken since stop counting,
    /// so the set of those prompted for only holds what's still waiting.
    pub fn set_waiting(&mut self, waiting: Vec<Waits>) {
        self.injected
            .retain(|id| waiting.iter().any(|w| &w.id == id));
        self.waiting = waiting;
    }

    pub fn signal(&mut self, signal: Signal) -> Outcome {
        let typed = self.nudge.is_none();
        let mut ended = false;
        match signal {
            Signal::Busy => {
                self.phase = Phase::Busy;
                // A prompt submitted means the user is at the prompt, not in
                // a dialog.
                self.dialog = false;
                if let Some(n) = &mut self.nudge {
                    n.started = true;
                }
            }
            Signal::Idle => {
                ended = self.phase != Phase::Idle;
                self.end_turn();
            }
            Signal::DialogOpen => self.dialog = true,
            Signal::DialogClosed => self.dialog = false,
            Signal::Other => {}
        }
        Outcome { typed, ended }
    }

    fn end_turn(&mut self) {
        self.phase = Phase::Idle;
        self.dialog = false;
        if self.nudge.is_some_and(|n| n.started) {
            self.nudge = None;
        }
    }

    pub fn tick(&mut self, now: Instant) -> Tick {
        let mut tick = Tick::default();
        let quiet = now.saturating_duration_since(self.last_output);
        match self.phase {
            Phase::Starting
                if self.idle_when_quiet
                    && quiet >= START_QUIET
                    && now.saturating_duration_since(self.started) >= START_QUIET =>
            {
                self.phase = Phase::Idle;
            }
            Phase::Busy if self.silent_turns && quiet >= SILENT_TURN => {
                // A dialog still open stays open: it waits on the user.
                let dialog = self.dialog;
                self.end_turn();
                self.dialog = dialog;
                tick.ended = true;
            }
            _ => {}
        }
        if self
            .nudge
            .is_some_and(|n| !n.started && now.saturating_duration_since(n.at) >= NO_TURN)
        {
            self.nudge = None;
        }
        let typing = self
            .last_key
            .is_some_and(|k| now.saturating_duration_since(k) < QUIET_KEYS);
        if self.phase != Phase::Idle || self.dialog || self.nudge.is_some() || typing {
            return tick;
        }
        let fresh: Vec<&Waits> = self
            .waiting
            .iter()
            .filter(|w| !self.injected.contains(&w.id))
            .collect();
        if fresh.is_empty() {
            return tick;
        }
        let senders: Vec<&str> = fresh.iter().map(|w| w.from.as_str()).collect();
        tick.inject = Some(line(&senders));
        let ids: Vec<String> = fresh.iter().map(|w| w.id.clone()).collect();
        self.injected.extend(ids);
        self.nudge = Some(Nudge {
            at: now,
            started: false,
        });
        tick
    }
}

/// The one line typed in for messages from `senders`, under `MAX_LINE`
/// characters, with nothing in it a terminal would act on.
pub fn line(senders: &[&str]) -> String {
    let mut unique: Vec<String> = Vec::new();
    for s in senders {
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        if !unique.contains(&s) {
            unique.push(s);
        }
    }
    let (what, it) = match senders.len() {
        1 => ("new message".to_string(), "it"),
        n => (format!("{n} new messages"), "them"),
    };
    let tail = format!(". Read {it} with msg_recv and handle {it}.");
    let head = format!("{APP_NAME}: {what} from ");
    let mut from = String::new();
    for (i, s) in unique.iter().enumerate() {
        let next = if i == 0 {
            s.clone()
        } else {
            format!("{from}, {s}")
        };
        let others = if i + 1 < unique.len() {
            " and others"
        } else {
            ""
        };
        if head.len() + next.len() + others.len() + tail.len() > MAX_LINE {
            from = if i == 0 {
                "another agent".into()
            } else {
                format!("{from} and others")
            };
            break;
        }
        from = next;
    }
    format!("{head}{from}{tail}")
}

/// `line` as a bracketed paste, which the app takes as text even where a
/// character would be a key binding.
pub fn paste(line: &str) -> Vec<u8> {
    let mut out = b"\x1b[200~".to_vec();
    out.extend(line.bytes().filter(|b| !b.is_ascii_control()));
    out.extend_from_slice(b"\x1b[201~");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waits(ids: &[(&str, &str)]) -> Vec<Waits> {
        ids.iter()
            .map(|(id, from)| Waits {
                id: (*id).into(),
                from: (*from).into(),
            })
            .collect()
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// A session that's idle, with the screen and keys long quiet.
    fn idle() -> (Core, Instant) {
        let t0 = Instant::now();
        let mut c = Core::new(t0, false);
        c.signal(Signal::Idle);
        (c, t0 + secs(10))
    }

    #[test]
    fn a_message_while_idle_types_one_line_in() {
        let (mut c, now) = idle();
        c.set_waiting(waits(&[("m1", "api@laptop")]));
        let t = c.tick(now);
        assert_eq!(
            t.inject.as_deref(),
            Some(
                format!(
                    "{APP_NAME}: new message from api@laptop. Read it with msg_recv and handle it."
                )
                .as_str()
            )
        );
    }

    #[test]
    fn nothing_waiting_types_nothing() {
        let (mut c, now) = idle();
        assert_eq!(c.tick(now), Tick::default());
    }

    #[test]
    fn nothing_is_typed_in_while_starting_or_busy() {
        let t0 = Instant::now();
        let mut c = Core::new(t0, false);
        c.set_waiting(waits(&[("m1", "a@x")]));
        assert_eq!(c.tick(t0 + secs(60)).inject, None, "starting");
        c.signal(Signal::Busy);
        c.output(t0 + secs(60));
        assert_eq!(c.tick(t0 + secs(61)).inject, None, "busy");
    }

    #[test]
    fn codex_counts_as_idle_once_its_screen_is_still_when_its_hooks_ran_before() {
        let t0 = Instant::now();
        let mut c = Core::new(t0, true);
        c.set_waiting(waits(&[("m1", "a@x")]));
        c.output(t0 + secs(2));
        assert_eq!(c.tick(t0 + secs(6)).inject, None, "drawn 4s ago");
        assert!(c.tick(t0 + secs(8)).inject.is_some());
    }

    #[test]
    fn an_open_dialog_holds_it_back_until_the_tool_runs() {
        let (mut c, now) = idle();
        c.signal(Signal::Busy);
        c.signal(Signal::DialogOpen);
        c.signal(Signal::Idle);
        assert!(!c.dialog(), "a turn ending closes it");
        c.signal(Signal::DialogOpen);
        c.set_waiting(waits(&[("m1", "a@x")]));
        assert_eq!(c.tick(now).inject, None);
        c.signal(Signal::DialogClosed);
        assert!(c.tick(now).inject.is_some());
    }

    #[test]
    fn typing_holds_it_back_for_three_seconds() {
        let (mut c, now) = idle();
        c.set_waiting(waits(&[("m1", "a@x")]));
        c.key(now);
        assert_eq!(c.tick(now + Duration::from_millis(2900)).inject, None);
        assert!(c.tick(now + secs(3)).inject.is_some());
    }

    #[test]
    fn a_silent_turn_ends_after_twenty_seconds() {
        let (mut c, now) = idle();
        c.signal(Signal::Busy);
        c.output(now);
        c.set_waiting(waits(&[("m1", "a@x")]));
        let t = c.tick(now + secs(19));
        assert_eq!(t, Tick::default());
        let t = c.tick(now + secs(20));
        assert!(t.ended);
        assert_eq!(c.phase(), Phase::Idle);
        assert!(t.inject.is_some());
    }

    #[test]
    fn a_silent_turn_with_a_dialog_open_leaves_it_open() {
        let (mut c, now) = idle();
        c.signal(Signal::Busy);
        c.signal(Signal::DialogOpen);
        c.output(now);
        c.set_waiting(waits(&[("m1", "a@x")]));
        let t = c.tick(now + secs(30));
        assert!(t.ended);
        assert!(c.dialog());
        assert_eq!(t.inject, None);
    }

    #[test]
    fn no_second_prompt_until_the_turn_it_started_ends() {
        let (mut c, now) = idle();
        c.set_waiting(waits(&[("m1", "a@x")]));
        assert!(c.tick(now).inject.is_some());
        // Another arrives before the prompt's turn starts, and while it runs.
        c.set_waiting(waits(&[("m1", "a@x"), ("m2", "b@x")]));
        assert_eq!(c.tick(now + secs(1)).inject, None);
        assert!(!c.signal(Signal::Busy).typed, "the prompt typed in");
        c.output(now + secs(2));
        assert_eq!(c.tick(now + secs(3)).inject, None);
        // That turn ends: the next idle is free to prompt, for m2 only.
        let o = c.signal(Signal::Idle);
        assert!(o.ended);
        let t = c.tick(now + secs(4));
        assert_eq!(
            t.inject.as_deref(),
            Some(
                format!("{APP_NAME}: new message from b@x. Read it with msg_recv and handle it.")
                    .as_str()
            )
        );
    }

    #[test]
    fn the_same_messages_are_never_prompted_for_twice() {
        let (mut c, now) = idle();
        c.set_waiting(waits(&[("m1", "a@x")]));
        assert!(c.tick(now).inject.is_some());
        c.signal(Signal::Busy);
        c.signal(Signal::Idle);
        // The session didn't take it: still waiting, but already prompted.
        assert_eq!(c.tick(now + secs(5)).inject, None);
    }

    #[test]
    fn a_prompt_that_starts_no_turn_is_given_up_on_after_thirty_seconds() {
        let (mut c, now) = idle();
        c.set_waiting(waits(&[("m1", "a@x")]));
        assert!(c.tick(now).inject.is_some());
        c.set_waiting(waits(&[("m1", "a@x"), ("m2", "b@x")]));
        assert_eq!(c.tick(now + secs(29)).inject, None);
        assert!(c.tick(now + secs(30)).inject.is_some());
    }

    #[test]
    fn a_prompt_the_user_types_counts_as_typed() {
        let (mut c, _) = idle();
        assert!(c.signal(Signal::Busy).typed);
        assert!(c.signal(Signal::Idle).ended);
        assert!(!c.signal(Signal::Idle).ended, "already idle");
    }

    #[test]
    fn a_model_is_reported_only_when_it_changes() {
        let (mut c, _) = idle();
        assert_eq!(c.set_model("gpt-5.5").as_deref(), Some("gpt-5.5"));
        assert_eq!(c.set_model("gpt-5.5"), None);
        assert_eq!(c.set_model(" "), None);
        assert_eq!(c.model(), Some("gpt-5.5"));
        assert_eq!(c.set_model("gpt-5.5-mini").as_deref(), Some("gpt-5.5-mini"));
    }

    #[test]
    fn hook_events_mean_what_each_app_says() {
        use Signal::*;
        let codex = [
            ("SessionStart", Busy),
            ("UserPromptSubmit", Busy),
            ("Stop", Idle),
            ("Interrupt", Idle),
            ("PermissionRequest", DialogOpen),
            ("PostToolUse", DialogClosed),
            ("PreModelRequest", Other),
        ];
        for (event, want) in codex {
            assert_eq!(classify(App::Codex, event, None), want, "{event}");
        }
        let gemini = [
            ("SessionStart", Idle),
            ("BeforeAgent", Busy),
            ("AfterAgent", Idle),
            ("AfterTool", DialogClosed),
            ("BeforeModel", Other),
        ];
        for (event, want) in gemini {
            assert_eq!(classify(App::Gemini, event, None), want, "{event}");
        }
        assert_eq!(
            classify(App::Gemini, "Notification", Some("ToolPermission")),
            DialogOpen
        );
        assert_eq!(classify(App::Gemini, "Notification", Some("Other")), Other);
        assert!(adds_context(App::Codex, "UserPromptSubmit"));
        assert!(adds_context(App::Gemini, "BeforeAgent"));
        assert!(!adds_context(App::Codex, "Stop"));
        assert!(!adds_context(App::Gemini, "BeforeModel"));
    }

    #[test]
    fn the_line_names_each_sender_once_and_stays_short() {
        assert_eq!(
            line(&["a@x", "a@x", "b@y"]),
            format!(
                "{APP_NAME}: 3 new messages from a@x, b@y. Read them with msg_recv and handle them."
            )
        );
        let long: Vec<String> = (0..30).map(|i| format!("agent-{i}@machine-{i}")).collect();
        let refs: Vec<&str> = long.iter().map(String::as_str).collect();
        let l = line(&refs);
        assert!(l.len() <= MAX_LINE, "{} chars: {l}", l.len());
        assert!(l.contains("and others"), "{l}");
        let huge = "x".repeat(300);
        let l = line(&[huge.as_str()]);
        assert!(l.len() <= MAX_LINE && l.contains("another agent"), "{l}");
        assert!(!line(&["a\x1b[2J@x"]).contains('\x1b'));
    }

    #[test]
    fn the_paste_is_bracketed_and_holds_no_control_bytes() {
        assert_eq!(paste("hi"), b"\x1b[200~hi\x1b[201~".to_vec());
        assert_eq!(paste("a\rb\x1b"), b"\x1b[200~ab\x1b[201~".to_vec());
    }
}

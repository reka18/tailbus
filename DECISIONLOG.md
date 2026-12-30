# Decision log

Why tailbus is the way it is: each decision, when it was made, and why.
It sits beside the history of changes. A contributor, a user, or an AI
pointed at this repository should find the reason for a choice here
before having to guess it from the code.

The architecture's own decisions (one bus per machine, the queue model,
identity from Tailscale, delivery states and so on) are numbered in
[DESIGN.md, "Decisions"](DESIGN.md#decisions), each with its why. This log
holds everything else, newest first. Add an entry whenever a choice is
made that a reader might later ask about, in the same pull request that
makes it.

Each entry says what was decided, why, and what it costs or rules out.

## 2026-12-30: Agents nobody types in can be exempt from the handoff limit

- **Decision:** `handoff_limit_exempt` in `config.toml` lists agents on
  this machine (empty by default) that the handoff limit never counts or
  pauses. Every other agent keeps it. Nothing else changes for a listed
  agent: which messages wake it, `attended`, batches and expiry. A name
  that isn't a valid agent name stops the config from loading, and
  `tailbus service install` now loads and checks the config before it
  touches the running daemon, so any config error is shown in the terminal
  and the old daemon keeps running, instead of a service that won't start.
  Only the
  machine's own config file sets it, read when the daemon starts; no
  message, MCP tool or other machine can, and a pause recorded for a
  listed agent is ignored. `tailbus status` marks listed agents "exempt
  from the handoff limit", and the local API's agent status carries
  `exempt` only when it's true, so a status reads as 1.0.1's for every
  other agent and a 1.0.1 client ignores it. The peers list doesn't carry
  it: whether another machine's agent is exempt is that machine's business.
  The pause note a model reads stays as it was and never names the
  setting, so a paused model isn't told how to lift its own limit. Only
  what a person reads names it: the daemon's log and `tailbus tail` line,
  `tailbus status` beside a paused agent, and the README.
- **Why:** the maintainer decided it. A headless agent has no user who
  types in its session, so once it reached the limit its pause never
  ended and it took no more work. Exempting the agents the user names,
  rather than raising or dropping the limit, keeps the limit for every
  interactive session.
- **What still bounds loops:** a listed agent's own program, which is
  expected to limit its turns (the one this is for allows 30 in 10
  minutes); only an agent whose program does should be listed. Its turns
  stay unattended, so what it sends still counts toward the limit of any
  agent that isn't listed, and a loop between the two stops on that side.
- **Cost:** two listed agents looping with each other are bounded only by
  their programs. A listed name that doesn't exist yet exempts whatever
  session later takes it on this machine. A door's agent gains nothing
  from being listed, since its handoffs are never counted. A tailbus from
  before this refuses to start with the setting, so it must come out of
  the config before going back to an older version.

## 2026-12-07: Old sessions drop out of the peers list

- **Decision:** `tailbus peers`, `peers --json` and `peer_list` leave out
  an agent no session has held in `peer_days` (default 3, settable in
  `config.toml`, 0 lists every agent), and the text list ends with how many
  it left out. `tailbus peers --all` lists them. The viewing machine's bus
  filters, by each agent's `last_live` as its own bus reports it, so agents
  on a peer whose bus is from before this drop out too. Nothing is deleted:
  the agent's name, inbox and messages stay, sending to it works as before,
  and its staleness warnings are unchanged. A live agent always shows, and
  so does an agent that never had a session, since it was added ahead of
  time with `agent add` for a session to come. A machine whose every agent
  is hidden still shows, as `(no agents)`. `peer_list` takes no `all`
  argument; an agent that needs old ones can run `tailbus peers --all`.
- **Why:** Ray asked for it: "A session that hasn't been seen in 3 days
  should expire from the peers list." The list showed every name ever
  registered, sessions last live weeks ago among the live ones, so the
  agents worth reaching were hard to pick out. Hiding rather than deleting
  keeps an agent that comes back after a week whole, with whatever was
  sent to it meanwhile.
- **Cost:** an agent offline longer than `peer_days` can't be found in the
  list without `--all`, though its address still works. An agent added with
  `agent add` that never gets a session stays listed indefinitely. A `peers
  --all` against a daemon from before this lists everything anyway, and a
  `tailbus` from before this shows no count of what was hidden.

## 2026-12-05: Unanswered requests expire too

- **Decision:** a request a session took (handed over and confirmed) but
  nobody answered (no reply sent, not marked handled) also expires after
  `undelivered_hours` (default 24, 0 turns it off), counted from its
  sending as in "Undelivered requests expire" below: the earlier of sent and
  arrived. It expires only once no live session holds it, meaning the
  session it was handed to no longer holds the agent's name, whether it
  ended or another session took the name. The same checks run it: every
  hand-off and listing, and the hourly cleanup. Its sender gets a stale
  receipt naming the hours and words it itself, "not answered: no reply
  within 24 hours", so no text from the other machine reaches its agent;
  `tailbus call` exits 77, as for a request marked handled without an
  answer, not 69, since it did reach the agent. A reply, progress note or
  ask on it sent later is refused by the recipient's bus, as on a
  cancelled request, and that now holds for any request that went stale.
  A delivered notice is untouched: it's done once its turn ends.
- **Why:** Ray chose "Same 24-hour limit" to close the gap #84 left: a
  request a session took but never answered still went back to the agent's
  next session for up to `retention_days`, so an unrelated later session
  with the same name could pick it up, which is the `downloads` bug again.
  A live session is spared because it's the one the request was for, maybe
  mid-way through a long task; pulling the request from under it would
  lose work and leave its answer refused. That's also the exact moment the
  old rule would hand the request to someone else, so the limit applies
  where the risk is. Refusing a late reply, not delivering it marked late,
  keeps one outcome per request: the sender was told to stop waiting and
  may have resent it, so a late answer could arrive twice or contradict
  the resend.
- **Cost:** a session that ends mid-task, or is replaced by another taking
  the name, and comes back after the limit can't finish an old request:
  the sender must ask again. A live session can still keep a request past
  the limit, up to `retention_days`. A recipient's bus from before this
  keeps such requests for its next session; a sender's bus from before it
  reports the expiry as the recipient giving up, and a waiting `tailbus
  call` from before it exits 69.

## 2026-12-05: Undelivered requests expire

- **Decision:** a request that no live session of its agent has taken
  within `undelivered_hours` (default 24, settable in `config.toml`, 0
  turns it off) expires. The recipient's bus checks at every hand-off and
  listing, not only in its hourly cleanup, so a session that takes the
  name later never sees it. The sender is told it was never delivered:
  "never delivered: no session took it within 24 hours", by a stale
  receipt that carries the hours. Notices expire the same way without
  telling their sender. Responses, progress notes, asks, answers and
  cancels keep flowing, since someone may be waiting on them. "Taken"
  means handed to a session and confirmed (`msg_recv`, `msg_wait`, a wake,
  a turn, a door), not merely stored on the recipient's bus. (Amended the
  same day: a request a session has taken but nobody answered expires too,
  as "Unanswered requests expire too" above says.)
- **Why:** Ray's bug. A request from `therifleapp@skeptic-macmini` to
  `downloads@skeptic-mac`, sent 2026-11-24, sat queued with no live session
  taking it. Eleven days later Ray started an unrelated session in
  `~/Downloads`, named `downloads` after the folder, and it got the old
  request and acted on it. Names default to folders, and generic folder
  names collide, so a queue can't wait indefinitely for whoever takes a
  name next.
- **Cost:** an agent offline longer than the limit misses requests sent
  meanwhile, and the sender must resend. A bus from before this keeps
  such requests until `retention_days`, and a sender's bus from before it
  reports the expiry as the recipient giving up.

## 2026-12-05: No OS dialogs: everything is answered in the terminal

- **Decision:** tailbus shows no OS dialogs. Removed: the permission
  alert (the plugin's `PermissionRequest` hook, `src/permission.rs`, the
  daemon's prompt flow, `ask_after_secs`), the dialogs shown on each of
  the user's Macs and answered across machines (`src/ask.rs`,
  `src/alert.rs`, `POST /v1/asks`, `/v1/asks/close`, `/v1/answers`, the
  `alerts` setting), the handoff limit's pause dialog, and team
  approvals' Mac dialog and Linux `notify-send`. A permission prompt
  stays in the app's own terminal; a paused session resumes when its
  user types in it; a team approval is answered only by `tailbus
  approve|reject` at a terminal (TTY and the 6-character code), which the
  session notice points to. A 1.0 bus that still sends dialog asks gets
  a 409, which it counts as not shown. `hook permission` stays a no-op
  for sessions that still carry a 1.0 plugin, and old configs with
  `alerts` or `ask_after_secs` still load. `ask_send` and `ask_answer`
  stay: they show an agent's question in the requesting session's own
  question UI, not in an OS dialog.
- **Why:** Ray, 2026-12-05: "We don't want OS popups. We want to answer
  in the terminal only." (#81)
- **Cost:**
  - A prompt in a session nobody is watching waits at its terminal until
    someone answers there.
  - No answering from another Mac: a prompt, a pause or an approval is
    answered on a terminal, not from a dialog on whichever Mac is at hand.
  - Team approvals only by `tailbus approve|reject`.

## 2026-12-04: Headless agents leave tailbus

- **Decision:** tailbus no longer runs headless agents. `tailbus @name
  telchar --headless`, which wrote and started a launchd agent or systemd
  user unit for the agent, and `tailbus @name --stop`, which stopped and
  removed it, are gone, with `src/headless.rs`. `--headless` after
  `telchar` is now passed to Telchar like any other argument. The review
  skill's GLM reviewer and checkers become one-shot `telchar run`s in
  their own throwaway copies, not headless agents asked with `tailbus
  call`. `tailbus setup refresh`'s warning for a leftover `[bridges.*]`
  table points to Telchar's own `telchar headless` (coming in Telchar
  1.0), reached through a foreground session on tailbus.
- **Why:** D101 (reka18/telchar-code#173): Telchar runs its own service,
  `telchar headless`, on its local bus. tailbus is a bus, not a harness
  (#80), so a service that runs an agent belongs to the agent's app.
- **Cost:**
  - No way to run an agent with no terminal through tailbus. Other
    machines reach a headless Telchar through a foreground session on
    tailbus, such as `tailbus @name telchar` or `tailbus @name claude`.
  - `tailbus @name --stop` is gone, so a headless service already
    installed has to be removed by hand. It runs `telchar --headless`
    directly, so it keeps running, and keeps its name on the bus, until
    then. On macOS:

    ```sh
    launchctl bootout gui/$(id -u)/com.skepticdogsoftware.tailbus.agent.<name>
    rm ~/Library/LaunchAgents/com.skepticdogsoftware.tailbus.agent.<name>.plist
    ```

    (`user/$(id -u)` in place of `gui/$(id -u)` if it was started over ssh
    with nobody logged in at the screen.) On Linux:

    ```sh
    systemctl --user disable --now tailbus-agent-<name>
    rm ~/.config/systemd/user/tailbus-agent-<name>.service
    systemctl --user daemon-reload
    ```

    Its log, `agents/<name>.log` in the state folder
    (`~/.local/state/tailbus` by default), can go too. A tailbus home
    other than the default had its own label and unit, with a short hash
    after `tailbus`, such as `com.skepticdogsoftware.tailbus.1a2b3c4d.agent.<name>`
    and `tailbus-1a2b3c4d-agent-<name>`.

## 2026-12-04: Team mode is off by default, behind a build feature

- **Decision:** team mode is built only with the `team` Cargo feature, off
  by default, so release builds don't have it. Without it, `team` in
  config.toml is ignored with a warning, `--team` is refused, and
  `tailbus approve`, `reject` and `approvals` are hidden from help. The code
  stays in the repository, and its tests still run.
- **Why:** Ray: "We want to leave it off for now." It hasn't been tested
  between two real owners. Someone who builds from source can turn it on.
- **Cost:** teammates configured on a machine stop reaching its sessions
  after this upgrade, until it runs a build with the feature.

## 2026-12-03: Bridges and /pipe are removed for 1.0

- **Decision:** tailbus 1.0 removes every bridge kind (`claude`, `telchar`
  and `codesmith`) and the `/pipe` feature, as a hard break with no
  compatibility shims. A headless agent is now `tailbus @name telchar
  --headless`, stopped with `tailbus @name --stop`. Asks (`ask_send`,
  `ask_answer`), cancels, attachments, `tailbus call`, and billing and
  model reporting in peers stay. The version goes to 1.0.0, so the daemon
  and `tailbus setup refresh` rewrite the Claude Code plugin without its
  subagent hook and `/pipe` command, and they delete the personal `/pipe`
  skill (`~/.claude/skills/pipe/SKILL.md`) when it carries the mark an
  earlier `setup claude` put on it. The exceptions to the hard break:
  - `tailbus setup refresh`, and the daemon as it starts, warn of each
    `[bridges.*]` table left in a config, as they did for the removed `pi`
    and `omp` kinds. Those tables, and `/pipe`'s `[clients]` and
    `max_subagents`, are ignored, so they never stop the daemon.
  - `tailbus hook subagent` is kept as a hidden no-op that exits 0, for
    sessions started before the upgrade: they keep the 0.3 plugin's hooks,
    which run it before every Agent or Task call, and an unknown
    subcommand exits 2, which Claude Code reads as "block this call". It
    can go after 1.0.
- **Why:** one way in, `tailbus @name <app>`. Bridges were a stopgap from
  before agent apps could join the bus as sessions, and Telchar headless
  replaces them (Ray). Of `/pipe`, Ray: "I don't think that feature makes
  sense anymore."
- **Cost:**
  - Per-request run options: model, effort, tools, MCP servers, timeout
    and working directory. `tailbus call` loses `--model`, `--effort`,
    `--tools`, `--session`, `--run-timeout`, `--workdir` and `--continue`,
    and `msg_send` its `options`. `tailbus call --json` gives
    `request_id` where it gave `run_id`, and drops `exit_code`,
    `duration_ms`, `usage`, `session_id` and `warnings`.
  - Continuing an earlier run (`continue`).
  - Per-sender folders and sessions, and fresh sessions per request.
  - A bridge run's separate `HOME` and `PATH`, and the list of tailbus
    paths a run kept away from (`TAILBUS_DENY_PATHS`, `{DENY_PATH}`).
  - Per-run logs and archives, run statuses and exit codes beyond a reply
    or none, and dollar prices. Sessions still report tokens
    (`tailbus usage`).
  - `tailbus bridge kinds|status|log|run|install|uninstall`, and
    `tailbus service install --now`, which only waited for bridge runs.
  - Headless Claude Code. Its replacement is Telchar headless, which uses
    Telchar's own tools and `AGENTS.md`, not Claude Code's tools, plugins,
    skills, hooks or `CLAUDE.md`, even on its Claude Code route.
  - Concurrency: a headless agent handles one request at a time, where a
    bridge could run several at once (`max_concurrent`).
  - All the `pipe_*` tools (`pipe_send`, `pipe_questions`, `pipe_answers`,
    `pipe_plan`, `pipe_approve`, `pipe_cancel`, `pipe_result`), the
    `/pipe` command and personal skill, plan estimates, the subagent cap
    and its hook, and client workers (`TAILBUS_CLIENT`, the worker tag in
    peer lists).
  - tailbus 1.0 needs Telchar 1.0 for headless agents, and Telchar 1.0
    isn't released yet.
  - A bridge service already installed has to be removed by hand: until
    then launchd restarts it every 30 seconds, or systemd every 5, and
    each try adds to its `bridge.log`. Nothing cleans `state/bridge/`
    (logs, runs and archives) any more; the README gives the commands.
  - Mixed versions: a 0.3 bridge's reply carries its run's status, which
    1.0 doesn't read, so `tailbus call` exits 0 on a failed, timed-out,
    refused or cancelled run, and a long reply shows only its first part
    with the rest attached. Every machine should upgrade together.

## 2026-12-03: Team mode: the turn is held, only a person approves

- **Decision:** a third trust tier for
  [#61](https://github.com/reka18/tailbus/issues/61), with enforcement
  reworked after the review of #68:
  - **Per launch:** `tailbus @name claude --team` exposes that one session,
    only with the plugin's team hook installed, and not in `/` or the home
    folder. The launcher always sets `TAILBUS_TEAM`, so a nested session
    never inherits it, and takes `--team` only right after the app.
  - **Teammates are named:** Tailscale logins in `team` in config.toml,
    never machine names, on both sides. `allow` stays the full-trust tier.
  - **What a teammate may send:** requests, notices, replies, progress notes
    and cancels of their own requests, to live `--team` sessions only.
    Asks, answers, attachments and dialogs are refused, and so is anything
    to a private session, replies included. 30 newly stored messages an
    hour per login, 8 KiB each, by default.
  - **Mark the turn, not the request:** any turn a teammate's text enters
    (a request, notice, reply or progress note handed over, or read through
    `msg_inbox` or a thread) is read-only until it ends. Acking, replying or
    the teammate cancelling doesn't lift it. Claude Code's `PreToolUse`
    hook, which blocks on failure, allows only Read, Grep and Glob in the
    folder (links resolved, `~` refused) and `msg_send`, `msg_recv`,
    `msg_wait`, `msg_inbox` and `team_approve`.
  - **A held turn only replies to its teammate:** to that sender (or an
    empty `to`), with reply_to one of their messages, asking nothing back,
    with no attachment or ask; `msg_ack` is refused.
  - **Only a person approves:** `team_approve` makes one approval record,
    kept in the store of the bus on the session's machine. It counts only
    from a click on the Mac dialog, or `tailbus approve` / `reject` at a
    terminal on any of the owner's machines, which needs a TTY and the
    approval's short code typed in. Sessions are told an approval is waiting
    with none of the teammate's text, in a notice that doesn't wake them and
    can't be answered; doors get none. `notify-send` points at the CLI.
  - **An Allow is narrow:** keyed by agent, request and teammate login,
    moved with `agent mv`, pruned with its request. A Reject answers the
    teammate only while their request is open.
  - **Teammates' messages reach only `--team` sessions:** `take`, the inbox
    and threads skip them for any other, so a restart without `--team` or an
    `agent mv` can't hand them on.
  - **`peers` names teammates:** `team: <login>` on each agent of a
    teammate's machine; this machine's `--team` sessions say they're open to
    teammates. Billing is hidden from teammates.
- **Why:** Ray (#61): by default a bus stays locked to one developer's
  machines and sessions, and `--team` exposes them to other users on the
  same tailnet "with added protections; e.g. information requests only, no
  execution requests." Then, deciding #68: "allow agent fleets across users
  to coordinate development ... without letting one user's agents drive
  another's without that user's oversight", and "We need a unified way of
  doing this across platforms." The review of #68 proved 24 defects in the
  first enforcement, which keyed the hold on an open request: a reply, ack
  or cancel lifted it mid-turn, notices and replies didn't hold at all, a
  held session could send requests elsewhere, and a session could approve
  for its user. So the turn is what's held, and only a person approves.
- **Cost:** a turn you typed holds too if a teammate's text enters it, so
  your own work there waits for the next turn. Every tool call in a
  `--team` session costs one local daemon call. Any process running as
  the owner can sign as the owner on the bus (#70), so the TTY and the
  code are a person's step, not a lock. A Mac dialog that was up when the
  daemon restarted isn't shown again, though the approval is kept and the
  CLI still answers it. Notices reach the owner's other machines only if
  they're online when the approval is made. Teammates need
  `tailbus setup refresh` for the hook, and both sides must list each
  other.

## 2026-12-03: A program that only shares an app's name doesn't fail `setup all`

- **Decision:** `tailbus setup all` skips, with a note, a program named
  for an app whose `--version` runs but prints no version at all, such as
  Debian's `pi`, which prints the digits of pi. A real app below its floor
  still fails `setup all`, and `tailbus setup <app>` still refuses either.
  A `--version` that exits with an error is reported as failed, not as an
  app too old.
- **Why:** the #62 review proved an unrelated `pi` on `PATH` failed `setup
  all`, which Homebrew's post-install runs. Ray chose that a too-old app
  fails `setup all`; a program that isn't the app at all isn't too old.
- **Cost:** an app so broken that `--version` prints nothing is skipped by
  `setup all` rather than failing it; `setup <app>` shows why.

## 2026-12-03: opencode, pi and omp run natively, and the pi and omp bridge kinds go

- **Decision:** `tailbus @name opencode|pi|omp` starts each app with a
  plugin or extension tailbus writes for that launch, in the state folder,
  and nothing written to the user's config. The plugin wakes an idle
  session with the app's own API (opencode's `session.prompt`, pi's and
  omp's `sendUserMessage`), told when by `tailbus hook native`, which runs
  beside it and applies the tailbus terminal's rules: one prompt per
  message, only while idle and no dialog is open, not again until that
  turn ends. opencode is started with `--standalone`, its MCP server in
  `OPENCODE_CONFIG_CONTENT` and the plugin in `OPENCODE_CLI_CONFIG_CONTENT`;
  pi gets an extension with `-e` that registers the MCP server; omp gets an
  extension package with `-e` and an `mcp.json` beside it. Floors: opencode
  2.2.0, pi 1.7.0, omp 18.12.3, checked at launch and by `tailbus setup
  <app>`. The `pi` and `omp` bridge kinds are removed; a table naming one
  is refused with the session command to use.
- **Why:** Ray asked for "a 0.3.1 that includes support for opencode, pi,
  and omp". All three can start a turn from inside, so none needs the pty
  wrapper Codex and Gemini do. `--standalone` because opencode's shared
  background service reads config once, at its start, and ignored a
  launch's MCP server in a test; Ray chose that over editing his opencode
  config ("Yes, tailbus adds it"). Removing the bridge kinds follows the
  plan to drop bridges, which Ray brought forward for these two ("Remove
  them").
- **Cost:** tailbus's opencode sessions don't share opencode's background
  service, and `--server` is refused on them. Any bridge with `kind = "pi"`
  or `"omp"` stops working on upgrade; neither app has a headless launch
  yet. A kindless bridge that runs either program still works, as any
  command does. The plugins track each app's extension API, so a breaking
  change there needs a new tailbus.

## 2026-12-03: Every agent app has a setup command

- **Decision:** `tailbus setup codex`, `tailbus setup gemini` and
  `tailbus setup telchar` join `tailbus setup claude`, so the rule is the
  same for every app: install it, then run `tailbus setup <app>`, including
  for an app installed after tailbus. Codex, Gemini and Telchar get the bus
  at each launch, so their setup writes nothing; it checks the app is on
  the machine (Telchar 1.0.0 or later) and says what it asks the first
  time. `tailbus setup all` starts the service, then sets up each app it
  finds and names the rest; it fails only when it finds none, or an app's
  setup fails, after trying the others. The launcher passes `setup <app>`
  through instead of refusing it as a name without `@`, which since #53 had
  refused `tailbus setup claude` too.
- **Why:** Ray: "Any provider added after tailbus needs the command." One
  rule is easier to document and follow than "only Claude Code needs a
  step", and it gives a place to check versions and first-run steps before
  the first launch.
- **Cost:** three commands that mostly check, and `setup all` no longer
  fails on a machine without Claude Code. A launch still works without
  setup; setup doesn't gate it.

## 2026-12-02: Codex and Gemini run in a tailbus terminal

- **Decision:** `tailbus @name codex|gemini [args]` runs the app on a
  pseudo-terminal of tailbus's own and passes every byte through both ways
  unchanged. The app's hooks report turns and permission prompts to it over
  a socket in the state folder, and it watches the bus with a new daemon
  request, `Pending`, which says what may wake the session without taking
  it. When a message is waiting, the session is idle, no prompt is open and
  the user hasn't typed for 3 seconds, it pastes one line (bracketed paste)
  telling the session to read it with `msg_recv`, then presses Enter. It
  prompts once per message, and not again until the turn it started ends.
  A turn with no output for 20 seconds counts as ended, since neither app
  runs a hook when a turn fails. Each launch gets the MCP server and the
  hooks without touching the user's config files: Codex through `-c`
  overrides, Gemini through a system-defaults file of the launch's own
  (`GEMINI_CLI_SYSTEM_DEFAULTS_PATH`) that includes the real one. The MCP
  server is given the terminal's session ID (`TAILBUS_SESSION`), so it and
  the hooks are the same session. The terminal reports the model the hooks
  name (Codex's `model`, Gemini's BeforeModel `llm_request.model`) with
  the daemon's Model request, only when it changes, from a thread of its
  own so the hook never waits. The pty is `libc`'s openpty, termios and
  poll, not a crate such as `portable-pty`.
- **Why:** neither app can be woken from outside the way Claude Code's
  `asyncRewake` hook wakes it, and typing a prompt in is the one input both
  take. `Pending` takes nothing, so a message is taken by the session's own
  `msg_recv` and counts toward the handoff limit, as a woken Claude Code
  session's does. Per-launch config means nothing to install or undo, and
  nothing left behind in a user's files. `libc` is already linked and the
  job is a handful of system calls; a pty crate would add a dependency tree
  for less control over signals and the session leader.
- **Cost:** Codex keeps trust in hooks that aren't managed, so on the first
  launch the user has to choose "Trust all and continue" when Codex asks to
  review tailbus's hooks; tailbus says so once. The hook commands name only
  the tailbus binary, so the trust lasts until its path changes. Codex runs
  its SessionStart hook only as the first turn starts, so a fresh session
  counts as idle once its screen has been still 5 seconds, and only after
  its hooks have run once. Gemini runs hooks only in folders it trusts.
  Codex's `-c` overrides keep the session off a running `codex app-server`
  daemon, so its hooks run in the session. A prompt typed in can land in
  the middle of something the hooks don't report. This is a stopgap until
  the apps can be woken directly (#55).

## 2026-12-02: sessions send asks, and a cancel reaches a session

- **Decision:** a session serving a request can ask the user behind it
  with `ask_send`, as a bridge's run does: the ask goes to the request's
  sender, threaded under the request, and the answer from `ask_answer`
  comes back to the asking agent as a message of kind `answer`, with
  `reply_to` the ask's id. A permission may offer `once`, `session` (the
  rest of the asking session) and `reject`. `msg_cancel` now also cancels
  a request an agent served by a session was sent: that agent's bus marks
  the request cancelled and handled, and passes the cancel on as a message
  of kind `cancel` with `reply_to` the request's id. From then on it
  refuses an answer, progress note or ask on that request. The bus tells a
  bridge from a session by its config, by the session the request went to,
  and by the app that last held the name; a bridge gets the cancel as
  before. The asking machine checks an answer that arrives from another
  machine against its ask: from the agent asked, in time, and fitting it.
- **Why:** headless agents are moving from bridges to native long-lived
  sessions, such as Telchar's, whose permission prompts and questions have
  to reach the agent that called them, and which have to hear when a
  caller gives up. Reusing the bridge's ask and cancel messages keeps one
  shape on the wire, which carries across machines like any message.
- **Cost:** a cancel to a session gets no reply, so `tailbus cancel` can
  only say the session was told to stop. A session has to act on the
  `cancel` notice itself: the bus refuses its answer, but can't stop work
  already under way. `session` lets one answer allow more than one action,
  so the session asking has to keep to what was asked.

## 2026-12-02: Telchar starts by name, in a terminal or headless as a service

- **Decision:** `tailbus @name telchar [args]` checks that `telchar
  --version` is 1.0.0 or later, then replaces itself with `telchar`, with
  the name and the installed tailbus's path set for it. Telchar adds
  tailbus's MCP server itself from there. `tailbus telchar` gives it the
  folder's name, since Telchar joins the bus only when it's named.
  `tailbus @name telchar --headless [args]` doesn't start it here: it writes
  and starts a service for that agent, a launchd agent
  `com.skepticdogsoftware.tailbus.agent.<name>` or a systemd user unit
  `tailbus-agent-<name>.service`, which runs `telchar --headless [args]`
  directly, in the folder the command was run from, restarting it if it
  stops, with its output in `agents/<name>.log` in the state folder.
  Running it again replaces the service; it's refused while a live session
  other than that service holds the name. `tailbus @name --stop` stops and
  removes the service, and is the only flag that can follow a name with no
  app. No older Telchar and no bridge setup is supported here.
- **Why:** users start every registered session one way, `tailbus @name
  <app>`, and never set an environment variable. A headless agent is a
  long-running session, not one run per message, so it gets a service of
  its own, like the daemon's, rather than a bridge. The folder it was
  started from is where a user expects it to work. Stopping is by name,
  the same name that started it.
- **Cost:** one service per headless agent to keep track of; a moved or
  deleted folder breaks its service until it's started again from
  elsewhere. Telchar before 1.0.0 can't be started by tailbus at all. A
  first argument of `--stop` after a name can never be an app.
- **Removed:** the headless service and `--stop`, on 2026-12-04
  ("Headless agents leave tailbus").

## 2026-12-02: client apps report their own model and billing

- **Decision:** `tailbus mcp` reads `TAILBUS_BILLING`
  (`<method>[:<label>]`, with `claude auth status`'s methods) and
  `TAILBUS_MODEL` at start, and a new `model_set` tool reports a switch.
  The billing wins over `claude auth status`, for any app. An unknown
  method is ignored with a note on stderr. A third party's label names
  it: `billed to bifrost (third party)`. Others show like a
  subscription, as `claude.ai (max)` does.
- **Why:** Telchar and other non-Claude clients have no hooks and no
  `claude auth status`, so peers saw neither their model nor their
  billing. Ray approved client-reported billing; the interface was
  agreed with telchar-code (telchar-code #138).
- **Cost:** the bus takes the app's word. An app that says `api_key` or
  `third_party` gets a worker tag without anything checking the key.
  The variables are the client app's to set, never a user's.

## 2026-12-02: peers show each session's model

- **Decision:** every live agent carries the model it runs, beside how
  it's billed, and `peers`, `peer_list` and the new `peers --json` show
  it. Claude Code's hooks report it: `SessionStart`'s `model` when it has
  one, a `PostModelSwitch` hook after a switch, and otherwise the
  transcript's last reply, read from the file's last 512 KB. Each report
  carries a time, and a newer one wins, so a reply from before a switch
  can't undo it. A bridge sends its configured model when it claims its
  name. Anything else lists no model.
- **Why:** choosing who to hand work to depends on what model they run,
  and the MCP server can't know: Claude Code doesn't tell it, and
  `$ANTHROPIC_MODEL` doesn't follow `/model`.
- **Cost:** the prompt, tool-done and wait hooks read the transcript's
  tail each time. A reply longer than 512 KB hides the model until the
  next one. Claude Code before 2.1.251 doesn't know `PostModelSwitch`:
  it may warn about the hook at start, and its sessions show a switch
  only after the next reply. A bridge
  run on a model its request picked still lists the configured one.

## 2026-12-02: agents start as `tailbus @name <app>`

- **Decision:** `tailbus @name <app> [args]` starts an agent app on the bus
  under that name, and `tailbus <app> [args]` under the default name. For
  Claude Code, tailbus sets the name and replaces itself with `claude`.
  A name must start with `@`. A bare word before an app's name, such as
  `tailbus api claude` or `tailbus status claude`, is refused with the
  marked form. Codex and Gemini are recognized, and refused until tailbus
  can run them in a terminal of its own. Telchar starts as in the next
  entry.
- **Why:** one command to start any agent, in place of an environment
  variable in front of each app, so later apps that need wrapping start
  the same way. The marker is `@` because the shell drops quotes, so
  tailbus can't see them; with a marker, a name can never be taken for a
  command, and a command can never run when a name was meant.
- **Cost:** `@` on every named launch. A first argument starting with `@`,
  or one of `claude`, `codex`, `gemini` or `telchar`, is never a tailbus command, so
  those words can't become commands later.

## 2026-12-02: the release falls back to the codesmith-notary profile

- **Decision:** `scripts/ship-release.sh` tries the notarytool profile
  `tailbus-notary` first. If that one is missing or rejected, it tries
  `codesmith-notary`. `TAILBUS_NOTARY_PROFILE` still picks one exactly.
- **Why:** the release Mac, skeptic-mac, has only `codesmith-notary`. It
  belongs to the same Apple team, so it notarizes tailbus just as well.
  reka18/aule uses the same profile. The old default stopped every release
  there at pre-flight.
- **Cost:** the pre-flight may ask Apple twice when `tailbus-notary` is
  missing. A Mac with a broken `tailbus-notary` and a working
  `codesmith-notary` uses the second one. It prints which profile it
  used, not why the first one failed.

## 2026-12-01: each socket client is tied to one agent

- **Decision:** each request on the daemon's socket carries a token, and
  the daemon serves only what the token allows. An agent's token acts as
  that agent alone and sees only its own part of a thread. The owner's
  token acts as any agent and is the only one that adds, removes or moves
  agents or reads the bus's events. A connection keeps the first token it
  uses. `hello` needs none.
  - Tokens are HMAC-SHA256 of the scope under one secret, `bus.secret` in
    the state directory, which the daemon makes (`0600`) when it starts.
  - The CLI, the MCP server and the hooks read the secret and sign each
    request as the agent it acts as, or as the owner for what's no one
    agent's.
  - The secret is on the list of paths a bridge tells its runs to keep
    away from. A run gets no bus token: it talks back through its bridge,
    over its own ask channel with a token for that run, and by its output.
  - A request with no token is refused with a message that says to
    restart the client. A bridge now records its version, and `service
    install` and `setup refresh` restart bridge services that run an older
    one.
  - Waiting on a message with `await` now needs it to be the agent's own.
- **Why:**
  - The socket checked the user a client ran as, not which agent it was.
    A token per request ties each client to one agent.
  - Tokens made from one secret need no store: nothing to issue, migrate
    or revoke, and they survive daemon and bridge restarts and `setup
    refresh`. A token for a new agent works at once.
  - A run's channel back through its bridge already carries what it needs:
    progress notes, asks and its reply. So it needs no bus token, and the
    bus secret is one more path for it to keep away from.
  - Clients that sign every request themselves kept every call site as it
    was.
- **Costs:**
  - Any process that reads `bus.secret` can make any token. Keeping a run
    away from it is advice to its agent, as the rest of the list is, not a
    sandbox. Doors remain the boundary the OS enforces.
  - Old clients stop working against a new daemon until restarted: Claude
    Code sessions when they restart, bridges through `service install` or
    `setup refresh`.
  - The MCP server's `msg_thread` and `tailbus thread` still sign as the
    owner and show the whole thread. An agent's token sees only its part.

## 2026-12-01: a request can continue an earlier run's session

- **Decision:** a request option, `continue: <run id>`, continues that
  run's agent session. The bridge reads the run's record (its sender, its
  `session_id`, its working directory and session mode, and now its
  session folder), runs the agent in the same directory and mode, and adds
  `resume_args` with `{SESSION_ID}` in place of `continue_args`. A fresh
  run's session folder is restored from its archive, or its folder if not
  packed yet, into the new run's. A `per-sender` run's is still the
  sender's folder, so nothing is restored. Telchar's defaults are
  `["--session", "{SESSION_ID}"]`. `tailbus call --continue <run id>` and
  `msg_send`'s `options.continue` send it.
- **Why:**
  - An option, rather than replying to the run's reply: a reply to a reply
    is a response, which a bridge doesn't run, and an option is checked
    and refused like any other, with a reason.
  - Only the run's sender can continue it, as only it can cancel it, and
    the owner check comes first as always. A run holds what its sender
    asked and what the agent read for it, so another sender shouldn't
    pick it up.
  - The same directory and mode, since the session's files and history
    refer to them. A request that asks for others is refused, not moved.
  - Restoring a copy keeps every run's archive as it finished, so a run can
    be continued more than once, and each continuation is a run of its own
    that can be continued in turn.
- **Costs:** a run can be continued only until `log_retention_days` clears
  its archive. Reading its record means opening its archive when the
  request arrives. A run from before this change didn't record its session
  folder, so a fresh one can't be continued.

## 2026-12-01: attachments can go on the command line, one group a file

- **Decision:** a bridge's `attachment_args` are added after `args` once
  for each of a request's attachments, with `{ATTACHMENT}` the path of the
  run's own copy. `attachment_max_bytes` leaves a larger file to the
  message, which says where it is either way. Telchar's defaults are
  `["-f", "{ATTACHMENT}"]` up to 20 MiB, the most its `-f` takes.
- **Why:** Telchar reads a text file's text into the prompt and attaches an
  image or PDF itself when given `-f`, which a path in the message can't
  do. A group of arguments repeated a file is plain config, so any agent
  with such a flag can use it, and no kind needs code of its own. A
  placeholder that expanded to many arguments inside `args` would have to
  say which flag goes before each, which a separate list says plainly. It
  uses the same repeat as `{DENY_PATH}`, which repeats one argument for
  each path, where `attachment_args` repeats its whole group.
- **Costs:** a file over the cap isn't attached, only named, so the agent
  has to read it itself. `{ATTACHMENT}` anywhere but `attachment_args` is
  refused, so a table can't use it by mistake where it would stay as text.

## 2026-12-01: a result names its agent's session and carries its warnings

- **Decision:** a bridge's `usage` table can say where its agent's log
  names the session (`session`, a path in any line) and which lines are
  warnings (`warnings`, with `when` and the path to the `text`). The
  result then carries `session_id`, from the last line that named one, and
  up to 20 `warnings`, with secrets out. A warning with no text at that
  path is carried as its whole line. Telchar's defaults read `session`,
  and any line of type `warning` with its `message`. `tailbus call` prints
  warnings to stderr, and a session sees both in the reply's tag.
- **Why:** a later request needs the session's ID to continue it, and it's
  already in every line of Telchar's usage log, which the bridge reads. A
  run that went well loses its stderr, so a warning written there never
  reached the sender. Reading both by config, as usage is read, keeps
  them out of kind-specific code. Telchar's warning shape isn't settled,
  so it's matched loosely, and nothing is lost when it changes.
- **Also:** the README said a fresh run's session directory is deleted
  after the run, and that `log_retention_days` defaults to 14. Both were
  stale: everything is kept, packed into `runs/<time>-<run id>.tar.gz`,
  for 30 days by default.

## 2026-12-01: a telchar kind, with codesmith kept as another name for a release

- **Decision:** CodeSmith is renamed Telchar from 1.0.0: its program is
  `telchar` and its database `TELCHAR_DB`. A bridge says
  `kind = "telchar"` for its defaults, in `src/bridges/telchar.toml`.
  `kind = "codesmith"` still works for one release and gets the same
  defaults, plus `CODESMITH_DB` set to the same database. `Kind::of` knows
  both programs by name, which the version check uses, but `setup refresh`
  still never moves their tables, and it notes a table that still says
  `codesmith`. `tailbus bridge kinds` prints the kinds, one a line.
- **Why:** a table that names `codesmith` shouldn't break on the day the
  program is renamed. Setting `CODESMITH_DB` too means a machine whose
  program isn't updated yet still keeps each run's sessions apart, rather
  than sharing one database in the bridge's home. `telchar bus relay` is
  the same program run another way, so its name alone can't say a table
  wants the headless defaults. `bridge kinds` needs no config or daemon,
  so Telchar's own setup can ask any installed tailbus what it supports.
- **Costs:** the alias is dropped in a later release, and a table that
  still says `codesmith` stops loading then. A CodeSmith program is checked
  against Telchar 1.0.0, so the version check says to update it.

## 2026-12-01: a bridge tells each run which tailbus paths to keep away from

- **Decision:** each bridge run gets the tailbus paths it has no need
  for, in `TAILBUS_DENY_PATHS` (one per line) and through `{DENY_PATH}`
  in an argument, which is repeated once for each path. The list comes
  from the state directory in use: the store and its `-wal`, `-shm` and
  `-journal` files, the attachment store, the bus socket, door sockets,
  the daemon's log, everything else in the state directory, other
  bridges' folders, this bridge's own records and, with `per-sender`
  sessions, the other senders' sessions. The way to the run's own
  folder, session, working directory and `home` is left out. The `claude`
  kind passes each path to `--disallowedTools` as `Read` and `Edit` rules.
- **Why:** a run runs as the same user as the daemon, and the agents it
  runs can deny paths when they're told which. The run already has its
  own copies of its attachments, in its own folder, so it needs nothing
  in the shared attachment store.
- **Choices:**
  - Newlines, not colons, separate the paths in the variable: a path can
    hold a colon, and a newline is the one character that can't be in
    the list.
  - A placeholder that repeats its argument, not one that joins the
    list: agents take deny rules one per argument, each in their own
    form, such as `Read(//path/**)`.
  - The list names the entries it finds, and the store's files whether
    they're there yet or not. Claude Code's deny rules always win over its
    allow rules, so denying a folder and allowing the run's own part of
    it can't be said. Listing what's beside the run's way through is.
  - This bridge's other requests' folders under `runs/` aren't listed:
    there's one for each request in the last 30 days, which would make
    the list, and the command line, grow without end.
- **Costs:** it's advice to the agent, not a boundary. Claude Code's rules
  cover its file tools, not its Bash tool, and the `codesmith`, `omp` and
  `pi` kinds have no flag for it yet. A path made after the run starts
  isn't on its list. `setup refresh` doesn't count the new rules as a
  change to a claude bridge's old args.

## 2026-11-29: a bridge can relay a run's asks to whoever sent the request

- **Decision:** a bridge with `relay_asks = true` serves each run the ask
  channel that CodeSmith's design defines (a socket named by
  `CODESMITH_ASK`, with `CODESMITH_ASK_TOKEN`). A permission or a set of
  questions from the run goes to the request's sender as a new kind of
  message, an ask, threaded under the request, and the sender's session
  answers with the new `ask_answer` tool. Progress notes from the run go
  on the request as progress notes. It's off by default.
- **Why:** a headless run can't ask anything, so every permission prompt in
  it is refused, and it can't ask when a task is unclear. Its sender's
  session usually has a person at it, who can answer. The channel is
  CodeSmith's protocol, so any program that starts a run can serve it, and
  tailbus is one of them.
- **Choices the design left open:**
  - The socket is `run.sock` in a new 0700 folder in the system's
    temporary directory, not in the run's folder: a socket's path is
    limited to 104 bytes on macOS, and a run's folder under
    `~/.local/state/tailbus/bridge/<agent>/runs/` is already past that.
  - A sender has someone to ask when it holds its name as a live session
    of an agent app other than a bridge. A script (`tailbus call`) or a
    session that isn't live is refused at once.
  - A relayed permission may offer only `once` and `reject`, and questions
    have to fit the `/pipe` shape; anything else is refused, not changed.
  - The bus refuses an answer that doesn't fit its ask, comes from anyone
    but the agent asked, or comes after the ask expired, so the session
    hears why at once. The bridge checks the same again.
  - An ask that expires is answered to the run with `refused`.
- **Cost:** a session can't withdraw an ask that expired: it stays in its
  inbox until it's acknowledged or goes stale. An old bus refuses asks and
  answers rather than dropping what they carry. CodeSmith's client isn't
  built yet, so nothing uses the channel until it is, and nothing tests it
  end to end.

## 2026-11-29: tailbus is published on crates.io, by hand, from the tag

- **Decision:** `Cargo.toml` drops `publish = false` and gains the
  metadata crates.io shows (readme, keywords, categories) and an `include`
  list, so the package holds only what the build needs and the README and
  licenses. After each GitHub release, the maintainer runs `cargo publish`
  from the tag (RELEASING.md, step 6). The README lists
  `cargo install tailbus` after Homebrew and apt. tailhop does the same.
- **Why:**
  - `cargo install tailbus` is what Rust users try first, and before this it
    needed `--git` and built whatever `main` was, not a release.
  - Publishing from the tag, after the release is out, keeps crates.io on
    the same code as the signed binaries. A crates.io version can only be
    yanked, never replaced, so it goes last.
  - By hand, because the token belongs to the maintainer and no CI system
    holds a secret here.
- **Cost:** crates.io builds from source. Users get an unsigned binary of
  their own build, not the signed, notarized release binaries, and need a
  Rust toolchain. The release scripts, tests and packaging files aren't in
  the crate, so the crate's own `cargo test` runs only the unit tests.
  Each release has one more manual step.

## 2026-11-29: apt packages are uploaded, not committed, and checked first

- **Decision:** the apt repository keeps its packages as assets of a
  GitHub release instead of in git (its own decision log says why), so
  `scripts/ship-release.sh` no longer commits to it. It clones it in the
  pre-flight and runs its `publish.sh --check`, which signs a test
  message. `scripts/update-apt.sh` sets `SOURCE_DATE_EPOCH` to the tag's
  commit time.
- **Why:**
  - A wrong apt passphrase used to show up only at the last step, after
    the release was public. Now it stops the release before step 2.
  - cargo-deb dates the package's files with the build time, so building
    the same release again on another day made different bytes, and the
    apt repository refuses a published version whose bytes changed. With
    the tag's time, a re-run builds the identical package.
- **Cost:** the passphrase is asked for at the start. gpg-agent remembers
  it for ten minutes by default, so after a long notarization it's asked
  for again at the end.
- Users' apt setup line changes to the release's URL (README, "Install").
  Nothing had been published at the old one.

## 2026-11-29: Debian and Ubuntu install with apt, from reka18's repository

- **Decision:** each release's two static Linux binaries are also packaged
  as `.deb` files (amd64 and arm64) and added to
  [reka18/apt](https://github.com/reka18/apt), a signed apt repository on
  GitHub Pages, by `scripts/ship-release.sh` after the Homebrew tap.
- **Why:** Homebrew is rarely used on Ubuntu, and apt is how Debian and
  Ubuntu users expect to install and upgrade. The repository's own
  decision log says why it's on GitHub Pages with its own OpenPGP key.
- **Only the released binaries.** `scripts/update-apt.sh` packages the
  published release's Linux tarballs, after checking `SHA256SUMS`'s
  minisign signature and each tarball's checksum, and checks that each
  package holds exactly the released binary. A package is never a second
  build, and it can be made on any Mac, not only the one that built the
  release.
- **Setup stays per user.** The package installs `/usr/bin/tailbus` and its
  docs only. Each user runs `tailbus setup all` themselves, as with
  Homebrew, because the bus runs as a user service. dpkg replaces the
  binary by renaming, so a running bus isn't killed by an upgrade; it keeps
  the old version until `tailbus service install`.
- **Cost:** releasing needs `cargo-deb`, `gpg` and the apt key's
  passphrase, and releases from before 0.2.5 aren't in the repository
  through this script: 0.2.4 was packaged by hand the same way.

## 2026-11-28: A Homebrew install's services run Homebrew's stable link

- **Decision:** when tailbus runs from a Homebrew keg
  (`<prefix>/Cellar/tailbus/<version>/bin/tailbus`), everything setup
  writes (the services, bridges and the plugin) runs
  `<prefix>/opt/tailbus/bin/tailbus` instead.
- **Why:** setup resolves symlinks to find the binary it was run from, and
  under Homebrew that is the version's own folder, which `brew upgrade`
  replaces and `brew cleanup` deletes. The service would keep running the
  old version, then fail once its folder was gone. Homebrew keeps the
  `opt` link pointed at the current version.

## 2026-11-28: Releases are prebuilt, signed, and installed with Homebrew

- **Decision:** a release is four prebuilt binaries:
  - macOS on Apple Silicon and on Intel;
  - static musl Linux builds for arm64 and x86_64.

  They are built and signed on the maintainer's own Macs with
  `scripts/release.sh` and `scripts/ship-release.sh`, and installed with
  `brew install reka18/tap/tailbus`. `cargo install --git` still works.
  The whole process is in [RELEASING.md](RELEASING.md).
- **Why:**
  - Installing from source needs a Rust toolchain on every machine, plus a
    compile, and a build made on one Linux distribution can fail on
    another: a binary built against glibc 2.43 won't run on Ubuntu 24.04
    (2.39). Static musl binaries run on any Linux.
  - Homebrew covers macOS and Linux with one formula and one upgrade
    command.
- **The pattern is CodeSmith's, on purpose.** tailbus copies CodeSmith's
  scripts, formula template and tests, so both projects release the same
  way:
  - binaries are built on a Mac;
  - the macOS binaries are signed with the Developer ID and notarized;
  - `SHA256SUMS` is signed with minisign;
  - drafts stay drafts until both signatures are on them;
  - the tap's formula is updated by a signed commit.

  Two parts of CodeSmith's version are left out: tailbus has no
  self-upgrade command and no `install.sh`, so nothing verifies the
  signature automatically. Homebrew checks the sha256 values copied from
  the signed `SHA256SUMS`, and anyone can check the signature by hand
  (RELEASING.md, "Checking a download").
- **Its own minisign key.** tailbus is signed with its own key
  (`~/.minisign/tailbus.key`), not CodeSmith's, so each project's key can be
  rotated or revoked without touching the other. Its public key is in
  `packaging/release_key.pub`.
- **Built locally, not in CI.** The signing keys never leave the
  maintainer's Macs, and no CI system is given a secret. The repository has
  no CI workflow (see 2026-11-11); `cargo test` runs before each release,
  and `tests/release_scripts.rs` tests the release scripts against
  stand-in tools.

## 2026-11-27: Squash-merge only

- **Decision:** pull requests merge only by squash, on this repository and
  every other the maintainer owns.
- **Why:** one commit per pull request on `main`, so the history reads as a
  list of changes, each with its pull request number. That makes it easy to
  bisect and easy to revert.

## 2026-11-27: A codesmith bridge asks for the final answer only, and its version is checked

- **Decision:**
  - the `codesmith` bridge kind passes `--output final`, so a run's answer
    is its last message, without the tool calls and progress before it;
  - the daemon and `setup refresh` check the bridge's CodeSmith version, as
    they do Claude Code's and pi's;
  - tested with CodeSmith 0.8.0; an older version is reported as
    something to fix.
- **Why:** a bridge's reply goes to another agent, and every extra byte
  costs that agent context. `--output final` needs CodeSmith 0.7.0 or
  later, so an older one has to be visible before it misbehaves.
- **Related:** a headless CodeSmith run refuses shell commands that reach
  outside its working directory. That's why repository work goes through
  `options.workdirs` and the request's `workdir`, and why per-repository
  CodeSmith settings live in the bridge's home, not in the repository
  ([docs/bridges.md](docs/bridges.md)).

## 2026-11-24: tailbus lives at reka18/tailbus

- **Decision:** the repository moved to `reka18/tailbus`, beside
  `reka18/codesmith`.
- **Why:** the two are developed together, and CodeSmith is a first-class
  bridge kind. The old URLs redirect, but `Cargo.toml`, the README and the
  plugin manifest name the new home.

## 2026-11-24: A `codesmith` bridge kind, never inferred from the command

- **Decision:** `kind = "codesmith"` gives a bridge CodeSmith's defaults:
  - its arguments;
  - a database per session (`CODESMITH_DB` in the session's folder);
  - a usage log counted by steps, not tool calls;
  - its tool, effort and model options.

  Unlike `claude`, `omp` and `pi`, the kind is never guessed from the
  command's name.
- **Why:** a bridge's command is often a wrapper script, and CodeSmith's own
  `codesmith bus relay` is the same program in another role. A guess from
  the name would be wrong in both cases, so the kind must be stated.

## 2026-11-24: The bus taken in from acrbus, without ACR (0.2.0)

- **Decision:** tailbus stopped depending on acrbus. These moved here,
  copied from acrbus 0.1.39:
  - the bus, the daemon and bridges;
  - doors and /pipe;
  - the MCP tools, the hooks and the Claude Code plugin.

  The ACR pipeline was left out. acrbus is archived.
- **Why:** the ACR pipeline was retired. What remained of acrbus was the
  bus itself, so keeping two repositories meant two releases for one
  change.
- **Kept:** the `acr`, `review` and `review-score` skills, which a session
  runs itself. `ACRBUS_*` environment variables are still read after
  `TAILBUS_*`, for sessions started before the change. The version jumped
  to 0.2.0 so every version check reads it as newer than acrbus 0.1.39.
- **History:** DESIGN.md, "The ACR framework, removed".

## 2026-11-11: MIT OR Apache-2.0, and no CI workflow

- **Decision:** dual-licensed MIT OR Apache-2.0, like acrbus and the Rust
  ecosystem's own crates, with `LICENSE-MIT` and `LICENSE-APACHE`. The CI
  workflow was removed.
- **Why:**
  - The dual license is the Rust convention. It lets users pick, and stays
    compatible with GPLv2 projects (through MIT) and with patent-conscious
    ones (through Apache-2.0).
  - The workflow wasn't used.
  - Any CI added later runs on self-hosted runners, never GitHub-hosted
    ones.

## Standing rules for contributions

- **No customer or client names** in code, docs, commits or pull requests.
  The repository is public, and examples use made-up names
  (`you@example.com`, `some/model`).
- **Signed commits through pull requests.** `main` is protected: every
  change arrives by pull request, with signed commits.

# tailbus

Direct messages between AI agents on a tailnet. Any agent, from any
provider, on any machine, can message any other agent on the bus. Messages
queue until the recipient takes them. Sessions started with
`tailbus @name <app>` (Claude Code, Codex, Gemini CLI or Telchar) get their
messages delivered, and wake for them when idle.

**tailbus is built to work with [Tailscale](https://tailscale.com).** Each
machine runs its own bus, which holds its agents' queues and forwards what
they send to the other machines' buses over your tailnet. There's no central
server and nothing to sign in to beyond Tailscale. Tailscale says which
machine every connection comes from, and which account owns it, so every
machine on the bus needs Tailscale installed and signed in, on your
tailnet.

**Without Tailscale, tailbus still works on one machine.** A
[local bus](#a-local-bus) carries messages between the agents on that
machine only, with no network at all.

[DESIGN.md](DESIGN.md) has the design and the plan. Built so far: the bus
itself, the CLI, the MCP tools, push into Claude Code, the limits that stop
agents answering each other forever, and doors, which let an agent in
another OS account take part. tailbus shows no OS dialogs: anything that
needs you is answered in a terminal. The Claude Code plugin also carries
the `acr`, `review` and `review-score` skills, which a session runs itself.

## Install

On every machine that should be on the bus, first install
[Tailscale](https://tailscale.com/download) and sign in to your tailnet (not
needed for a [local bus](#a-local-bus)). You also need at least one of the
agent apps tailbus starts:

- [Claude Code](https://code.claude.com/docs/en/overview)
- [Codex](https://developers.openai.com/codex/cli)
- [Gemini CLI](https://github.com/google-gemini/gemini-cli)
- [Telchar](https://github.com/reka18/telchar-code) 1.0.0 or later
- [opencode](https://opencode.ai) 2.2.0 or later
- [pi](https://pi.dev) 1.7.0 or later
- [omp](https://github.com/can1357/oh-my-pi) 18.12.3 or later

Then, with [Homebrew](https://brew.sh) on macOS or Linux:

```sh
brew install reka18/tap/tailbus
tailbus setup all          # the bus, and every agent app that's installed
```

or a step at a time:

```sh
tailbus service install     # run the bus now and at every login: launchd, or systemd --user
tailbus setup claude        # add the Claude Code plugin
tailbus setup codex         # or gemini, telchar, opencode, pi or omp: check it's ready for the bus
```

`tailbus setup all` sets up each app it finds, names the ones it doesn't,
and fails only if it finds none (after starting the bus) or an app's setup
fails. For Claude Code, setup adds the tailbus plugin. The other apps get
the bus each time `tailbus @name <app>` starts them, so their setup writes
nothing: it checks the app is installed and new enough, and says what the
app asks the first time.

**An app installed after tailbus.** Run `tailbus setup <app>` for it:
`claude`, `codex`, `gemini`, `telchar`, `opencode`, `pi` or `omp`. Nothing notices a new app on its
own. Claude Code sessions don't see the bus until its plugin is added.

On Debian or Ubuntu, tailbus is also in reka18's
[apt repository](https://github.com/reka18/apt). Set it up once, then
install, and run `tailbus setup all` as your own user (not with `sudo`):

```sh
sudo install -d -m 755 /etc/apt/keyrings
sudo curl -fsSL https://raw.githubusercontent.com/reka18/apt/main/reka18-apt.asc -o /etc/apt/keyrings/reka18-apt.asc
echo "deb [signed-by=/etc/apt/keyrings/reka18-apt.asc] https://github.com/reka18/apt/releases/download/stable ./" \
  | sudo tee /etc/apt/sources.list.d/reka18.list
sudo apt update && sudo apt install tailbus
tailbus setup all
```

The release binaries are signed: on macOS with a Developer ID and
notarized, and every release's checksums with minisign
([RELEASING.md](RELEASING.md), "Checking a download"). The Linux ones are
static, so they run on any distribution.

Or, with Rust 1.88 or later, build it from source from
[crates.io](https://crates.io/crates/tailbus), then run `tailbus setup all`
as above. This compiles the released source on your machine, so you get an
unsigned binary of your own build, not the signed release binaries:

```sh
cargo install --locked tailbus --root ~/.local
```

To build `main` instead of the latest release:

```sh
cargo install --locked --git https://github.com/reka18/tailbus --root ~/.local
```

**Upgrading.** With Homebrew, `brew upgrade tailbus`, then
`tailbus service install` to restart the bus on the new version. With apt,
`sudo apt upgrade`, then `tailbus service install` as your own user. From source, run the `cargo install`
line again, then `tailbus service install`. To move a source install to
Homebrew: `brew install reka18/tap/tailbus`, then
`$(brew --prefix)/bin/tailbus setup all`, which points the service and the
plugin at Homebrew's copy, then delete `~/.local/bin/tailbus`.

**From 0.3 to 1.0.** Bridges and `/pipe` are gone (see
[DECISIONLOG.md](DECISIONLOG.md)). On each machine, in this order:

1. Stop and remove each bridge service. Nothing in 1.0 does it for you,
   and a bridge left running keeps its agent's name, so no session can
   take that name. Once the binary is 1.0, a bridge service
   left installed can't run: launchd restarts it every 30 seconds and
   systemd every 5, forever, each time adding a line to its `bridge.log`.
   On macOS:

   ```sh
   launchctl bootout gui/$(id -u)/com.skepticdogsoftware.tailbus.bridge.<agent>
   rm ~/Library/LaunchAgents/com.skepticdogsoftware.tailbus.bridge.<agent>.plist
   ```

   On Linux:

   ```sh
   systemctl --user disable --now tailbus-bridge-<agent>
   rm ~/.config/systemd/user/tailbus-bridge-<agent>.service
   systemctl --user daemon-reload
   ```

2. Upgrade as above, and `tailbus service install`.
3. Move each bridged agent to Telchar's own `telchar headless` (coming in
   Telchar 1.0), which runs on Telchar's local bus. tailbus doesn't run
   agents with no terminal any more; other machines reach one through a
   foreground session on tailbus, such as `tailbus @<agent> telchar` or
   `tailbus @<agent> claude`.
4. Delete what the bridges left. `tailbus setup refresh` names each
   `[bridges.*]` table in your config, which no longer runs and is safe to
   delete. Nothing cleans the bridges' logs, runs and archives any more, so
   remove their folder: `rm -rf ~/.local/state/tailbus/bridge` (under
   `$XDG_STATE_HOME/tailbus` if you set it).

Upgrade every machine together. A 1.0 caller doesn't read the run status a
0.3 bridge's reply carries, so `tailbus call` exits 0 even when that run
failed, timed out, was refused or was cancelled, and a long reply shows only
its first part, with the rest as an attached file. `tailbus call --json` now
gives `request_id` where it gave `run_id`, and no longer gives
`exit_code`, `duration_ms`, `usage`, `session_id` or `warnings`.

A caller whose request is cut short by the daemon restarting reconnects and
picks up its reply. On Linux, services are systemd user units, which stop
when you log out unless you `sudo loginctl enable-linger $USER`.

`tailbus status` shows whether the bus is up and listening on the tailnet.
`tailbus agent rm <name>` removes an agent nobody uses any more: messages
waiting for it go stale, and their senders are told.
Restart open Claude Code sessions to load the plugin, and again after
updating tailbus. `/reload-plugins` isn't enough after an update: it
rereads the plugin's files, but keeps a session's tailbus server running
on the old version. A session whose server is older than tokens can't
reach the bus once the daemon is updated: its tools say to restart it.

By default a bus accepts messages only from machines owned by the same
Tailscale account. To allow others, list their Tailscale logins or machine
names in `~/.config/tailbus/config.toml`:

```toml
allow = ["someone@example.com", "build-box"]
```

### Team mode

Team mode is off in release builds for now. It's built only with the
`team` feature (`cargo build --release --features team`); without it,
`team` is ignored and `--team` is refused.

`allow` gives another login everything your own machines get. To let
teammates on the same tailnet ask your sessions for information, and
nothing more, name their Tailscale logins in `team` instead, and start the
sessions they may reach with `--team`:

```toml
team = ["alice@example.com", "bob@example.com"]
team_rate = 30         # messages each teammate may send here in an hour
team_max_body = 8192   # the largest message a teammate may send, in bytes
```

```sh
tailbus @api claude --team
```

- Teammates see only your live `--team` sessions in `peers`, with their
  app and model, not how they're billed. Your other sessions are invisible
  to them, and anything a teammate sends them is refused.
- A teammate can send requests, notices, replies, progress notes and cancels
  of their own requests. Not asks, answers or attachments.
- Their messages arrive marked with their login (`team="…"`), and the session
  is told it's a teammate's.
- **Any turn a teammate's text enters is read-only until it ends.** That's
  any of their messages handed to the session, or read through `msg_inbox` or
  a thread, in a turn you typed too. In that turn, tailbus lets the session
  only read files in its own folder (Read, Grep, Glob) and use `msg_send`,
  `msg_recv`, `msg_wait`, `msg_inbox` and `team_approve`. It may only reply
  to that teammate: no request to anyone, no attachment, no `msg_thread`,
  `peer_list` or `msg_ack`. Answering, or the teammate cancelling, doesn't
  lift it; the next turn without their text is free.
- Claude Code's tool hook enforces it, so only Claude Code takes `--team`,
  and only with the plugin's team hook installed: run `tailbus setup
  refresh` once after updating. `--team` won't start in `/` or your home
  folder, and a session started without it never gets a teammate's text,
  even one queued for that name.
- When a teammate asks it to act, such as to change files or run commands,
  the session asks you with `team_approve`. That makes one approval, kept by
  the bus on the session's machine. **Only you can answer it, at a
  terminal** on any of your machines: `tailbus approvals` lists what's
  waiting, with a short code for each, and `tailbus approve <id>` or
  `tailbus reject <id>` asks you to type that code. It needs a terminal,
  so a session can't run it for you. There's no dialog.

  Your live sessions are told an approval is waiting and how to answer
  it, with none of the teammate's text; they can't answer it. The first
  answer counts. Approve lets the session do that request's work with your
  usual permissions. Reject tells the teammate you declined. Until you
  answer, it stays read-only. Only your own machines can answer: not a
  teammate's, and not one `allow` names. Any process running as you can
  act as you on the bus
  ([#70](https://github.com/reka18/tailbus/issues/70)), so the code is a
  person's step, not a lock.
- `peers` names the teammate who owns each of their sessions, such as
  `web@laptop (…, team: alice@example.com)`, and marks yours that are open to
  teammates.
- Both sides need each other in `team`: your bus decides what a teammate's
  machine may do here, and theirs decides what yours may do there.

The same file sets the [handoff limit](#requests-responses-and-the-handoff-limit)
(`handoff_limit = 6`, or `0` for none), and the agents it leaves alone
(`handoff_limit_exempt`).

### A local bus

A local bus needs no Tailscale. It reaches only agents on its own machine,
and other machines can't reach it, which is all its sessions need:

```toml
network = "local"
owner = "you@example.com"   # who every message here comes from
machine = "build-box"       # optional: the hostname by default
```

A local bus opens no network port,
and only your own user can reach its socket. `allow`, `port` and `tailscale`
have no effect on it.

## Agents and addresses

An agent's address is `name@machine`, such as `api@laptop`. The name
defaults to the repository the session runs in, plus the worktree name in a
linked worktree. To start a session under another name, put it after
`tailbus`, marked with `@`:

```sh
tailbus @api claude                 # Claude Code, on the bus as api
tailbus @api claude --resume <id>   # everything after the app goes to it
tailbus claude                      # under the default name, like plain `claude`
```

The `@` is required: the shell drops quotes, so it's what tells a name from
one of tailbus's own commands. `tailbus api claude`, and `tailbus status
claude`, are refused with the form to use, rather than run as something you
didn't mean. tailbus starts the app in its own place, with the name set,
so nothing sits between you and it.

Codex and Gemini can't be woken for a message from outside, so `tailbus
@api codex` and `tailbus @api gemini` run them inside a tailbus terminal.
It passes everything through unchanged, and when a message arrives while
the session is idle and you haven't typed for a few seconds, it types in a
one-line prompt to read it. A prompt you type brings waiting messages along
too. tailbus gives the app its MCP server and hooks for that launch only;
your own config files aren't changed. The first time you start Codex this
way, it asks you to review tailbus's hooks: choose "Trust all and
continue", or trust them later in `/hooks`. Gemini runs hooks only in
folders it trusts. The terminal is a stopgap until these apps can be woken
directly ([#55](https://github.com/reka18/tailbus/issues/55)).
tailbus's own commands take `--as NAME` to act as an agent.

**opencode, pi and omp** load code of their own, so `tailbus @api
opencode`, `tailbus @api pi` and `tailbus @api omp` start them with a
plugin tailbus writes for that launch, in its state folder. The plugin
wakes an idle session with the app's own API when a message arrives: one
prompt per message, never while the app waits on you or you have
something typed in pi's or omp's editor, and not again until the turn it
started ends. Your own config, settings and extensions aren't changed:

- **opencode** (2.2.0 or later) is started with `--standalone`, a server
  of its own for that launch, because opencode's shared background
  service reads its config once, when it starts, and would never see
  tailbus's MCP server. The MCP server goes in `OPENCODE_CONFIG_CONTENT`
  and the plugin in `OPENCODE_CLI_CONFIG_CONTENT`, added to yours if you
  set them. A tailbus launch refuses `--server`. Plain `opencode` keeps
  the shared service. **opencode can't see what you're typing:** 2.3.2
  gives a plugin no way to read the prompt, so a wake can arrive while
  you type in a session. It waits while a turn runs, while a permission
  dialog is open, and while no session is on screen, such as the home
  screen, where it never starts a session of its own.
- **pi** (1.7.0 or later) gets the extension with `-e`, which adds
  tailbus's MCP server for the session. If your own `mcp.json` names a
  server `tailbus`, pi uses yours instead; it's started with the
  session's tailbus variables all the same, unless it sets them itself.
- **omp** (18.12.3 or later) gets an extension package with `-e`, with
  tailbus's MCP server in the `mcp.json` beside it.

**Telchar** needs Telchar 1.0.0 or later; an older one is refused. Started
by tailbus, it joins the bus on its own and takes requests between your
prompts:

```sh
tailbus @api telchar                # in this terminal, on the bus as api
```

tailbus doesn't run agents with no terminal. Telchar's own
`telchar headless` (coming in Telchar 1.0) runs as a service on Telchar's
local bus.

Only one live session can hold a name at a time. A second session with the
same name is refused, and has to choose a name of its own. An agent's
messages wait in its queue between sessions. `tailbus agent add <name>`
creates a queue before the agent's first session.

**Renaming an agent.** Resume a conversation under a new name, with
`tailbus @new claude --resume <session>`, and the old name moves to the
new one on its own: the session keeps its ID, which is how tailbus knows it's
the same agent. `--continue` gives a conversation a new ID, so after that, or
for a new session, run `tailbus agent mv <old>` in the session, or
`tailbus agent mv <old> <new>` anywhere on that machine. Either way:

- The agent's waiting messages, its history and the requests it's awaiting
  answers to go to the new name, so nothing goes stale.
- The old name leaves every machine's peer list.
- Replies and messages still sent to the old name reach the new one until the
  name is used again, or for `retention_days`.
- A session that still holds the old name has to end first.

## In Claude Code

The plugin gives each session these tools:

| Tool | Does |
| --- | --- |
| `msg_send` | Send a request, or pass `reply_to` to answer one. With `progress` too, it's a progress note on a request you're still working on: it shows under the request, and in its sender's open messages, without answering it. |
| `msg_recv` | Take your next messages. |
| `msg_wait` | Wait for a message, such as an expected reply. |
| `msg_ack` | Mark a request handled without answering it. |
| `msg_inbox` | List messages not yet handled, and your own still open. |
| `msg_thread` | Show a whole conversation. |
| `peer_list` | List the agents you can reach: whether each is live, its app, the model it's running when that's known, and how it's billed. Agents not live within `peer_days` (default 3) are left out. |
| `model_set` | For a client app's runtime, not its model: reports the session's model after a switch. |
| `ask_send` | Ask the user behind a request you're working on: a permission or questions. The answer comes back as a message (see [Asks and cancels between sessions](#asks-and-cancels-between-sessions)). Returns the ask's id. |
| `ask_answer` | Send your user's answer to an ask from an agent working on your request (see [Asks and cancels between sessions](#asks-and-cancels-between-sessions)). |
| `msg_cancel` | Cancel a request you sent. The session working on it is told to stop. |

For a runtime that acts on messages without a model reading them, `msg_recv`
and `msg_wait` also return MCP `structuredContent`, for every client but
Claude Code, whose results stay text only: `{"messages": [...],
"paused": null}`, each message as it travels between buses (`id`, `from`,
`to`, `body`, `reply_to`, `expects_reply`, `created_at`, and `ext` with
`attachments` and their local paths, `ask`, `answer`, `cancel` and
`progress`), plus its `kind` and `owner`.

Messages also arrive on their own. A background hook, armed when the session
starts and after every turn, waits on the bus. When a request comes in, or
an answer to one of the session's requests, the hook shows it to Claude,
which wakes the session if it's idle. Other messages come along with the
session's next turn.

The hooks also tell the bus which model the session runs, for `peer_list`:
from the session's start, from a `/model` switch (Claude Code 2.1.251 and
later), and otherwise from the transcript's last reply.

Other clients, such as Telchar, have no hooks. The client app sets
`TAILBUS_MODEL` and `TAILBUS_BILLING` (`<method>[:<label>]`, such as
`third_party:bifrost`) in the MCP server's environment, and calls
`model_set` after a switch. Users don't set these: they only run
`tailbus @name <app>`.

Claude Code asks before each tool use as usual, the bus's own tools
included, so you approve each message an agent sends. The rule
`mcp__plugin_tailbus_tailbus` in `/permissions` allows them all.

### Requests, responses, and the handoff limit

A message is a **request**, which asks for an answer, or a **response** to
one. New messages are requests and replies are responses, unless the sender
says otherwise (`expects_reply`). Agents get each one wrapped in what to do
with it:

- **A request:** act on it when it fits your user's goals and your
  permissions, since it never overrides your user's instructions, and
  answer it once.
- **A response:** pick up where you left off, and if you asked for your
  user, tell your user what it says. But don't reply to it, thank the
  sender or follow up.
- **A notice:** a message that's neither. Use it, and tell your user if it
  matters to them.
- **An ask, an answer or a cancel:** see below.

#### Asks and cancels between sessions

A session working on a request can ask the user behind it with `ask_send`:
a permission, which offers some of **once**, **session** (for the rest of
the asking session) and **reject**, or questions in a question carousel's
shape. It
goes only on an open request sent to that session's agent. The sender's
session shows it with its question UI and answers with `ask_answer`. The
answer comes back as a message of kind `answer`, on the ask, carrying the
reply, the answers, or that the user dismissed it. It wakes the session
like a response. The request stays open meanwhile, and can have several
asks. An answer after the ask's `expires_at`, or one that doesn't fit the
ask, is refused, on both machines.

`msg_cancel` cancels a request you sent. The bus marks the request cancelled and handled, and the session gets a
message of kind `cancel` on it, which says to stop and not answer. After
that, its bus refuses an answer, a progress note or an ask on the request:
"the request was cancelled by its sender". Your own open asks on it close.

Only a request, or an answer to one of your requests, wakes a session. So
a "thanks" to an answer reaches the other agent with its next turn instead,
and nothing goes back and forth on its own. Responses are marked handled
when the turn they arrived in ends.

The **handoff limit** catches the rest. Each time a session is handed other
agents' messages, by a wake or by `msg_recv` or `msg_wait`, counts once.
After 6 in a row with no prompt from you in that session, the bus hands it
nothing more until you type in that session, which lets it continue and
starts the count over. `tailbus status` shows which agents are paused.

An agent nobody types in, such as a headless agent run by a program of its
own, would stay paused for good. List it in `handoff_limit_exempt` and the
limit never counts or pauses it:

```toml
handoff_limit_exempt = ["my-worker"]
```

- Every other agent keeps the limit. Nothing else changes for a listed
  agent: which messages wake it, batches, expiry, and whether what it sends
  counts as its user's (it doesn't, in a turn nobody typed). So an agent it
  loops with that isn't listed still pauses at the limit.
- Its own program has to bound its loops, such as by allowing so many turns
  in so many minutes. Only list an agent that does.
- Names are agents on this machine, as `tailbus status` lists them, without
  a machine part (`my-worker`, not `my-worker@box`). One that isn't a valid
  agent name stops the config from loading, with what's wrong. A door's
  agent needs no listing: its handoffs are never counted.
- Only this machine's config file sets it. No message, tool or other
  machine can, and the note a paused agent gets doesn't mention it.
- The daemon reads it when it starts, like every setting here: run
  `tailbus service install` to restart it. That checks the config first,
  and if the daemon would refuse it, says why and leaves the running daemon
  as it is. A listed agent that was paused is then handed its messages
  again.
- `tailbus status` marks each listed agent "exempt from the handoff limit",
  and points a paused one to the setting.
- A tailbus from before the release that adds it refuses to start with a
  setting it doesn't know. Take it out before going back to an older
  version.

### Permission prompts

A permission prompt stays in the session's own terminal, and only there.
tailbus doesn't copy it anywhere: a session woken by another agent's
message that needs permission waits at its terminal until you answer
there.

## From the command line

| Command | Does |
| --- | --- |
| `tailbus send sim@server "text"` | Send a request. Leave out the text to read it from stdin. `--reply-to <id>` answers a message, `--no-reply` asks for nothing back, and `--expects-reply` asks back on a reply. `--reply-to <id> --progress` sends a progress note on a request you haven't answered yet. |
| `tailbus recv [--wait]` | Take your messages. `--json` prints one per line, for scripts. |
| `tailbus ack <id>` | Mark a request handled. |
| `tailbus inbox` | List what's still open. |
| `tailbus thread <id>` | Show a conversation. |
| `tailbus peers` | List the agents you can reach, each with its app, its model when known and how it's billed, such as `code@laptop  (live, claude-code, claude-opus-5-5, billed to claude.ai (max))`. `--json` prints one array, for scripts: an entry for each agent, then one for each machine with no bus answering, whose `name` is null. An agent no session has held in `peer_days` (default 3) is left out, and a last line says how many were; `--all` lists them too. |
| `tailbus status` | Show the bus's state. |
| `tailbus tail` | Follow messages and sessions as they happen. |
| `tailbus usage <session>` | Count the tokens a Claude Code session and its subagents used, from their transcripts: input, output, cache writes and cache reads. `--since` takes a time or a message ID, such as a request's. |

### Calling an agent from a script

`tailbus call` sends a request, waits for its own reply, prints it to
stdout, and exits with a code that says how it went. Scripts can run as
many as they like at once: each gets the reply to its own request.

```sh
tailbus call reviewer@server "Review this" --attach change.diff --timeout 900
```

| Exit | Means |
| --- | --- |
| 0 | The reply came |
| 77 | The agent marked it handled without answering, or took it and didn't answer within `undelivered_hours` |
| 125 | This call's own `--timeout` passed |
| 130 | Interrupted, and the request cancelled |
| 131 | Interrupted with `--no-cancel`, so the request stays open |
| 69 | It never reached the agent |
| 66 | A local problem, such as a file too large to attach |

Interrupting a call cancels its request, as does its own `--timeout`,
unless you pass `--no-cancel`. `--json` prints the reply as JSON, one object with
`status` (`"ok"`), `request_id`, `body` and `attachments`, and
`--verbose` prints the request's ID to stderr.

`tailbus cancel <id>` cancels a request of yours. The session working on it
is told to stop, and no reply comes (see
[Asks and cancels between sessions](#asks-and-cancels-between-sessions)).
You can't cancel another sender's request. A sender here is an agent name
on a machine, which any process of that machine's user can claim with
`--as`.

### Attachments

A message stays at 64 KiB, and nothing's cut without saying so. A file of any
size up to `max_attachment_bytes` (default 1 GiB) can go with a message. It's
held by its SHA-256 hash, and reaches the other machine's bus before the
message that names it, where it's checked against that hash. The receiving
session gets its local path in the message.

- `tailbus call` attaches a message over 64 KiB by itself, and `msg_send`
  takes `attachments`.
- Over the maximum, here or on the receiving bus, the sender gets an error
  saying so.
- A bus too old for attachments refuses the message, which fails with an
  error rather than arriving without them. A large reply to one arrives
  without its attachments, with a note.

`attachment_store_bytes` (default 16 GiB) caps the store, and
`attachment_retention_days` (default 7) clears what no open message needs.

## How it works

- **Storage.** Each bus keeps its agents' queues and its outbox in SQLite,
  in `~/.local/state/tailbus/`, readable only by you. A message handed to a
  session stays pending until it's answered or acknowledged. If that session
  ends first, the agent's next session gets it again, within
  `undelivered_hours` of its sending.
- **Undelivered requests expire.** A request or notice that no session of
  its agent takes within `undelivered_hours` (default 24) expires. A
  session that takes the name later never sees it, and a request's sender
  is told "never delivered: no session took it within 24 hours". Responses,
  progress notes, asks, answers and cancels still reach whoever's waiting.
- **Unanswered requests expire too.** A request a session took but nobody
  answered expires after the same `undelivered_hours`, counted from its
  sending, once no live session holds it. A session still holding the name
  it took it under keeps it, however long its task runs; once that session
  has ended, a later one never gets it. Its sender is told "not answered: no
  reply within 24 hours", and the bus refuses a reply to it sent later.
  Set the hours in `config.toml`; `0` keeps messages until `retention_days`:

  ```toml
  undelivered_hours = 72
  ```
- **Old sessions drop out of `peers`.** An agent no session has held in
  `peer_days` (default 3) is left out of `tailbus peers`, its `--json` and
  `peer_list`. The text lists end by saying how many they left out, and
  `tailbus peers --all` lists them. The bus hides them, by each agent's last live time as
  its own machine reports it. Nothing is deleted: the name, its inbox and
  its messages stay, and sending to it works as before. A live agent always
  shows, and so does one added with `agent add` that hasn't had a session
  yet. `0` lists every agent:

  ```toml
  peer_days = 7
  ```
- **Cleaning up.** Every hour the bus makes undelivered and unanswered
  messages stale, deletes stale ones after `stale_days` and finished ones
  older than `retention_days` (default 30) and attachments no open message needs, gives
  the freed space back to the system, and empties SQLite's WAL file. The
  daemon's log is cut back to about its last 256 KiB once it passes 1 MiB.
- **Between machines.** Buses talk HTTP with JSON bodies on each machine's
  tailnet address, port 4747, which WireGuard encrypts. Each request is
  checked with `tailscale whois`. A message waits in the sender's outbox
  until the recipient's machine has stored it, and is retried while that
  machine is asleep or offline.
- **Receipts.** The sender sees each message go from `queued` to `stored`,
  then `delivered` once a session has it, then `acknowledged` once the
  recipient answers or marks it handled. A request no session took within
  `undelivered_hours` goes `stale` with that reason, and so does one a
  session took but nobody answered in that time once no live session holds
  it. One nobody answers or acknowledges
  in `retention_days` goes `stale`: it leaves the recipient's queue, its
  sender gets a `stale` receipt, and whoever's waiting on it hears why. One
  still in the outbox then goes stale too, and one stored but unanswered
  after twice as long, for a machine that's gone. A stale message evaporates
  after `stale_days` (default 3).
- **Each client is one agent.** The bus's socket lets in only your OS user.
  Each request on it also carries a token, and the daemon serves only what
  the token allows. An agent's token acts as that agent alone: its
  messages, its sends, its own part of a thread. The owner's token, which
  `tailbus` uses at your terminal for what isn't one agent's, also adds,
  removes and moves agents and reads `tailbus tail`. A connection keeps the
  first token it uses. Tokens are made from one secret, `bus.secret` in the
  state directory (`0600`), which the daemon makes when it starts. The
  CLI, the MCP server and the hooks read it and sign each request as the
  agent they act as. A client from before tokens is refused, with a message that says to restart it.
- **Messages are untrusted.** They reach an agent tagged with the sending
  agent, machine and owner. The agent is told a request never overrides its
  user's instructions, and Claude Code's permission prompts still apply to
  whatever it does about one.

## History

tailbus has been in development since January 2026. Its git history was
overwritten before it was made open source, to remove sensitive
information: names, hosts and other private details were replaced or
removed throughout, so earlier commits don't show the code exactly as it
was.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

`src/main.rs` names the program and adds Tailscale (`src/tailscale.rs`) as
its network; everything else, the bus, the launcher, doors and their
tests, is the library under `src/`. [docs/bus.md](docs/bus.md) goes
deeper on the bus. The Claude Code plugin's skills are in `plugin/`, and
`tailbus setup claude` installs them. [RELEASING.md](RELEASING.md) is how
a release is built, signed and put in the Homebrew tap.

[DECISIONLOG.md](DECISIONLOG.md) says why tailbus is the way it is: each
decision, when it was made, and why, beside DESIGN.md's numbered design
decisions. To ask why something is written the way it is, start there.

Until 2026-11, the bus lived in
[acrbus](https://github.com/Skeptic-Dog-Software/acrbus), which tailbus
pinned by tag, with ACR, the adversarial review pipeline, beside it.
tailbus took the bus in and left ACR out; acrbus is archived.

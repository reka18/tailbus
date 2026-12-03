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
agents answering each other forever, permission alerts on your Macs,
[`/pipe`](#pipe), which hands a whole task to an agent on another machine
and gets back a reviewed result, [bridges](#headless-agents), which answer
messages with a headless agent such as Telchar or Claude Code, and doors, which let an
agent in another OS account take part. The Claude Code plugin also carries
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
`tailbus service install` to restart the bus on the new version (it waits
for bridge runs under way, below). With apt, `sudo apt upgrade`, then
`tailbus service install` as your own user. From source, run the `cargo install`
line again, then `tailbus service install`. To move a source install to
Homebrew: `brew install reka18/tap/tailbus`, then
`$(brew --prefix)/bin/tailbus setup all`, which points the service and the
plugin at Homebrew's copy, then delete `~/.local/bin/tailbus`.

**Bridges restart on an update.** The daemon refuses a client that sends no
token, as an older tailbus doesn't. So `tailbus service install`, and
`tailbus setup refresh`, also restart each bridge service that runs an
older tailbus. A bridge you run yourself, rather than as a service, needs
restarting by hand.

**Updates wait.** `tailbus service install` and `tailbus bridge install`,
which an update runs, first wait for bridge runs under way to finish, up to
half an hour, so an update never throws a call away. `--now` restarts at
once. A caller whose request is cut short by the daemon restarting anyway
reconnects and picks up its reply. On Linux, services are systemd user
units, which stop when you log out unless you `sudo loginctl enable-linger
$USER`.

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
  of their own requests. Not `/pipe` tasks, run options, asks, answers,
  attachments, or answers to your dialogs.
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
  the bus on the session's machine. **Only you can answer it**:
  - **Allow** or **Reject** on the dialog on your Mac;
  - or at a terminal on any of your machines: `tailbus approvals` lists
    what's waiting, with a short code for each, and `tailbus approve <id>`
    or `tailbus reject <id>` asks you to type that code. It needs a
    terminal, so a session can't run it for you.

  Your live sessions are told an approval is waiting and how to answer
  it, with none of the teammate's text; they can't answer it. On Linux,
  `notify-send` points at the command too. The first answer counts and
  the rest close. Allow lets the session do that request's work with your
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
(`handoff_limit = 6`, or `0` for none), and `alerts = false` stops this Mac
showing tailbus's dialogs. A `[clients]` table tags
[clients' workers](#pipe) here, such as `work = "acme"`, and
`max_subagents = 5` caps the subagents a `/pipe` task runs at once.
`[bridges.<agent>]` tables set up [headless agents](#headless-agents).

### A local bus

A local bus needs no Tailscale. It reaches only agents on its own machine,
and other machines can't reach it, which is all its sessions and
[bridges](#headless-agents) need:

```toml
network = "local"
owner = "you@example.com"   # who every message here comes from
machine = "build-box"       # optional: the hostname by default
```

Each bridge's `owner` must match `owner`. A local bus opens no network port,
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
tailbus @api telchar --headless     # with no terminal, as a service
tailbus @api --stop                 # stop and remove that service
```

`--headless` runs Telchar as a service of its own (a launchd agent on macOS,
a systemd user unit on Linux) in the folder you ran it from. It starts at
login, restarts if it stops, and writes to `agents/api.log` in tailbus's
state folder. Running it again replaces it. It's refused while a live
session holds the name. `--stop` leaves the agent's queue and history.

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
- Another machine's `/pipe` worker still knows the task's sender by the old
  name, so approve or cancel a task in flight before renaming.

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
| `peer_list` | List the agents you can reach: whether each is live, its app, the model it's running when that's known, and how it's billed. |
| `model_set` | For a client app's runtime, not its model: reports the session's model after a switch. |
| `ask_send` | Ask the user behind a request you're working on: a permission or questions. The answer comes back as a message (see [Asks and cancels between sessions](#asks-and-cancels-between-sessions)). Returns the ask's id. |
| `ask_answer` | Send your user's answer to an ask from an agent working on your request: a headless run or a session (see [When a run needs to ask](#when-a-run-needs-to-ask)). |
| `msg_cancel` | Cancel a request you sent. A bridge kills its run; a session is told to stop. |
| `pipe_send`, `pipe_questions`, `pipe_answers`, `pipe_plan`, `pipe_approve`, `pipe_cancel`, `pipe_result` | The steps of a [`/pipe`](#pipe). |

For a runtime that acts on messages without a model reading them, `msg_recv`
and `msg_wait` also return MCP `structuredContent`, for every client but
Claude Code, whose results stay text only: `{"messages": [...],
"paused": null}`, each message as it travels between buses (`id`, `from`,
`to`, `body`, `reply_to`, `expects_reply`, `created_at`, `pipe`, and `ext`
with `attachments` and their local paths, `ask`, `answer`, `cancel`,
`progress` and `result`), plus its `kind` and `owner`.

Messages also arrive on their own. A background hook, armed when the session
starts and after every turn, waits on the bus. When a request comes in, or
an answer to one of the session's requests, the hook shows it to Claude,
which wakes the session if it's idle. Other messages come along with the
session's next turn.

The hooks also tell the bus which model the session runs, for `peer_list`:
from the session's start, from a `/model` switch (Claude Code 2.1.251 and
later), and otherwise from the transcript's last reply. A bridge lists the
model in its config.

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
the asking session) and **reject**, or questions in the `/pipe` shape. It
goes only on an open request sent to that session's agent. The sender's
session shows it with its question UI and answers with `ask_answer`. The
answer comes back as a message of kind `answer`, on the ask, carrying the
reply, the answers, or that the user dismissed it. It wakes the session
like a response. The request stays open meanwhile, and can have several
asks. An answer after the ask's `expires_at`, or one that doesn't fit the
ask, is refused, on both machines.

`msg_cancel` cancels a request you sent. For an agent a session serves,
the bus marks the request cancelled and handled, and the session gets a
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
nothing more, and a dialog on its Mac offers **Keep waiting** or **Let them
continue**. Typing in the session also lets it continue, and starts the
count over. `tailbus status` shows which agents are paused.

### Permission alerts

A session woken by another agent's message may need permission for
something, with nobody at its terminal. So the bus also shows the prompt as
a dialog on your Macs, with **Deny**, **Allow** and **Allow for session**.
Your answer goes back to the session, and the first answer from any Mac
wins.

- **When:** at once, if another agent's message started the session's
  turn. In a turn you started, only after the prompt has waited at its
  terminal for a minute (`ask_after_secs`).
- **The terminal still works.** Its own prompt stays open, and answering
  there withdraws the alerts.
- **Allow for session** adds only the allow rule the dialog names, such as
  `Bash(npm test)`, until that session ends. For a file outside the
  session's project, it also gives access to that folder, which the dialog
  names along with its machine. It never switches the session's mode.
- **Which Macs:** this one, and the bus on each of your other online Macs,
  meaning machines owned by your own Tailscale account, not ones you only
  allowed. Set `alerts = false` in a Mac's config to keep dialogs off it.
  Its prompts and pauses then show on your other Macs.

Only a click on a dialog can answer an alert. Neither agent can, and
nothing on the bus's socket can either. Question carousels and plan
approvals stay at the terminal, since only you can answer those.

### /pipe

```
/pipe [--model <model>] [--effort <level>] <client or agent@machine> <task>
```

Hands a task to a **worker**, another Claude Code session, usually a
client's and billed to that client's API key. The worker does all the work.
Your session coordinates, so your own plan pays only for that.

1. **The worker asks first, every time.** Its clarifying questions,
   including which ACR dimensions to review, come back as a question
   carousel for you. Your agent never answers them for you.
2. **You approve its plan, every time.** The worker then sends its plan:
   how many subagents research and build, the ACR dimensions and rounds,
   and the model and effort. Its bus adds an estimate of the tokens it will
   use, low, expected and worst, from what earlier tasks used. You approve
   up to the worst case, ask for a smaller plan, or cancel, in a carousel.
   Your agent can't approve it for you: the bus refuses an approval unless
   you just answered a carousel or typed in the session.
3. **The work, then ACR.** The worker builds the result in subagents, then
   has fresh reviewers attack it one dimension at a time, for up to 3
   rounds (the `acr` skill has the method). A hook on the worker refuses
   to start a subagent before the plan is approved, or once the task has
   used the approved tokens. The worker can then send a plan for what's
   left, which you approve the same way, or stop and send what's done.
4. **The result comes back:** what was done, the review of each dimension,
   where reviewers disagreed, and the model and effort that actually ran.
   It also has the tokens the worker and its subagents used, which tailbus
   counts from their transcripts, so the agent doesn't report them itself.
   Your agent shows it as it came, then its own interpretation, labeled as
   its own.

To ask the worker something about the result, just ask your agent. To stop
a task partway, ask your agent to cancel it: the worker starts no more
subagents, and sends back what it has done.

- **Just `/pipe`** asks for the worker, model and effort in a carousel,
  then for the task.
- **Model and effort** default to the worker's own model at `xhigh`.
  `--model` takes `opus`, `sonnet`, `fable` or a model ID, and `--effort`
  takes `low` to `max`.
- **Workers.** Start a worker's session with `TAILBUS_CLIENT=<client>`, or
  list it under `[clients]` in its machine's config. The tag holds only
  while `claude auth status` says the session is billed to an API key.
  `peer_list` shows each worker's client and billing, or why its tag was
  refused. `/pipe` sends only to a live session.
- **At most 5 subagents at once** on any task. The hub's bus sends its
  `max_subagents` with each task, and the worker keeps to the smaller of
  that and its own. The same hook refuses a subagent past the cap, and the
  worker starts it once another finishes.
- **Estimates** start from the first run across machines, about 12.5
  million tokens per subagent on Opus at `xhigh`, until the worker has
  finished tasks of its own on the plan's model and effort. They're token
  counts only, never prices.
- **Hub sessions,** the ones that aren't workers, offer to `/pipe` work
  that's clearly a client's instead of doing it.
- **The handoff limit** doesn't count messages sent from a turn you
  started, or right after you answered a carousel. The sending bus marks
  them, not the agent.

The plugin's own command is `/tailbus:pipe`. `tailbus setup claude` also
installs `~/.claude/skills/pipe`, so `/pipe` works as typed.

## From the command line

| Command | Does |
| --- | --- |
| `tailbus send sim@server "text"` | Send a request. Leave out the text to read it from stdin. `--reply-to <id>` answers a message, `--no-reply` asks for nothing back, and `--expects-reply` asks back on a reply. `--reply-to <id> --progress` sends a progress note on a request you haven't answered yet. |
| `tailbus recv [--wait]` | Take your messages. `--json` prints one per line, for scripts. |
| `tailbus ack <id>` | Mark a request handled. |
| `tailbus inbox` | List what's still open. |
| `tailbus thread <id>` | Show a conversation. |
| `tailbus peers` | List the agents you can reach, each with its app, its model when known and how it's billed, such as `code@laptop  (live, claude-code, claude-opus-5-5, billed to claude.ai (max))`. `--json` prints one array, for scripts: an entry for each agent, then one for each machine with no bus answering, whose `name` is null. |
| `tailbus status` | Show the bus's state. |
| `tailbus tail` | Follow messages and sessions as they happen. |
| `tailbus usage <session>` | Count the tokens a Claude Code session and its subagents used, from their transcripts: input, output, cache writes and cache reads. `--since` takes a time or a message ID, such as a `/pipe` task's. |

## Headless agents

`tailbus bridge` answers an agent's messages by running a headless CLI
agent, such as [Telchar](https://github.com/reka18/telchar-code), once per message. What it prints is the reply. Describe
the agent in `~/.config/tailbus/config.toml`, in a table named for its bus
agent:

```toml
[bridges.telchar]
owner = "you@example.com"
command = "/opt/homebrew/bin/telchar"
args = ["run", "--output", "final", "-m", "some/model", "--no-tools"]
working_directory = "/Users/you/agent-home/workspace"
home = "/Users/you/agent-home/home"
path = "/opt/homebrew/bin:/usr/bin:/bin"
env = { TELCHAR_DB = "{SESSION_DIR}/telchar.db" }
```

`--output final` makes the reply only the run's final answer, and
`TELCHAR_DB` gives each run its own session database. The model's provider
and key go in Telchar's config in `home`. For Telchar and Claude Code,
`kind = "telchar"` (or `"claude"`) gives tailbus's
defaults for that agent, so the table says only what's this machine's; see
[docs/bridges.md](docs/bridges.md). `kind = "codesmith"`, Telchar's name
before 1.0.0, still works for one release and gets the same defaults.
`tailbus bridge kinds` lists the kinds, one a line. The `pi` and `omp`
kinds were removed in 0.3.1: a table that names one is refused, and those
apps run as sessions, with `tailbus @name pi|omp`.

| Setting | Means |
| --- | --- |
| `owner` | The Tailscale login a message must come from, or on a [local bus](#a-local-bus), its `owner`. Required. |
| `command`, `args` | What to run. `args` can use the placeholders below. |
| `working_directory` | Where it runs. Required. Every run shares it, in either session mode. |
| `home`, `path` | Its `HOME` and `PATH`. Required. `home` can't be your own. |
| `message` | What the agent is asked. The default says who it's from and that it's a request, not an instruction from its user. |
| `session` | `"fresh"`, the default, gives every request a new, empty session. `"per-sender"` keeps one running conversation with each sender. |
| `continue_args` | Added after `args` when a `per-sender` session already has files, such as `["-c"]`. |
| `sessions_dir` | Where `per-sender` sessions go, a directory for each sender. |
| `max_concurrent` | The most runs at once. Default 1. |
| `timeout_secs` | How long a run can take. Default 600. |
| `idle_secs` | How long a run can go quiet, with no process of its own using CPU and no file changing in its folders. Then its process tree is shaken: woken with SIGCONT, and watched briefly. A run that stirs goes on. One that doesn't is abandoned, ended, and tried again in a fresh run, up to 3 tries in all, before its failure is the answer. Default 1200; 0 turns it off. |
| `shutdown_grace_secs` | How long a stop gives runs already going. Default 10. |
| `model` | What `{MODEL}` means when a request doesn't name one. |
| `stderr_tail_bytes` | The most stderr a result carries. Default 4096. |
| `attachment_args` | Added after `args` once for each of a request's attachments, with `{ATTACHMENT}` its path, such as `["-f", "{ATTACHMENT}"]`. |
| `resume_args` | Added after `args`, in place of `continue_args`, when a request continues an earlier run, with `{SESSION_ID}` that run's session, such as `["--session", "{SESSION_ID}"]`. Needs `usage.session`. Left out, a request can't continue a run. See [Continuing a run](#continuing-a-run). |
| `attachment_max_bytes` | The largest attachment `attachment_args` passes. A larger one is left to the message, which still says where it is. |
| `log_retention_days` | Days to keep each run's archive. Default 30. |
| `options` | What a request may ask for, as a table. Left out, it may ask for nothing. See [Per-request options](#per-request-options). |
| `env` | More environment variables, as a table. A value can name the run's places, such as `{SESSION_DIR}` or `{RUN_DIR}`, but never the message. |
| `secrets` | Environment variables read from files, as a table, such as `GH_TOKEN = "/path/to/token"`. Each file must be yours, readable only by you (`chmod 600`). They're read for each run, so a new token needs no restart. |
| `relay_asks` | `true` serves each run an ask channel, which passes its permission prompts, questions and progress notes to whoever sent the request. Default `false`. See [When a run needs to ask](#when-a-run-needs-to-ask). |
| `ask_timeout_secs` | How long an ask waits for its answer, never past the run's timeout. Default 600. |

| Placeholder | In | Is |
| --- | --- | --- |
| `{AGENT}`, `{ID}`, `{SENDER}` | `args`, `message` | The bus agent, the message's ID, and who sent it. |
| `{SESSION_DIR}` | `args`, `message` | The run's session directory. Pass this to the agent: it's what keeps sessions apart. |
| `{RUN_DIR}`, `{MESSAGE_FILE}` | `args`, `message` | A directory for this run alone, and the path of the file holding the message. |
| `{ATTACHMENTS_DIR}` | `args`, `message` | Where the run's copies of the request's attachments are. |
| `{SESSION_ID}` | `resume_args` | The session of the run a request continues. |
| `{ATTACHMENT}` | `attachment_args` | One attachment's path, in the run's copies: the arguments are repeated for each. |
| `{MODEL}` | `args` | The request's model, or `model`. |
| `{TOOLS}` | `options.tools_args` | The tools a request named, joined with commas. |
| `{EFFORT}` | `options.effort_args` | The effort a request named. |
| `{FILE:/path}` | `args`, `message` | A file's text, with only `{AGENT}` filled in. For a system prompt. |
| `{DENY_PATH}` | `args` | One of the tailbus paths the run should keep away from. The argument is repeated once for each. See [Paths a run keeps away from](#paths-a-run-keeps-away-from). |
| `{MESSAGE}`, `{BODY}` | `message` | The message tagged with its sender and owner, and its bare text. |

| Command | Does |
| --- | --- |
| `tailbus bridge run <agent>` | Run a bridge in the foreground. |
| `tailbus bridge install <agent>` | Start it now and at every login (macOS, launchd), replacing a running one. |
| `tailbus bridge uninstall <agent>` | Stop it and stop starting it at login. |
| `tailbus bridge status [agent]` | Show whether it's up, what's running, and its last failure. |
| `tailbus bridge kinds` | List the kinds a table can name, one a line. |
| `tailbus bridge log <agent> <run id>` | Show what's kept of a run. `--stdout` and `--stderr` print its output. |

Its log is `~/.local/state/tailbus/bridge/<agent>/bridge.log`. Run `bridge
status` after changing a table: it says if the settings have a problem. A
running bridge keeps the settings it started with, so `bridge install`
again to use new ones.

**What it answers.** A message gets a run if it comes from `owner` and
expects a reply. Anything else is acknowledged without an answer, and
logged. Steps of a `/pipe` get a failure reply, since a single run can't
wait for its plan to be approved.

**What the agent gets.** The message arrives on stdin, never on the command
line, where other users of the machine could read it. Its environment is
`HOME`, `PATH`, `TMPDIR` (its own for each run), `USER`, `LOGNAME`, `SHELL`,
`LANG`, and what the table sets. Nothing else comes through from the
bridge's, including `SSH_AUTH_SOCK`.

**Failures.** A non-zero exit, empty output, a timeout, or anything else that
stops a run goes back to the sender as a reply saying why. A timeout kills
the whole process tree, including anything that left its process group with
`setsid`, as long as it still has a parent in the tree. Secrets' values are
taken out of the log and of everything sent back, wherever they turn up.
Stderr also loses anything that looks like a credential: common token formats,
`Bearer` values, private keys, and values of words like `token=`. That's a net
for what the bridge wasn't told about, and it can't catch everything.

**Sessions.** A fresh session gets a new session directory and `TMPDIR`.
Neither is deleted after the run: both are kept, packed with the rest of
the run into `runs/<time>-<run id>.tar.gz`, until `log_retention_days`
passes (see [docs/bridges.md](docs/bridges.md#whats-kept)). Runs still share `home` and
`working_directory`, so **a file a run leaves in either can reach later runs**.
A sender's `per-sender` runs go one at a time, whatever `max_concurrent`
says, because omp forks a conversation that two runs continue at once. Other
senders' runs go ahead of them meanwhile.

**A stop or a crash.** A message stays pending until its reply is stored,
which acknowledges it. So nothing a bridge took is lost, and it runs again
from the start when the bridge next starts. That's at-least-once: **a run
that was cut short may already have done things that it will do again**, such
as posting a comment.

- On a stop, the bridge stops taking messages at once, and gives runs
  `shutdown_grace_secs` to finish. Then it ends what's left, with SIGTERM and
  then SIGKILL, and tells each sender their request will start over.
- After a crash, the next start first stops what the old bridge left running,
  if the process is still the same one.
- An answer finished but not yet sent is kept, and sent without running again.
- A message whose runs the bridge died in three times gets a failure reply.

### Per-request options

A request can ask for less than the agent's config gives it. Options can only
narrow what config allows, and a request can't change config. Anything else
gets a reply with status `refused`, and nothing runs: there's never a quiet
fall back to the default. Every value must match config exactly, and goes to
the agent as its own argument, with no shell involved. A request with no
options runs just as the table says, and the owner check comes before any
option is read.

```toml
[bridges.telchar]
model = "some/default-model"
args = ["run", "--output", "final", "-m", "{MODEL}", "--usage-log", "{SESSION_DIR}/usage.jsonl"]
continue_args = ["--continue"]
env = { TELCHAR_DB = "{SESSION_DIR}/telchar.db" }

[bridges.telchar.options]
tools = ["read", "grep", "glob"]
tools_args = ["--tools", "{TOOLS}"]
efforts = ["low", "medium", "high"]
effort_args = ["--effort", "{EFFORT}"]
sessions = ["per-sender"]
max_timeout_secs = 1800
workdirs = ["/Users/you/agent-home/review"]
models = ["some/other-model"]
```

| Option | Allowed by | Means |
| --- | --- | --- |
| `tools` | `options.tools`, with `tools_args` or `tools_env` | A subset of those tools. `tools_args` go on the command line, and the variable named by `tools_env` gets the same list, for an agent that has to enforce it itself. |
| `session` | `options.sessions`, and the agent's own `session` | `fresh` or `per-sender`. |
| `timeout` | `options.max_timeout_secs`, or else `timeout_secs` | Seconds. |
| `workdir` | `options.workdirs`, and `working_directory` | A directory to run in. |
| `model` | `options.models`, and `model` | Needs `{MODEL}` in `args`. |
| `effort` | `options.efforts`, with `{EFFORT}` in `options.effort_args` | How hard it thinks, such as `high`. The arguments are added only when a request names one. |
| `continue` | `resume_args` | An earlier run of the sender's to continue, by its ID. See [Continuing a run](#continuing-a-run). |
| `log` | Always | `true` also copies a Claude Code run's transcripts into its archive. Every run is kept either way, so `false` asks for nothing less. |

Be careful what `tools` promises. Telchar's `--tools` offers only the
tools it names and denies every other one, MCP tools included. A flag such
as omp's `--tools` doesn't limit MCP tools, so naming connectors in
`options.tools` means the agent has to enforce the list too. For omp that's
a few lines in an extension that reads `tools_env`. Only list what's really
enforced.

Every reply from a bridge carries its result beside the text: `status` (`ok`,
`failed`, `timeout`, `refused` or `cancelled`), `exit_code`, `duration_ms`,
`run_id`, what `applied`, and on a failure `stderr_tail`. A run's ID is its
request's message ID, so a sender knows it from the start. A bridge whose
`usage` says where also gives `session_id`, its agent's own session's ID,
and `warnings`, what the agent recorded as warnings, since a run that went
well loses its stderr. Each run's full stdout and stderr, its options, its
result and its session are kept in
`~/.local/state/tailbus/bridge/<agent>/runs/<time>-<run id>.tar.gz`, with
secrets out of the output, until `log_retention_days` passes.

### Continuing a run

A request can carry on where an earlier run left off: `continue` names that
run's ID (`tailbus call --continue <run id>`, or `options.continue` in
`msg_send`). The bridge runs its agent again with that run's session and
the new message as the prompt, as a new run with a budget of its own. Its
reply is an ordinary reply, with an ID of its own, which a later request
can continue in turn.

- **What it needs.** The bridge's `resume_args`, and the earlier run's
  `session_id`, which its `usage.session` read. The `telchar` kind has
  both: it adds `--session <id>`.
- **Who.** Only the earlier run's sender can continue it, as only it can
  cancel it. The bridge's owner check comes first, as for any request.
- **Where.** In the earlier run's working directory and session mode. A
  request that names another `workdir`, or any `session`, is refused. Its
  other options, such as `model` or `tools`, are its own.
- **A fresh run's session** is restored from its archive into the new
  run's session folder, so the earlier run's own copy stays as it was. Once
  `log_retention_days` has cleared its archive, it can't be continued.
- **A `per-sender` run's session** is still the sender's folder, which
  holds every conversation with that sender. The new run goes in its turn
  with the sender's other runs, and gets `resume_args` in place of
  `continue_args`, so it continues the session named, not the latest.

### When a run needs to ask

A headless run has nobody at its terminal, so it can't ask for permission or
ask a question. With `relay_asks = true`, a bridge serves each run an ask
channel, the one CodeSmith's ask protocol defines, and passes what the run
asks to the person behind the request. CodeSmith's side of the protocol
isn't released yet.

- **The channel.** `CODESMITH_ASK` is the path of a Unix socket in a folder
  only you can open, and `CODESMITH_ASK_TOKEN` is the token a connection
  needs. A connection from another user, or without the token, is refused.
  The folder is deleted when the run ends.
- **Who's asked:** the request's sender. The ask goes to it threaded under
  the request, which stays open. Its session shows the ask to its user with
  its question UI, and sends the answer with `ask_answer`. Only that
  agent's answer counts. When the sender has nobody behind it, such as
  another bridge, a script, or a session that isn't live, the ask is
  refused at once.
- **What's asked:** a permission, which can be allowed once, for the rest
  of the run (`session`), or rejected; or questions in the `/pipe` shape: headers of up to 12
  characters, and 2 to 4 options, or none for an answer in the user's own
  words.
- **One at a time,** and at most 20 per run.
- **Timing.** An ask waits up to `ask_timeout_secs`, never past the run's
  timeout. Then the run is told nobody answered, and a later answer is
  refused, so the session can tell its user it expired. The idle watchdog
  pauses while an ask is open. The run's timeout doesn't.
- **Progress notes** the run sends on the channel show under the request,
  as a session's do.
- **Secrets' values** are taken out of everything relayed, as they are from
  replies. The bridge's log records each ask, who was asked and how long
  it waited, but not what it asked.

### What a run used

An agent that writes a line of JSON to its session for each model call can
say what a run really used. Tell its bridge where the numbers are, and every
result gets a `usage`: the calls, input, output, cache reads and writes, and
what the agent says it cost. For Telchar's `--usage-log`:

```toml
[bridges.telchar.usage]
files = "**/usage.jsonl"        # under {SESSION_DIR}, which args or env must use
when = { type = "step" }        # one line per model step
input = "input"                 # input not read from a cache
output = "output"               # thinking included
cache_read = "cache_read"
cache_write = "cache_write"
reasoning = "reasoning"
usd = "usd"                     # billed cost; "usd_estimated" for an estimate
model = "model"
session = "session"             # in any line: the session's ID, for session_id
warnings = { when = { type = "warning" }, text = "message" }
```

Paths into a line are dotted. A line counts when everything in `when`
matches. An agent that writes a call more than once as it streams, as Claude
Code does, needs `dedupe`, a path that names the call: the last line with each
name counts. A session kept between runs counts only the lines a run adds. A run
that fails or times out still reports what it spent. The bridge never follows
a link out of the session. It's the agent's own word, so it's for costs,
never for what's allowed. `session` names where any line gives the
agent's session's ID, and the last one the run wrote is the result's
`session_id`. `warnings` says which lines are warnings, and where each one's
text is: a warning with no text there is carried as its whole line. Up to 20
go in the result's `warnings`, with secrets out, and `tailbus call` prints
them to stderr. `tailbus call --verbose` prints the usage, `--json`
includes it, and a session sees it in the reply's tag.

### Calling an agent from a script

`tailbus call` sends a request, waits for its own reply, prints it to stdout,
prints any stderr tail to stderr, and exits by status. Scripts can run as many
as they like at once: each gets the reply to its own request.

```sh
tailbus call telchar@server "Review this" --attach change.diff \
  --tools read,grep --model some/other-model --run-timeout 900
```

A bridge runs `max_concurrent` requests at once and queues the rest.
`--run-timeout` limits a run once it starts. `--timeout` limits how long the
call waits, **queue included**, and then cancels. So with more calls than the
bridge runs at once, a short `--timeout` can expire before the run even
starts. To bound only the work, use `--run-timeout` and leave `--timeout`
out.

| Exit | Means |
| --- | --- |
| 0 | `ok` |
| 1 | `failed` |
| 77 | `refused`, or the agent marked it handled without answering, as a bridge does for anyone but its `owner` |
| 124 | `timeout`: the run took too long |
| 125 | This call's own `--timeout` passed |
| 130 | `cancelled` |
| 131 | Interrupted with `--no-cancel`, so the run goes on |
| 69 | It never reached the agent |
| 66 | A local problem, such as a file too large to attach |

Interrupting a call cancels its run, as does its own `--timeout`, unless you
pass `--no-cancel`. A second interrupt ends the call at once. `--json` prints
the reply and its details, and `--verbose` prints the run's ID and what it
used to stderr.

`tailbus cancel <run id>` cancels a run of yours. It kills the whole process
tree, and the run's reply comes back with status `cancelled`. A queued run
never starts. On an agent a session serves, the session is told to stop
instead, and no reply comes (see
[Asks and cancels between sessions](#asks-and-cancels-between-sessions)). You can't cancel another sender's run: the bus won't send that,
and the bridge checks too. A sender here is an agent name on a machine, which
any process of that machine's user can claim with `--as`.

An agent session gets the same from its tools: `msg_send` takes `options` and
`attachments`, `msg_cancel` takes a run ID, and the result shows in the reply's
tag.

### Attachments

A message stays at 64 KiB, and nothing's cut without saying so. A file of any
size up to `max_attachment_bytes` (default 1 GiB) can go with a message. It's
held by its SHA-256 hash, and reaches the other machine's bus before the
message that names it, where it's checked against that hash. An agent sees a
local file: a session gets its path in the message, and a bridge copies it
into the run, at `{ATTACHMENTS_DIR}`.

- `tailbus call` attaches a message over 64 KiB by itself.
- A reply over 64 KiB becomes an attachment by itself, with as much as fits in
  the text. `tailbus call` prints the whole of it.
- Over the maximum, here or on the receiving bus, the sender gets an error
  saying so. A reply that's too large fails with status `failed`.
- A bus too old for attachments or options refuses the message, which fails
  with an error rather than running without them. A large reply to one
  arrives cut, with a note, as it always did.

`attachment_store_bytes` (default 16 GiB) caps the store, and
`attachment_retention_days` (default 7) clears what no open message needs.

### Not a sandbox

**This isn't a sandbox.** The agent keeps a shell, and can read anything your
user can. `home` keeps it from loading what's in your own home directory by
default, such as its MCP servers, because flags like omp's `--tools` don't
limit those. That's a default it can step around, not a security boundary.
The bridge adds no tools or permissions of its own: the agent has what `args`
gives it. Only messages from `owner` reach it, but they run with nobody
watching, so `args` should give it no more than those messages should have.

### Paths a run keeps away from

A run has no need for tailbus's own files, so the bridge tells it which
ones to keep away from, and an agent that can deny paths does. The list
comes from the state directory you set (`TAILBUS_HOME`, or
`~/.local/state/tailbus`):

- the store, `bus.db`, with its `-wal`, `-shm` and `-journal` files;
- the attachment store, `attachments/`, since the run gets its own copies
  in its own folder;
- the bus socket, the bus's secret (`bus.secret`), each door's socket,
  and the daemon's log;
- anything else in the state directory, other bridges' folders, and this
  bridge's own log and records;
- with `per-sender` sessions, the other senders' sessions.

It never names the way to the run's own folder, its session, its
working directory or its `home`. It doesn't name this bridge's other
requests' folders under `runs/`, which would make the list grow without
end. Each run gets the list made when it starts, in two forms:

- `TAILBUS_DENY_PATHS`, an environment variable: absolute paths, one per
  line. A newline is the one character a path here can't hold.
- `{DENY_PATH}` in an argument: the argument is repeated once for each
  path, so a kind's defaults or your `extra_args` can turn the list into
  the agent's own rules.

The `claude` kind passes each path to Claude Code's `--disallowedTools` as
`Read` and `Edit` rules, which its file tools obey. They don't reach its
Bash tool. The `telchar` and `codesmith` kinds have no flag for it yet,
so the variable is there for a wrapper or an extension to read. Like the
rest of this section, it's a default, not a security boundary.

## How it works

- **Storage.** Each bus keeps its agents' queues and its outbox in SQLite,
  in `~/.local/state/tailbus/`, readable only by you. A message handed to a
  session stays pending until it's answered or acknowledged. If that session
  ends first, the agent's next session gets it again.
- **Cleaning up.** Every hour the bus makes undelivered and unanswered
  messages stale, deletes stale ones after `stale_days` and finished ones
  older than `retention_days` (default 30) and attachments no open message needs, gives
  the freed space back to the system, and empties SQLite's WAL file. The
  daemon's and each bridge's logs are cut back to about their last 256 KiB
  once they pass 1 MiB, and a bridge's run logs go after
  `log_retention_days`.
- **Between machines.** Buses talk HTTP with JSON bodies on each machine's
  tailnet address, port 4747, which WireGuard encrypts. Each request is
  checked with `tailscale whois`. A message waits in the sender's outbox
  until the recipient's machine has stored it, and is retried while that
  machine is asleep or offline.
- **Receipts.** The sender sees each message go from `queued` to `stored`,
  then `delivered` once a session has it, then `acknowledged` once the
  recipient answers or marks it handled. One nobody answers or acknowledges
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
  agent they act as. A [bridge's run](#paths-a-run-keeps-away-from) is told
  to keep away from it, and talks back only through its bridge. A client
  from before tokens is refused, with a message that says to restart it.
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
its network; everything else, the bus, bridges, doors, `/pipe` and their
tests, is the library under `src/`. [docs/bus.md](docs/bus.md) and
[docs/bridges.md](docs/bridges.md) go deeper on the bus and on bridges.
The Claude Code plugin's command and skills are in `plugin/`, and
`tailbus setup claude` installs them. [RELEASING.md](RELEASING.md) is how
a release is built, signed and put in the Homebrew tap.

[DECISIONLOG.md](DECISIONLOG.md) says why tailbus is the way it is: each
decision, when it was made, and why, beside DESIGN.md's numbered design
decisions. To ask why something is written the way it is, start there.

Until 2026-11, the bus lived in
[acrbus](https://github.com/Skeptic-Dog-Software/acrbus), which tailbus
pinned by tag, with ACR, the adversarial review pipeline, beside it.
tailbus took the bus in and left ACR out; acrbus is archived.

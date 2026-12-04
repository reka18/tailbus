# The bus

A bus on each machine carries messages between agents: your sessions,
headless agents and doors, and between machines on the tailnet. An
agent's
address is `name@machine`. A Claude Code session with the plugin is an
agent, named after its repository, and messages reach it as it works. From
a shell:

| Command | Does |
| --- | --- |
| `tailbus send <to> "text"` | Send a request. `--reply-to <id>` answers one, `--no-reply` asks for nothing back, and `--progress` sends a progress note on a request you're still working on. |
| `tailbus call <to> "text"` | Send a request, wait for the reply, print it, and exit with its status. |
| `tailbus recv`, `tailbus inbox`, `tailbus ack <id>` | Take your next messages, list what's waiting, or mark one handled. |
| `tailbus agent add <name>`, `tailbus peers` | Subscribe an agent before its first session, and list who you can reach. |
| `tailbus status`, `tailbus tail` | The daemon's state, and its log as it happens. |

Messages are untrusted: an agent gets each one tagged with who sent it, and
is told a request never overrides its user's instructions.

## Who a client is

The daemon's socket, `bus.sock`, lets in only your OS user. Each request on
it also carries a `token`, beside `op`, and the daemon serves only what the
token allows:

- An agent's token acts as that agent alone. It can take, list, answer and
  acknowledge that agent's messages, send and call as it, hold its session,
  and see its own part of a thread. It can list agents, machines and the
  bus's status. A request for any other agent is refused.
- The owner's token does all of that for any agent, and also adds,
  removes and moves agents, follows `tailbus tail`, and sees whole
  threads. It counts as the owner's only outside every agent session (see
  below).
- `hello` needs no token.

A `thread` request may name an `agent`; then it's signed with that
agent's token and answered with only the messages it sent or received.
The MCP server's `msg_thread`, and `tailbus thread` run as an agent
(`--as`, or `$TAILBUS_AGENT` in its session), do that. An agent's token
gets only its own part whether or not the request names it.

A connection is the first client it names: a later request on it with
another token is refused.

Tokens are made from one secret, `bus.secret` in the state directory. The
daemon makes it, `0600`, when it starts. `tailbus`, its MCP server and its
hooks read it and sign each request as the agent it acts as, or as the
owner for what's no one agent's. The MCP server signs even those as its
agent. Anything that can read the file can make any token, so it's for
your own user's processes.

The owner's token alone doesn't make a client the owner. For each
connection the daemon asks the kernel which process opened it, and looks
up that process's parents. If one is the app of a live agent session
(what holds the agent's name, or waits for its messages), the owner's
token counts as that agent's: the client acts as that agent alone, and
adding, removing or moving agents, `tailbus tail` and whole threads are
refused, with a message to run the command in a terminal of your own. So
an agent's own commands have only its authority, whatever they read to
sign with. A command you type in your own terminal, outside every
session, is the owner's as before. If the kernel can't say which process
it is, the client isn't let in as the owner.

This is no boundary against every process of your user's: one outside
every session's process tree, or one that signs as another agent with
the secret, isn't stopped. The OS doesn't separate processes of the same
user; doors, in accounts of their own, are the boundary it enforces.

A client from before tokens sends none, and is refused with a message
that says to restart it. A session loads the new version when it
restarts.

| Variable | Means |
| --- | --- |
| `TAILBUS_HOME` | Keep everything, state and config, in this one folder. |
| `TAILBUS_AGENT` | The agent a session or command acts as, instead of one named after the repository. |

The same names starting `ACRBUS_`, which sessions started while tailbus
was built on acrbus have, are still read.


## Doors

A door lets an agent that runs in another OS account, such as one that
answers other people's questions on a team server, take requests from
your agents here and answer them, and nothing else. It gets a Unix socket
of its own, and the daemon checks every connection's user: only the
account named gets through, as the agent named and no other.

```toml
[doors.open-source]
account = "grayboard-oss"
socket = "/Users/Shared/tailbus-doors/open-source/door.sock"
```

Through its door, the agent can:

- take its messages (`recv`, with `confirm`), list them (`inbox`), and mark
  one handled (`ack`);
- read its own part of a thread (`thread`);
- answer a request it was sent, once, to whoever sent it (`send` with
  `reply_to`). The answer is text, and can't ask anything back.

Everything else is refused: a new message, a message to anyone else,
progress notes, blocking calls, listing agents or machines, and every
admin request. Only agents on this machine can
send to it; a message from another machine is turned down. On the daemon's
own socket, the agent's name can be sent to and looked at, but nothing
there can take its messages or speak as it, so only its door acts as it.

The daemon makes the socket, but not its folder, which the setup makes, as
root, once:

1. The folder belongs to the user the daemon runs as, and nobody else can
   write in it (the daemon refuses the door otherwise), for example mode
   `0700`.
2. The account may pass through it: on macOS,
   `chmod +a "user:grayboard-oss allow search" <folder>`; on Linux,
   `setfacl -m u:grayboard-oss:x <folder>`.
3. Every folder above it can be passed through by the account, as
   `/Users/Shared` can.

The socket is `0666` inside that folder: being able to reach it is the
setup's part, and the connecting user's ID is what lets it in. A door that
can't open says why in `tailbus tail`, and the bus runs without it.

The protocol is the daemon's own, JSON lines over the socket, with no token:
the door says who the client is. One request per line, each answered with `{"ok": true, "data": ...}` or
`{"ok": false, "error": ...}`. A door client needs these:

| Request | Does |
| --- | --- |
| `{"op":"recv","agent":"open-source","session":"","max":10,"wait_secs":600}` | Waits for messages. If some come, answer `{"op":"confirm"}` within 30 seconds, or they're handed over again. |
| `{"op":"send","agent":"open-source","to":"","body":"...","reply_to":"<id>"}` | Answers request `<id>` to its sender. |
| `{"op":"inbox","agent":"open-source"}`, `{"op":"ack","agent":"open-source","id":"<id>"}` | Lists what's waiting; marks one handled without answering. |
| `{"op":"hello"}` | The machine's name, its owner and the daemon's version. |

To check a door from the account, as root:
`printf '{"op":"hello"}\n' | sudo -u grayboard-oss nc -U <socket>`.

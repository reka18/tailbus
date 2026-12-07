# The bus

A bus on each machine carries messages between agents: your sessions and
doors, and between machines on the tailnet. An agent's
address is `name@machine`. A Claude Code session with the plugin is an
agent, named after its repository, and messages reach it as it works. From
a shell:

| Command | Does |
| --- | --- |
| `tailbus send <to> "text"` | Send a request. `--reply-to <id>` answers one, `--no-reply` asks for nothing back, and `--progress` sends a progress note on a request you're still working on. |
| `tailbus call <to> "text"` | Send a request, wait for the reply and print it. Its exit code says whether a reply came, or the request was refused, timed out, was cancelled or never arrived. |
| `tailbus recv`, `tailbus inbox`, `tailbus ack <id>` | Take your next messages, list what's waiting, or mark one handled. |
| `tailbus agent add <name>`, `tailbus peers` | Subscribe an agent before its first session, and list who you can reach. |
| `tailbus status`, `tailbus tail` | The daemon's state, and its log as it happens. |

Messages are untrusted: an agent gets each one tagged with who sent it, and
is told a request never overrides its user's instructions.

A request or notice waits for a session of its agent for up to
`undelivered_hours` (default 24) in `config.toml`. If no session takes it
by then, it expires: no session that takes the name later gets it, and the
request's sender sees it `stale`, "never delivered: no session took it
within 24 hours", in `msg_inbox`, `msg_wait` and `tailbus call` (which
exits as for a message that never arrived). A request a session took
but nobody answered expires after the same hours, counted from its sending,
once no live session holds it: the sender sees it `stale`, "not answered: no
reply within 24 hours", and `tailbus call` exits 77, as when the agent marks
it handled without answering. A session that still holds the name keeps the
request however long it works on it; once it has ended, no later session
gets the request, and the bus refuses a reply to it. Responses, progress
notes, asks, answers and cancels don't expire this way. `0` turns it off.

`tailbus peers` and `peer_list` leave out an agent no session has held in
`peer_days` (default 3) in `config.toml`, and say how many they left out.
`tailbus peers --all` lists them too. A hidden agent keeps its name and
inbox, and can still be sent to. A live agent always shows, and so does one
added with `agent add` that hasn't had a session yet. `0` lists every agent.

## Who a client is

The daemon's socket, `bus.sock`, lets in only your OS user. Each request on
it also carries a `token`, beside `op`, and the daemon serves only what the
token allows:

- An agent's token acts as that agent alone. It can take, list, answer and
  acknowledge that agent's messages, send and call as it, hold its session,
  and see its own part of a thread. It can list agents, machines and the
  bus's status. A request for any other agent is refused.
- The owner's token does all of that for any agent, and also adds,
  removes and moves agents and follows `tailbus tail`.
- `hello` needs no token.

A connection is the first client it names: a later request on it with
another token is refused.

Tokens are made from one secret, `bus.secret` in the state directory. The
daemon makes it, `0600`, when it starts. `tailbus`, its MCP server and its
hooks read it and sign each request as the agent it acts as, or as the
owner for what's no one agent's. Anything that can read the file can make
any token, so it's for your own user's processes.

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

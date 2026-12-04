// tailbus's extension for omp, written by `tailbus @NAME omp` for that
// launch and loaded with `-e` as a package, with tailbus's MCP server in the
// mcp.json beside it. It wakes the session when a bus message arrives:
// `tailbus hook native`, run beside it, says when, and this sends the prompt
// with omp's own sendUserMessage. Nothing is saved to omp's settings.
import { spawn, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";

const BIN = process.env.__PREFIX___BIN ?? "tailbus";
// How often a held wake is tried again, while the session is busy or the
// user has something typed in the editor.
const RETRY_MS = 1000;
// A helper that couldn't be started (the binary is gone) isn't tried again
// for this long.
const SPAWN_BACKOFF_MS = 30_000;

// Keeps the session out of tailbus's own state and secrets, which no task
// needs: `tailbus hook keep-out` decides each tool call before it runs, and
// a call it can't check is refused.
type Refusal = { block: true; reason: string };
function keepOut(toolName: string, input: unknown, cwd: string): Promise<Refusal | undefined> {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (r: Refusal | undefined) => {
      if (!settled) {
        settled = true;
        resolve(r);
      }
    };
    const refuse = (why: string) =>
      finish({ block: true, reason: `tailbus couldn't check this call (${why}), so it's refused` });
    let child: ChildProcess;
    try {
      child = spawn(BIN, ["hook", "keep-out", "omp"], { stdio: ["pipe", "pipe", "ignore"], env: process.env });
    } catch (err) {
      refuse(String(err));
      return;
    }
    let out = "";
    child.stdout?.on("data", (d: any) => (out += String(d)));
    child.on("error", (err: any) => refuse(String(err)));
    child.on("close", (code: number | null) => {
      if (code !== 0) return refuse(`it exited with ${code}`);
      if (!out.trim()) return finish(undefined);
      try {
        const answer = JSON.parse(out);
        finish(answer?.block ? { block: true, reason: String(answer.reason) } : undefined);
      } catch {
        refuse("its answer couldn't be read");
      }
    });
    child.stdin?.on("error", () => {});
    child.stdin?.end(JSON.stringify({ tool_name: toolName, tool_input: input, cwd }));
  });
}

function modelName(model: any): string | undefined {
  if (!model) return undefined;
  if (typeof model === "string") return model;
  const id = model.id ?? model.name;
  if (!id) return undefined;
  return model.provider ? `${model.provider}/${id}` : String(id);
}

export default function (pi: any) {
  let helper: ChildProcess | undefined;
  let spawnFailedAt = 0;
  // Set once the session starts, cleared when it shuts down: a helper that
  // dies in between is started again on the next event.
  let wanted = false;
  let ctx: any;
  let held: string | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let busy = false;
  let dialog = false;
  let lastModel: string | undefined;

  const write = (event: Record<string, unknown>) => {
    try {
      helper?.stdin?.write(JSON.stringify(event) + "\n");
    } catch {}
  };

  const start = () => {
    if (helper || !wanted || Date.now() - spawnFailedAt < SPAWN_BACKOFF_MS) return;
    let child: ChildProcess;
    try {
      child = spawn(BIN, ["hook", "native"], { stdio: ["pipe", "pipe", "ignore"], env: process.env });
    } catch {
      spawnFailedAt = Date.now();
      return;
    }
    helper = child;
    child.on("error", () => {
      spawnFailedAt = Date.now();
      if (helper === child) helper = undefined;
    });
    child.stdin?.on("error", () => {});
    child.on("exit", () => {
      if (helper === child) helper = undefined;
    });
    createInterface({ input: child.stdout! }).on("line", (line) => {
      try {
        const msg = JSON.parse(line);
        if (typeof msg.wake === "string") {
          held = msg.wake;
          if (!timer) deliver();
        }
      } catch {}
    });
    // A new helper knows nothing yet: tell it where things stand.
    if (lastModel) write({ event: "model", model: lastModel });
    if (dialog) write({ event: "dialog_open" });
    write({ event: busy ? "busy" : "idle" });
  };

  // Tracks the state a restarted helper is told, then passes the event on.
  const send = (event: Record<string, unknown>) => {
    switch (event.event) {
      case "busy":
        busy = true;
        break;
      case "idle":
        busy = false;
        break;
      case "dialog_open":
        dialog = true;
        break;
      case "dialog_closed":
        dialog = false;
        break;
      case "model":
        lastModel = event.model as string;
        break;
    }
    if (!helper) {
      start();
      return; // start() just told it the state, this event included
    }
    write(event);
  };

  const retry = () => {
    if (!timer) timer = setTimeout(deliver, RETRY_MS);
  };

  const deliver = () => {
    timer = undefined;
    if (!held || !ctx) return;
    const typing = (ctx.ui?.getEditorText?.() ?? "").trim() !== "";
    if (!ctx.isIdle?.() || typing || dialog) {
      retry();
      return;
    }
    const text = held;
    held = undefined;
    // If the send fails, keep the wake and try again.
    const failed = () => {
      held ??= text;
      retry();
    };
    try {
      const result: any = pi.sendUserMessage(text, { attribution: "agent" });
      if (result && typeof result.then === "function") result.then(undefined, failed);
    } catch {
      failed();
    }
  };

  const noteModel = (c: any) => {
    const model = modelName(c?.models?.current?.() ?? c?.model);
    if (model && model !== lastModel) send({ event: "model", model });
  };

  pi.on("tool_call", async (event: any, c: any) =>
    keepOut(event?.toolName ?? "", event?.input ?? {}, c?.cwd ?? process.cwd()),
  );
  pi.on("session_start", async (_event: any, c: any) => {
    ctx = c;
    wanted = true;
    start();
    noteModel(c);
    send({ event: "idle" });
  });
  pi.on("agent_start", async (_event: any, c: any) => {
    ctx = c;
    send({ event: "busy" });
  });
  pi.on("turn_start", async (_event: any, c: any) => noteModel(c));
  pi.on("after_provider_response", async (_event: any, c: any) => noteModel(c));
  pi.on("agent_end", async (event: any, c: any) => {
    ctx = c;
    if (!event?.willContinue) send({ event: "idle" });
  });
  pi.on("tool_approval_requested", async () => send({ event: "dialog_open" }));
  pi.on("tool_approval_resolved", async () => send({ event: "dialog_closed" }));
  pi.on("session_shutdown", async () => {
    wanted = false;
    if (timer) clearTimeout(timer);
    timer = undefined;
    helper?.stdin?.end();
    helper = undefined;
  });
}

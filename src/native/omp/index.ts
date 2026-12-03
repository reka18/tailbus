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

function modelName(model: any): string | undefined {
  if (!model) return undefined;
  if (typeof model === "string") return model;
  const id = model.id ?? model.name;
  if (!id) return undefined;
  return model.provider ? `${model.provider}/${id}` : String(id);
}

export default function (pi: any) {
  let helper: ChildProcess | undefined;
  let ctx: any;
  let held: string | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let lastModel: string | undefined;

  const send = (event: Record<string, unknown>) => {
    try {
      helper?.stdin?.write(JSON.stringify(event) + "\n");
    } catch {}
  };

  const noteModel = (c: any) => {
    const model = modelName(c?.models?.current?.() ?? c?.model);
    if (model && model !== lastModel) {
      lastModel = model;
      send({ event: "model", model });
    }
  };

  const deliver = () => {
    timer = undefined;
    if (!held || !ctx) return;
    const typing = (ctx.ui?.getEditorText?.() ?? "").trim() !== "";
    if (!ctx.isIdle?.() || typing) {
      timer = setTimeout(deliver, RETRY_MS);
      return;
    }
    const text = held;
    held = undefined;
    pi.sendUserMessage(text, { attribution: "agent" });
  };

  const start = () => {
    if (helper) return;
    helper = spawn(BIN, ["hook", "native"], { stdio: ["pipe", "pipe", "ignore"], env: process.env });
    helper.on("exit", () => {
      helper = undefined;
    });
    createInterface({ input: helper.stdout! }).on("line", (line) => {
      try {
        const msg = JSON.parse(line);
        if (typeof msg.wake === "string") {
          held = msg.wake;
          if (!timer) deliver();
        }
      } catch {}
    });
  };

  pi.on("session_start", async (_event: any, c: any) => {
    ctx = c;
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
    if (timer) clearTimeout(timer);
    timer = undefined;
    helper?.stdin?.end();
    helper = undefined;
  });
}

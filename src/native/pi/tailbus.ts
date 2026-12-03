// tailbus's extension for pi, written by `tailbus @NAME pi` for that launch
// and loaded with `-e`. It gives the session tailbus's MCP server, and wakes
// it when a bus message arrives: `tailbus hook native`, run beside it, says
// when, and this sends the prompt with pi's own sendUserMessage. Nothing is
// saved to pi's settings.
import { spawn, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";

const BIN = process.env.__PREFIX___BIN ?? "tailbus";
const SERVER = "tailbus";
// How often a held wake is tried again, while the session is busy or the
// user has something typed in the editor.
const RETRY_MS = 1000;

function serverEnv(): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (v && (k.startsWith("__PREFIX___") || k === "XDG_STATE_HOME" || k === "XDG_CONFIG_HOME")) {
      env[k] = v;
    }
  }
  return env;
}

function modelName(model: any): string | undefined {
  if (!model) return undefined;
  if (typeof model === "string") return model;
  const id = model.id ?? model.name;
  if (!id) return undefined;
  return model.provider ? `${model.provider}/${id}` : String(id);
}

export default function (pi: any) {
  try {
    const servers = pi.getMcpServers?.() ?? {};
    const names = Array.isArray(servers) ? servers.map((s: any) => s?.name) : Object.keys(servers);
    if (!names.includes(SERVER)) {
      pi.registerMcpServer(SERVER, {
        command: BIN,
        args: ["mcp"],
        env: serverEnv(),
        timeout: 660,
        // The bus tools are called by name, as the wake prompt says.
        exposure: "direct",
        description: "tailbus: messages to and from other AI agents on the bus",
      });
    }
  } catch (err) {
    console.error(`tailbus: couldn't add its MCP server: ${err}`);
  }

  let helper: ChildProcess | undefined;
  let ctx: any;
  let held: string | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const send = (event: Record<string, unknown>) => {
    try {
      helper?.stdin?.write(JSON.stringify(event) + "\n");
    } catch {}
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
    pi.sendUserMessage(text);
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
    const model = modelName(c.model);
    if (model) send({ event: "model", model });
    send({ event: "idle" });
  });
  pi.on("agent_start", async (_event: any, c: any) => {
    ctx = c;
    send({ event: "busy" });
  });
  pi.on("agent_settled", async (_event: any, c: any) => {
    ctx = c;
    send({ event: "idle" });
  });
  pi.on("ui_prompt_start", async () => send({ event: "dialog_open" }));
  pi.on("ui_prompt_end", async () => send({ event: "dialog_closed" }));
  pi.on("model_select", async (event: any) => {
    const model = modelName(event.model);
    if (model) send({ event: "model", model });
  });
  pi.on("session_shutdown", async () => {
    if (timer) clearTimeout(timer);
    timer = undefined;
    helper?.stdin?.end();
    helper = undefined;
  });
}

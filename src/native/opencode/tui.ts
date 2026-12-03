// tailbus's plugin for opencode, written by `tailbus @NAME opencode` for that
// launch and loaded as a CLI plugin through OPENCODE_CLI_CONFIG_CONTENT. The
// MCP server comes through OPENCODE_CONFIG_CONTENT, to the server of this
// launch's own (--standalone). This plugin wakes the session on screen when a
// bus message arrives: `tailbus hook native`, run beside it, says when, and
// this sends the prompt with opencode's own session.prompt. Nothing is saved
// to opencode's settings.
//
// opencode 2.3.2 gives a plugin no way to read the prompt being typed, so a
// wake is held only while a turn runs, while a permission dialog is open, and
// while no session is on screen (the home screen, where the user may be
// writing a first prompt). It never creates a session or leaves the screen.
import { spawn, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";
import { Plugin } from "@opencode/plugin/tui";

const BIN = process.env.__PREFIX___BIN ?? "tailbus";
// How often a held wake is tried again, while the session is busy.
const RETRY_MS = 1000;
// A helper that couldn't be started (the binary is gone) isn't tried again
// for this long.
const SPAWN_BACKOFF_MS = 30_000;

// A model as opencode gives it: `{providerID, id}` in session events,
// `{providerID, modelID}` from ui.model.current().
function modelName(m: any): string | undefined {
  const id = m?.id ?? m?.modelID;
  if (!id) return undefined;
  return m.providerID ? `${m.providerID}/${id}` : String(id);
}

export default Plugin.define({
  id: "tailbus.wake",
  setup(context: any) {
    let helper: ChildProcess | undefined;
    let spawnFailedAt = 0;
    let stopped = false;
    let held: string | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let busy = false;
    let dialog = false;
    let model: string | undefined;
    // The session whose turn is running. Its end, and its dialogs, count
    // even after the user moves to another session or home.
    let turn: string | undefined;
    let failedWake: string | undefined;

    const write = (event: Record<string, unknown>) => {
      try {
        helper?.stdin?.write(JSON.stringify(event) + "\n");
      } catch {}
    };

    const start = () => {
      if (helper || stopped || Date.now() - spawnFailedAt < SPAWN_BACKOFF_MS) return;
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
            if (!timer) void deliver();
          }
        } catch {}
      });
      // A new helper knows nothing yet: tell it where things stand.
      if (model) write({ event: "model", model });
      if (dialog) write({ event: "dialog_open" });
      write({ event: busy ? "busy" : "idle" });
    };

    const send = (event: Record<string, unknown>) => {
      if (!helper) {
        start();
        return; // start() just told it the state, this event included
      }
      write(event);
    };

    // The session on screen, if one is.
    const onScreen = (): string | undefined => {
      const route = context.ui?.router?.current?.();
      return route?.type === "session" ? route.sessionID : undefined;
    };
    const sessionOf = (event: any): string | undefined => event?.data?.sessionID;
    const mine = (event: any) => {
      const id = sessionOf(event);
      return id !== undefined && (id === onScreen() || id === turn);
    };

    const retry = () => {
      if (!timer) timer = setTimeout(deliver, RETRY_MS);
    };

    const deliver = async () => {
      timer = undefined;
      if (!held) return;
      const sessionID = onScreen();
      if (busy || dialog || !sessionID) {
        retry();
        return;
      }
      const text = held;
      held = undefined;
      try {
        await context.client.session.prompt({ sessionID, text });
        failedWake = undefined;
      } catch (err) {
        // Keep the wake and try again; say so once, not every second.
        held ??= text;
        if (failedWake !== text) {
          failedWake = text;
          context.ui?.toast?.show?.({ title: "tailbus", message: `Couldn't wake the session yet: ${err}`, variant: "error" });
        }
        retry();
      }
    };

    start();

    const stops = [
      context.data.on("session.execution.started", (e: any) => {
        const id = sessionOf(e);
        if (id === undefined || id !== onScreen()) return;
        turn = id;
        busy = true;
        send({ event: "busy" });
      }),
      ...["session.execution.succeeded", "session.execution.failed", "session.execution.interrupted"].map(
        (type) =>
          context.data.on(type, (e: any) => {
            if (!mine(e)) return;
            if (turn !== undefined && sessionOf(e) !== turn) return;
            turn = undefined;
            busy = false;
            dialog = false;
            send({ event: "idle" });
          }),
      ),
      context.data.on("permission.asked", (e: any) => {
        if (!mine(e)) return;
        dialog = true;
        send({ event: "dialog_open" });
      }),
      context.data.on("permission.replied", (e: any) => {
        if (!mine(e)) return;
        dialog = false;
        send({ event: "dialog_closed" });
      }),
      context.data.on("session.model.selected", (e: any) => {
        const name = modelName(e?.data?.model);
        if (!mine(e) || !name) return;
        model = name;
        send({ event: "model", model });
      }),
    ];
    try {
      const name = modelName(context.ui?.model?.current?.());
      if (name) {
        model = name;
        send({ event: "model", model });
      }
    } catch {}
    send({ event: "idle" });

    return () => {
      stopped = true;
      for (const stop of stops) {
        try {
          stop?.();
        } catch {}
      }
      if (timer) clearTimeout(timer);
      helper?.stdin?.end();
      helper = undefined;
    };
  },
});

// tailbus's plugin for opencode, written by `tailbus @NAME opencode` for that
// launch and loaded as a CLI plugin through OPENCODE_CLI_CONFIG_CONTENT. The
// MCP server comes through OPENCODE_CONFIG_CONTENT, to the server of this
// launch's own (--standalone). This plugin wakes the session on screen when a
// bus message arrives: `tailbus hook native`, run beside it, says when, and
// this sends the prompt with opencode's own session.prompt. Nothing is saved
// to opencode's settings.
import { spawn, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";
import { Plugin } from "@opencode/plugin/tui";

const BIN = process.env.__PREFIX___BIN ?? "tailbus";
// How often a held wake is tried again, while the session is busy.
const RETRY_MS = 1000;

export default Plugin.define({
  id: "tailbus.wake",
  setup(context: any) {
    let helper: ChildProcess | undefined;
    let held: string | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let busy = false;
    let dialog = false;

    const send = (event: Record<string, unknown>) => {
      try {
        helper?.stdin?.write(JSON.stringify(event) + "\n");
      } catch {}
    };

    // The session on screen, if one is.
    const onScreen = (): string | undefined => {
      const route = context.ui?.router?.current?.();
      return route?.type === "session" ? route.sessionID : undefined;
    };
    const mine = (event: any) => {
      const id = event?.data?.sessionID;
      return id !== undefined && id === onScreen();
    };

    const deliver = async () => {
      timer = undefined;
      if (!held) return;
      if (busy || dialog) {
        timer = setTimeout(deliver, RETRY_MS);
        return;
      }
      const text = held;
      held = undefined;
      try {
        let sessionID = onScreen();
        if (!sessionID) {
          const created = await context.client.session.create({
            location: context.location ?? context.data.location.default(),
          });
          sessionID = created?.data?.id ?? created?.id;
          if (sessionID) context.ui.router.navigate({ type: "session", sessionID });
        }
        if (sessionID) await context.client.session.prompt({ sessionID, text });
      } catch (err) {
        context.ui?.toast?.show?.({ title: "tailbus", message: `Couldn't wake the session: ${err}`, variant: "error" });
      }
    };

    helper = spawn(BIN, ["hook", "native"], { stdio: ["pipe", "pipe", "ignore"], env: process.env });
    helper.on("exit", () => {
      helper = undefined;
    });
    createInterface({ input: helper.stdout! }).on("line", (line) => {
      try {
        const msg = JSON.parse(line);
        if (typeof msg.wake === "string") {
          held = msg.wake;
          if (!timer) void deliver();
        }
      } catch {}
    });

    const stops = [
      context.data.on("session.execution.started", (e: any) => {
        if (!mine(e)) return;
        busy = true;
        send({ event: "busy" });
      }),
      ...["session.execution.succeeded", "session.execution.failed", "session.execution.interrupted"].map(
        (type) =>
          context.data.on(type, (e: any) => {
            if (!mine(e)) return;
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
        const m = e?.data?.model;
        if (mine(e) && m?.id) send({ event: "model", model: m.providerID ? `${m.providerID}/${m.id}` : m.id });
      }),
    ];
    try {
      const m = context.ui?.model?.current?.();
      if (m?.id) send({ event: "model", model: m.providerID ? `${m.providerID}/${m.id}` : m.id });
    } catch {}
    send({ event: "idle" });

    return () => {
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

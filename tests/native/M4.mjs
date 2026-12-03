// M4: a failing send loses the wake. pi/omp: sendUserMessage throwing from the
// retry timer is an uncaught exception, a rejection is unhandled, and the wake
// is never tried again. opencode: a failed session.prompt only toasts.
import { load, fakeSpawn, piHost, ocHost, sleep, tick, check, done } from "./_harness.mjs";
const uncaught = [], unhandled = [];
process.on("uncaughtException", (e) => uncaught.push(String(e)));
process.on("unhandledRejection", (e) => unhandled.push(String(e)));
for (const rel of ["src/native/pi/tailbus.ts", "src/native/omp/index.ts"]) {
  for (const mode of ["throw", "reject"]) {
    uncaught.length = 0; unhandled.length = 0;
    const { spawn, spawns } = fakeSpawn();
    const ext = await load(rel, { spawn });
    const h = piHost();
    let n = 0;
    h.pi.sendResult = () => { if (n++ === 0) { if (mode === "throw") throw new Error("not ready"); return Promise.reject(new Error("not ready")); } };
    ext(h.pi);
    await h.fire("session_start");
    h.state.editor = "x";
    spawns[0].wake("tailbus: new message");
    await tick(); await sleep(20);
    h.state.editor = "";
    await sleep(3300); // first retry fails, later ones would succeed
    check(`${rel} ${mode}: no uncaught exception`, uncaught.length === 0, uncaught.join("; "));
    check(`${rel} ${mode}: no unhandled rejection`, unhandled.length === 0, unhandled.join("; "));
    check(`${rel} ${mode}: wake tried again after the failure`, h.sent.length >= 2, `sends=${h.sent.length}`);
  }
}
{
  const { spawn, spawns } = fakeSpawn();
  const plugin = await load("src/native/opencode/tui.ts", { spawn });
  const h = ocHost();
  let n = 0;
  h.context.promptResult = () => { if (n++ === 0) throw new Error("server busy"); };
  plugin.setup(h.context);
  spawns[0].wake("tailbus: new message");
  await tick(); await sleep(2300);
  check("opencode: failed prompt is retried or reported to the helper",
    h.calls.prompt.length >= 2 || spawns[0].lines.length > 1,
    `prompts=${h.calls.prompt.length} toasts=${h.calls.toast.length} helper=${JSON.stringify(spawns[0].events())}`);
}
done();

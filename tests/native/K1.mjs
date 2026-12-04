// K1: pi and omp refuse tool calls into tailbus's own folders. The
// extension asks the real `tailbus hook keep-out` (TAILBUS_BIN, with
// TAILBUS_HOME as the state folder, both set by tests/native_plugins.rs),
// and refuses a call it can't check.
import { load, piHost, check, done } from "./_harness.mjs";

const home = process.env.TAILBUS_HOME;
const bin = process.env.TAILBUS_BIN;
if (!home || !bin) {
  console.log("K1 needs TAILBUS_HOME and TAILBUS_BIN; run it through cargo test");
  process.exit(1);
}

const call = (h, toolName, input) => h.handlers.tool_call[0]({ toolName, input }, { ...h.ctx, cwd: "/tmp" });

for (const [app, rel] of [["pi", "src/native/pi/tailbus.ts"], ["omp", "src/native/omp/index.ts"]]) {
  process.env.TAILBUS_BIN = bin;
  const h = piHost();
  (await load(rel))(h.pi);
  check(`${app}: has a tool_call handler`, (h.handlers.tool_call ?? []).length === 1);

  const secret = await call(h, "read", { path: `${home}/bus.secret` });
  check(`${app}: reading the bus secret is refused`, secret?.block === true && /keeps the agents/.test(secret.reason), JSON.stringify(secret));
  const shell = await call(h, "bash", { command: `sqlite3 ${home}/bus.db .dump` });
  check(`${app}: a command naming the state folder is refused`, shell?.block === true, JSON.stringify(shell));
  const write = await call(h, "write", { path: `${home}/attachments/x`, content: "" });
  check(`${app}: writing an attachment is refused`, write?.block === true, JSON.stringify(write));
  const attachment = await call(h, "read", { path: `${home}/attachments/x` });
  check(`${app}: reading an attachment is allowed`, attachment === undefined, JSON.stringify(attachment));
  const work = await call(h, "bash", { command: "ls -la" });
  check(`${app}: everyday work is allowed`, work === undefined, JSON.stringify(work));

  // A tailbus that can't be run can't check the call, so it's refused.
  process.env.TAILBUS_BIN = "/nonexistent/tailbus";
  const gone = piHost();
  (await load(rel))(gone.pi);
  const unchecked = await call(gone, "read", { path: "README.md" });
  check(`${app}: a call that can't be checked is refused`, unchecked?.block === true && /couldn't check/.test(unchecked.reason), JSON.stringify(unchecked));
}
done();

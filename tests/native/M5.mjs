// M5: no 'error' listener on the helper: a missing tailbus binary (ENOENT)
// crashes the host process; a helper that dies is never started again.
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { load, fakeSpawn, piHost, ocHost, tick, check, done } from "./_harness.mjs";
const self = fileURLToPath(import.meta.url);
if (process.argv[2] === "child") {
  const rel = process.argv[3];
  const { spawn } = await import("node:child_process");
  const mod = await load(rel, { spawn });
  if (rel.includes("opencode")) mod.setup(ocHost().context);
  else { const h = piHost(); mod(h.pi); await h.fire("session_start"); }
  await new Promise((r) => setTimeout(r, 300));
  console.log("HOST STILL RUNNING");
  process.exit(0);
}
for (const rel of ["src/native/pi/tailbus.ts", "src/native/omp/index.ts", "src/native/opencode/tui.ts"]) {
  const r = spawnSync(process.execPath, [self, "child", rel], { env: { ...process.env, TAILBUS_BIN: "/nonexistent/tailbus" }, encoding: "utf8" });
  const err = (r.stderr.match(/Error: spawn[^\n]*/) ?? [""])[0];
  check(`${rel}: host survives a missing tailbus binary`, r.status === 0 && r.stdout.includes("HOST STILL RUNNING"), `status=${r.status} ${err}`);
}
for (const rel of ["src/native/pi/tailbus.ts", "src/native/omp/index.ts"]) {
  const { spawn, spawns } = fakeSpawn();
  const ext = await load(rel, { spawn });
  const h = piHost();
  ext(h.pi);
  await h.fire("session_start");
  spawns[0].emit("exit", 1);  // helper crashes
  await tick();
  await h.fire("agent_start");
  await h.fire(rel.includes("omp") ? "agent_end" : "agent_settled");
  check(`${rel}: a dead helper is started again`, spawns.length >= 2, `spawns=${spawns.length}`);
}
done();

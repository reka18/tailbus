// S3: pi/omp: helper1's late 'exit' clears the reference to helper2, so the
// next session_start spawns helper3 while helper2 still runs.
import { load, fakeSpawn, piHost, tick, check, done } from "./_harness.mjs";
for (const rel of ["src/native/pi/tailbus.ts", "src/native/omp/index.ts"]) {
  const { spawn, spawns } = fakeSpawn();
  const ext = await load(rel, { spawn });
  const h = piHost();
  ext(h.pi);
  await h.fire("session_start");
  await h.fire("session_shutdown");   // /new: helper1's stdin closed
  await h.fire("session_start");      // helper2 spawned before helper1 exits
  spawns[0].emit("exit", 0);          // helper1 exits now
  await tick();
  await h.fire("agent_start");
  check(`${rel}: helper2 still gets events`, spawns[1].events().includes("busy"), JSON.stringify(spawns[1].events()));
  await h.fire("session_start");      // e.g. /resume
  check(`${rel}: no third helper while helper2 runs`, spawns.length === 2, `spawns=${spawns.length}`);
}
done();

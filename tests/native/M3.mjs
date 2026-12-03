// M3: pi/omp hold a wake while the user types, then send it on retry even
// though a dialog (pi ui_prompt / omp tool approval) has opened meanwhile.
import { load, fakeSpawn, piHost, sleep, tick, check, done } from "./_harness.mjs";
for (const [rel, open] of [["src/native/pi/tailbus.ts", "ui_prompt_start"], ["src/native/omp/index.ts", "tool_approval_requested"]]) {
  const { spawn, spawns } = fakeSpawn();
  const ext = await load(rel, { spawn });
  const h = piHost();
  ext(h.pi);
  await h.fire("session_start");
  h.state.editor = "half typed";               // user typing: wake is held
  spawns[0].wake("tailbus: new message");
  await tick(); await sleep(20);
  check(`${rel}: held while typing`, h.sent.length === 0);
  await h.fire(open);                           // a dialog opens
  h.state.editor = "";                          // the editor reads empty under it
  await sleep(1300);                            // retry fires
  check(`${rel}: not sent while the dialog is open`, h.sent.length === 0, `sent=${h.sent.length}`);
}
done();

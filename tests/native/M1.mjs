// M1: opencode drops a turn's end for a session no longer on screen, so busy
// stays true and a later wake never goes out.
import { load, fakeSpawn, ocHost, sleep, tick, check, done } from "./_harness.mjs";
const { spawn, spawns } = fakeSpawn();
const plugin = await load("src/native/opencode/tui.ts", { spawn });
const h = ocHost();
plugin.setup(h.context);
const helper = spawns[0];
h.fire("session.execution.started", "A");          // turn starts in A, on screen
h.fire("permission.asked", "A");                    // A asks permission
h.state.route = { type: "home" };                   // user goes home
h.fire("permission.replied", "A");                  // answered elsewhere (e.g. tabs)
h.fire("session.execution.succeeded", "A");         // A's turn ends off screen
const ev = helper.events();
check("helper told idle after A's turn ended", ev.lastIndexOf("idle") > ev.lastIndexOf("busy"), JSON.stringify(ev));
check("helper told dialog closed", ev.lastIndexOf("dialog_closed") > ev.lastIndexOf("dialog_open"), JSON.stringify(ev));
h.state.route = { type: "session", sessionID: "A" }; // back to A, idle
helper.wake("tailbus: new message");
await tick(); await sleep(1300);
check("wake delivered to the idle session", h.calls.prompt.length === 1, `prompts=${h.calls.prompt.length}`);
done();

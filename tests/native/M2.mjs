// M2: opencode delivers a wake with no check on the user's draft. On the home
// screen it creates a session and navigates away from what the user is typing.
// opencode 2.3.2's TUI plugin context (ui: dialog, toast, format, router,
// panel, tabs, model, slot) has no prompt-text accessor, so the test models
// "the user is typing on home" and asserts the plugin doesn't leave the screen.
import { load, fakeSpawn, ocHost, sleep, tick, check, done } from "./_harness.mjs";
const { spawn, spawns } = fakeSpawn();
const plugin = await load("src/native/opencode/tui.ts", { spawn });
const h = ocHost();
h.state.route = { type: "home" }; // user is on home, typing a first prompt
plugin.setup(h.context);
spawns[0].wake("tailbus: new message");
await tick(); await sleep(50);
check("no session.create from the home screen", h.calls.create.length === 0, `create=${h.calls.create.length}`);
check("no navigate away from the home screen", h.calls.navigate.length === 0, JSON.stringify(h.calls.navigate));
check("no prompt sent", h.calls.prompt.length === 0, `prompt=${h.calls.prompt.length}`);
done();

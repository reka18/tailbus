// Regression tests for the native plugins (from the #62 review), run by
// tests/native_plugins.rs or by hand: `node tests/native/M1.mjs`.
// Loads a tailbus plugin source (src/native/...) with its host mocked.
// Node 24 strips the TypeScript types; the child_process and opencode
// imports are swapped for mocks on globalThis.__mocks.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
export const repo = path.resolve(here, "../..");
let n = 0;

export function fakeSpawn() {
  const spawns = [];
  const spawn = (bin, args) => {
    const child = new EventEmitter();
    child.lines = [];
    child.ended = false;
    child.stdin = { write: (s) => { child.lines.push(...s.trim().split("\n").map((l) => JSON.parse(l))); return true; }, end: () => { child.ended = true; }, on: () => {} };
    child.stdout = new PassThrough();
    child.wake = (text) => child.stdout.write(JSON.stringify({ wake: text }) + "\n");
    child.events = () => child.lines.map((l) => l.event);
    child.bin = bin;
    child.args = args;
    spawns.push(child);
    return child;
  };
  return { spawn, spawns };
}

export async function load(rel, { spawn } = {}) {
  let src = fs.readFileSync(path.join(repo, rel), "utf8").replaceAll("__PREFIX__", "TAILBUS");
  if (spawn) {
    src = src.replace(/^import \{ spawn, type ChildProcess \} from "node:child_process";$/m,
      "const { spawn } = globalThis.__mocks.cp;");
  }
  src = src.replace(/^import \{ Plugin \} from "@opencode\/plugin\/tui";$/m,
    "const Plugin = { define: (p: any) => p };");
  globalThis.__mocks = { cp: { spawn } };
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "tb-review-"));
  const file = path.join(dir, `plugin${n++}.ts`);
  fs.writeFileSync(file, src);
  return (await import(pathToFileURL(file).href)).default;
}

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const tick = () => new Promise((r) => setImmediate(r));

// pi/omp host: pi.on handlers, and a ctx whose state the test sets.
export function piHost() {
  const handlers = {};
  const sent = [];
  const pi = {
    on: (name, fn) => { (handlers[name] ??= []).push(fn); },
    sendUserMessage: (text, opts) => { sent.push(text); return pi.sendResult?.(text); },
    registerMcpServer: () => {},
    getMcpServers: () => ({}),
  };
  const state = { idle: true, editor: "" };
  const ctx = { isIdle: () => state.idle, ui: { getEditorText: () => state.editor }, model: undefined };
  const fire = async (name, event = {}) => { for (const fn of handlers[name] ?? []) await fn(event, ctx); };
  return { pi, ctx, state, sent, fire, handlers };
}

// opencode TUI host.
export function ocHost() {
  const handlers = {};
  const calls = { prompt: [], create: [], navigate: [], toast: [] };
  const state = { route: { type: "session", sessionID: "A" } };
  const context = {
    location: "/w",
    client: { session: {
      prompt: async (a) => { calls.prompt.push(a); if (context.promptResult) return context.promptResult(a); },
      create: async (a) => { calls.create.push(a); return { data: { id: "NEW" } }; },
    } },
    data: { on: (type, fn) => { (handlers[type] ??= []).push(fn); return () => {}; } },
    ui: {
      router: { current: () => state.route, navigate: (r) => { calls.navigate.push(r); state.route = r; } },
      toast: { show: (t) => calls.toast.push(t) },
      model: { current: () => undefined },
    },
  };
  const fire = (type, sessionID, extra = {}) => { for (const fn of handlers[type] ?? []) fn({ type, data: { sessionID, ...extra } }); };
  return { context, state, calls, fire };
}

let failed = 0;
export function check(name, ok, detail = "") {
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ": " + detail : ""}`);
  if (!ok) failed++;
}
export function done() {
  console.log(failed ? `${failed} FAILED` : "all passed");
  process.exit(failed ? 1 : 0);
}

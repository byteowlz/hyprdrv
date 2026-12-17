// Run with `node pi/test.mjs` and the Pi 1.10 SDK. No model calls or desktop access.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { delimiter, dirname, isAbsolute, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

function findSdk() {
  if (process.env.PI_SDK_DIR) return resolve(process.env.PI_SDK_DIR, "dist/index.js");
  for (const dir of (process.env.PATH ?? "").split(delimiter).filter(isAbsolute)) {
    const cli = join(dir, "pi");
    if (!existsSync(cli)) continue;
    for (let p = dirname(realpathSync(cli)); p !== dirname(p); p = dirname(p)) {
      if (p.endsWith("/pi-coding-agent") && existsSync(join(p, "dist/index.js"))) return join(p, "dist/index.js");
    }
  }
  throw new Error("Set PI_SDK_DIR to the installed @earendil-works/pi-coding-agent directory.");
}

const sdk = findSdk();
const extension = fileURLToPath(new URL("./index.ts", import.meta.url));
const binary = process.env.HYPRDRV_TEST_BIN;
const cwd = mkdtempSync(join(tmpdir(), "hyprdrv-test-"));
const agentDir = join(cwd, "agent");
for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, {
  HOME: cwd, TMPDIR: cwd, PATH: dirname(process.execPath) + ":/usr/bin:/bin",
  PI_CODING_AGENT_DIR: agentDir, PI_OFFLINE: "1", JITI_FS_CACHE: "0",
});

// A local typed classifier exercises the real Code Mode API without sending
// any data to an external model or requiring user credentials.
function fixtureProvider(pi) {
  pi.registerProvider("fixture", {
    apiKey: "offline",
    models: [{
      type: "classifier", id: "route", name: "Offline", api: "fixture-classify",
      baseUrl: "https://example.invalid", input: ["text"], contextWindow: 2048,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    }],
    classifiers: {
      "fixture-classify": { classify: async (model, context) => {
        assert.equal(context.questions.action.criteria["schedule.today"], "Check today’s schedule");
        return { provider: model.provider, model: model.id, stopReason: "stop", answers: {
          action: { type: "choice", choice: "schedule.today", probabilities: { "schedule.today": 1, abstain: 0 }, confidence: 1 },
        } };
      } },
    },
  });
}

async function exercise(pi, check, codeMode = false) {
  const settingsManager = pi.SettingsManager.inMemory();
  const resourceLoader = new pi.DefaultResourceLoader({
    cwd, agentDir, settingsManager, additionalExtensionPaths: [extension],
    extensionFactories: codeMode ? [pi.createCodemodeExtension(), fixtureProvider] : [],
    noExtensions: true, noSkills: true, noPromptTemplates: true, noThemes: true, noContextFiles: true,
  });
  await resourceLoader.reload();
  const { session, extensionsResult } = await pi.createAgentSession({
    cwd, agentDir, settingsManager, resourceLoader, noTools: "builtin",
    tools: codeMode ? ["+codemode"] : undefined,
    modelRuntime: await pi.ModelRuntime.create({ modelsPath: null, refreshOnCreate: false }),
    sessionManager: pi.SessionManager.inMemory(cwd),
  });
  const shutdown = () => session.extensionRunner.emit({ type: "session_shutdown", reason: "quit" });
  try {
    assert.deepEqual(extensionsResult.errors, []);
    await session.bindExtensions({});
    assert.deepEqual(session.getActiveToolNames().sort(), codeMode ? ["codemode", "hyprdrv"] : ["hyprdrv"]);
    const tool = session.agent.state.tools.find(t => t.name === "hyprdrv");
    assert.equal(tool.executionMode, "sequential");
    await check((args, signal = AbortSignal.timeout(10_000)) => tool.execute("test", args, signal), shutdown, session);
  } finally {
    await shutdown();
    session.dispose();
  }
}

// Script just the two model turns. Let Pi validate, dispatch and deliver
// the real tool result through its normal agent loop.
async function agentLoop(session, code, expected = /schedule\.today/) {
  const local = createRequire(sdk);
  const load = name => {
    const file = local.resolve.paths(name).map(dir => join(dir, "@earendil-works", name, "dist/index.js")).find(existsSync);
    assert.ok(file, "Missing Pi dependency " + name);
    return import(pathToFileURL(file).href);
  };
  const { Agent } = await load("pi-agent-core");
  const { createAssistantMessageEventStream } = await load("pi-ai");
  let turn = 0;
  const agent = new Agent({
    initialState: { tools: session.agent.state.tools },
    streamFn(model) {
      const stream = createAssistantMessageEventStream();
      const request = ++turn === 1;
      const message = {
        role: "assistant", api: model.api, provider: model.provider, model: model.id, timestamp: Date.now(),
        usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
          cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
        stopReason: request ? "toolUse" : "stop",
        content: request ? [{ type: "toolCall", id: "discovery", name: "codemode", arguments: { code } }]
          : [{ type: "text", text: "Done" }],
      };
      stream.push({ type: "done", reason: message.stopReason, message });
      return stream;
    },
  });
  // Pi attributes nested tool calls to the current session turn.
  agent.subscribe(event => {
    if (event.type === "message_end") session.agent.state.messages = agent.state.messages;
  });
  await agent.prompt("Which action could check my schedule?");
  const results = agent.state.messages.filter(m => m.role === "toolResult");
  assert.equal(turn, 2);
  assert.equal(results.length, 1);
  assert.equal(results[0].isError, false, JSON.stringify(results[0].content));
  assert.match(JSON.stringify(results[0].content), expected);
}

async function synthetic(call, shutdown) {
  const catalog = async () => JSON.parse((await call({ op: "catalog" })).content[0].text);
  const first = await catalog();
  assert.equal(first.id, 1);
  await assert.rejects(call({ op: "inspect", query: "€".repeat(41) }), /Invalid fields/);
  await assert.rejects(call({ op: "inspect", limit: 41 }), /Invalid fields/);
  await assert.rejects(call({ op: "press", ref: "x", confirm: true }), /Invalid fields/);
  await assert.rejects(call({ op: "act", action: "open.safari", query: "x" }), /Invalid fields/);
  for (const goal of [undefined, "", "   ", "ü".repeat(257), "test\nrun", "\u202e", "\u200b"]) {
    await assert.rejects(call({ op: "goal", goal }), /Invalid fields/);
  }
  await assert.rejects(call({ op: "goal", goal: "Read a window", approved: true }), /Invalid fields/);
  await assert.rejects(call({ op: "goal", goal: "Read a window", action: "open.safari" }), /Invalid fields/);
  const next = await call({ op: "inspect", query: "€".repeat(40), limit: 1 });
  assert.deepEqual(JSON.parse(next.content[0].text), { pid: first.pid, id: 2 });
  const task = "ü".repeat(256);
  const done = await call({ op: "goal", goal: task });
  assert.deepEqual(JSON.parse(done.content[0].text), { answer: task, untrusted: true, truncated: false });
  assert.equal((await call({ op: "goal", goal: "denied" })).isError, true);
  assert.notEqual((await catalog()).pid, first.pid);
  const before = await catalog();
  assert.equal((await call({ op: "press", ref: "denied" })).isError, true);
  assert.notEqual((await catalog()).pid, before.pid);
  for (const query of ["wrong-id", "extra-line", "oversize"]) {
    await assert.rejects(call({ op: "inspect", query }), /did not confirm/);
  }
  for (const args of [{ op: "inspect", query: "hold" }, { op: "goal", goal: "hold" }]) {
    const active = await catalog();
    const cancel = new AbortController();
    const pending = assert.rejects(call(args, cancel.signal), /did not confirm/);
    await assert.rejects(catalog(), /already in progress/);
    cancel.abort();
    await pending;
    assert.notEqual((await catalog()).pid, active.pid);
  }
  const stale = assert.rejects(call({ op: "inspect", query: "hold" }), /did not confirm/);
  await shutdown();
  await stale;
  await assert.rejects(catalog(), /cancelled/);
}

try {
  const pi = await import(pathToFileURL(sdk).href);
  const helper = join(cwd, ".local/lib/hyprdrv/hyprdrv.app/Contents/MacOS/hyprdrv");
  mkdirSync(dirname(helper), { recursive: true });
  writeFileSync(helper, String.raw`#!/usr/bin/env node
if (process.argv.length !== 3 || process.argv[2] !== "agent") process.exit(1);
require("node:readline").createInterface({ input: process.stdin }).on("line", line => {
  const { id, op, query, ref, goal } = JSON.parse(line);
  if (query === "hold" || goal === "hold") return;
  if (query === "oversize") return process.stdout.write("x".repeat(65537));
  const reply = ref === "denied" || goal === "denied" ? { id, ok: false, error: "denied" }
    : op === "goal" ? { id, ok: true, result: { answer: goal, untrusted: true, truncated: false } }
    : { id: query === "wrong-id" ? id + 1 : id, ok: true, result: { pid: process.pid, id } };
  process.stdout.write(JSON.stringify(reply) + (query === "extra-line" ? "\n{}\n" : "\n"));
});
`, { mode: 0o700 });
  await exercise(pi, synthetic);
  await exercise(pi, async (_call, _shutdown, session) => {
    await agentLoop(session, 'return await tools.hyprdrv({ op: "goal", goal: "Summarize this window" });', /Summarize this window/);
  }, true);
  console.log("Pi", pi.VERSION, "session and synthetic transport passed");
  if (binary) {
    assert.ok(isAbsolute(binary), "HYPRDRV_TEST_BIN must be absolute");
    process.env.HYPRDRV_BIN = binary;
    await exercise(pi, async (call, _shutdown, session) => {
      await agentLoop(session, `
        const {actions} = JSON.parse(await tools.hyprdrv({op:"catalog"}));
        const schedule = actions.find(a => a.id === "schedule.today");
        const [model] = await models.getAvailableOfType("classifier", "fixture");
        const result = await models.classify(model, {
          state: { request: "What is on my schedule?" },
          questions: { action: { type: "choice", instructions: "Pick the matching action or abstain.",
            criteria: { [schedule.id]: schedule.label, abstain: "No match" } } }
        });
        return result.answers.action.choice;
      `);
      const catalog = (await call({ op: "catalog" })).content[0].text;
      assert.match(catalog, /"schedule\.today"/);
      assert.equal(JSON.parse(catalog).goal.max_bytes, 512);
      assert.equal((await call({ op: "act", action: "unknown.test" })).isError, true);
      assert.equal((await call({ op: "press", ref: "stale" })).isError, true);
    }, true);
    console.log("Native catalog, Code Mode classifier and invalid request checks passed");
  }
} finally {
  rmSync(cwd, { force: true, recursive: true });
}

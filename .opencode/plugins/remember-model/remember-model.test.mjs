import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setupRememberModel } from "./remember-model.mjs";

const model = { providerID: "test", id: "coder", variant: "deep" };

async function fixture(t, saved, sharedRoot) {
  const root = sharedRoot ?? await mkdtemp(join(tmpdir(), "remember-model-"));
  const file = join(root, ".opencode", "last-model.json");
  if (saved !== undefined) {
    await mkdir(join(root, ".opencode"));
    await writeFile(file, typeof saved === "string" ? saved : JSON.stringify(saved));
  }
  const hooks = {};
  const sessions = {
    main: { projectID: "project", location: { directory: root } },
    child: { projectID: "project", parentID: "main", location: { directory: root } },
    other: { projectID: "project", location: { directory: `${root}-other` } },
    foreign: { projectID: "other", location: { directory: root } },
  };
  const catalog = [{ ...model, enabled: true, variants: [{ id: "deep" }], cost: [] }];
  const switches = [];
  let transform;
  let selected;
  const removed = new Set();
  const editor = {
    list: () => catalog.filter(m => !removed.has(`${m.providerID}/${m.id}`)),
    get: (providerID, id) => editor.list().find(m => m.providerID === providerID && m.id === id),
    remove: (providerID, id) => removed.add(`${providerID}/${id}`),
    default: { set: (providerID, id) => { selected = { providerID, id }; } },
  };
  let publish;
  const ctx = {
    location: { directory: root, project: { id: "project" } },
    model: {
      transform: async fn => { transform = fn; fn(editor); },
      reload: async () => { removed.clear(); transform(editor); },
      list: async input => {
        assert.deepEqual(input, { location: { directory: root } });
        return { location: { directory: root }, data: editor.list() };
      },
    },
    session: {
      get: async ({ sessionID }) => sessions[sessionID],
      context: async ({ sessionID }) => sessions[sessionID].messages ?? [],
      hook: async (name, fn) => { hooks[name] = fn; },
      switchModel: async input => switches.push(input),
    },
    event: {
      async *subscribe({ types, signal }) {
        assert.deepEqual(types, ["session.model.selected"]);
        const queue = [];
        let wake;
        publish = value => new Promise(done => {
          queue.push({ value, done });
          wake?.();
        });
        const abort = () => wake?.();
        signal.addEventListener("abort", abort, { once: true });
        try {
          while (!signal.aborted) {
            if (!queue.length) await new Promise(resolve => { wake = resolve; });
            wake = undefined;
            if (signal.aborted) break;
            const { value, done } = queue.shift();
            yield value;
            done();
          }
        } finally {
          signal.removeEventListener("abort", abort);
        }
      },
    },
  };
  const cleanup = await setupRememberModel(ctx, root);
  t.after(async () => {
    await cleanup();
    if (!sharedRoot) await rm(root, { recursive: true, force: true });
  });
  const select = (sessionID, model) => publish({
    type: "session.model.selected",
    data: { sessionID, model },
  });
  return { root, file, hooks, sessions, switches, catalog, ctx, select, selected: () => selected };
}

test("persists the primary model and restores the default and variant after reload", async t => {
  const f = await fixture(t);
  assert.equal(f.selected(), undefined);
  await f.hooks.context({ sessionID: "main", model });
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")), { version: 1, model });
  assert.deepEqual(f.selected(), { providerID: "test", id: "coder" });
  const restored = await fixture(t, JSON.parse(await readFile(f.file, "utf8")));
  assert.deepEqual(restored.selected(), { providerID: "test", id: "coder" });
  await restored.hooks.prompt({ sessionID: "main" });
  assert.deepEqual(restored.switches, [{ sessionID: "main", model }]);
});

test("ignores children, other directories and other projects", async t => {
  const f = await fixture(t, { version: 1, model });
  for (const sessionID of ["child", "other", "foreign"]) {
    await f.hooks.context({ sessionID, model: { ...model, id: "wrong" } });
    await f.hooks.prompt({ sessionID });
  }
  assert.deepEqual(f.switches, []);
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")).model, model);
});

test("preserves explicit selections, resumed sessions and forks", async t => {
  const f = await fixture(t, { version: 1, model });
  f.sessions.main.model = { providerID: "other", id: "explicit" };
  await f.hooks.prompt({ sessionID: "main" });
  delete f.sessions.main.model;
  f.sessions.main.messages = [{ type: "user" }];
  await f.hooks.prompt({ sessionID: "main" });
  f.sessions.main.messages = [];
  f.sessions.main.fork = { sessionID: "original" };
  await f.hooks.prompt({ sessionID: "main" });
  assert.deepEqual(f.switches, []);
});

test("refuses silent fallback for unavailable models and tolerates missing variants", async t => {
  const f = await fixture(t, { version: 1, model });
  f.catalog[0].enabled = false;
  await assert.rejects(f.hooks.prompt({ sessionID: "main" }), /automatic fallback was prevented/);
  assert.deepEqual(f.switches, []);
  f.catalog[0].enabled = true;
  f.catalog[0].variants = [];
  await f.hooks.prompt({ sessionID: "main" });
  assert.deepEqual(f.switches[0].model, { providerID: "test", id: "coder" });
});

test("malformed state does not prevent startup or subsequent persistence", async t => {
  const f = await fixture(t, "{invalid");
  assert.equal(f.selected(), undefined);
  await f.hooks.context({ sessionID: "main", model });
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")).model, model);
});

test("serializes concurrent writes and retains the last model", async t => {
  const f = await fixture(t);
  const last = { providerID: "test", id: "coder" };
  await Promise.all([
    f.select("main", model),
    f.select("main", last),
  ]);
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")).model, last);
});

test("records a selection without waiting for a message", async t => {
  const f = await fixture(t);
  await f.select("main", model);
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")).model, model);
  assert.deepEqual(f.selected(), { providerID: "test", id: "coder" });
});

test("a request in an older session cannot overwrite the latest selection", async t => {
  const f = await fixture(t);
  await f.select("main", model);
  const old = { ...model, id: "old" };
  f.catalog.push({ ...old, enabled: true, variants: [], cost: [] });
  f.sessions.older = { projectID: "project", location: { directory: f.root }, model: old };
  await f.hooks.context({ sessionID: "older", model: old });
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")).model, model);
});

test("new sessions read another plugin instance's latest selection", async t => {
  const first = await fixture(t, { version: 1, model });
  const second = await fixture(t, undefined, first.root);
  const next = { providerID: "test", id: "next" };
  for (const f of [first, second]) {
    f.catalog.push({ ...next, enabled: true, variants: [], cost: [] });
  }
  await first.select("main", next);
  await second.hooks.prompt({ sessionID: "main" });
  assert.deepEqual(second.switches, [{ sessionID: "main", model: next }]);
  assert.deepEqual(second.selected(), { providerID: "test", id: "next" });
});

test("ignores selection events from children and unrelated projects", async t => {
  const f = await fixture(t);
  for (const sessionID of ["child", "other", "foreign"]) await f.select(sessionID, model);
  await assert.rejects(readFile(f.file), { code: "ENOENT" });
});

test("removes free OpenCode models but preserves paid OpenCode and other providers", async t => {
  const f = await fixture(t, { version: 1, model });
  const free = { providerID: "opencode", id: "free", enabled: true, cost: [{ input: 0 }], variants: [] };
  const paid = { ...free, id: "paid", cost: [{ input: 1 }] };
  const mixed = { ...free, id: "mixed", cost: [{ input: 0 }, { input: 1 }] };
  const go = { ...free, providerID: "opencode-go" };
  f.catalog.push(free, paid, mixed, go);
  await f.ctx.model.reload();
  const { data: models } = await f.ctx.model.list({ location: { directory: f.root } });
  assert.equal(models.includes(free), false);
  assert.equal(models.includes(go), false);
  assert.equal(models.includes(paid), true);
  assert.equal(models.includes(mixed), true);
  assert.equal(models.some(m => m.providerID === "test"), true);
  await f.select("main", free);
  await f.hooks.context({ sessionID: "main", model: free });
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")).model, model);
});

test("a free fallback cannot seed an empty preference", async t => {
  const f = await fixture(t);
  const free = { providerID: "opencode", id: "fallback", enabled: true, cost: [], variants: [] };
  f.catalog.push(free);
  await f.hooks.context({ sessionID: "main", model: free });
  await assert.rejects(readFile(f.file), { code: "ENOENT" });
});

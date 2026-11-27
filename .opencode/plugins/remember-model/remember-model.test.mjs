import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile, mkdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setupRememberModel } from "./remember-model.mjs";

const model = { providerID: "test", id: "coder", variant: "deep" };

async function fixture(t, saved) {
  const root = await mkdtemp(join(tmpdir(), "remember-model-"));
  t.after(() => rm(root, { recursive: true, force: true }));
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
  const catalog = [{ ...model, enabled: true, variants: [{ id: "deep" }] }];
  const switches = [];
  let transform;
  let selected;
  const editor = {
    get: (providerID, id) => catalog.find(m => m.providerID === providerID && m.id === id),
    default: { set: (providerID, id) => { selected = { providerID, id }; } },
  };
  const ctx = {
    location: { project: { id: "project" } },
    model: {
      transform: async fn => { transform = fn; fn(editor); },
      reload: async () => transform(editor),
      list: async () => catalog,
    },
    session: {
      get: async ({ sessionID }) => sessions[sessionID],
      context: async ({ sessionID }) => sessions[sessionID].messages ?? [],
      hook: async (name, fn) => { hooks[name] = fn; },
      switchModel: async input => switches.push(input),
    },
  };
  await setupRememberModel(ctx, root);
  return { root, file, hooks, sessions, switches, catalog, selected: () => selected };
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

test("ignores unavailable models and falls back when a variant disappears", async t => {
  const f = await fixture(t, { version: 1, model });
  f.catalog[0].enabled = false;
  await f.hooks.prompt({ sessionID: "main" });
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
    f.hooks.context({ sessionID: "main", model }),
    f.hooks.context({ sessionID: "main", model: last }),
  ]);
  assert.deepEqual(JSON.parse(await readFile(f.file, "utf8")).model, last);
});

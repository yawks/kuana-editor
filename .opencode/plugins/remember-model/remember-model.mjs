import { mkdir, readFile, rename, unlink, writeFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { watchFile, unwatchFile } from "node:fs";
import { isAbsolute, join, relative, resolve } from "node:path";

function modelRef(value) {
  if (!value || typeof value !== "object") return undefined;
  if (typeof value.providerID !== "string" || !value.providerID.trim()) return undefined;
  if (typeof value.id !== "string" || !value.id.trim()) return undefined;
  if (value.variant !== undefined &&
      (typeof value.variant !== "string" || !value.variant.trim())) return undefined;
  return {
    providerID: value.providerID,
    id: value.id,
    ...(value.variant === undefined ? {} : { variant: value.variant }),
  };
}

function within(root, directory) {
  if (typeof directory !== "string") return false;
  const path = relative(root, resolve(directory));
  return path === "" || (!isAbsolute(path) && path !== ".." && !path.startsWith("../"));
}

function available(models, ref) {
  const model = models.find(model =>
    model.providerID === ref.providerID && model.id === ref.id && model.enabled);
  if (!model) return undefined;
  // Keep the base model usable when a formerly available variant disappears.
  return ref.variant && !model.variants.some(variant => variant.id === ref.variant)
    ? { providerID: ref.providerID, id: ref.id }
    : ref;
}

function freeOpenCode(model) {
  return ["opencode", "opencode-go"].includes(model.providerID) &&
    model.cost.every(tier => !tier.input);
}

export async function setupRememberModel(ctx, projectRoot) {
  const root = resolve(projectRoot);
  const directory = join(root, ".opencode");
  const file = join(directory, "last-model.json");
  const warn = error => console.warn("[kuana.remember-model]", error.message);
  // Unlike session.get/context, model.list retains the location/data envelope.
  const models = async () => (await ctx.model.list({
    location: { directory: ctx.location.directory },
  })).data;
  let remembered;
  let pending = Promise.resolve();

  async function refresh() {
    let next;
    try {
      const saved = JSON.parse(await readFile(file, "utf8"));
      next = saved.version === 1 ? modelRef(saved.model) : undefined;
      if (!next) throw new Error("Invalid last-model.json; keeping the previous preference.");
    } catch (error) {
      if (error.code !== "ENOENT") {
        warn(error);
        return false;
      }
    }
    if (JSON.stringify(next) === JSON.stringify(remembered)) return false;
    remembered = next;
    return true;
  }
  await refresh();

  // A transform changes the project catalog default, never a session's explicit selection.
  await ctx.model.transform(editor => {
    // Avoid the free-model fallback even while providers are still publishing.
    for (const model of editor.list()) {
      if (freeOpenCode(model)) editor.remove(model.providerID, model.id);
    }
    if (!remembered) return;
    const model = editor.get(remembered.providerID, remembered.id);
    if (model?.enabled) editor.default.set(remembered.providerID, remembered.id);
  });

  const changed = () => {
    pending = pending.then(async () => {
      if (await refresh()) await ctx.model.reload();
    }).catch(warn);
  };
  watchFile(file, { persistent: false, interval: 250 }, changed);

  async function ownRootSession(sessionID) {
    const session = await ctx.session.get({ sessionID });
    return !session.parentID &&
      session.projectID === ctx.location.project.id &&
      within(root, session.location.directory) ? session : undefined;
  }

  // Catalog defaults cannot retain variants. Restore the full reference before the
  // first prompt, but do not alter resumed sessions, forks, or explicit selections.
  await ctx.session.hook("prompt", async event => {
    await pending;
    if (await refresh()) await ctx.model.reload();
    if (!remembered) return;
    const session = await ownRootSession(event.sessionID);
    if (!session || session.model || session.fork) return;
    if ((await ctx.session.context({ sessionID: event.sessionID })).length) return;
    const model = available(await models(), remembered);
    if (!model) {
      throw new Error(
        `Remembered model ${remembered.providerID}/${remembered.id} is unavailable. ` +
        "Connect its provider or choose another model; automatic fallback was prevented.",
      );
    }
    await ctx.session.switchModel({ sessionID: event.sessionID, model });
  });

  async function remember(value) {
    const model = modelRef(value);
    if (!model) return;
    pending = pending.then(async () => {
      await refresh();
      const candidate = (await models()).find(m => m.providerID === model.providerID && m.id === model.id);
      if (!candidate || !candidate.enabled || freeOpenCode(candidate)) return;
      if (JSON.stringify(model) === JSON.stringify(remembered)) return;
      const temporary = `${file}.${randomUUID()}.tmp`;
      try {
        await mkdir(directory, { recursive: true });
        await writeFile(temporary, `${JSON.stringify({
          version: 1,
          model,
        }, null, 2)}\n`, { mode: 0o600 });
        await rename(temporary, file);
        remembered = model;
        await ctx.model.reload();
      } finally {
        await unlink(temporary).catch(() => {});
      }
    }).catch(warn);
    await pending;
  }

  // Record actual selection events, even before a prompt is sent. A request in
  // an older conversation must not overwrite a more recent explicit choice.
  const controller = new AbortController();
  const events = (async () => {
    for await (const event of ctx.event.subscribe({
      types: ["session.model.selected"],
      signal: controller.signal,
    })) {
      try {
        if (await ownRootSession(event.data.sessionID)) await remember(event.data.model);
      } catch (error) {
        warn(error);
      }
    }
  })().catch(error => {
    if (!controller.signal.aborted) warn(error);
  });

  // Seed only when there is no preference yet. Never learn a fallback or let an
  // old session's model replace the most recently selected model.
  await ctx.session.hook("context", async event => {
    try {
      await pending;
      await refresh();
      if (!remembered && await ownRootSession(event.sessionID)) await remember(event.model);
    } catch (error) {
      warn(error);
    }
  });

  return async () => {
    unwatchFile(file, changed);
    controller.abort();
    await events;
    await pending;
  };
}

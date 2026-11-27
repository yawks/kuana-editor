import { mkdir, readFile, rename, unlink, writeFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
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

export async function setupRememberModel(ctx, projectRoot) {
  const root = resolve(projectRoot);
  const directory = join(root, ".opencode");
  const file = join(directory, "last-model.json");
  const warn = error => console.warn("[kuana.remember-model]", error.message);
  let remembered;
  let pending = Promise.resolve();

  try {
    const saved = JSON.parse(await readFile(file, "utf8"));
    remembered = saved.version === 1 ? modelRef(saved.model) : undefined;
    if (!remembered) warn(new Error("Invalid last-model.json; keeping the OpenCode default."));
  } catch (error) {
    if (error.code !== "ENOENT") warn(error);
  }

  // A transform changes the project catalog default, never a session's explicit selection.
  await ctx.model.transform(editor => {
    if (!remembered) return;
    const model = editor.get(remembered.providerID, remembered.id);
    if (model?.enabled) editor.default.set(remembered.providerID, remembered.id);
  });

  async function ownRootSession(sessionID) {
    const session = await ctx.session.get({ sessionID });
    return !session.parentID &&
      session.projectID === ctx.location.project.id &&
      within(root, session.location.directory) ? session : undefined;
  }

  // Catalog defaults cannot retain variants. Restore the full reference before the
  // first prompt, but do not alter resumed sessions, forks, or explicit selections.
  await ctx.session.hook("prompt", async event => {
    try {
      if (!remembered) return;
      const session = await ownRootSession(event.sessionID);
      if (!session || session.model || session.fork) return;
      if ((await ctx.session.context({ sessionID: event.sessionID })).length) return;
      const model = available(await ctx.model.list(), remembered);
      if (model) await ctx.session.switchModel({ sessionID: event.sessionID, model });
    } catch (error) {
      warn(error);
    }
  });

  // context is only the primary agent loop: title generation, compaction,
  // transient generation and child agents must not replace the remembered model.
  await ctx.session.hook("context", async event => {
    try {
      const model = modelRef(event.model);
      if (!model || !await ownRootSession(event.sessionID)) return;
      pending = pending.then(async () => {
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
    } catch (error) {
      // Preference persistence must never prevent a model request.
      warn(error);
    }
  });

  return async () => { await pending; };
}

// Only metadata is queried here. The installed quota plugin handles credentials
// and authenticated provider requests in fresh.mjs; tokens are never exported.
import { createRequire } from 'node:module';
import { existsSync, readdirSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

export function findQuotaCli(cache, configured = '') {
  if (configured) {
    if (!existsSync(configured)) throw new Error('Configured quota_cli does not exist.');
    return configured;
  }
  const root = join(cache, 'opencode', 'npm', '@slkiser');
  const candidates = [];
  if (existsSync(root)) for (const pkg of readdirSync(root)) {
    if (!pkg.startsWith('opencode-quota@')) continue;
    const dir = join(root, pkg);
    for (const version of readdirSync(dir)) {
      const cli = join(dir, version, 'node_modules/@slkiser/opencode-quota/dist/bin/opencode-quota.js');
      if (existsSync(cli)) candidates.push(cli);
    }
  }
  candidates.sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
  if (!candidates.length) throw new Error('OpenCode Quota not found. Install @slkiser/opencode-quota in OpenCode, or set quota_cli in the extension settings.');
  return candidates[0];
}

export function accountsFromDatabase(path) {
  const { DatabaseSync } = createRequire(import.meta.url)('node:sqlite');
  const db = new DatabaseSync(path, { readOnly: true });
  try {
    return db.prepare("SELECT id, label, active FROM credential WHERE integration_id = 'openai' ORDER BY active DESC, time_updated DESC, id DESC").all()
      .map(row => ({ id: row.id, label: row.label, active: row.active === 1 }));
  } finally { db.close(); }
}

export function resetLabel(seconds, now = Date.now()) {
  if (!Number.isFinite(seconds)) return null;
  const reset = new Date(seconds * 1000);
  if (!Number.isFinite(reset.getTime())) return null;
  if (reset.getTime() <= now) return 'due now · refresh quota';
  const minutes = Math.ceil((reset.getTime() - now) / 60000);
  if (minutes < 60) return `in ${minutes} ${minutes === 1 ? 'minute' : 'minutes'}`;
  const today = new Date(now);
  if (reset.toDateString() === today.toDateString()) {
    return `in ${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, '0')}m`;
  }
  return `${reset.toLocaleDateString('en-GB', { weekday: 'long' })} at ${reset.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false })}`;
}

export function normalize(accounts, report, now = Date.now()) {
  if (report.version !== 3) throw new Error('Unsupported OpenCode Quota export version; expected 3.');
  const provider = report.providers?.openai;
  const entries = provider?.status === 'ok' && Array.isArray(provider.entries) ? provider.entries : [];
  const ageSeconds = Number.isFinite(provider?.fetchedAt)
    ? Math.max(0, Math.floor(now / 1000 - provider.fetchedAt)) : null;
  const active = accounts.filter(a => a.active);
  return {
    active: active.length === 1 ? active[0].label : null,
    ageSeconds,
    providerStatus: provider?.status ?? 'unavailable',
    accounts: accounts.map(account => {
      // The plugin appends plan names. Match exactly or with a known plan suffix;
      // never attach another account's quota when aliases are ambiguous.
      const names = [...new Set(entries.map(e => e.account).filter(name =>
        name === account.label || ['Plus', 'Pro', 'Business', 'Free', 'Enterprise', 'Edu'].some(plan => name === `${account.label} (${plan})`)))];
      const uniqueLabel = accounts.filter(a => a.label === account.label).length === 1;
      const matched = uniqueLabel && names.length === 1 ? entries.filter(e => e.account === names[0]) : [];
      return { ...account, windows: matched.map(entry => ({
        window: entry.window,
        remaining: Number.isFinite(entry.percentRemaining) && entry.percentRemaining >= 0 && entry.percentRemaining <= 100
          ? entry.percentRemaining : null,
        reset: resetLabel(entry.resetAt, now),
        reference: linearRemaining(entry.window, entry.resetAt, now),
      })) };
    }),
  };
}

// Quotas are displayed as remaining, so the linear reference falls from 100
// to 0 over the window. An elapsed reset belongs to stale data: hide its marker.
export function linearRemaining(window, resetAt, now = Date.now()) {
  const duration = { '5h': 5 * 3600, Weekly: 7 * 24 * 3600 }[window];
  if (!duration || !Number.isFinite(resetAt) || !Number.isFinite(now)) return null;
  const secondsLeft = resetAt - now / 1000;
  if (secondsLeft <= 0) return null;
  return Math.min(100, secondsLeft / duration * 100);
}

export function snapshot(settings = {}) {
  const home = homedir();
  const data = process.env.XDG_DATA_HOME || join(home, '.local/share');
  const cache = process.env.XDG_CACHE_HOME || join(home, '.cache');
  const database = settings.database || process.env.OPENCODE_DB || join(data, 'opencode/opencode.db');
  if (!existsSync(database)) throw new Error('OpenCode database not found. Sign in to OpenCode first, or set database in the extension settings.');
  try {
    const cli = findQuotaCli(cache, settings.quota_cli);
    const { report, cached } = readQuotaReport(cli, database);
    const result = normalize(accountsFromDatabase(database), report);
    result.fromCache = cached;
    if (cached) result.quotaError = 'Live quota refresh failed (network, authentication or incompatible plugin). Showing saved quotas; automatic refresh will retry.';
    return result;
  } catch {
    const result = normalize(accountsFromDatabase(database), { version: 3 });
    result.fromCache = true;
    result.quotaError = 'Cannot fetch or read quotas. Check the installed @slkiser/opencode-quota plugin, quota_cli setting, network and OpenAI sign-in.';
    return result;
  }
}

export function readQuotaReport(cli, database, run = execFileSync) {
  const options = {
    encoding: 'utf8', maxBuffer: 1024 * 1024,
    env: { ...process.env, OPENCODE_DB: database, NODE_NO_WARNINGS: '1' },
    stdio: ['ignore', 'pipe', 'pipe'],
    killSignal: 'SIGKILL',
  };
  try {
    const helper = fileURLToPath(new URL('./fresh.mjs', import.meta.url));
    const report = JSON.parse(run(process.execPath, [helper, cli], { ...options, timeout: 30000 }));
    if (report.version !== 3 || report.providers?.openai?.status !== 'ok') throw new Error('Invalid live report');
    return { report, cached: false };
  } catch {
    const report = JSON.parse(run(process.execPath, [cli, 'show', '--provider', 'openai', '--json'], { ...options, timeout: 15000 }));
    if (report.version !== 3) throw new Error('Invalid saved report');
    return { report, cached: true };
  }
}

export function supportsSqlite(version) {
  const [major, minor] = version.replace(/^v/, '').split('.').map(Number);
  return major > 23 || (major === 23 && minor >= 4) || (major === 22 && minor >= 13);
}

// Finder's PATH may select an old system Node before the user's nvm installation.
function compatibleNode() {
  const versions = join(homedir(), '.nvm/versions/node');
  const nvm = existsSync(versions) ? readdirSync(versions)
    .filter(supportsSqlite).sort((a, b) => b.localeCompare(a, undefined, { numeric: true }))
    .map(version => join(versions, version, 'bin/node')) : [];
  for (const node of [...nvm, '/opt/homebrew/bin/node', '/usr/local/bin/node']) {
    if (!existsSync(node) || node === process.execPath) continue;
    try {
      const version = execFileSync(node, ['-p', 'process.versions.node'], { encoding: 'utf8', timeout: 3000 });
      if (supportsSqlite(version.trim())) return node;
    } catch { /* Try the next installed runtime. */ }
  }
  throw new Error(`Node.js ${process.versions.node} was selected by Kuana; Node.js 22.13+ is required and no compatible installation was found.`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    if (supportsSqlite(process.versions.node)) console.log(JSON.stringify(snapshot(JSON.parse(process.argv[2] || '{}'))));
    else process.stdout.write(execFileSync(compatibleNode(), [fileURLToPath(import.meta.url), ...process.argv.slice(2)], {
      encoding: 'utf8', timeout: 50000, maxBuffer: 1024 * 1024,
      env: { ...process.env, NODE_NO_WARNINGS: '1' }, stdio: ['ignore', 'pipe', 'pipe'],
    }));
  }
  catch (error) {
    console.log(JSON.stringify({ error: error.message }));
    process.exitCode = 1;
  }
}

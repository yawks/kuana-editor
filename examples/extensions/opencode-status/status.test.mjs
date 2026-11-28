import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DatabaseSync } from 'node:sqlite';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { accountsFromDatabase, normalize, supportsSqlite, resetLabel, linearRemaining, readQuotaReport } from './status.mjs';

test('refresh fetches live JSON without starting OpenCode and passes the chosen database', () => {
  const report = { version: 3, providers: { openai: { status: 'ok', fetchedAt: 123, entries: [] } } };
  let calls = 0;
  const result = readQuotaReport('/plugin/dist/bin/opencode-quota.js', '/chosen/opencode.db', (node, args, options) => {
    calls++;
    assert.equal(node, process.execPath);
    assert.ok(args[0].endsWith('/fresh.mjs'));
    assert.equal(args[1], '/plugin/dist/bin/opencode-quota.js');
    assert.equal(options.env.OPENCODE_DB, '/chosen/opencode.db');
    assert.equal(options.timeout, 30000);
    assert.equal(options.killSignal, 'SIGKILL');
    return JSON.stringify(report);
  });
  assert.deepEqual(result, { report, cached: false });
  assert.equal(calls, 1);
});

test('failed, timed out, incompatible or invalid live refresh falls back to saved quotas', () => {
  const cached = { version: 3, providers: { openai: { status: 'ok', fetchedAt: 100, entries: [] } } };
  for (const live of [
    () => { throw new Error('network / timeout / module not found'); },
    () => 'not JSON',
    () => JSON.stringify({ version: 99 }),
    () => JSON.stringify({ version: 3, providers: { openai: { status: 'error' } } }),
    () => JSON.stringify({ version: 3, providers: { openai: { status: 'partial' } } }),
  ]) {
    let calls = 0;
    const result = readQuotaReport('/quota.js', '/db', (_, args, options) => {
      if (++calls === 1) return live();
      assert.deepEqual(args, ['/quota.js', 'show', '--provider', 'openai', '--json']);
      assert.equal(options.timeout, 15000);
      return JSON.stringify(cached);
    });
    assert.equal(calls, 2);
    assert.deepEqual(result, { report: cached, cached: true });
  }
});

test('unusable cache is reported when live refresh also fails', () => {
  for (const fallback of [() => { throw new Error('missing'); }, () => 'invalid', () => '{"version":99}']) {
    let calls = 0;
    assert.throws(() => readQuotaReport('/quota.js', '/db', () => {
      if (++calls === 1) throw new Error('offline');
      return fallback();
    }));
  }
});

test('linear remaining reference follows the 5h and weekly windows', () => {
  const now = 1800000000000;
  const seconds = now / 1000;
  assert.equal(linearRemaining('5h', seconds + 5 * 3600, now), 100);
  assert.equal(linearRemaining('5h', seconds + 2.5 * 3600, now), 50);
  assert.equal(linearRemaining('Weekly', seconds + 7 * 86400 / 4, now), 25);
  assert.equal(linearRemaining('Weekly', seconds + 8 * 86400, now), 100);
  for (const reset of [seconds, seconds - 1, null, undefined, NaN, Infinity]) {
    assert.equal(linearRemaining('5h', reset, now), null);
  }
  assert.equal(linearRemaining('Unknown', seconds + 3600, now), null);
  const result = normalize([{ label: 'A', active: true }], {
    version: 3, providers: { openai: { status: 'ok', entries: [
      { account: 'A', window: '5h', resetAt: seconds + 2.5 * 3600, percentRemaining: 70 },
    ] } },
  }, now);
  assert.equal(result.accounts[0].windows[0].reference, 50);
  assert.equal(result.accounts[0].windows[0].remaining, 70);
});

test('resets use local weekdays and relative durations without calendar dates', () => {
  const now = new Date(2026, 10, 27, 10, 0).getTime();
  assert.equal(resetLabel((now + 34 * 60000) / 1000, now), 'in 34 minutes');
  assert.equal(resetLabel((now + 184 * 60000) / 1000, now), 'in 3h 04m');
  assert.equal(resetLabel((now + 60 * 60000) / 1000, now), 'in 1h 00m');
  assert.equal(resetLabel(new Date(2026, 10, 30, 13, 4).getTime() / 1000, now), 'Monday at 13:04');
  const midnight = new Date(2026, 10, 27, 23, 50).getTime();
  assert.equal(resetLabel(new Date(2026, 10, 28, 0, 10).getTime() / 1000, midnight), 'in 20 minutes');
  assert.equal(resetLabel(now / 1000, now), 'due now · refresh quota');
  assert.equal(resetLabel(null, now), null);
  assert.equal(resetLabel(Infinity, now), null);
});

test('accepts only Node versions supported by the quota CLI', () => {
  for (const version of ['20.12.2', '22.12.0', '23.3.0', 'invalid']) assert.equal(supportsSqlite(version), false);
  for (const version of ['v22.23.1', '22.13.0', '23.4.0', '26.13.1']) assert.equal(supportsSqlite(version), true);
});

test('reads only account metadata and honors the active flag, not list order', () => {
  const dir = mkdtempSync(join(tmpdir(), 'kuana-status-'));
  try {
    const path = join(dir, 'opencode.db');
    const db = new DatabaseSync(path);
    db.exec('CREATE TABLE credential (id TEXT, integration_id TEXT, label TEXT, active INTEGER, time_updated INTEGER, value TEXT)');
    const insert = db.prepare('INSERT INTO credential VALUES (?, ?, ?, ?, ?, ?)');
    insert.run('a', 'openai', 'Other', 0, 10, 'secret-never-exported');
    insert.run('b', 'openai', 'Work', 1, 1, 'secret-never-exported');
    insert.run('c', 'anthropic', 'Claude', 1, 20, 'secret-never-exported');
    db.close();
    const accounts = accountsFromDatabase(path);
    assert.deepEqual(accounts, [ { id: 'b', label: 'Work', active: true }, { id: 'a', label: 'Other', active: false } ]);
    assert.ok(!JSON.stringify(accounts).includes('secret'));
  } finally { rmSync(dir, { recursive: true }); }
});

test('matches exact account labels and plans, rejects ambiguous or invalid quotas', () => {
  const accounts = [{ label: 'Work', active: true }, { label: 'Work team', active: false }];
  const entries = [
    { account: 'Work (Plus)', window: '5h', percentRemaining: 44 },
    { account: 'Work team (Business)', window: 'Weekly', percentRemaining: 25 },
  ];
  const report = { version: 3, providers: { openai: { status: 'ok', fetchedAt: 100, entries } } };
  const result = normalize(accounts, report, 190000);
  assert.equal(result.active, 'Work');
  assert.equal(result.ageSeconds, 90);
  assert.equal(result.accounts[0].windows[0].remaining, 44);
  assert.equal(result.accounts[1].windows[0].remaining, 25);
  assert.deepEqual(normalize([accounts[0], accounts[0]], report).accounts[0].windows, []);
  entries.push({ account: 'Work', percentRemaining: 999 });
  assert.deepEqual(normalize(accounts, report).accounts[0].windows, []);
  entries.pop(); entries[0].percentRemaining = -1;
  assert.equal(normalize(accounts, report).accounts[0].windows[0].remaining, null);
  report.providers.openai.status = 'error';
  assert.deepEqual(normalize(accounts, report).accounts[0].windows, []);
  assert.equal(normalize([{ label: 'A', active: true }, { label: 'B', active: true }], report).active, null);
  assert.throws(() => normalize(accounts, { version: 99 }), /Unsupported/);
});

// Run in a bounded child process: only the installed quota plugin handles
// credentials and provider requests. Never print its raw errors or tokens.
import { resolve, dirname } from 'node:path';
import { pathToFileURL } from 'node:url';

try {
  const root = resolve(dirname(process.argv[2]), '..');
  const load = path => import(pathToFileURL(resolve(root, path)).href);
  const [
    { checkProviders },
    { buildQuotaExportFromSnapshot },
    { createSqliteCredentialSource },
    { bindCredentialSource },
    { loadSettings },
    { createCliQuotaClient },
  ] = await Promise.all([
    load('lib/quota-dialog-commands.js'),
    load('lib/quota-export.js'),
    load('lib/opencode-auth-sqlite.js'),
    load('lib/opencode-auth.js'),
    load('settings/index.js'),
    load('lib/cli-show.js'),
  ]);
  const unbind = bindCredentialSource(createSqliteCredentialSource());
  try {
    const directory = process.cwd();
    const loaded = await loadSettings({ projectDir: directory });
    const host = {
      client: createCliQuotaClient({ directory, anthropicBinaryPath: loaded.settings.providers.anthropic.binaryPath }),
      workspaceRoot: directory,
      locationDirectory: directory,
      settings: () => loaded,
      providers: undefined,
    };
    const snapshot = await checkProviders(host, 'openai');
    const report = buildQuotaExportFromSnapshot(snapshot);
    if (report.version !== 3 || report.providers?.openai?.status !== 'ok') {
      throw new Error('Quota request failed');
    }
    process.stdout.write(JSON.stringify(report));
  } finally {
    unbind();
  }
} catch {
  process.stderr.write('Live quota refresh failed or installed plugin is incompatible.\n');
  process.exitCode = 1;
}

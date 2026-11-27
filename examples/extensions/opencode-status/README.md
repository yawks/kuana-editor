# OpenCode Status for Kuana

Shows the **global active OpenAI account in OpenCode** and its saved 5-hour/weekly quotas
in Kuana's status bar with native colored progress bars. Click it for one card per account,
quota gauges, percentages **remaining**, and reset times. Hover for the active account's
weekly limit and the age of the data. Below 50% is amber; below 20% is red.
Cards sit side by side when there is enough room and stack in narrower panels.

Resets show `in 34 minutes` below an hour, `in 3h 04m` later today,
or `Monday at 13:04` on another day (local timezone). An elapsed reset says
`due now · refresh quota`; cached percentages are never assumed to have reset.

Uses the installed `@slkiser/opencode-quota` plugin's version 3 JSON export,
the same data used by OpenCode Quota in Desktop. No upstream code is copied.
`orca-opencode-status` handles session activity; it is not the quota source.

## Install

Requires this Kuana build with `show-cards` and `set-status-gauges` support,
Node.js 22.13+ and OpenCode 2 with an OpenAI account connected.
If Kuana's PATH selects an older Node, the helper looks for a compatible nvm
or Homebrew installation automatically.
Install `@slkiser/opencode-quota` in OpenCode and open `/quota` once.

From this folder:

```sh
rustup target add wasm32-wasip2
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/kuana_opencode_status.wasm kuana.wasm
```

In Kuana: **Settings → Extensions → Install from Folder…**, choose this folder,
then allow the extension to run `node`. It starts when a project opens;
**Find Action → OpenCode Status: Refresh Status** also starts it.
Click the status item, or use **Show Accounts and Quotas**, for details.

## Data and limits

- Every minute, reads account metadata from OpenCode's SQLite database in
  **read-only** mode, and reads the quota plugin's saved JSON via its CLI.
  It never reads the credential `value` column, exports tokens, changes accounts,
  or makes an OpenAI request of its own.
- **Refresh Status re-reads the cache; it does not fetch fresh quotas.**
  OpenCode Quota must keep updating that cache (e.g. while OpenCode Desktop is
  running). Data older than ten minutes is marked `cached`. The details panel
  is a snapshot; click the status item again to update it.
- The account shown is OpenCode's **global selection**. The extension API cannot
  inspect Kuana's agent session, so a per-session override is not reflected.
- Cards and bars use the new native `show-cards` and `set-status-gauges` host calls.
  Older Kuana builds cannot load this extension version.
- Standard paths respect `XDG_DATA_HOME`, `XDG_CACHE_HOME` and `OPENCODE_DB`.
  Settings → Extensions → OpenCode Status lets you override the database path
  or `quota_cli` (the installed plugin's `dist/bin/opencode-quota.js`). The
  default discovery supports OpenCode 2's npm cache layout. These settings
  take **absolute paths**, without `~` expansion.
- Node execution requires a trusted project (or no open project).

## Verify

```sh
node --disable-warning=ExperimentalWarning --test status.test.mjs
node --disable-warning=ExperimentalWarning status.mjs
kuana extension check .
```

The second command prints account labels and quota data, never tokens.
Reference: https://github.com/slkiser/opencode-quota

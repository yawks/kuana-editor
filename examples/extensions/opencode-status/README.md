# OpenCode Status for Kuana

Shows the **global active OpenAI account in OpenCode** and its 5-hour/weekly quotas
in Kuana's status bar with native colored progress bars. Click it for one card per account,
quota gauges, percentages **remaining**, and reset times. Hover for the active account's
weekly limit and the age of the data. Below 50% is amber; below 20% is red.
Cards sit side by side when there is enough room and stack in narrower panels.

A vertical line marks the remaining quota at a linear consumption pace, calculated
from the reset time over 5 hours or 7 days. More remaining than the line means
headroom; less means consumption is ahead of that pace. The status tooltip shows
the reference and the difference in percentage points. Unknown or elapsed resets
have no marker. This reference is indicative; it does not make cached quotas fresh.
This version extends the native gauge interface: rebuild Kuana and this extension
together (older gauge extensions need rebuilding against the updated WIT).

Resets show `in 34 minutes` below an hour, `in 3h 04m` later today,
or `Monday at 13:04` on another day (local timezone). An elapsed reset says
`due now · refresh quota`; cached percentages are never assumed to have reset.

Uses the installed `@slkiser/opencode-quota` plugin to fetch quotas and produce
its version 3 JSON export, without starting OpenCode. No upstream code is copied.
`orca-opencode-status` handles session activity; it is not the quota source.

## Install

Requires this Kuana build with `show-cards` and `set-status-gauges` support,
Node.js 22.13+ and OpenCode 2 with an OpenAI account connected.
If Kuana's PATH selects an older Node, the helper looks for a compatible nvm
or Homebrew installation automatically.
Install `@slkiser/opencode-quota` in OpenCode. Once signed in, OpenCode can be closed.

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

- Every minute (after the preceding check finishes, while the window is active),
  fetches fresh quotas through the installed plugin. **Refresh Status** and opening
  details also fetch live data. OpenCode does not need to be running.
- Account metadata is read from SQLite in **read-only** mode. The plugin reads
  saved credentials to authenticate its provider requests; credentials are never
  exported to the extension UI and the helper does not change accounts.
- Live fetching uses internal modules of `@slkiser/opencode-quota` (tested with
  6.2.2). An incompatible plugin, expired sign-in, network error or 30-second
  timeout falls back to `show --json`. This is explicitly marked `cached` with
  a warning in the status tooltip, even if the cache is recent. If neither source
  works, quotas are unavailable. The next tick retries automatically.
- The details panel is a snapshot; click the status item again to update it.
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

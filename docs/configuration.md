# Configuration

## Command line and environment

| Flag | Environment | Default | |
|---|---|---|---|
| `--host <HOST>` | `EAY_GATEWAY_HOST` | `127.0.0.1` | Keep it on localhost; the admin API has no auth |
| `--port <PORT>` | `EAY_GATEWAY_PORT` | `20129` | |
| `--data-dir <PATH>` | `EAY_GATEWAY_DATA_DIR` | see below | |
| `--admin-token <T>` | `EAY_GATEWAY_ADMIN_TOKEN` | off | Full admin access token |
| `--admin-read-token <T>` | `EAY_GATEWAY_ADMIN_READ_TOKEN` | off | Admin token that can only `GET` |
| `--console-origin <O>` | `EAY_GATEWAY_CONSOLE_ORIGINS` | off | Browser origin(s), comma-separated, allowed to call the gateway (see below) |
| | `EAY_GATEWAY_LOG` | `warn` | Log level on stderr: `off`, `error`, `warn`, `info`, `debug` or `trace` (see below) |
| | `EAY_TELEGRAM_API_BASE` | `https://api.telegram.org` | Bot API server for the [Telegram bot](integrations.md#telegram) |
| `--idle-exit <MIN>` | | off | Exit after MIN minutes with no HTTP requests; never while a Telegram bot is connected |
| `--wait` | | off | While another gateway uses the data folder, wait for it to stop, then start. Login items use this |
| `-V`, `--version` | | | Print the version |
| `service install\|uninstall\|status` | | | Start at login (see [Getting started](getting-started.md#start-at-login)) |
| `connect [TOOL]`, `disconnect <TOOL>` | | | Use the gateway in Claude Code, Codex CLI or Antigravity, or undo it (see [Integrations](integrations.md#coding-tools)) |
| `update` | | | Replace this binary with the latest signed release (see [Updating](#updating)) |
| `-h`, `--help` | | | |

## Web workspace and browser access

The daemon has no embedded web UI of its own; `GET /` returns a short JSON description. The flagship workspace UI is a separate app, [eay-workspace](https://github.com/Eay-Core/eay-workspace), that calls the daemon's API from the browser.

Browsers send an `Origin` header, and the gateway only answers origins it trusts:

- `http://localhost:<port>`, `http://127.0.0.1:<port>` and `http://[::1]:<port>` are always allowed,
  so a console running locally works with no setup.
- A hosted console needs its origin listed: `--console-origin https://nannndev.github.io`.
- Any other web page gets `403`, including simple form posts and uploads, so a site you visit
  cannot use your gateway.
- Requests without an `Origin` (CLIs, SDKs, desktop apps calling from native code) are not affected.

Allowed preflights also answer Chrome's Private Network Access check, which a public page needs
before it can call `127.0.0.1`. If you expose the gateway beyond localhost, set `--admin-token` too.

The older `NOTCHI_GATEWAY_HOST`, `NOTCHI_GATEWAY_PORT` and `NOTCHI_GATEWAY_DATA_DIR` names are
still read when the `EAY_GATEWAY_*` ones are unset.

## Logs

Warnings and errors go to stderr: failed upstream attempts, MCP servers that do not answer, OAuth
login errors, database problems. `EAY_GATEWAY_LOG=info` (or `debug`) shows more. The level applies to
the gateway itself; HTTP libraries never log below `warn`, because their debug output can include
request headers. Known API key formats and URL query strings are masked in every line. At `debug`, the
output of local MCP servers is logged too, so check what they print before sharing such a log.

## Data folder

| OS | Default |
|---|---|
| macOS, Linux | `~/.eay-gateway` |
| Windows | `%APPDATA%\eay-gateway` |

| File | Contents |
|---|---|
| `gateway.db` | SQLite: providers, accounts, extra keys, usage log, settings, combos, virtual keys |
| `gateway.key` | 32-byte key that encrypts secrets in `gateway.db` (AES-256-GCM); `0600` on Unix |
| `gateway.lock` | Held while a gateway runs on this folder |

Back up `gateway.db` and `gateway.key` together. One without the other is useless.

**Migration:** on first run with the default folder, the gateway moves an existing
`~/.notchi-gateway` (or `%APPDATA%\notchi-gateway`) to the new location, so accounts survive the
rename from Notchi Gateway.

## Sharing one gateway between apps

Several apps on one machine (for example OpenNotchi plus your own scripts) should share one gateway,
not each bundle or run their own:

1. **Probe** `GET /health`. If it answers `{"service":"eay-gateway","version":"…"}` and the version
   is new enough for you, use it. If it is too old, ask before you stop it: another app may be using it.
2. **Otherwise find it**, in this order: Homebrew (`/opt/homebrew/bin`, `/usr/local/bin`,
   `/home/linuxbrew/.linuxbrew/bin`), the shared location below, then `PATH`. An app opened from
   Finder has a bare `PATH`, so look in the folders yourself.
3. **Start it** with `--idle-exit 30`, detached from your app, and don't kill it when your app quits.
   It exits by itself after 30 minutes without requests, but not while an agent, a streamed answer or
   a terminal is still going.
4. **If it is not installed**, ask the user, then install it to the shared location.
5. **One gateway per data folder.** A second gateway on the same folder exits with status **3**
   ("another eay-gateway is already using …"). This protects OAuth accounts: two gateways
   refreshing the same token would invalidate each other's refresh tokens.

To run a separate, isolated gateway on purpose, give it its own `--port` and `--data-dir`.

### Shared location

An install that does not come from Homebrew goes to the same place on every OS:

| OS | Path |
|---|---|
| macOS, Linux | `~/.eay-gateway/bin/eay-gateway` |
| Windows | `%USERPROFILE%\.eay-gateway\bin\eay-gateway.exe` |

On Windows this is deliberately not the data folder: `%APPDATA%` is copied between machines on some
networks, and the binary is over 60 MB.

To install, download `eay-gateway-<target>` (`-unknown-linux-musl` on Linux), `eay-gateway-<target>.minisig`
and `SHA256SUMS.txt` from the latest release. Check the SHA-256 and the
[minisign](https://jedisct1.github.io/minisign/) signature against the key in
`crates/eay-gateway/release-key.pub` **before** the file is made executable or run, then rename it into place.
Releases up to 0.19.0 have no signatures.

### Updating

`eay-gateway update` does the same checks, replaces its own binary in one step, and leaves the old one
untouched if anything fails. A gateway that is running from that binary, on any port, notices within a
few seconds, waits until no agent, streamed answer or terminal has been going for five seconds, and starts itself again
with the same options. A Homebrew install is refused; use `brew upgrade nannndev/tap/eay-gateway`.

Apps should run this command instead of replacing the binary themselves.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Stopped normally (signal or `--idle-exit`) |
| 1 | Couldn't open the database, bind the port, or the server failed |
| 2 | Bad command-line arguments or bind address |
| 3 | Another gateway already uses this data folder (never with `--wait`) |

After a stop, running requests get 3 seconds to finish. Connections still open then, such as event
streams, are closed.

## Token saver

Coding agents send the output of every command again in each turn. The token saver shortens the output
of common commands before a request goes to the provider. It is **off by default**.

- For the whole gateway: `POST /gateway/settings` with `{"token_saver": true}`.
- For one request: the header `x-eay-token-saver: true`, or `false` to turn it off.

It works on `/v1/chat/completions`, `/v1/messages` (with `count_tokens`) and `/v1/responses`.

| Command | What is left out |
|---|---|
| `git status` | Hints such as `(use "git add …")` |
| `git diff`, `git show` | `index`, `---` and `+++` lines, context far before a change, changes after 100 lines of a hunk or 500 lines in all |
| `grep`, `rg`, `git grep` with line numbers | The file name on every line (it is shown once), matches after 25 in a row in a file |
| `find`, `fd`, `rg --files`, `git ls-files` | The folder on every line (one line per folder), names after 40 in a folder |
| `ls -l` | Modes, owners and dates |
| `docker logs`, `kubectl logs`, `journalctl`, `tail`/`cat` of a `.log` file | Three or more lines in a row that differ only in times, ids and other long numbers |
| Test runs (`cargo test`, `go test`, `pytest`, `npm test`, `vitest`, …) | Lines of passing tests and build progress |

A shortened result ends with a note, so the model can get the full output by adding `| cat`. These are
sent as they are:

- output of any other command, so files that are read, and commands with a pipe, a redirect or a second
  command (`cd … &&` in front is fine)
- results marked as errors or with a non-zero exit code, and content with a signature
- results that would not get shorter

The same output is always shortened the same way, so the provider's prompt cache keeps working from
turn to turn. Switching the token saver on or off in the middle of a chat rebuilds that cache once.

The characters left out are on each row of `GET /gateway/usage` as `saved_chars`.
`GET /gateway/analytics` has an estimate in tokens per day, `saved_estimate`. It is not money saved: most
repeated input is billed at the provider's lower cache price.

Results of tools that the gateway runs itself are not shortened. The filters for diffs, searches and file
lists come from [RTK](https://github.com/rtk-ai/rtk) (Apache License 2.0), with changes. RTK itself is not
needed. If you already run commands through `rtk`, nothing is shortened twice.

## Usage of Antigravity

Antigravity talks to Google directly unless it is [connected](/integrations#antigravity) to the gateway,
so the gateway does not see that usage. It can read it from the files Antigravity keeps on the same
machine. This is **off by default**; turn it on with `POST /gateway/settings` and
`{"import_antigravity_usage": true}`.

- The whole history is imported once, then new calls every ten minutes. `POST /gateway/usage/import` does
  it right away.
- It reads `~/.gemini/antigravity`, `antigravity-ide` and `antigravity-cli`, folder `conversations`,
  `*.db`. The files are opened read-only, also while Antigravity is running. Older `.pb` conversations
  are not read.
- Only the model, the time, the token counts and the id of each response are kept. The text of the
  conversations is never decoded, stored or logged.
- The rows have the app and provider `antigravity` and the source `antigravity-local`. They have no
  virtual key and no account, so budgets, rate limits and cooldowns ignore them. The cost is an estimate
  at API prices.
- Each call is counted once, also when the IDE has a copy of the app's conversation. Calls that went
  through a gateway are left out, as they are in the log already.
- After `DELETE /gateway/usage`, calls from before that moment are not imported again. Turning the setting
  off keeps the rows that are there.

Google does not document these files. A call or file that does not look as expected is skipped and
reported, not guessed. What the fields mean is described in
`crates/eay-gateway-core/src/local_usage/antigravity.rs`.

## Background work

- **Model lists:** every hour the gateway re-fetches the model list of each connected provider whose
  list is more than a day old.
- **Antigravity usage:** if [turned on](#usage-of-antigravity), new calls are imported every ten minutes.
- **Quotas:** fetched on demand by `GET /gateway/accounts/usage` and cached for 2 minutes per
  account. A failed read keeps the last good values.
- **Tokens:** OAuth access tokens are refreshed shortly before they expire, and once more on a 401.

## Limits

| Limit | Value | What happens |
|---|---|---|
| Request body | 64 MB | Larger bodies get `413`. Fits long agent contexts, inline images/PDFs and audio uploads. |
| Upstream connect | 10 s | The next provider is tried. |
| Upstream silence | 300 s | A provider that sends nothing for this long (mid-stream too) is cut off; long generations that keep streaming are not affected. |
| Concurrent subagents | 8 | Extra subagents wait in `queued`. |
| Per-key requests in flight | `max_concurrent` on the key | Over the cap → `429`. |
| MCP `tools/call` | 120 s | The tool returns an error to the model. |
| Idle local MCP server | 10 min | The process exits; the next call starts it again. |

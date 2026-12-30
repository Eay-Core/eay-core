# Changelog

All notable changes to `eay-core` (formerly `eay-gateway`) are documented in this file.

## [Unreleased]

## [0.24.0] - 2026-12-30

### Added
- **Clean up your own Telegram account**: sign in with your phone number to leave groups and channels, delete private chats on your side and sort chats into folders. Chats are removed one by one, with the pauses Telegram asks for; groups and channels you own are never left. The login is stored encrypted and never returned. New routes under `/gateway/integrations/telegram-account`, capability `telegram_account`.
- **Agent tools `eay_telegram`** for the same work, offered when an account is connected and you mention Telegram. Every change asks you first and shows the chat names, also when approvals are set to `auto`. Agents see names, types and dates, never messages, and cannot send any.
- **Telegram bot**: connect a bot from @BotFather and link one Telegram account to it with a one-time link. From there you can chat with an agent in a project, approve or deny tool calls, answer an agent's questions, and approve finished tickets or ask for changes. In chats from Telegram, everything that changes something waits for your approval, whatever the agent's own setting is. The gateway fetches the messages itself, so it needs no public address. See [Telegram](docs/integrations.md#telegram).

## [0.23.0] - 2026-12-30

### Changed
- **A sync with `"direction": "pull"` never deletes tickets.** Tickets whose GitHub issue was deleted are now only removed by the default direction, `both`.
- `GatewayStore::finish_task_run` no longer takes tokens and cost; it reads them from the usage log. `find_task_by_github_issue` is gone.

### Fixed
- **Running a ticket could throw away commits**: when the ticket's branch already existed, the run reset it to the current commit. The run now continues that branch.
- **A run could edit your own checkout**: when its isolated folder could not be made, the agent worked in the project folder without a warning. The run now stops and says why.
- **GitHub sync left old tickets open**: it read only the newest 100 issues and pull requests, so tickets with an older issue never closed. It also marked cancelled tickets as done and sent a close request for every finished ticket each time; it no longer does.
- **Auto-run never started**: the gateway looked for the setting in another place than where EAY Workspace saves it. If the switch is on in a project, approving a ticket now starts its next ready tickets that have an agent. When one cannot start, the ticket has a comment with the reason.
- **Ticket runs always showed a cost of $0**: a run now has the tokens and cost of all its requests, also when it failed or was stopped.
- **Accounts that can only fail were tried first on every request**: an account without credits, disabled by its provider, or refused for an outdated client now rests for 6 hours and is tried last. `blocked_reason` in `/gateway/accounts` and `/gateway/providers` says why.

## [0.22.0] - 2026-12-25

### Added
- **Cortex savings per run**: `cortex_comparison` in a project's usage now has the input tokens, uncached input tokens and cost of a whole run, subagents included (`run_input_tokens`, `run_uncached_input_tokens`, `run_cost`, also in `savings_pct`). The averages per request made Cortex look like a loss, because it leads to fewer but larger requests. Only runs from this version on are counted; the existing fields stay.

### Changed
- **The Core of Project Cortex is more useful for the same tokens**: folders that other code imports come first instead of folders with the most files (often icons), Markdown headings and config keys are no longer listed as symbols, each symbol is shown with its file name, a Go package counts once in Key Modules, and file and importer counts are gone.

### Fixed
- **Claude Code's auto mode with `claude -p` and the Agent SDK** on a Claude subscription: Claude's own checks of each action never arrived, because the gateway translated these requests and dropped the `safeguards` field. They are now passed through unchanged, like those of interactive Claude Code. From 16 February 2027 Claude Code denies such actions without these checks.
- **Prompt cache lost after an edit with Project Cortex**: the Core could change between two messages of a session, and the provider then read the whole history again at full price. A session now keeps its first Core. Knowledge that changed or went stale since then is added to the newest message.
- **Copies of a repository in the Cortex index**: git worktrees inside a project, such as those under `.claude/worktrees/`, are left out when their repository is already indexed.

## [0.21.1] - 2026-12-25

### Fixed
- **Token counts in streamed `/v1/messages` answers** were always 0 when the request was translated, as for `claude -p`, the Agent SDK and every provider other than Claude. They now have the real numbers, with cached tokens apart as Claude reports them; answers without streaming count those apart too. The last chunk of `/v1/chat/completions` and the end of `/v1/responses` streams also have the usage for providers where it was missing.
- **Claude accounts showed as "Free"** whatever their subscription, and `auto` then left out Opus. The plan is now read at login and with every new token, so accounts that are already connected show it within a day.

## [0.21.0] - 2026-12-25

### Added
- **`eay-gateway connect`** points Claude Code, Codex CLI or Antigravity at the gateway with one command, and `eay-gateway disconnect` puts their previous settings back. Only the needed settings change; comments and everything else in the config files stay. Apps can do the same through `/gateway/integrations/tools` ([#121](https://github.com/Eay-Core/eay-core/issues/121)).
- **`POST /v1/messages/count_tokens`** counts tokens with a connected Claude subscription or Anthropic API key.
- **Token saver**, off by default: shortens the output of `git status`, `git diff`, searches, file lists, logs and test runs in tool results before they go to the provider. Turn it on with the `token_saver` setting or the `x-eay-token-saver` header. Files, errors and signed content are never changed. Usage rows have `saved_chars`, analytics an estimate in tokens. Some filters come from [RTK](https://github.com/rtk-ai/rtk).
- **Usage of Antigravity**, off by default: with the `import_antigravity_usage` setting, the gateway adds the token usage of the Antigravity app, IDE and CLI on this machine to its usage log, past conversations included. It reads model, time and token counts only, never the conversation ([#124](https://github.com/Eay-Core/eay-core/issues/124)).

### Changed
- **Claude requests on `/v1/messages` are no longer translated** when they go to a Claude subscription or Anthropic API key. Server tools, `tool_choice`, `metadata`, the client's `anthropic-beta` values and fields the gateway does not know now reach Claude, and its events and errors come back as they are. Requests that use gateway features, or go to another provider, are translated as before. The gateway no longer adds cache breakpoints or shortens old tool results in requests it passes through.

## [0.20.2] - 2026-12-24

### Fixed
- **Start at login on Windows** failed with "Access is denied" without admin rights. The scheduled task is now for your user only, as documented. It also no longer stops after three days and starts on battery power too. To get this for a task that already works, run `eay-gateway service install` once more with the same options.
- **Start at login on Windows** no longer opens a terminal window that stops the gateway when closed. The task starts a small launcher (`eay-gateway-login.exe`, built into `eay-gateway.exe`) that runs the gateway hidden and keeps its output since the last login in `%USERPROFILE%\.eay-gateway\bin\eay-gateway-login.log`. `service uninstall` stops the gateway also after it has updated itself, and lets running requests finish for a few seconds. To get this for an existing task, run `eay-gateway service install` once more with the same options.

## [0.20.1] - 2026-12-24

### Fixed
- **Antigravity with a paid Google plan** was always treated as a free account, so `ag/auto` never used the models of the plan. The plan is now read from Google at login and with every new token; existing logins pick it up within about an hour.
- **Antigravity's image models** no longer show up as chat models (once the list is fetched again, within a day). Their picture was lost and another model silently answered. Gemini Helium is in the built-in list.
- **Gemini CLI with Gemini 3** keeps working after a tool call. The follow-up was rejected for a missing thought signature, and `auto` fell back to Gemini 2.5.
- **Switching to Claude in the middle of a chat** no longer fails on unsigned reasoning of the model before it (Gemini, Codex and OpenAI-style models), for clients that send it back.
- **Start at login while a gateway already runs** no longer tries again every few seconds. The login gateway waits until the other one stops, then takes over (new `--wait` option). To get this, run `eay-gateway service install` once more with the same options as before (it replaces the old setup), or `brew services restart eay-gateway`.
- **A restart after `eay-gateway update`** no longer waits for a slow background job such as a git clone; it gets one second.

## [0.20.0] - 2026-12-23

### Security
- **Projects and the assistant need admin access**: on a gateway reachable from other machines, anyone could name a project in `x-eay-project` (ids were listed by `agent/eay-assistant`) and have the model run commands in its folder, without a key. Projects, `eay-assistant`, MCP servers and GitHub tools are now only for callers that could use the management routes: `x-admin-token` when an admin token is set, otherwise requests from this machine. A key linked to a project keeps that project. Gateways on the default `127.0.0.1` without any admin token work as before. **If you set an admin token (a read token alone counts, and is not enough itself), clients that use projects, the assistant or `x-eay-mcp` must send it as `x-admin-token`, also on the same machine.**
- **`Host: localhost` is no longer taken as proof of a local request**: the connection must come from this machine too. Without an admin token, a gateway listening on other addresses accepted management requests from anyone who sent that header. In Docker, set an admin token to use the management routes.

### Added
- **Agents can manage skills**: new `eay_skills` tools `search_skills`, `preview_skill`, `create_skill`, `update_skill` and `install_skill` next to `read_skill`, for the Workspace Assistant and for agent, project and session runs on this machine that mention skills. Changes wait for approval unless the tool policy sets its own approval mode. `GET /gateway/mcp` lists the server under `builtin_servers`.
- **Core crate API**: new `skills` module (`parse_frontmatter`, `marketplace::{search, fetch}`, `tools`), and `Provider::callable_seeds`.
- **Live model lists for Claude, Codex and Gemini CLI subscriptions**: they are fetched from the provider daily like the others, so new models show up without an update. The built-in list stays the fallback.
- **`eay-gateway update`**: downloads the latest release for this platform, verifies its checksum and minisign signature, and replaces the binary in one step. A running gateway switches to it once no agent is working. Homebrew installs are refused with the `brew upgrade` command to use.
- **Shared install location**: `~/.eay-gateway/bin/eay-gateway` for installs that do not come from Homebrew, so all EAY apps use one gateway.
- **Signed releases**: every binary is published with a `.minisig` signature.
- **Usage per app**: each usage row records the app that sent the request, from the new `x-eay-app` header, a known `x-eay-source`, the virtual key's name, or a known User-Agent (Claude Code, Codex, Cursor). `GET /gateway/analytics` lists `apps` and takes an `app` filter. Existing rows stay unknown. The name is self-declared and used for reports only; budgets and limits stay on virtual keys.

### Changed
- **Newer default models**: Claude 5.6, Haiku 5.5 and Fable 5.2, GPT-6 for Codex (`gpt-5.6-terra` left the Codex picker in December 2026; `auto` now starts with `gpt-6.1-terra`), Gemini 4 and 3.8 Flash. Retired models are gone from the built-in lists.
- **Price estimates** follow the current Anthropic, OpenAI and Google price lists. GPT-6 and Gemini 4 no longer count as free, and `claude-opus-5.6` style ids are recognised.
- **`read_skill` follows the tool policy** when tools are offered, not only when it is called.
- **`--idle-exit` waits for running work**: agents, streamed answers and open terminals keep the gateway up, not only new requests.
- **Core crate API**: `UsageEntry` and `ChatOptions` have a new field `app`, `GatewayStore::analytics` takes an app filter, and `passthrough_openai_post` takes `ChatOptions`. `ChatOptions::mcp_allowed` now also decides about projects and `eay-assistant`; set it to `true` for trusted callers.

### Fixed
- **Thinking on Claude 4.7 and later**: these models reject `budget_tokens` and `temperature`, so requests with a reasoning effort, from Claude Code, or from an agent with a temperature failed. They now get adaptive thinking with the matching effort, and `output_config.effort` from `/v1/messages` clients is kept.
- **Thinking on Gemini 3 and later** uses `thinkingLevel`; Gemini 4 rejects the old `thinkingBudget`.
- **Claude through Antigravity** keeps working after a tool call. The follow-up was rejected for missing tool call ids, and another model silently took over.
- **Several Claude thinking blocks in one reply** are kept apart with their own signatures instead of being merged into one invalid block, and blocks made stale by a changed prompt are dropped instead of failing the request.
- **`auto` with a custom provider**: it now uses the models synced from or added to the `custom` provider, instead of sending the placeholder name `custom/<model-name>` upstream. B.AI, which has no built-in models either, is no longer skipped after a sync, and model lists no longer show the placeholder as a model.
- **Skill descriptions**: `description: >` and `|` blocks and wrapped lines in `SKILL.md` are read in full, not as `>`. Skills imported with a wrong description show as `updated` in the local scan, so importing with `overwrite` repairs them. Nested keys such as `metadata.name` no longer replace the real ones.
- **Wrong skill downloaded**: when a skill id was not found in a repository, the marketplace could return another skill from it. It now answers 404, and repositories whose default branch is not `main` or `master` work.
- **Marketplace paging** no longer stops after 200 skills once the list is cached.
- **Importing local skills** with `overwrite` keeps a disabled skill disabled, keeps its name's case, and remembers its repository.
- **A client that disconnects no longer leaves a ghost run**: its waiting approvals and questions are removed, and a `cancelled` event is sent. Previously the approval stayed listed but could not be answered, and consoles showed the run as active.
- **Saving a skill** without a `source` returns the source that is stored, not `null`.
- **Moving from Notchi Gateway** also works when an app has already installed the binary in `~/.eay-gateway/bin`.
- **Stopping the gateway while an app is connected**: SIGTERM, Ctrl-C and `--idle-exit` now end the process within about 4 seconds. Previously an open `GET /gateway/events` stream kept it alive without a port but still holding `gateway.lock`, so no new gateway could start on that data folder. Running requests get 3 seconds to finish.
- **`x-eay-source` on media and embeddings**: images, audio and embeddings now keep the source tag on their usage rows.

## [0.19.0] - 2026-12-22

### Security
- **`x-eay-redact` covers tool results**: output from tools the gateway runs (files, shell, MCP, web, subagents) is now masked before the next upstream turn, and subagents inherit the setting. Previously only the messages sent by the client were masked (#101).

### Added
- **Streaming with gateway tools**: with `stream: true`, assistant text now arrives while the model writes it, also between tool rounds, instead of in one chunk at the end. Gateway-run tool calls and rejected research drafts are not shown (#100).
- **Logs on stderr**: the binary now prints warnings and errors. Set the level with `EAY_GATEWAY_LOG`. API keys and URL queries are masked (#99).

### Changed
- **Sessions keep the whole conversation**: messages beyond the latest 40 are no longer deleted and stay readable in `GET /gateway/sessions/:id`. The prompt gets a recent window cut at a turn boundary, plus a note about the omitted part. A client that sends its whole thread with a session id (EAY Workspace) no longer gets it duplicated in the prompt and in storage. Existing sessions are moved to the new `session_messages` table on first start; an older gateway opened on the same database afterwards does not see their messages (#102).
- **`cache_control` is only sent to Claude**: OpenAI-compatible upstreams no longer receive it, including aggregators that serve Claude models.
- **Core crate API**: `UsageEntry` has a new field `cache_write_tokens`, and `pricing::cost` takes the cache writes as its last argument.

### Fixed
- **Claude prompt caching**: `cache_control` from `/v1/messages` reaches Claude upstreams, requests without markers get breakpoints, and cache writes are priced apart from fresh input (#97).
- **Timed-out commands leave nothing running**: the project terminal and `run_command` stop the whole process group on timeout or when the request is dropped (#98).
- **Session transcripts** in `.eay/sessions` are written once per turn, not twice (#103).
- **Redaction no longer mangles ordinary words**: text such as `task-runner-config` or `disk-usage-monitor` is not mistaken for an `sk-` key.

## [0.18.1] - 2026-12-17

### Added
- **Battle persistence docs**: `/gateway/battles`, `/gateway/elo`, and `/gateway/benchmarks` are documented for `eay-battle`. The routes themselves were already stored in SQLite.

### Fixed
- **Auto failover on an empty answer**: a 200 whose stream is only reasoning (no assistant text and no tool call) is no longer treated as success. `auto` continues to the next model on that provider, then the next provider. The empty body is returned only when every target is empty or failover is off.

## [0.18.0] - 2026-12-13

### Added
- **Gateway capabilities on health**: `GET /gateway/health` now includes a `capabilities` object so clients (eay-workspace) can detect shipped IDE surfaces (`project_files`, `project_pty`, `cortex`, `tasks`, …) without guessing from version alone.

### Changed
- **SQLite WAL**: `gateway.db` opens with `journal_mode=WAL` and a 5s `busy_timeout` so concurrent chat/FS/session traffic is less likely to stall on lock contention.
- **Faster project search/index**: project text search and `@file` index walk via `ignore::WalkBuilder` (`.gitignore` + skip dirs), matching Project Cortex — large monorepos no longer DFS/`read_to_string` every path naively.
- **Durable virtual-key rate windows**: `rate_limit_per_min` hits are stored in SQLite (`key_rate_hits`) so restarting the gateway no longer resets per-key budgets.

## [0.17.1] - 2026-12-12

### Fixed
- **Windows folder picker**: the Open Folder dialog and project roots no longer use the `\\?\C:\…` verbatim path form, which failed with "os error 123" on every folder because the UI appends `/` segments to it.

### Changed
- **Module split for maintainability**: every production Rust file over 600 LOC was split by responsibility into submodules (e.g. `providers/{catalog,oauth}.rs`, `github/{auth,repos,project,tools}.rs`, `store/tasks/{crud,runs,tools}.rs`, `engine/{upstream,chat}.rs`, `routes/tasks/{run,review,integrations}.rs`), and inline `#[cfg(test)]` modules in those files moved to `tests.rs`. Public API is unchanged; every module re-exports its items. The `PROVIDERS` static data (`providers/catalog.rs`) is the one intentional exception to the size limit.



## [0.15.1] - 2026-12-06

### Fixed
- **OpenCode Console OAuth login**: switched `opencode` (`oc`) from the broken PKCE redirect flow to the official OpenCode CLI Device Authorization flow (`POST https://opencode.ai/console/auth/device/code` & `/auth/device/token` with `client_id: "opencode-cli"`), resolving relative verification URIs and fixing the organization inference header (`x-opencode-org-id`).
- **Gemini CLI OAuth env fallback**: `gemini-cli` OAuth start, callback, and token refresh now also fall back to `GEMINI_OAUTH_CLIENT_ID` and `GEMINI_OAUTH_CLIENT_SECRET` environment variables when not stored in gateway settings.

### Changed
- **Per-turn token efficiency**:
  - Lowered default Project Cortex Core budget from `3,000` to `1,200` tokens (with tighter `140`-char knowledge summaries and `6` symbols/dir) while keeping full on-demand lookup via the `cortex` tool.
  - Scaled wildcard (`*`) Gateway Skills catalog descriptions adaptively (`50` chars when >25 skills are enabled, `90` chars when >10) and trimmed `eay_delegate` agent descriptions (`80` chars, max `12` agents).
  - Intent-gated `eay_github` and `eay_tasks` tool schemas so they are only attached when the user prompt or prior conversation turns reference GitHub/task workflows.
  - Lowered tool-output compaction threshold from `120,000` to `48,000` chars (~12k tokens), keeping the latest `4` non-system messages in full and compacting every `4` rounds during long tool loops.

## [0.15.0] - 2026-12-06

### Added
- **Workspace Assistant Agents & Teams tools**: added `list_teams` (Read), `save_agent` and `save_team` (Standard, approval-gated with `guard_self` protection and `reload_data` UI events), and `delete_agent` / `delete_team` (God mode), plus live `KNOWLEDGE` prompt loading at runtime with clarifying-questions & team-recommendation workflow.
- **OpenCode OAuth & CLI import**: added `opencode` (`oc`) subscription provider using OpenCode Console OAuth 2.0 (PKCE S256 with CIMD client ID, loopback callback on port `54549`, token refresh, and `opencode.ai/zen/v1` routing) plus one-click CLI credential import from `~/.local/share/opencode/opencode.db` (OpenCode v2 SQLite) and legacy `auth.json`.
- **Per-Project GitHub detail, branches & comments API**: extended `GET /gateway/projects/:id/github` with `?repo=`, `?pr_state=all|open|closed`, `?issue_state=all|open|closed`, repo metadata, `branches`, and richer PR/Issue/Run fields; added `GET /gateway/projects/:id/github/pulls/:number`, `GET /gateway/projects/:id/github/issues/:number`, and `POST /gateway/projects/:id/github/issues/:number/comments`.

## [0.14.2] - 2026-12-05

### Added
- **Workspace Assistant backend**: built-in `eay_control` tool server, offered only to the reserved `eay-assistant` agent (seeded on first boot; cannot be deleted or turned off). Read tools cover providers (status only, never secrets), models, combos, agents, skills, MCP servers, usage, projects, prefs and session metadata (#67).
- **Assistant access modes**: `read_only`, `standard` (default) and `god`, plus approval `auto` / `manual_for_writes` (default) / `manual`, set via `GET/PUT /gateway/assistant`. Enforced in the engine on every run; the assistant can never change its own configuration (#68).
- **`ui_action` events** on `/gateway/events`: `set_theme`, `navigate`, `open_project` (opens a new session), `open_session`, `reload_prefs`, `reload_data` (#69).
- **Standard-mode tools**: `set_pref` (synced keys only), `save_custom_theme` (validated palette + theme `fx`), `toggle_agent`/`toggle_skill`/`toggle_mcp_server`, `save_combo` for existing combos, `set_project_folder`, and `folder_missing` flag (#70, #74).
- **God-mode tools**: create/delete projects, sessions, combos, MCP servers and custom themes (#71).
- **Health auth flag**: `/gateway/health` now includes `admin_auth_required` (#75).

### Changed
- **Antigravity models**: Gemini 4 Hydrogen / Carbon / Neon and Claude 5.5 via Antigravity. Chat now sends the ids `fetchAvailableModels` lists unchanged (the old `(level)` suffix returns 404); `gemini-3.8-flash-*` maps to `gemini-3.8-flash-tiered`. Default model is `gemini-4-hydrogen-medium` (all plans).

### Fixed
- Normalize case-insensitive and trailing-slash checks for `localhost` and Tauri WebView origins (`tauri.localhost`) in CORS and loopback host guards (#75).
- Return `400` instead of `404` when refusing to toggle the reserved `eay-assistant` agent.

## [0.14.1] - 2026-12-03

### Changed
- Bump `tree-sitter-proto` grammar crate from `0.4.0` to `0.6.1` in `eay-codemap` (#65).
- Bump `bytes` from `1.12.1` to `1.12.2` (#64).
- Update GitHub Actions workflow dependencies across CI and release pipelines (#63).

## [0.14.0] - 2026-12-01

### Added
- **Project Cortex**: compact per-project index under `.eay/cortex/` (file Map, Knowledge entries, opt-in LLM file Summaries) injected into project runs within a token budget. One read-only `cortex` agent tool looks up a path, symbol or `knowledge/<id>`, or searches everything else. `save_memory` files Knowledge proposals for human review. Routes under `/gateway/projects/:id/cortex/*` cover status, rebuild, settings, search, Knowledge, proposals and summaries.
- **eay-codemap**: new crate bundled in the gateway (no plugin install). Parses symbols in ~35 languages with tree-sitter, falling back to line patterns for SQL, OCaml and Julia. Resolves local imports from tsconfig paths, Cargo workspaces, `go.mod`, `composer.json`, `pubspec.yaml` and package layouts; uncertain imports are skipped, not guessed.
- **Cortex graph**: `GET /gateway/projects/:id/cortex/graph` returns folder- and file-level import graphs (file level capped at 300 nodes). The `cortex` tool lists `imports` and `imported_by` for a file.
- **Cortex usage comparison**: usage rows tag Cortex on/off, `cortex_runs` records file reads and Cortex calls, and project usage returns `cortex_comparison`. Send `x-eay-cortex: off` to run a request without Cortex.
- **Benchmark script**: `scripts/cortex_bench.py` measures tokens, file reads and accuracy with Cortex on and off.

### Changed
- Skip Cortex in projects below `min_files` (default 40); the Map still refreshes.
- Migrate `.eay/memory.md` and `metadata.cortex` into Knowledge on first rebuild.

### Fixed
- Strip the Windows `\\?\` prefix from git checkpoint and worktree roots.
- Return the Knowledge `stale` flag in the API.
- Store Map `built_at` in whole seconds so it round-trips through JSON.

## [0.13.0] - 2026-11-29

### Added
- **Isolated Per-Ticket Git Worktrees & 1-Click GitHub PRs**:
  - Automatic Git worktree provisioning at `<repo>/.eay/worktrees/<KEY>` on branch `eay/<key>-<slug>` during ticket runs (`POST /tasks/:task_id/run`) via `ChatOptions::project_root_override` (inherited across delegated subagents) so parallel ticket runs never collide with each other or the user's checked-out branch.
  - Added `GET /gateway/projects/:id/tasks/:task_id/worktree` for isolated branch/diff inspection, automatic worktree commit + merge + cleanup on `POST /approve`, and 1-click branch push + GitHub Pull Request creation via `POST /gateway/projects/:id/tasks/:task_id/create-pr`.
- **Persistent Project Memory (`.eay/memory.md`) & `save_memory` Tool**:
  - Auto-injects `<project.root>/.eay/memory.md` into project system context alongside `.eay/rules.md`, exposes built-in `eay_project` `save_memory` tool for durable agent notes, and adds `GET/PUT /gateway/projects/:id/memory` and `POST /gateway/projects/:id/memory/append`.
- **Hidden Git File Checkpoints (`refs/eay/checkpoints/<id>`)**:
  - Fast working-tree snapshots using Git plumbing (`git write-tree` + `git commit-tree` with a temporary `GIT_INDEX_FILE` so `git log`, `git stash`, and the user's staged index stay untouched), exposed via `GET/POST /gateway/projects/:id/checkpoints` and `POST /gateway/projects/:id/checkpoints/:checkpoint_id/restore`.
- **Task Execution v2 (`cancel`, `ActivityHub` & Live Workspace Session Mirroring)**:
  - Added `POST /gateway/projects/:id/tasks/:task_id/cancel` to abort running ticket tasks immediately, automatic startup recovery (`reset_orphaned_task_runs`) for interrupted runs, `ActivityHub` run registration for Agent Tree visibility, real-time mirroring into `workspace_sessions`, and explicit `eay_tasks` tool guidance for `@to-tickets`.

## [0.12.0] - 2026-11-27

### Added
- **Agentic Project Tasks & Tickets Backend (#35–#40)**:
  - SQLite task store (`tasks`, `task_dependencies`, `task_comments`, `task_runs`) with monotonic project keys (`EAY-1`, `EAY-2`, ...), atomic batch creation with `temp_id` resolution, BFS cycle detection, unblocked frontier queries, and SSE `task_*` events.
  - Built-in `eay_tasks` agent tools (`list_tasks`, `get_task`, `create_task`, `update_task`, `link_blocker`, `add_comment`) automatically exposed for project-scoped agent runs.
  - Dedicated Ticket Run execution (`POST /run`), human Review Gate (`POST /approve` with optional git commit + auto-run frontier dispatch, and `POST /request-changes`).
  - Skill-driven AI ticket draft generation (`POST /tasks/generate`) with fenced-JSON parsing and self-cycle stripping.
  - Optional 2-way GitHub Issues synchronization (`POST /tasks/sync-github`) with multi-repo discovery (`detect_project_github_repos`), `target_repo`-scoped push/pull, and deleted remote issue reconciliation (HTTP 404/410).
  - Deterministic Markdown footprint export (`POST /tasks/export-footprint`) writing `<KEY>-<slug>.md` to `.eay/tasks/` and cleaning stale files.
- **Standard Matt Pocock Skills Pre-installed on Startup**: Idempotent `seed_default_skills()` (`INSERT OR IGNORE`, `source = 'mattpocock/skills'`) seeding `to-tickets`, `to-spec`, `grill-me`, `grill-with-docs`, `implement-spec`, `tdd`, `code-review`, and `diagnosing-bugs`.

### Fixed
- **Health Version Reporting (#41)**: `/gateway/health` now returns `env!("CARGO_PKG_VERSION")` instead of a hardcoded version string.
- **Windows Sidecar Resilience**: Startup stderr logging uses non-panicking `write_fmt` so closed stderr pipes on Windows never trigger a `BrokenPipe` panic.

## [0.11.1] - 2026-11-27

### Added
- **Multi-Repo Git Workspace Support**: `GET /gateway/projects/:id/changes` automatically discovers nested Git repositories (up to 2 directory levels, skipping build/dependency folders) and returns per-repo status (`multi_repo`, `repos[]`). `GET /gateway/projects/:id/diff` resolves diffs against the nearest enclosing repository, and `POST /gateway/projects/:id/git` accepts an optional `repo` parameter to scope all Git actions (`stage`, `unstage`, `discard`, `commit`, `push`, `pull`, `branches`, `checkout`, `create_branch`, `stash`, `log`, `diff_summary`).
- **Local Device Skill Discovery & Anti-Duplicate Import**: Added `GET /gateway/skills/local/scan` and `POST /gateway/skills/local/import` to scan `~/.agents/skills`, `~/.claude/skills`, `~/.cursor/skills`, `~/.codex/skills`, `~/.gemini/antigravity/skills`, `~/.config/opencode/skills`, and `~/.windsurf/skills` with canonical symlink + normalized name deduplication and automatic GitHub repository auto-grouping via `~/.agents/.skill-lock.json`.
- **Project Tasks Specification**: Added `docs/specs/project-tasks.md` with Domain Glossary, ADRs, user stories, SQLite schema, API contracts, and testing strategy.

### Changed
- **Comprehensive Model Pricing & Startup Backfill**: Expanded `pricing.rs` to cover Gemini 1.5–3.x, Claude 3.5–5.5, GPT-4o/4.1/5/Codex/o3/o4-mini, DeepSeek, MiniMax, GLM, Kimi/Moonshot, Qwen, Grok, NVIDIA Nemotron, Llama, Mistral/Devstral/Codestral, and Cohere Command, plus automatic startup backfill for historical `$0.00` usage rows in SQLite.

## [0.11.0] - 2026-11-27

### Added
- **GitHub App Integration & Built-in `eay_github` Agent Tools:**
  - Added `crates/eay-gateway-core/src/github.rs` and `/gateway/integrations/github/*` routes supporting **GitHub App OAuth Device Flow** (official `EAY Workspace` public Client ID `Iv23liajgjoolPxE6SEx`, overridable via `EAY_GITHUB_CLIENT_ID`), 1-click local `gh` CLI import, and Personal Access Token (PAT) fallback — all stored AES-256-GCM encrypted at rest.
  - Added repository listing (`GET /gateway/integrations/github/repos`), secure credential-free cloning (`POST /gateway/integrations/github/clone` using transient `http.extraheader`), and per-project GitHub inspection (`GET /gateway/projects/:id/github` returning open PRs, open issues, and recent GitHub Actions workflow runs).
  - Exposed 6 built-in `eay_github` agent tools (`github_list_repos`, `github_list_prs`, `github_list_issues`, `github_list_runs` as read-only; `github_create_issue` and `github_create_pr` guarded by `read_only` and `manual_for_writes` tool policies).

### Changed / Refactored
- **Modular OAuth Architecture (#28, #30):**
  - Split monolithic `crates/eay-gateway-core/src/oauth/mod.rs` (2,877 lines → 61 lines) into focused per-provider modules (`claude.rs`, `codex.rs`, `copilot.rs`, `gemini.rs`, `grok.rs`, `antigravity.rs`, `cline.rs`, `codebuddy.rs`, `kiro.rs`, `minimax.rs`, `muse.rs`, `trae.rs`, `zai.rs`, `zed.rs`), `importers.rs`, `listener.rs`, `manager.rs`, `device.rs`, and `tokens.rs`.
  - Introduced strongly-typed `OAuthError` (`thiserror::Error`) in `oauth/error.rs`, mapped cleanly to HTTP status codes in `routes/accounts.rs`.
- **Modular Engine Architecture (#29, #31):**
  - Reduced `crates/eay-gateway-core/src/engine/mod.rs` (2,734 lines → 868 lines) by extracting `engine/tools.rs`, `engine/policy.rs`, `engine/delegation.rs`, `engine/tool_loop.rs`, `engine/prepare.rs`, `engine/reply.rs`, and typed `ChatError` (`thiserror::Error`) in `engine/error.rs`.
- **Isolated Core Unit Tests (#32):**
  - Added comprehensive isolated unit tests across `oauth/tests.rs`, `engine/tests.rs`, `engine/policy.rs`, `engine/delegation.rs`, `engine/error.rs`, `oauth/error.rs`, and `github.rs` (334 unit tests passing).

## [0.10.1] - 2026-11-26

### Added
- **Persistent Workspace Sessions Store:**
  - Added SQLite `workspace_sessions` table (`store/workspace.rs`) and `/gateway/workspace/sessions` CRUD endpoints (`GET`, `PUT /:id`, `DELETE /:id`) so `eay-workspace` chat history, canvas artifacts, and branch lineage persist across browsers and desktop installs.
- **Project-Level Context Defaults (`project.metadata.defaults`):**
  - Integrated per-project `skillsMode`, `skills`, `mcpServers`, and `webSearch` defaults directly into the request execution engine (`engine/mod.rs`).
- **Tauri Desktop Default CORS Allowlist:**
  - Allowed `tauri://localhost`, `http://tauri.localhost`, and `https://tauri.localhost` origins by default in `routes/mod.rs` so Tauri desktop apps work out of the box without extra `--console-origin` flags.
- **Search Provider Enhancements:**
  - Expanded search query handling and fallback reliability in `crates/eay-gateway-core/src/search.rs`.

## [0.10.0] - 2026-11-25

### Added
- **Interactive Follow-Up Questions (`eay_ask_user`):**
  - Added built-in `eay_ask_user` tool allowing root agents (`depth == 0`) to pause execution and request structured answers (single-select, multi-select, or custom text) from the user before continuing.
  - Added `GET /gateway/questions` and `POST /gateway/questions/:id` endpoints backed by `ActivityHub`, emitting `awaiting_answer`, `answered`, and `question_timeout` SSE phases.
- **Smart Tool Loop Guard:**
  - Replaced the fixed `MAX_MCP_ROUNDS = 12` cap with an adaptive loop guard (safety ceiling of 100 rounds) that detects genuine stalls (3 identical tool-call rounds or 4 consecutive error rounds) and periodically compacts old tool outputs every 12 rounds.
- **Generic MCP OAuth 2.0, Progressive Skills & Per-Account Usage:**
  - Added generic MCP OAuth 2.0 discovery/authorization, Gemini JSON schema sanitization, progressive on-demand skill loading (`eay_skills__read_skill`), and per-account OAuth usage tracking.
- **Skill `source` Metadata:**
  - Added `source` column to SQLite `skills` table (`ALTER TABLE` migration), preserved on save, and returned from `POST /gateway/skills/marketplace/fetch`.

### Fixed
- **Subagent Skill Inheritance:** `run_delegate` now forwards `opts.skills` to delegated child runs and strengthens the `eay_skills__read_skill` prompt directive.
- **Local Provider Connection Status:** No-key local providers (such as Ollama, Coqui, and SearXNG) are only reported as `connected: true` when a custom base URL is configured or a health check has succeeded without error.

## [0.9.0] - 2026-11-24

### Added
- **Web & Deep Search (`POST /v1/search`, `POST /v1/fetch`, `x-eay-web-search`):**
  - Added 14 search & page-fetch providers (Tavily, Exa, Brave Search, Serper, SearchAPI, Google PSE, Linkup, You.com, SearXNG, TinyFish, Ollama Web Search, Xquik, Jina Reader, Firecrawl) with normalized responses and automatic failover.
  - Added built-in `eay_web` agent tools (`web_search` and `web_fetch`) activated via `x-eay-web-search: true` (and inherited by delegated subagents) with current-date awareness in the system prompt.
  - Zero-key out-of-the-box fallback: `web_search` falls back to live `bing-news` → `google-news` → `wikipedia` → `duckduckgo` when no paid search API key is configured, and `web_fetch` uses `jina-reader` automatically unless paused.
- **21 New Chat & LLM API-Key Providers:** `alicode`, `alicode-intl`, `alims-intl`, `alitp-intl`, `api-airforce`, `bai`, `baidu`, `bazaarlink`, `bedrock` (AWS Bedrock OpenAI-compatible endpoint), `bluesminds`, `deeprelay`, `kilo-gateway`, `llm7`, `morph`, `opendesign-go`, `qwencloud`, `sensenova`, `sensenova-intl`, `synthetic`, `tencent`, `tokenrouter`. See `docs/providers.md`.
- **21 Native Media, Audio & Embeddings Providers:**
  - **TTS & STT (`/v1/audio/*`):** ElevenLabs, Cartesia, PlayHT, Fish Audio, Inworld, Deepgram, AssemblyAI, Coqui, Tortoise, and self-hosted STT/TTS servers.
  - **Image Generation (`/v1/images/generations`):** Black Forest Labs (FLUX), Stability AI (SD 3.5), fal.ai, Runway (Gen-4), SD WebUI, NanoBanana, and Recraft.
  - **Embeddings (`/v1/embeddings`):** Voyage AI, Jina AI, and self-hosted embedding servers. All keep OpenAI-compatible request/reply shapes and are never picked for chat or `auto`.
- **5 New OAuth Subscription Logins:** CodeBuddy China (`cbcn`), CodeBuddy Intl (`cbi`), Z.ai GLM Coding Plan (`zc`), Trae SOLO (`trae`, experimental, with raw `Cloud-IDE-JWT` paste-token fallback), and Zed (`zed`, experimental).
- **Hybrid Dual-Store Project Footprint (`.eay/`):** auto-syncs project sessions (Markdown + JSON) and `.eay/rules.md` into `<project.root>/.eay/` alongside SQLite for portable re-hydration across machines.
- **Live Plan Checklist & Rich Tool Activity Metadata:**
  - Added built-in `eay_project/update_steps` tool emitting `plan_steps` SSE events for real-time task checklists.
  - Enriched `ActivityMeta` with full relative `path`, `from_path`, compact `diff` previews, `output_preview`, `steps`, and `Created` vs `Edited` detection for `write_file`.
- **Provider Roadmap (`docs/roadmap.md`):** documents providers not supported yet and why.

### Fixed
- **Reasoning Models & SSE Forwarding:** `json_reply_to_sse` now preserves `reasoning_content` (and `reasoning`) plus `usage` after non-streaming MCP/tool loops; SSE aggregator and activity emitter accept both `delta.reasoning_content` and `delta.reasoning`.
- **Tool Loop Wrap-Up:** raised `MAX_MCP_ROUNDS` from `8` to `12` and added an explicit wrap-up directive before the final turn so open-weights models (Nemotron, Qwen, DeepSeek) summarize cleanly instead of emitting raw `<tool_call>` XML.
- **OAuth Local Callback CORS:** local callback listener now responds to `OPTIONS` preflight requests and includes `Access-Control-Allow-Origin` and `Access-Control-Allow-Private-Network: true`.
- **Antigravity Model Routing:** preserved exact model name for Antigravity `gemini-3.8-flash` models.

## [0.8.0] - 2026-11-22

### Added
- **Full Project Workspace API (Files CRUD, Global Search & Binary Preview):**
  - `PUT /gateway/projects/:id/files` saves text files inside the project root.
  - `GET /gateway/projects/:id/files/raw?path=` streams raw binary/image assets with proper MIME types.
  - `POST /gateway/projects/:id/mkdir`, `PATCH /gateway/projects/:id/files` (rename/move), and `DELETE /gateway/projects/:id/files` for full file-tree management confined to the project root.
  - `GET /gateway/projects/:id/search?q=` performs fast project-wide text search skipping build/dependency folders.
  - `GET /gateway/projects/:id/files/index?q=&limit=` provides a BFS shallow-first recursive file index with fuzzy/separator-tolerant matching for `@file` mentions, skipping `.build`, `.swiftpm`, `DerivedData`, `.vercel`, `.turbo`, `Pods`, `node_modules`, and `target`.
- **Project Git Integration:**
  - `GET /gateway/projects/:id/changes` (working tree status + ahead/behind counts) and `GET /gateway/projects/:id/diff?path=`.
  - `POST /gateway/projects/:id/git` supporting `stage`, `unstage`, `discard`, `commit`, `pull`, `push`, `branches`, `checkout`, `create_branch`, `log`, `show_commit`, `stash`, `stash_pop`, `stash_list`, and `diff_summary`.
- **Interactive Project Terminal:**
  - `POST /gateway/projects/:id/terminal` executes commands confined to the project root with stateful `cd` tracking and ANSI color output.
- **Per-Request Execution & Approval Modes:**
  - `x-eay-tool-mode` (`all`, `read_only`, `none`) and `x-eay-approval` (`auto`, `manual_for_writes`, `manual`) headers work on any request (`auto`, single models, or agents), not just saved agent profiles.
- **Wildcard Skills (`x-eay-skills: *`):**
  - Passing `*` in `x-eay-skills` automatically injects all enabled gateway skills into the system prompt for any model or agent.
- **`skills.sh` Marketplace Leaderboard & Official Filter:**
  - `GET /gateway/skills/marketplace` now supports `view=all-time|trending|hot|search` and `official=true` backed by live `skills.sh` leaderboard endpoints (including `weeklyInstalls`, `isOfficial`, `change`, and cached GitHub repo stats).
- **API-Key Priority & Masked Key Hints:**
  - `GET /gateway/providers` now exposes `has_primary_key` and UTF-8-safe `primary_key_hint` (last 4 characters, never the raw secret).
  - `POST /gateway/providers/:id/keys/:key_id/promote` promotes an extra API key to `#1 Primary` and swaps the previous primary key into the fallback list without losing it.
- **Multi-Account OAuth Model Sync:**
  - `POST /gateway/providers/:id/models/sync` for subscription providers now queries **all enabled accounts** and stores the merged union, so Pro/higher-tier models are never hidden behind a Free account.
- **Updated Provider Seed Model Catalogs:**
  - Refreshed built-in seed models across OpenRouter, xAI, Groq, Mistral, Together, Cohere, Fireworks, Perplexity, Cerebras, Hyperbolic, SambaNova, Novita, SiliconFlow, GitHub Models, Ollama, Azure OpenAI, DeepInfra, and Nebius (Qwen3, Llama 4, DeepSeek-R1/V3, Grok 4/3, GPT-5.4/4.1, Claude 4.6, Devstral/Magistral, Command A, etc.).

### Changed
- Refactored `eay-gateway-core/src/workspace.rs` into modular submodules (`workspace/{mod,fs,git,terminal,tools}.rs`).

## [0.7.0] - 2026-11-21

### Added
- **Expanded Built-in Project Tools (`eay_project`):** added `find_files`, `git_status`, `move_file`, `delete_file`, and `run_command` alongside `list_dir`, `read_file`, `grep`, `write_file`, and `edit_file`.
- **Skills Marketplace Proxy:** added `GET /gateway/skills/marketplace` and `POST /gateway/skills/marketplace/fetch` to search and import `SKILL.md` skills from `skills.sh` and GitHub.

## [0.6.0] - 2026-11-21

### Added
- **Project folders:** a project can point at a folder (`root`, absolute or `~/…`;
  `"create": true` makes a new one). Requests in the project get file tools confined to it:
  `mcp__eay_project__list_dir`, `read_file`, `grep` (read-only) and `write_file`, `edit_file`.
  Paths with `..`, absolute paths elsewhere and symlinks out of the folder are refused. Tool
  policies and approvals apply as for MCP tools (`manual_for_writes` reviews every edit), and the
  system prompt tells the model which folder it works in.
- `GET /gateway/projects/:id/files?path=` lists a folder in the project or returns a file's text
  (first 256 KB), for showing the project in a UI.
- `GET /gateway/fs/dirs?path=` lists subfolders (default: home), so a browser UI can pick a
  project folder. Admin-only, hidden folders left out.
- **Session titles:** `PATCH /gateway/sessions/:id` `{"title":"…"}` renames a session. The title
  shows in `GET /gateway/sessions` and the session detail and survives new messages.

### Upgrade notes
- The database gains `projects.root` and `sessions.title`, added on first start. Existing
  projects have no folder and existing sessions no title.

## [0.5.0] - 2026-11-19

### Added
- **Projects** (`prj_…`): a container an app uses to group its work. `POST /gateway/projects` with
  a name, optional `instructions` (added as a system prompt to every agent and subagent in the
  project) and free-form `metadata` the gateway stores but never reads.
- `x-eay-project` runs a request in a project. A key linked to a project
  (`PUT /gateway/keys/:id/project`) always uses it and cannot reach another one (`403`). A session
  is bound to its first project; using it for another is `409`. Subagents inherit the project.
- `GET /gateway/projects/:id` lists the project's keys, teams and sessions;
  `GET /gateway/projects/:id/usage` reports requests, tokens, cached tokens, estimated cost and
  errors, per model, agent and team. Teams link with `PUT /gateway/teams/:id/project`.
- Deleting a project keeps its keys, teams, sessions and usage, unlinked.

### Fixed
- Release workflow: publishing downloaded every artifact, including the Docker job's build
  record, which failed to extract and stopped v0.4.0 from publishing. It now takes only the
  binaries. Both macOS targets build on one runner, and the universal binary and release are made
  on Linux, so a release waits for one macOS runner instead of three.

### Upgrade notes
- The database gains a `projects` table and `project` columns on keys, teams, sessions and usage,
  added on first start. Existing data is untouched and belongs to no project.

## [0.4.0] - 2026-11-19

### Added
- **Agent teams:** a model with a subagent budget can hand work to your saved agents
  (`eay_delegate` lists them and takes `agent`), and all delegations in one reply run in parallel.
  The request shows up as the root of the run tree. Cancelling a run stops the runs under it, and
  a saved agent delegates only when its own policy allows it. The lead and its workers share a
  team thread (`eay_say`). An agent can list the MCP servers it uses on a loopback request.
- **Rosters:** `POST /gateway/teams` saves a list of agents under a stable id (`tm_…`).
  `x-eay-team` limits who a request may delegate to. A session stores that id and keeps its own
  transcript, so renaming the team or sharing it across two sessions does not mix the chats.
- Cancelling a lead while its workers are running stops the request there. The model is not asked
  for a wrap-up turn. A provider call that is already in flight still finishes.
- `GET /gateway/subagents/tree`: runs nested by parent, for team views.
- **Usage by speaker:** each request log row stores the agent (or a worker's role) and the roster id.
  `GET /gateway/analytics` adds `agents` and `teams`, each with the upstream models they used.
  Older rows have neither and stay out of those lists.

### Changed
- Management routes dropped the `/admin` segment. `/gateway/admin/teams` is now
  `/gateway/teams`, and the same for accounts, providers, keys, agents, sessions, and the rest.
  `/v1`, `/gateway/v1`, and `/gateway/health` are unchanged. The admin token is unchanged.
  The old `/gateway/admin/*` paths still work (same auth and CORS), so existing clients such as
  OpenNotchi keep running; new code should use `/gateway/*`.

## [0.3.1] - 2026-11-19

### Changed
- **Linux binaries are static** (musl + rustls): one file with no glibc or OpenSSL dependency, so
  it runs on any distribution, including Ubuntu 20.04/22.04, Debian 11/12 and Alpine. The 0.3.0
  Linux binary needed glibc 2.39 (Ubuntu 24.04+).
- New **Linux ARM64** binary (`eay-gateway-aarch64-unknown-linux-musl`) for Raspberry Pi and ARM VPS.
- HTTPS to providers uses rustls with the system's certificates, falling back to built-in roots
  when the system has none. The Docker image no longer needs OpenSSL.

The x64 Linux binary is still also published as `eay-gateway-x86_64-unknown-linux-gnu`, so existing
download links keep working.

## [0.3.0] - 2026-11-19

### Security
- Without an admin token, `/gateway/admin/*` and the `x-eay-mcp` header only accept loopback `Host` headers. This blocks DNS rebinding from a web page, which could otherwise register a local (stdio) MCP server and run a command.
- Admin token is compared in constant time. New read-only admin token (`--admin-read-token` / `EAY_GATEWAY_ADMIN_READ_TOKEN`) that can only make `GET` requests.
- `x-eay-session-id` memory is private to each virtual key (and to the no-key local caller).

### Added
- **Model-driven subagents:** with `tool_policy.max_subagents`, the model gets an `eay_delegate` tool to hand subtasks to subagents; they inherit a policy at least as strict as their parent's and stop at depth 3.
- **Manual approval** for gateway-run tools: `tool_policy.approval` (`auto`, `manual`, `manual_for_writes`), `GET /gateway/admin/approvals`, `POST /gateway/admin/approvals/:id`; unanswered calls are denied after 5 minutes.
- **Sessions API:** `GET /gateway/admin/sessions` and `GET /gateway/admin/sessions/:id` (messages and the session's subagents).
- **Thinking / reasoning effort works with every provider:** Claude Code's `thinking`, OpenAI `reasoning_effort` and Codex `reasoning.effort` are translated for Claude, Codex, Gemini and OpenAI-compatible upstreams; reasoning streams back to clients, and Claude's signed thinking is replayed with tool results.
- **Tool policies** for gateway-run MCP tools on agents and keys: `mode` (`all`, `read_only`, `none`), `allow` and `deny` lists; the stricter of agent and key wins.
- **Install and run:** Homebrew formula (`brew install nannndev/tap/eay-gateway`), a container image on `ghcr.io/nannndev/eay-gateway` (amd64/arm64) with `compose.yaml`, and `eay-gateway service install|uninstall|status` to start at login on macOS, Linux and Windows. `--version` flag.
- **Integrations guide** for Claude Code, Codex, Cursor, Cline, SDKs, desktop and web apps.
- Per-key `max_concurrent` (requests in flight; streamed responses hold their slot until they end).
- Subagents: `POST /gateway/admin/subagents/:id/cancel`, `GET …/:id?wait=N` to join on a run, `parent_id`, `mcp`, `api_key` (runs under that key's limits), at most 8 running at once, history kept across restarts.
- `x-eay-run-id` header to follow your own request on `/gateway/admin/events`.
- MCP: `POST /gateway/admin/mcp/import` (Claude Desktop / Claude Code / Cursor / VS Code configs), `POST /gateway/admin/mcp/:name/call` to run one tool directly.
- `--console-origin` / `EAY_GATEWAY_CONSOLE_ORIGINS`: browser origins allowed to call the gateway (CORS, including Chrome's Private Network Access preflight). `http://localhost:<port>` is always allowed.
- End-to-end tests against a mock upstream and mock MCP servers.

### Changed
- **The web console is no longer embedded.** It moved to [eay-console](https://github.com/nannndev/eay-console), a separate app that calls the gateway's API. `GET /` returns a JSON description and `/ui` is gone.
- Browser requests from origins that are not allowed now get `403` (requests without an `Origin`, like CLIs and SDKs, are unaffected).
- `/v1/responses` streams real Responses events (text, function calls, usage) and forwards function tools, `tool_choice` and `function_call` history, so Codex CLI tool use works through the gateway.
- Local MCP servers stay running between calls (stateful servers keep their state); remote ones reuse their `mcp-session-id`. Tool lists are cached.
- MCP tool names over 64 characters are shortened to a stable form; image results reach the model as images; errors include the server's stderr.
- `rate_limit_per_min` counts client requests, not failover attempts.
- Request body limit raised from 2 MB to 64 MB. Upstreams silent for 300 s are cut off; connect timeout 10 s.
- `~` in MCP commands and arguments expands to the home folder.

### Fixed
- Anthropic streams sent text deltas with index 0 even when a thinking or tool block came first.
- `/v1/responses` dropped Codex CLI's `reasoning.effort`.
- Session memory is now saved for streamed replies (it only worked for non-streaming requests).

### Upgrade notes
- The console is no longer at `/ui`. Run [eay-console](https://github.com/nannndev/eay-console) instead; a hosted copy needs `--console-origin <its origin>`.
- Sessions saved before this version are not loaded any more (they were not tied to a key). Delete them with `DELETE /gateway/admin/sessions/:id`.
- If you reach the admin API through a hostname other than `localhost`/`127.0.0.1` without `--admin-token`, it now returns `403`. Set an admin token.

## [0.2.0] - 2026-11-18

### Added
- **Multi-Protocol Endpoints:**
  - `POST /v1/messages` (`/gateway/v1/messages`) — Anthropic-native Messages endpoint (streaming SSE & JSON) with automatic resolution for bare `claude-*` model names.
  - `POST /v1/responses` (`/gateway/v1/responses`) — OpenAI Responses API endpoint.
  - `POST /v1/embeddings`, `/v1/images/generations`, `/v1/audio/speech`, `/v1/audio/transcriptions`, `/v1/audio/translations`.
- **Multimodal & Smart Routing:**
  - Request translation for images, PDFs/documents, video, and audio across Anthropic, Gemini, Codex, and Command Code.
  - Automatic base64 decoding for plain-text and source-code file attachments (`normalize_text_documents`) so all text-only models can read them.
  - Automatic multimodal target filtering (`filter_multimodal_targets`) when using `auto`.
- **Skills, Agent Profiles & Session Memory:**
  - Reusable Context/Skill presets (`/gateway/admin/skills`), activatable via `model+skill`, `x-eay-skills`, or virtual-key `default_skills`, plus `SKILL.md` upload in Web Console.
  - Agent Personality Profiles (`/gateway/admin/agents`, usable via `model: "agent/<name>"`) combining model/combo, skills, personality prompt, `temperature`, and `max_tokens`.
  - SQLite-backed conversation memory via `x-eay-session-id` (`DELETE /gateway/admin/sessions/:id`).
- **Guardrails, Budgets & Security:**
  - Virtual key token and USD budgets (`max_tokens_budget`, `max_cost_usd`).
  - Optional secret redaction (`x-eay-redact: true`) and context window trimming (`x-eay-max-context-chars`).
  - Optional admin authentication via `--admin-token <TOKEN>` or `EAY_GATEWAY_ADMIN_TOKEN`.
- **Subagents & Rich Live Activity Stream:**
  - Background subagent runner (`/gateway/admin/subagents`) and real-time SSE activity feed (`/gateway/admin/events`, `/gateway/admin/activity`).
  - Rich activity phases (`queued`, `preparing`, `routing`, `waiting_upstream`, `thinking`, `calling_tool`, `generating`, `failover`, `completed`, `failed`) with structured `meta` (`action`, `file`, `lines`, `added`, `removed`, `command`, `duration_ms`).
- **External MCP Connectors:**
  - Connect local `stdio` and remote Streamable HTTP MCP servers (`/gateway/admin/mcp*`) with custom `env`/`headers`, `mcp-session-id` handshake, and automatic tool execution loop via `x-eay-mcp`.
- **Embedded Web Control Console & VitePress Docs:**
  - Built-in Deep Dark Monochrome console at `/` and `/ui` (Overview, OAuth logins & live quotas, API-key providers, Routing & Combos, Skills, Agents, Subagents & Activity, MCP presets, Virtual Keys, Playground).
  - VitePress documentation & landing page in `docs/` with GitHub Pages workflow.

### Refactored
- Split monolithic `engine.rs`, `translate.rs`, and `store.rs` into focused submodules (`engine/`, `translate/`, `store/`).

## [0.1.0] - 2026-11-18
- Initial release with `/v1/chat/completions`, `/v1/models`, 14 OAuth subscription logins, 52 API-key providers, routing strategies, AES-256-GCM credential store, and virtual keys.

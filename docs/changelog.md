# Changelog

All notable changes to **eay-core** (formerly `eay-gateway`) are listed below.

## v0.17.0 — 2026-12-08

- **Project Cortex smart retrieval & hotspots:** added camelCase/snake_case identifier tokenization, fan-in ranking boost, partial multi-term fallback in `cortex::search`, unambiguous suffix path resolution (`token.rs` → `src/auth/token.rs`) and `ambiguous_file` candidates in `cortex::get`, plus a deterministic `## Key Modules` hotspot section in the Core prompt.
- **Project Cortex Auto-Scan & Knowledge lifecycle:** added `POST /gateway/projects/:id/cortex/bootstrap` (1-click Auto-Scan Architecture with LLM synthesis + deterministic fallback), `POST /gateway/projects/:id/cortex/knowledge/:entry/verify` (clears `stale` by refreshing source hashes), `POST /gateway/projects/:id/cortex/proposals/approve-all` and `reject-all`, `GET /gateway/projects/:id/cortex/get?q=`, and `active_in_prompt` + `hotspots` fields in status.
- **Built-in MCP discovery:** `GET /gateway/mcp` now returns `builtin_servers` (`eay_media`, `eay_workspace`, `eay_cortex`, `eay_web`, `eay_github`, `eay_tasks`, `eay_control`) with live tool lists and auth status.

## v0.16.0 — 2026-12-07

- **Built-in `eay_media` tool server (`#81`):** intent-gated media & document generation (`generate_image`, `generate_audio`, `generate_document` for pure-Rust PDF 1.4, OOXML DOCX, print-ready HTML, CSV, and Markdown with zero new Cargo dependencies) + `GET /gateway/generated/:filename` asset endpoint with path-traversal validation and `?download=1`.
- **Failover bucket skip:** `execute_chat_turn` immediately skips remaining models on the same account/provider bucket after cooldown, `429`, `401`/`402`/`403`, or transport failures.
- **Pure-Rust GitHub remote detection:** reads `.git/config` directly (supports standard repos, worktrees, submodules, non-`origin` remotes, and SSH/HTTPS/git URL variants).

## v0.15.1 — 2026-12-06

- **OpenCode OAuth Device Flow fix:** switched `opencode` (`oc`) to the official OpenCode CLI Device Authorization flow (`/console/auth/device/code` & `/token` with `client_id: "opencode-cli"`) and updated the inference org header to `x-opencode-org-id`.
- **Gemini CLI OAuth env fallback:** added `GEMINI_OAUTH_CLIENT_ID` and `GEMINI_OAUTH_CLIENT_SECRET` fallback alongside stored gateway settings.
- **Per-turn token efficiency:** reduced default Cortex Core budget (`3,000` → `1,200` tokens), adaptively compacted large `*` Gateway Skills catalogs, intent-gated `eay_github` and `eay_tasks` tool schemas, capped `eay_delegate` roster to 12 agents, and lowered tool-output compaction threshold (`120k` → `48k` chars, every 4 rounds).

## v0.15.0 — 2026-12-06

- **Workspace Assistant Agents & Teams tools (`eay_control`):** added `list_teams`, `save_agent`, `save_team`, `delete_agent`, and `delete_team` with live `KNOWLEDGE` loading so the assistant can ask clarifying questions, recommend rosters, and create/update agents and teams directly.
- **OpenCode OAuth & CLI import:** added `opencode` (`oc`) OAuth 2.0 PKCE S256 sign-in (`opencode.ai/console`) with auto-refresh and one-click CLI import from `~/.local/share/opencode/opencode.db` (v2) or `auth.json` (v1).
- **Per-Project GitHub detail & branches API:** extended `/gateway/projects/:id/github` with multi-repo selection, open/closed/all filtering, and branch listing; added PR detail (with changed files & diff patches), Issue detail, and inline commenting endpoints.

## v0.14.2 — 2026-12-05

- **Workspace Assistant backend (`eay_control`):** built-in `eay_control` tool server for the reserved `eay-assistant` agent with `read_only`, `standard`, and `god` access modes, approval policies (`GET/PUT /gateway/assistant`), `ui_action` SSE events, theme `fx` support in `save_custom_theme`, and `set_project_folder` / `folder_missing` support.
- **Antigravity models:** added Gemini 4 Hydrogen / Carbon / Neon and Claude 5.5, sending listed model IDs unchanged (default `gemini-4-hydrogen-medium`).
- **Auth & Health hardening (`#75`):** normalized case-insensitive/trailing-slash `localhost` and Tauri origin checks (`tauri.localhost`) and added `admin_auth_required` to `/gateway/health`.

## v0.14.1 — 2026-12-03

- Updated `tree-sitter-proto` (`0.4.0` → `0.6.1`) in `eay-codemap`, `bytes` (`1.12.1` → `1.12.2`), and GitHub Actions workflow dependencies.

## v0.14.0 — 2026-12-01

- **Project Cortex**: compact per-project index under `.eay/cortex/` (file Map, Knowledge entries, opt-in LLM file Summaries) injected into project runs within a token budget. One read-only `cortex` agent tool looks up a path, symbol or `knowledge/<id>`, or searches everything else. `save_memory` files Knowledge proposals for human review. Routes under `/gateway/projects/:id/cortex/*` cover status, rebuild, settings, search, Knowledge, proposals and summaries.
- **eay-codemap**: new crate bundled in the gateway (no plugin install). Parses symbols in ~35 languages with tree-sitter, falling back to line patterns for SQL, OCaml and Julia. Resolves local imports from tsconfig paths, Cargo workspaces, `go.mod`, `composer.json`, `pubspec.yaml` and package layouts; uncertain imports are skipped, not guessed.
- **Cortex graph**: `GET /gateway/projects/:id/cortex/graph` returns folder- and file-level import graphs (file level capped at 300 nodes). The `cortex` tool lists `imports` and `imported_by` for a file.
- **Cortex usage comparison**: usage rows tag Cortex on/off, `cortex_runs` records file reads and Cortex calls, and project usage returns `cortex_comparison`. Send `x-eay-cortex: off` to run a request without Cortex.
- **Benchmark script**: `scripts/cortex_bench.py` measures tokens, file reads and accuracy with Cortex on and off.
- Skip Cortex in projects below `min_files` (default 40); the Map still refreshes.
- Migrate `.eay/memory.md` and `metadata.cortex` into Knowledge on first rebuild.
- Strip the Windows `\\?\` prefix from git checkpoint and worktree roots.
- Return the Knowledge `stale` flag in the API.
- Store Map `built_at` in whole seconds so it round-trips through JSON.

## v0.13.0 — 2026-11-29

- **Isolated Per-Ticket Git Worktrees & 1-Click GitHub PRs:** ticket runs automatically provision an isolated worktree at `<repo>/.eay/worktrees/<KEY>` on branch `eay/<key>-<slug>` (`project_root_override` inherited by subagents), with `GET /tasks/:task_id/worktree`, 1-click merge + cleanup on `POST /approve`, and 1-click push + GitHub PR creation (`POST /tasks/:task_id/create-pr`).
- **Persistent Project Memory (`.eay/memory.md`):** auto-injected into project system prompts alongside `.eay/rules.md`, paired with the built-in `save_memory` agent tool and `GET/PUT /memory` + `POST /memory/append` endpoints.
- **Hidden Git File Checkpoints (`refs/eay/checkpoints/*`):** fast Git plumbing snapshots using a temporary `GIT_INDEX_FILE` (`GET/POST /checkpoints`, `POST /checkpoints/:id/restore`) enabling 1-click rollback of working-tree files without touching `git log` or `git stash`.
- **Task Execution v2:** live task cancellation (`POST /tasks/:task_id/cancel`), orphaned run recovery on startup, `ActivityHub` Agent Tree integration, real-time `workspace_sessions` mirroring, and stronger `eay_tasks` directive for `@to-tickets`.

## v0.12.0 — 2026-11-27

- **Agentic Project Tasks & Tickets (`#35`–`#40`):**
  - SQLite task store (`tasks`, `task_dependencies`, `task_comments`, `task_runs`) with monotonic project keys (`EAY-1`, `EAY-2`, …), atomic batch creation (`temp_id` resolution), BFS cycle detection, unblocked frontier queries (`?frontier=true`), and real-time `task_*` SSE events.
  - Built-in `eay_tasks` agent tools (`list_tasks`, `get_task`, `create_task`, `update_task`, `link_blocker`, `add_comment`) automatically exposed on project-scoped runs.
  - Dedicated Ticket Run execution (`POST /run`), human Review Gate (`POST /approve` with optional git commit + `auto_run_next` frontier dispatch, and `POST /request-changes`), skill-driven AI draft generation (`POST /tasks/generate`), 2-way multi-repo GitHub Issues sync (`POST /tasks/sync-github` with `target_repo` and HTTP `404`/`410` deleted-issue reconciliation), and deterministic `.eay/tasks/` Markdown footprint export (`POST /tasks/export-footprint`).
- **Pre-installed Standard Engineering Skills:** idempotent startup seeding (`INSERT OR IGNORE`, `source = 'mattpocock/skills'`) of `to-tickets`, `to-spec`, `grill-me`, `grill-with-docs`, `implement-spec`, `tdd`, `code-review`, and `diagnosing-bugs`.
- **Fixes:** `/gateway/health` now reports `env!("CARGO_PKG_VERSION")` dynamically (`#41`), and startup stderr logging uses non-panicking `write_fmt` so closed stderr pipes on Windows sidecar launches never trigger `BrokenPipe`.

## v0.11.1 — 2026-11-27

- **Multi-Repo Git Workspace Support:** `GET /gateway/projects/:id/changes` discovers nested Git repositories (up to 2 levels deep) returning `multi_repo` and `repos[]`; `/diff` resolves diffs against the nearest enclosing repo; `/git` accepts an optional `repo` parameter.
- **Local Device Skill Discovery & Import:** added `GET /gateway/skills/local/scan` and `POST /gateway/skills/local/import` across `~/.agents`, `~/.claude`, `~/.cursor`, `~/.codex`, `~/.gemini/antigravity`, `~/.config/opencode`, and `~/.windsurf` with symlink deduplication and `.skill-lock.json` source grouping.
- **Comprehensive Model Pricing & Backfill:** expanded `pricing.rs` across Gemini, Claude, GPT/Codex/o3, DeepSeek, MiniMax, GLM, Kimi, Qwen, Grok, NVIDIA, Llama, Mistral, and Cohere, with automatic startup backfill for historical `$0.00` usage rows.

## v0.11.0 — 2026-11-27

- **GitHub App Integration & Built-in `eay_github` Agent Tools:** added GitHub App OAuth Device Flow (`EAY Workspace` Client ID), 1-click `gh` CLI import, PAT fallback, repo listing, credential-free cloning (`http.extraheader`), per-project PR/Issue/Actions inspection, and 6 built-in `eay_github` agent tools (`github_list_repos`, `github_list_prs`, `github_list_issues`, `github_list_runs`, `github_create_issue`, `github_create_pr`).
- **Modular OAuth & Engine Architecture (`#28`–`#32`):** split monolithic `oauth/mod.rs` and `engine/mod.rs` into focused submodules with strongly-typed `OAuthError` / `ChatError` (`thiserror`) and expanded isolated unit test coverage.

## v0.10.1 — 2026-11-26

- **Persistent Workspace Sessions Store:** added SQLite `workspace_sessions` table and `/gateway/workspace/sessions` CRUD routes so `eay-workspace` chat history, artifacts, and branch lineage persist across installs.
- **Project-Level Context Defaults:** wired `project.metadata.defaults` (`skillsMode`, `skills`, `mcpServers`, `webSearch`) directly into `engine/mod.rs`.
- **Tauri Desktop CORS Allowlist:** allowed `tauri://localhost`, `http://tauri.localhost`, and `https://tauri.localhost` out of the box.

## v0.10.0 — 2026-11-25

- **Rebrand to `eay-core` (Every AI, Yours):** repository renamed from `eay-gateway` to `eay-core` as the core engine of the `eay-*` ecosystem (`eay-core`, `eay-workspace`, `eay-battle`), keeping the `eay-gateway` CLI binary and `~/.eay-gateway` data directory backward-compatible.
- **Interactive Follow-Up Questions (`eay_ask_user`):** built-in `eay_ask_user` tool allowing root agents (`depth == 0`) in interactive sessions to pause execution and request structured answers (`GET /gateway/questions`, `POST /gateway/questions/:id`) with `awaiting_answer` / `answered` SSE events and Q&A summary metadata.
- **Smart Tool Loop Guard:** replaced the fixed `MAX_MCP_ROUNDS = 12` limit with an adaptive loop guard (ceiling 100 rounds, stuck-loop detection after 3 identical rounds or 4 consecutive error rounds, and periodic context compaction every 12 rounds).
- **Generic MCP OAuth 2.0, Progressive Skills & Per-Account Usage:** generic MCP OAuth 2.0 discovery, Gemini JSON schema sanitizer, progressive on-demand skill loading (`mcp__eay_skills__read_skill`), subagent skill inheritance, and skill `source` column metadata.
- **Local Provider Status Fix:** no-key local providers (Ollama, Coqui, SearXNG) only report `connected: true` when a custom base URL is configured or a health check has succeeded.

## v0.9.0 — 2026-11-24

- **Web & Deep Search (`POST /v1/search`, `POST /v1/fetch`, `x-eay-web-search`):** 14 search & fetch providers (Tavily, Exa, Brave, Serper, Jina Reader, Firecrawl, …) plus built-in `web_search` & `web_fetch` agent tools enabled via `x-eay-web-search: true` with zero-key live fallback (`bing-news` → `google-news` → `wikipedia` + `jina-reader`) and automatic current-date context.
- **21 New Chat & LLM API-Key Providers:** Alibaba (Coding, Model Studio, Token Plan), API.airforce, AWS Bedrock, B.AI, Baidu Qianfan, Bazaarlink, BluesMinds, DeepRelay, Kilo Gateway, LLM7, Morph, OpenDesign Go, QwenCloud, SenseNova, Synthetic, Tencent Hunyuan, and TokenRouter. See [Providers](providers.md).
- **21 Native Media, Audio & Embeddings Providers:** ElevenLabs, Cartesia, PlayHT, Fish Audio, Inworld, Deepgram, AssemblyAI, Coqui, Tortoise, Black Forest Labs, Stability AI, fal.ai, Runway, SD WebUI, NanoBanana, Recraft, Voyage AI, Jina AI, and self-hosted embedding / STT / TTS servers — all via standard OpenAI `/v1/audio/*`, `/v1/images/generations`, and `/v1/embeddings` endpoints.
- **5 New OAuth Subscription Logins:** CodeBuddy (China & Intl), Z.ai GLM Coding Plan, Trae SOLO (experimental, with `Cloud-IDE-JWT` paste-token fallback), and Zed (experimental), plus CORS/Private Network Access support on the local OAuth callback listener.
- **Hybrid Dual-Store Project Footprint (`.eay/`):** automatically flushes project sessions and `.eay/rules.md` to `<project.root>/.eay/` alongside SQLite.
- **Live Plan Checklist & Rich Tool Diffs:** built-in `update_steps` tool emitting `plan_steps` SSE events, plus `path`, `from_path`, compact `diff` previews, and `output_preview` in `ActivityMeta`.
- **Reasoning & Tool Loop Fixes:** preserved `reasoning_content` / `reasoning` and `usage` in `json_reply_to_sse`, raised `MAX_MCP_ROUNDS` to 12 with a clean wrap-up directive, and preserved exact Antigravity `gemini-3.8-flash` model names.
- **[Provider roadmap](roadmap.md):** what's not supported yet, and why.

## v0.8.0 — 2026-11-22

- **Full Project Workspaces:** save files (`PUT /gateway/projects/:id/files`), stream raw binary/images (`/files/raw`), create/rename/delete files & folders (`/mkdir`, `PATCH`/`DELETE /files`), search across files (`/search`), and fast BFS `@file` indexing (`/files/index`).
- **Source Control & Integrated Terminal:** Git status, diffs, stage/unstage/discard, commit, pull/push, branches, log, and stash (`/changes`, `/diff`, `/git`), plus a project-confined terminal (`/terminal`) with stateful `cd`.
- **Per-Request Execution & Approval Modes:** `x-eay-tool-mode` and `x-eay-approval` headers let `auto` and single models use Full Auto, Ask on Writes, Manual, Read-Only, or Chat-Only modes.
- **Wildcard Skills & `skills.sh` Leaderboards:** `x-eay-skills: *` injects all enabled gateway skills; `GET /gateway/skills/marketplace` now supports `view=all-time|trending|hot|search` and `official=true`.
- **API-Key Ordering & Multi-Account OAuth Sync:** `POST /gateway/providers/:id/keys/:key_id/promote` swaps any extra key to `#1 Primary` (with safe masked `primary_key_hint`), and OAuth model sync now merges models across **all enabled accounts** (e.g. Free + Pro).
- **Updated Seed Model Catalogs:** refreshed built-in models across 18 providers (Qwen3, Llama 4, DeepSeek-R1/V3, Grok 4/3, GPT-5.4/4.1, Claude 4.6, Devstral, Command A, etc.).

## v0.7.0 — 2026-11-21

- **Expanded Project Tools (`eay_project`):** added `find_files`, `git_status`, `move_file`, `delete_file`, and `run_command`.
- **Skills Marketplace:** search and import `SKILL.md` skills from `skills.sh` (`/gateway/skills/marketplace`).

## v0.6.0 — 2026-11-21

- **Project folders:** point a project at a folder and its agents can list, read, search and edit
  files there, and nowhere else. Pick the folder from a browser with `GET /gateway/fs/dirs`, and
  show the project's files with `GET /gateway/projects/:id/files`.
- **Rename sessions:** `PATCH /gateway/sessions/:id` gives a session a title.

## v0.5.0 — 2026-11-19

- **Projects:** group keys, teams, sessions and usage under one id (`prj_…`), with shared
  instructions for every agent and free-form metadata for your app. Send `x-eay-project`, or link
  a key so everything it does lands in its project. Usage per project, by model, agent and team.
- Releases no longer stall on GitHub's macOS runners: both macOS builds share one runner, and
  publishing runs on Linux. This is what held up the v0.4.0 release files.

## v0.4.0 — 2026-11-19

- **Agent teams:** a lead agent hands work to your saved agents (reviewer, tester, …), several at
  once. The lead is the root of the run tree. Cancelling it stops the workers under it. A saved
  agent delegates only when its own policy sets a subagent budget. The lead and its workers share
  one team thread. An agent can list the MCP servers it uses from this machine. A roster
  (`x-eay-team`, id `tm_…`) limits which agents that thread may call. Sessions store the team id
  and keep separate chats, so a rename does not drop them. Cancelling the lead skips its wrap-up
  turn.
- Usage rows now store the agent (or a worker's role) and the roster id. `GET /gateway/analytics`
  lists `agents` and `teams` with the upstream models each one used. Older rows stay out of those lists.
- Management routes dropped the `/admin` segment. `/gateway/admin/teams` is now
  `/gateway/teams`, and the same for accounts, providers, keys, agents, sessions, and the rest.
  `/v1`, `/gateway/v1`, and `/gateway/health` are unchanged. The admin token is unchanged.
  The old `/gateway/admin/*` paths still work, so existing clients such as OpenNotchi keep running.

## v0.3.1 — 2026-11-19

- **Linux binaries run everywhere:** static builds (no glibc or OpenSSL needed) for x64 and the new
  ARM64, so they work on Ubuntu 20.04+, Debian, Alpine and Raspberry Pi.

## v0.3.0 — 2026-11-19

### Highlights
- **Agents that delegate:** a model can start its own subagents (`max_subagents`), with manual approval for tools that change things, and a sessions API to see what happened.
- **Thinking everywhere:** reasoning effort and Claude thinking are translated for every provider; reasoning streams back to clients.
- **Tool policies:** limit which MCP tools the gateway runs per agent or key (`read_only`, allow/deny lists).
- **Easy install:** Homebrew, Docker image, and `eay-gateway service install` to start at login; new [Integrations](integrations.md) guide.
- **Safer by default:** admin API and MCP tools are loopback-only without an admin token (blocks DNS rebinding); new read-only admin token; session memory is private per key.
- **Codex CLI works end to end:** `/v1/responses` streams real Responses events and carries function tools and tool-call history.
- **Multi-agent:** cancel, join (`?wait=`), parent trees, MCP access and per-key limits for subagents; at most 8 at once; history survives restarts.
- **Multi-access:** per-key `max_concurrent`; rate limits count requests, not failover attempts.
- **MCP:** servers stay running between calls, config import from other apps, run a tool directly, long tool names shortened, image results passed as images, stderr in errors.
- **Limits:** 64 MB request bodies, 300 s upstream silence cut-off.
- **Headless:** the web console moved to its own app, [eay-console](https://github.com/nannndev/eay-console); the gateway allows it through `--console-origin` and refuses other web pages.

Upgrade notes: the console moved out of `/ui` to [eay-console](https://github.com/nannndev/eay-console); older sessions are not loaded (they were not tied to a key); reaching admin through a non-loopback hostname without `--admin-token` now returns `403`.

## v0.2.0 — 2026-11-18

### Highlights
- **Multi-Protocol Endpoints:** Added Anthropic-native `POST /v1/messages`, OpenAI `POST /v1/responses`, `/v1/embeddings`, `/v1/images/generations`, `/v1/audio/speech`, `/v1/audio/transcriptions`, and `/v1/audio/translations`.
- **Multimodal & Smart Routing:** Image, PDF/document, video, and audio translation for Anthropic, Gemini, and Codex; automatic plain-text/code attachment decoding for all providers; smart multimodal target filtering in `auto`.
- **Skills, Agents & Session Memory:** Reusable Context/Skill presets (`+skill`, `x-eay-skills`, `SKILL.md` upload), Agent Personalities (`agent/<name>`), and SQLite session memory (`x-eay-session-id`).
- **Guardrails & Budgets:** Virtual key `max_tokens_budget` and `max_cost_usd` enforcement, secret redaction (`x-eay-redact`), context trimming (`x-eay-max-context-chars`), and optional `--admin-token` protection.
- **Subagents & Rich Live Activity:** Background subagent runner (`/gateway/admin/subagents`) and SSE event stream (`/gateway/admin/events`) with structured `meta` (`action`, `file`, `lines`, `added`, `removed`, `command`, `duration_ms`).
- **External MCP Connectors:** Connect `stdio` and Streamable HTTP MCP servers (`/gateway/admin/mcp*`) with custom `headers`/`env` and automatic tool execution via `x-eay-mcp`.
- **Embedded Web Control Console:** Built-in Deep Dark Monochrome console at `/` and `/ui` covering OAuth logins, live quotas, routing/combos, skills, agents, MCP presets, virtual keys, and playground.
- **Modular Core:** Split `engine`, `translate`, and `store` into focused submodules.

## v0.1.0 — 2026-11-18
- Initial release: `/v1/chat/completions`, `/v1/models`, 14 OAuth subscription logins, 52 API-key providers, priority/round-robin/fill-first routing, AES-256-GCM encrypted store, and virtual keys.

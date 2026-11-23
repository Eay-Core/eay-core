# Changelog

All notable changes to **eay-gateway** are listed below.

## Unreleased

- **20 new API-key providers:** Alibaba (Coding, Model Studio, Token Plan), API.airforce, B.AI, Baidu Qianfan, Bazaarlink, BluesMinds, DeepRelay, Kilo Gateway, LLM7, Morph, OpenDesign Go, QwenCloud, SenseNova, Synthetic, Tencent Hunyuan, and TokenRouter. See [Providers](providers.md).
- **Web search and fetch:** new `POST /v1/search` and `POST /v1/fetch` over 14 search providers (Tavily, Exa, Brave, Serper, Jina Reader, Firecrawl, …).
- **TTS, STT and image providers:** ElevenLabs, Cartesia, PlayHT, Fish Audio, Inworld, Deepgram, AssemblyAI, Coqui, Tortoise, Black Forest Labs, Stability AI, fal.ai, Runway, SD WebUI, NanoBanana and Recraft, all through the usual OpenAI endpoints.
- **Trae SOLO:** sign in with Trae for text chat with its hosted models.
- **[Provider roadmap](roadmap.md):** what's not supported yet, and why.
- **Zed:** sign in with Zed and use its hosted Claude, GPT, Gemini and Grok models.
- **New subscription logins:** CodeBuddy (China and international) and the Z.ai GLM Coding Plan.
- **AWS Bedrock** (OpenAI-compatible endpoint, Bedrock API key).
- **Embedding and audio providers:** Voyage AI, Jina AI, and self-hosted embedding / speech-to-text / text-to-speech servers.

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

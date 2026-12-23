# eay-core

> **Every AI, Yours.** — One Core. Every AI Tool.

**`eay-core`** (formerly `eay-gateway`) is the local-first AI runtime, multi-provider routing engine, and multi-agent orchestrator at the heart of the **EAY** ecosystem.

It exposes a single local, OpenAI-, Anthropic-, and Responses-compatible endpoint (`http://127.0.0.1:20129`) unifying all your AI subscriptions and API keys — complete with automatic failover, progressive Skills, Agent Teams, project workspaces, MCP tools, guardrails, and real-time subagent activity over SSE.

Point **[eay-workspace](https://github.com/nannndev/eay-workspace)**, **Claude Code**, **Codex**, **Cursor**, **OpenNotchi**, or any OpenAI/Anthropic SDK at `http://127.0.0.1:20129`. **`eay-core`** routes every turn to your best available account and automatically fails over when an account hits a rate limit, runs out of quota, or goes down.

---

## Why EAY?

**EAY** is a pure brand mark — phonetically close to *"AI"*, short, fast to type in a terminal, and free from forced acronyms:

- **Every AI, Yours.** — Combine subscription logins and pay-per-token API keys under one endpoint you fully control.
- **Own Your AI Stack.** — Local-first, self-hosted, BYOK & OAuth subscriptions, AES-256-GCM encrypted credentials at rest, zero vendor lock-in.
- **One Core. Every AI Tool.** — One central engine (`eay-core`) powering first-party apps and external developer tools alike.
- **AI, On Your Terms.** — Custom routing combos, per-key token/USD budgets, tool approval gates, and portable `.eay/` project memory.

### The `eay-*` Ecosystem

| Project | Role |
|---|---|
| **`eay-core`** | The brain & local Rust runtime (routing engine, OAuth/API providers, MCP host, agents, skills, project workspace APIs). Ships the `eay-gateway` daemon binary and `eay-gateway-core` Rust library. |
| **`eay-workspace`** | Flagship workspace for vibe coding, deep research, multi-agent orchestration, and live preview. |
| **`eay-battle`** | Side-by-side multi-model arena and prompt evaluation studio powered by `eay-core`. |
| **`eay-*`** | Modular ecosystem convention (`eay-cli`, `eay-flow`, `eay-studio`, …) built on top of `eay-core`. |

---

## Key Features

- **19 subscription logins** (Claude, ChatGPT/Codex, GitHub Copilot, Gemini CLI, Antigravity, Kimi, Cline, Kiro, CodeBuddy, GLM Coding Plan, Trae, Zed, …) and **70+ API-key, search & media providers** (OpenAI, Anthropic, DeepSeek, OpenRouter, Groq, NVIDIA, AWS Bedrock, Tavily, Exa, ElevenLabs, FLUX, …)
- **Multi-protocol endpoints:**
  - `POST /v1/chat/completions` (OpenAI Chat Completions)
  - `POST /v1/messages` (Anthropic native — plug-and-play for Claude Code & Anthropic SDKs)
  - `POST /v1/responses` (OpenAI Responses API)
  - `POST /v1/embeddings`, `/v1/images/generations`, `/v1/audio/speech`, `/v1/audio/transcriptions`, `/v1/audio/translations`
  - `POST /v1/search` & `POST /v1/fetch` (Web & deep search with zero-key live fallback)
- **Thinking everywhere:** Claude Code's "think hard", OpenAI `reasoning_effort`, and Codex `reasoning.effort` translate seamlessly across Claude, Codex, Gemini, and OpenAI-compatible providers; reasoning streams back to the client
- **Smart Routing & Failover:** `auto`, `<alias>/auto`, custom combos (`auto/coding`), priority / round-robin / fill-first account strategies, and automatic quarantine cooldowns after rate limits
- **Multimodal & Code-Ready:** Translates images, PDFs, video, and audio across Anthropic, Gemini, and Codex; automatically decodes plain-text/code attachments for text-only models and skips text-only providers when `auto` receives binary media
- **Agents, Progressive Skills & Interactive Follow-Ups:**
  - **Progressive Skills** (`x-eay-skills: *`, `@skill` / `/skill` mentions, `SKILL.md` upload, local device skill discovery, live `skills.sh` leaderboard marketplace, and 8 pre-installed Matt Pocock engineering workflow skills) with on-demand `mcp__eay_skills__read_skill` loading
  - **Interactive Follow-Up Questions (`eay_ask_user`)** allowing agents to pause mid-run, ask structured multiple-choice or custom questions, and resume immediately upon user answer
  - **Agent Profiles (`agent/<name>`) & Teams (`x-eay-team`)** combining model/combo, skills, personality, tuning, and tool policies
  - **Session Memory** via `x-eay-session-id` + portable `.eay/` dual-store project footprint
- **Agentic Project Tasks & GitHub Sync:** built-in SQLite task engine (`EAY-1`, `EAY-2`, …) with DAG blocker cycle detection, unblocked frontier queries, dedicated ticket runs with human **Review Gate** (`/run`, `/approve`, `/request-changes`), skill-driven AI ticket generation (`/tasks/generate`), built-in `eay_tasks` & `eay_github` agent tools, 2-way multi-repo GitHub Issues sync (`/tasks/sync-github`), and `.eay/tasks/` Markdown export
- **Project Workspaces:** attach a local folder (`root`) to a project for confined file CRUD, recursive `@file` indexing, global search, multi-repo Git source control (status, diffs, stage/commit/branches/stash/log), an interactive project terminal, and built-in `eay_project` tools (including live `update_steps` plan checklists)
- **Multi-Agent Orchestration & Smart Loop Guard:** parallel subagent delegation (`eay_delegate`), shared team threads (`eay_say`), adaptive tool-loop guard (up to 100 rounds with stuck-loop detection and automatic context compaction), and hierarchical run cancellation
- **Tool Policies & Approval Gates:** per agent, virtual key, or per-request headers (`x-eay-tool-mode`, `x-eay-approval`), with `read_only` / allow / deny lists and **manual approval** (`manual` or `manual_for_writes`)
- **Guardrails & Budgets:** Virtual keys (`gw-sk-…`) with per-key `allowed_providers`, `rate_limit_per_min`, `max_concurrent`, `max_tokens_budget`, `max_cost_usd`, private session memory, secret redaction (`x-eay-redact: true`), and context trimming (`x-eay-max-context-chars`)
- **External MCP Connectors (`x-eay-mcp`):** Connect local `stdio` MCP servers (Filesystem, GitHub, Postgres) and Streamable HTTP remote MCP servers (Notion, Linear, Figma) with OAuth 2.0 discovery and one-click config import from Claude Desktop, Claude Code, Cursor, or VS Code

---

## Quick Start

```sh
brew install nannndev/tap/eay-gateway && brew services start eay-gateway
# or: download a binary from Releases, then `eay-gateway service install` to start it at login
```

Connect a provider, then send a request:

```sh
curl -X POST http://127.0.0.1:20129/gateway/providers/deepseek/connect \
  -H 'content-type: application/json' -d '{"api_key":"sk-..."}'

curl http://127.0.0.1:20129/v1/chat/completions -H 'content-type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Hello from eay-core!"}]}'
```

Or point Claude Code CLI directly at `eay-core`:

```sh
export ANTHROPIC_BASE_URL="http://127.0.0.1:20129"
export ANTHROPIC_API_KEY="gw-sk-local"
claude
```

Prebuilt binaries for macOS (Universal), Windows, and Linux (static musl x64 & ARM64) are on the
[Releases page](https://github.com/Eay-Core/eay-core/releases). For a home server, NAS, or
Raspberry Pi, use the Docker image (`ghcr.io/eay-core/eay-core`): see [Getting started](docs/getting-started.md#on-a-server-nas-or-raspberry-pi-docker).

---

## Documentation

| Guide | Description |
|---|---|
| [Brand & Ecosystem](docs/brand.md) | **EAY** brand identity, taglines, `eay-*` product architecture, and monochrome brand marks |
| [Getting started](docs/getting-started.md) | Install, run as a login service or Docker container, connect accounts and keys |
| [Project Tasks](docs/tasks.md) | Agentic tickets, DAG blockers, Review Gate, AI generation, 2-way multi-repo GitHub sync, and `.eay/tasks/` export |
| [Integrations](docs/integrations.md) | `eay-workspace`, Claude Code, Codex, Cursor, Cline, SDKs (Python, TS, Go), agents & delegation |
| [Configuration](docs/configuration.md) | CLI flags, environment variables, data folder (`~/.eay-gateway`), sharing one runtime across apps |
| [Routing](docs/routing.md) | Model IDs, `auto` modes, combos, account strategies, fallback order, and cooldowns |
| [Providers](docs/providers.md) | All subscription OAuth logins, API-key providers, search providers, and native media/audio endpoints |
| [HTTP API](docs/api.md) | `/v1` inference APIs and `/gateway/<resource>` admin routes: keys, agents, projects, questions, approvals, SSE |
| [Architecture](docs/architecture.md) | Workspace crates, request flow, tool loop, SQLite schema, and embedding in Rust |
| [Core library](docs/core.md) | `eay-gateway-core` Rust crate reference: modules, engine API, limits, store, translators, tests |
| [Development](docs/development.md) | Building, testing, releasing, and adding new providers |

To preview the VitePress documentation site locally:

```sh
npm install
npm run docs:dev    # http://localhost:5173
```

---

## Security

- By default `eay-core` binds to `127.0.0.1` and admin routes accept only requests from this machine (a loopback connection and `Host`, which also stops DNS rebinding). If you expose it beyond localhost, pass `--admin-token <TOKEN>` (or set `EAY_GATEWAY_ADMIN_TOKEN`) to protect management routes. Projects, MCP servers and the assistant on `/v1` then need it too, as `x-admin-token` ([details](docs/api.md#admin-callers-on-v1)). Add `--admin-read-token <TOKEN>` for read-only dashboards.
- Browser pages can only call the daemon from `http://localhost:<port>`, `http://127.0.0.1:<port>`, or origins explicitly allowed via `--console-origin`; other origins receive `403`.
- API keys and OAuth tokens are encrypted on disk with **AES-256-GCM** using a local `0600` key file (`gateway.key`).
- Clients of `/v1/*` can authenticate with virtual keys (`gw-sk-…`) enforcing per-key provider allowlists, rate limits, concurrency caps, token/USD budgets, and tool policies.

## Experimental Providers

Antigravity, Grok CLI, Kiro, CodeBuddy, Trae, Zed, and MiniMax Code identify as their official clients to reach private endpoints. They can stop working whenever those clients change, and using them may violate a provider's terms of service or get an account flagged.

## License

MIT

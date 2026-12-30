# HTTP API

Base URL: `http://127.0.0.1:20129`. All bodies are JSON. Errors look like
`{"detail":"…","error":{"message":"…"}}`, or OpenAI-style `{"error":{"message":"…","type":"gateway_error"}}`
on `/v1`.

## OpenAI-compatible API

### `POST /v1/chat/completions`

OpenAI Chat Completions request: `model`, `messages` (text, `image_url` / `input_image`, `file` / `input_file` PDFs & documents, `video_url`, `input_audio`, tool calls, tool results),
`tools`, `temperature`, `max_tokens`, `stream`. See [Routing](routing.md) for `model`.

- `stream: true`: server-sent `chat.completion.chunk` events ending with `data: [DONE]`
- `stream: false`: a single `chat.completion` with `usage`
- With gateway-run tools and `stream: true`, assistant text is sent while the model writes it, including
  what it says between tool rounds. Tool calls the gateway runs itself are not shown. An error after the
  first text arrives as a `data: {"error": …}` event, because the status was already sent.

Responses come back in OpenAI format whatever the upstream speaks. When every attempt fails the
status is **502** with the last upstream error in the message.

Also served at `/gateway/v1/chat/completions`.

#### Thinking and reasoning effort

Ask for more reasoning with `reasoning_effort` (`minimal`, `low`, `medium`, `high`), Anthropic's
`thinking`, or Responses' `reasoning.effort`. The gateway translates it for whichever provider
answers:

| Upstream | Sent as |
|---|---|
| Claude (subscription or API key) | `thinking` with a token budget (`low` ≈ 4k, `medium` ≈ 10k, `high` ≈ 32k); `max_tokens` is raised above the budget and `temperature` is dropped, as Anthropic requires |
| ChatGPT / Codex | `reasoning.effort`, with reasoning summaries |
| Gemini | `thinkingConfig.thinkingBudget` |
| OpenAI-compatible APIs | `reasoning_effort`, unchanged |

The model's reasoning comes back as `reasoning_content` in chat chunks and as `thinking` blocks to
Anthropic clients. Claude's signed thinking is passed back to Claude with tool results, as Claude
requires for tool use with thinking. Session memory stores answers, not reasoning.

### `POST /v1/messages`

Anthropic-native Messages endpoint (used by Claude Code CLI and Anthropic SDKs). Requests that end up at Claude are [passed through](#claude-pass-through); for every other provider the gateway translates them (`system`, `messages` with text/images/PDFs/`tool_use`/`tool_result`, `tools`, `stream`) and returns Anthropic-format JSON or SSE (`message_start`, `content_block_delta`, `message_stop`). Bare Claude model ids automatically resolve to your connected `claude` OAuth or `anthropic` provider (or fall back to `auto`). `thinking` (Claude Code's "think hard") works with every provider; see [Thinking and reasoning effort](#thinking-and-reasoning-effort). Also served at `/gateway/v1/messages`.

Prompt caching: `cache_control` markers (with `ttl`) are passed on to Claude upstreams. A translated request
without any gets breakpoints on its tools, system prompt, previous turn and latest turn; a passed-through one
stays as the client wrote it. Other upstreams never receive the field.

#### Claude pass-through

When the request goes to a Claude subscription or an Anthropic API key, the body is sent as the client wrote
it and the answer comes back unchanged, so server tools, `tool_choice`, `metadata`, new fields and new event
types all work. The gateway only sets the model id, swaps the credentials, adds the `anthropic-beta` values
the login needs to the client's own, and lets Claude drop replayed `thinking` blocks that no longer match.
Account choice, failover (until the first byte), cooldowns, key limits and usage work as for other requests.
If every attempt fails at Claude, the last error keeps its status, `error.type`, `retry-after` and `request-id`.

A request is translated instead when:

- another provider is next in line, for example as a fallback of `auto`;
- the gateway has to change the body: an `agent/` model, skills, MCP servers, a session, project or team, web
  search or deep research, `x-eay-redact`, `x-eay-max-context-chars`, a virtual key with a project, skills or a tool
  policy, or a chat without tools that asks for a picture or document;
- it goes to a Claude subscription and its system prompt does not start like the one of Claude Code,
  `claude -p` or the Agent SDK. Use an Anthropic API key to pass those through.

A translated request loses fields the gateway does not know, such as the `safeguards` of Claude Code's
[auto mode](integrations.md#claude-code).

### `POST /v1/messages/count_tokens`

Counts the input tokens of a Messages request with Claude. It needs a Claude subscription or Anthropic API key
and returns `404` without one. Counting is not recorded as usage. Also served at
`/gateway/v1/messages/count_tokens`.

### `POST /v1/responses`

OpenAI Responses endpoint (`instructions`, `input`, `max_output_tokens`, `temperature`, `reasoning.effort`, function `tools`, `stream`). Translates requests and returns `response` objects or SSE. Also served at `/gateway/v1/responses`.

### `POST /v1/embeddings`

Forwards OpenAI-compatible embedding requests (`model`, `input`, …) to connected OpenAI-family providers. Also served at `/gateway/v1/embeddings`.

### `POST /v1/images/generations`

Forwards OpenAI-compatible image generation requests (`model`, `prompt`, `size`, `n`, …) to connected OpenAI-family providers with virtual-key auth, failover, and cooldowns. Also served at `/gateway/v1/images/generations`.

### `GET /gateway/generated/:filename`

Serves assets created by the built-in intent-gated `eay_media` tool server (`generate_image`, `generate_audio`, `generate_document` for `pdf`, `docx`, `html`, `csv`, `md`). Pass `?download=1` to force `Content-Disposition: attachment`.

### `POST /v1/audio/speech`

Forwards OpenAI-compatible Text-to-Speech requests (`model`, `input`, `voice`, `response_format`, …) and returns the upstream audio stream/bytes. Also served at `/gateway/v1/audio/speech`.

### `POST /v1/audio/transcriptions` & `POST /v1/audio/translations`

Forwards `multipart/form-data` audio uploads (`file`, `model`, …) to connected OpenAI-compatible providers. The `model` can be specified in the multipart form or via `?model=` query parameter. Also served under `/gateway/v1/audio/*`.

### `POST /v1/search`

Web search across connected search providers, with failover. Also served at `/gateway/v1/search`.

```json
{ "query": "rust async traits", "max_results": 5, "search_type": "web", "provider": "tavily" }
```

`provider` (id or alias) and `search_type` (`web` or `news`) are optional; `max_results` is 1–20 (default 5).
Without `provider`, every connected search provider is tried in turn (falling back to built-in zero-key `bing-news` → `google-news` → `wikipedia` → `duckduckgo` if no paid search key is connected). The answer is the same shape for all of them:

```json
{ "provider": "tavily", "query": "…", "results": [{ "title": "…", "url": "…", "snippet": "…", "published_at": null, "score": 0.9 }] }
```

### `POST /v1/fetch`

Reads one web page through a connected fetch provider (Jina Reader, Firecrawl, Tavily, Exa, TinyFish).
Body: `{ "url": "https://…", "format": "markdown" }` (`markdown`, `text` or `html`; `provider` optional).
Answer: `{ "provider", "url", "title", "format", "content" }`. Also served at `/gateway/v1/fetch`.

### Request Headers (Skills, Memory & Guardrails)

| Header | Description |
|---|---|
| `x-eay-skills` | Comma-separated skill names (or `*` for all enabled gateway skills) to inject into the system prompt (alternative to `model+skill` suffix) |
| `x-eay-tool-mode` | Override gateway tool execution mode for this request: `all`, `read_only`, or `none` (works on `auto`, single models, and agents) |
| `x-eay-approval` | Override gateway tool approval policy for this request: `auto`, `manual_for_writes`, or `manual` |
| `x-eay-session-id` | Works with streaming and non-streaming requests. Persist and replay conversation history for this session id in SQLite. Sessions are private to the caller: each virtual key (and the no-key local caller) has its own namespace, so the same id under two keys is two different sessions. The whole conversation is stored. Send only the new messages, or repeat the conversation: messages already stored are recognised and not added twice. The prompt gets the latest 40-59 messages, cut at a turn boundary, after a note that lists the user's latest requests from the omitted part |
| `x-eay-project` | Run this request in a project (`prj_…`): the project's instructions are added as a system prompt, and the request, its subagents and their usage belong to the project. With a session id, the session is bound to the project on first use; sending a different project for that session later is `409`. A key linked to a project always uses that project, and naming another one is `403` |
| `x-eay-app` | Name of the app sending the request (≤64 characters), for usage reports. See [Usage per app](#usage-per-app) |
| `x-eay-source` | Feature inside the app, such as `battle` or `git` (≤64 characters). Kept on the usage row as `source` |
| `x-eay-team` | Use this roster. Send the team id (`tm_…`), or its name when exactly one team has that name. The speaker must be one of its agents (`model: agent/<lead>`), and `eay_delegate` may name only the other members. Sent with a session id, the session stores the team id. Renaming the team does not drop the chat. A new session id starts an empty chat on the same roster. Two sessions may use one roster and do not share messages |
| `x-eay-run-id` | Your own id for this request (≤64 chars, `[A-Za-z0-9_-]`), so you can follow it on `/gateway/events` |
| `x-eay-max-context-chars` | Trim older non-system messages when total characters exceed this limit |
| `x-eay-redact` | Set to `true` or `1` to redact common API keys/tokens in messages and in the results of gateway-run tools (subagents included) before forwarding upstream. System prompts are not masked |
| `x-eay-token-saver` | `true` or `false`: shorten command output in tool results for this request, whatever the gateway setting says. See [Token saver](/configuration#token-saver) |
| `x-eay-mcp` | Comma-separated external MCP server names (or `*` for all enabled) to attach and execute MCP tools automatically. Needs [admin access](#admin-callers-on-v1) |
| `x-eay-web-search` | Set to `true` or `1` to attach built-in `eay_web` (`web_search` & `web_fetch`) tools and current-date context for live web & deep search |

### `GET /v1/models`

`{"object":"list","data":[{"id":"auto","object":"model","owned_by":"eay-gateway"}, …]}`. Auto modes
come first, then the models of connected providers (`owned_by` = provider id).
Also at `/gateway/v1/models`.

### Virtual keys

Without an `Authorization` header (or with any key not starting with `gw-sk-`) requests are
accepted, as they come from this machine. A `gw-sk-…` key must exist and be enabled (otherwise
**401**), and its limits apply:

- `allowed_providers`: provider ids or aliases it may use; anything else is **403**
- `rate_limit_per_min`: requests per minute; over it is **429**
- `max_tokens_budget`: total token cap (`input + output`); over it is **429**
- `max_cost_usd`: total estimated USD cost cap; over it is **429**
- `default_skills`: list of skill names automatically injected for requests using this key

| | |
|---|---|
| `GET /gateway/keys` | List keys (prefix only, plus usage totals and limits) |
| `POST /gateway/keys` | `{"name":"ci","allowed_providers":["deepseek"],"rate_limit_per_min":30,"max_tokens_budget":100000,"max_cost_usd":5.0,"max_concurrent":4,"default_skills":["rust"],"tool_policy":{"mode":"read_only"}}` → returns the secret `key` once. `tool_policy` limits gateway-run MCP tools (see [Tool policies](#tool-policies)). `rate_limit_per_min` counts client requests (failover attempts and MCP tool rounds inside one request do not count extra). `max_concurrent` caps requests in flight at once (a streamed response holds its slot until it ends); over the cap → `429` |
| `PATCH /gateway/keys/:id/toggle` | Enable / disable |
| `DELETE /gateway/keys/:id` | Delete |

### Projects

A project is a container your app uses to group its work: keys, teams, sessions and usage share
one id (`prj_…`). The gateway uses only `instructions`; `metadata` is yours (a repo path, a
customer id, a tenant) and is stored as you send it.

| Endpoint | |
|---|---|
| `GET /gateway/projects` | All projects |
| `POST /gateway/projects` | `{"name":"Shop","instructions":"Answer in Indonesian.","metadata":{"repo":"/code/shop"}}` → `{"project":{"id":"prj_…",…}}`. `metadata` must be a JSON object (up to 64 KB); `instructions` up to 20 000 bytes |
| `GET /gateway/projects/:id` | The project plus its `keys` (prefix only), `teams` and `sessions` |
| `root` (in create / update) | Absolute folder the project works in; add `"create":true` to make a new folder. Requests in the project then get file tools `mcp__eay_project__list_dir`, `read_file`, `grep` (read-only) and `write_file`, `edit_file`, confined to that folder (no `..`, no symlinks out). Tool policies and approvals apply as for MCP tools, e.g. `manual_for_writes` |
| `GET /gateway/projects/:id/files?path=` | Inside the project's `root`: a folder gives `{path, entries:[{name, dir}]}` (folders first, `node_modules`/`.git`/`target`… left out), a file gives `{path, content, size, truncated}` (first 256 KB) |
| `PUT /gateway/projects/:id/files` | `{"path":"src/app.ts","content":"…"}`: write/save a text file inside the project's `root` |
| `PATCH /gateway/projects/:id/files` | `{"from":"old.ts","to":"new.ts"}`: rename or move a file/folder inside the project's `root` |
| `DELETE /gateway/projects/:id/files` | `{"path":"tmp.ts"}` (or `?path=`): delete a file or empty directory inside the project's `root` |
| `POST /gateway/projects/:id/mkdir` | `{"path":"src/utils"}`: create a directory (including parents) inside the project's `root` |
| `GET /gateway/projects/:id/files/raw?path=` | Stream raw binary/image file contents with MIME type (confined to `root`) |
| `GET /gateway/projects/:id/files/index?q=&limit=` | Recursive BFS shallow-first file index with fuzzy matching for `@file` mentions (skips build/vendor directories) |
| `GET /gateway/projects/:id/search?q=` | Project-wide text search returning matching file paths, line numbers, and snippets |
| `GET /gateway/projects/:id/changes` | Git working tree changes (`status`, `added`, `removed`, `staged`) plus branch and ahead/behind counts |
| `GET /gateway/projects/:id/diff?path=` | Unified Git diff for one file or the whole project |
| `POST /gateway/projects/:id/git` | Git actions inside `root`: `stage`, `unstage`, `discard`, `commit`, `pull`, `push`, `branches`, `checkout`, `create_branch`, `log`, `show_commit`, `stash`, `stash_pop`, `stash_list`, `diff_summary` |
| `POST /gateway/projects/:id/terminal` | `{"command":"npm test","cwd":"."}`: run a shell command confined to `root` with stateful `cd` tracking. On timeout or when the request is dropped, everything the command started is killed (on Windows, a child whose parent already exited can survive) |
| `GET /gateway/projects/:id/pty?cols=&rows=&cwd=` | WebSocket: interactive login shell (real PTY) started in `root`. Send `{"type":"input","data"}` / `{"type":"resize","cols","rows"}`; receives binary output and a final `{"type":"exit","code"}`. Browsers pass the admin token as `?admin_token=` |
| `GET /gateway/workspace/sessions` · `PUT`/`DELETE /gateway/workspace/sessions/:id` | eay-workspace chat sessions (full UI state as JSON; body `id` must match the URL) |
| `GET /gateway/workspace/prefs` · `PUT /gateway/workspace/prefs/:key` | eay-workspace user preferences as `{ key: JSON }` (project order, prompt templates, agent characters, custom themes) |
| `GET /gateway/fs/dirs?path=` | Subfolders of `path` (default: home; `~` works) as `{path, parent, home, dirs}`, for picking a project folder from a browser. Hidden folders are left out |
| `PUT /gateway/projects/:id` | Same body as create; the id and creation time stay |
| `DELETE /gateway/projects/:id` | Deletes the project. Its keys, teams, sessions and usage are kept, unlinked |
| `GET /gateway/projects/:id/usage` | `totals` (requests, tokens, cached tokens, estimated cost, errors) and per `models`, `agents` and `teams`, plus [`cortex_comparison`](#cortex-savings). `?days=N` limits the range |
| `PUT /gateway/keys/:id/project` | `{"project":"prj_…"}` links a key, `{"project":null}` unlinks it. Every request with that key then runs in the project. If the project has a folder, whoever holds the key can read and change its files and run commands on the gateway's machine; to limit that, create the key with `"tool_policy": {"mode":"read_only"}` or `{"mode":"none"}` (the policy of an existing key cannot be changed) |
| `PUT /gateway/teams/:id/project` | Same, for a team. Editing the team later keeps the link |

How a request finds its project, in order: the key's project, then `x-eay-project`, then the
session's project. The last two need [admin access](#admin-callers-on-v1). Subagents run in their parent's project. Requests made before a project existed
are not counted toward it.

#### Cortex savings

`cortex_comparison` in the project usage has the same fields for `on` and `off` (runs with and without
Project Cortex), and `savings_pct` with how much less `on` used, in percent (negative when it used more,
null when a side has no data). `has_baseline` is false while there is nothing without Cortex to compare to.

A run is one request to the gateway with every model call it led to, its subagents included. Compare the
`run_*` fields: with Cortex a run makes fewer but larger model calls, so the averages per call can look
like a loss when the run as a whole used less.

| Field | Meaning |
|---|---|
| `measured_runs` | Finished runs behind the `run_*` fields. Runs from before these fields existed are not in them |
| `run_input_tokens` | Average input tokens of a whole run, cached ones included. Also in `savings_pct` |
| `run_uncached_input_tokens` | The same without tokens read from the provider's prompt cache. Also in `savings_pct` |
| `run_cost` | Average estimated cost of a whole run, in USD. Also in `savings_pct` |
| `runs`, `avg_turns`, `avg_file_reads`, `avg_cortex_calls`, `avg_core_tokens` | Finished runs, and averages per run of the main agent. `savings_pct` has `turns` and `file_reads` |
| `requests`, `avg_input_tokens`, `cache_share`, `cost` | Model calls: how many, average input tokens per call, cached share, and total cost. `savings_pct.input_tokens` compares `avg_input_tokens` |

The two sides are different tasks, and maybe different models, so small differences say little.

## Health

| | |
|---|---|
| `GET /health` | `{"service":"eay-gateway","status":"ok","version":"0.1.0"}`; probe this before starting another gateway |
| `GET /gateway/health` | `{"status":"ok","version":"…","admin_auth_required":false,"capabilities":{…}}`. `capabilities` lists shipped admin/IDE surfaces as booleans (`project_files`, `project_search`, `project_git`, `project_terminal`, `project_pty`, `cortex`, `tasks`, `tasks_github_pull` (a `pull` sync never deletes tickets), `workspace_sessions`, `events`, `mcp`, `agents`, `skills`, `telegram`). Older cores omit `capabilities` — treat that as unknown, not “all false”. |

## Providers (API keys)

| | |
|---|---|
| `GET /gateway/providers` | Every API-key provider: `connected`, `enabled`, `has_primary_key`, `primary_key_hint` (last 4 chars, never raw secret), `base_url`, `models`, `custom_models`, `seed_models`, `synced_count`, `models_synced_at`, `extra_keys`, `cooling`, `latency_ms`, `error` |
| `POST /gateway/providers/:id/connect` | `{"api_key":"…","base_url":"…"}`: verifies, saves, syncs models |
| `POST /gateway/providers/:id/disconnect` | Forget the key and its synced models |
| `PATCH /gateway/providers/:id/toggle` | `{"enabled":false}`; keeps the key |
| `POST /gateway/providers/:id/keys` | `{"api_key":"…","label":"…"}`: add another key (verified first) |
| `POST /gateway/providers/:id/keys/:key_id/promote` | Promote an extra key to `#1 Primary` and swap the previous primary key into the fallback list |
| `POST /gateway/providers/:id/key` | Save a key without verifying |
| `POST /gateway/providers/:id/import` | Import a saved login: `commandcode`, `xiaomi-mimo`, `codex`, `kiro` |
| `POST /gateway/providers/:id/models/sync` | Re-fetch the provider's model list now (for OAuth providers, merges models across all enabled accounts) |
| `GET /gateway/providers/:id/models` | `models`, `custom_models`, `seed_models`, `synced_models`, `models_synced_at` |
| `POST /gateway/providers/:id/models` | `{"model":"…"}`: add a custom model |
| `PUT /gateway/providers/:id/models` | `{"models":[…]}`: replace custom models |
| `DELETE /gateway/providers/:id/models` | `{"model":"…"}`, or `DELETE …/models/:model` |

Extra keys are managed with the account endpoints below (toggle, reorder, delete), using the
provider id.

## Accounts (subscriptions)

| | |
|---|---|
| `GET /gateway/accounts` | `accounts` (id, provider, label, email, enabled, plan, `cooling_until`, `last_error`), `providers` (id, alias, name, flow), `models`, `aliases`, `provider_enabled` |
| `GET /gateway/accounts/usage?days=7&tz_offset_min=420&force=true` | Per account: `plan`, `quotas` (name, used, total, `remaining_percentage`, `reset_at` in unix seconds, unlimited), `quota_message`, `today_tokens`, `days` (tokens per local day, oldest first), `cooling_until`. `tz_offset_min` is minutes east of UTC; `force` skips the 2-minute quota cache |
| `POST /gateway/accounts/:provider/start` | Begin a login → `session_id`, `kind` (`redirect`/`device`), `auth_url` or `verification_uri` + `user_code`, `interval` |
| `POST /gateway/accounts/:provider/poll` | `{"session_id":"…"}` → `{"status":"pending"|"done"|"expired"}` (device logins) |
| `POST /gateway/accounts/:provider/complete` | `{"session_id":"…","callback":"<pasted callback URL or code>"}` (browser logins, manual fallback) |
| `POST /gateway/accounts/:provider/test` | `{"account_id":"…"}` → `{"valid":true,"latency_ms":…}` |
| `PATCH /gateway/accounts/:provider/:id/toggle` | `{"enabled":false}`: pause / resume |
| `POST /gateway/accounts/:provider/reorder` | `{"account_ids":["…","…"]}` |
| `DELETE /gateway/accounts/:provider/:id` | Remove one account |

## Routing

| | |
|---|---|
| `GET /gateway/settings` | `settings` + `auto_order` |
| `POST /gateway/settings` | Any of `routing_strategy`, `fallback_order`, `provider_priority`, `auto_models_per_provider`, `cooldown_secs`, `token_saver`, `import_antigravity_usage`, `gemini_oauth_client_id`, `gemini_oauth_client_secret`, `clear_gemini_secret`. Unknown values are **400** |
| `GET /gateway/combos` | `{"combos":{"coding":["cx/gpt-6.2-sol","cc/auto"]}}` |
| `POST /gateway/combos` | `{"name":"coding","targets":[…]}` |
| `PUT /gateway/combos/:name` | `{"targets":[…]}` |
| `DELETE /gateway/combos/:name` | |
| `GET /gateway/models` | Every model of every provider with `enabled` and `custom` flags |

## Usage and analytics

Each upstream attempt is one row, including a failover that failed before the next provider was
tried. A chat is logged when the response has been sent or the client disconnects. Cost is an
estimate from the built-in price table (see [Cost](providers.md#cost)), not a bill. Account quotas
are a different call: `GET /gateway/accounts/usage`.

`GET /gateway/stats` is all-time. It does not take `days`.

| Field | Meaning |
|---|---|
| `requests` | Rows in the log |
| `input_tokens`, `output_tokens` | Sums. Cached tokens are not included |
| `errors` | Rows whose `status` is `error`, or whose `status_code` is 400 or higher |
| `active_keys` | Enabled virtual keys |
| `connected_providers` | Enabled API-key providers that have a key, plus enabled subscription providers |

`GET /gateway/analytics?days=7&tz_offset_min=420` is the chart rollup. Omit `days` for all history.
`tz_offset_min` is minutes east of UTC, the same rule as account quotas. A day with no traffic is
left out of `days`.

Add `app=<name>` to show one app: every list below except `apps` is narrowed to it. An empty `app=`
selects the requests with no known app.

| Field | Meaning |
|---|---|
| `days` | One object per local day that had traffic: `date` (`YYYY-MM-DD`), `requests`, `input`, `output`, `cached`, `cost`, `saved_estimate` (input tokens the [token saver](/configuration#token-saver) left out of successful requests, at four characters a token) |
| `models` | Up to 12 model/provider pairs in that range, busiest first: `model`, `provider`, `tokens` (input + output), `cost` |
| `top_models` | Same shape as `models`, but today only, up to 8 |
| `recent` | The last 20 rows of the whole log, not cut by `days`: `ts` (unix seconds), `model`, `provider`, `input`, `output`, `ok` (`status_code` below 400), `cost` |
| `agents` | Up to 30 speakers in that range, busiest first. A row is the saved agent, or a worker's role when it has no profile. Each has `agent`, `requests`, `tokens`, `cost`, and `models` (up to 8 upstream models: `provider`, `model`, `requests`, `tokens`, `cost`) |
| `teams` | Up to 30 rosters in that range, busiest first: `id` (`tm_…`), `name` (the label now; the id if the roster was deleted), `requests`, `tokens`, `cost`, `agents` (who spent it: `agent`, `requests`, `tokens`, `cost`), `models` (every upstream model that roster used, same shape as an agent's `models`, up to 8) |
| `apps` | Up to 30 apps in that range, busiest first, same shape as `agents` with `app` instead of `agent`. `app` is null for requests with no known app. Always lists every app, also when `app=` is set |

A request with a raw model and no agent is left out of `agents`. If that request was bound to a roster, its tokens still count in that team's total and in the team's `models`. The gap between the team's tokens and the sum of its `agents` is those direct calls. Rows logged before these columns existed stay out of both lists.

### Usage per app

The gateway names the app behind each request from the first of these that is present:

1. the `x-eay-app` header
2. an `x-eay-source` value that only one app sends (`eay-code`, `eay-workspace-git`, `battle`, …)
3. the virtual key's name
4. the `User-Agent` of a known client: `claude-code`, `codex`, `cursor`, `antigravity`

Otherwise the app is null. Subagents keep the app of the request that started them. Task runs, Cortex
summaries and other work started from a management route use that route's headers. Rows logged before
this column existed stay null.

The app is whatever the client says it is, so it is for reporting only. Budgets, rate limits and
provider limits work on [virtual keys](#virtual-keys), never on the app name.

`GET /gateway/usage?limit=100` returns `{ "usage": [ … ] }`, newest first. `limit` defaults to 100.

| Field | Meaning |
|---|---|
| `id` | `usg_…` |
| `ts` | Unix seconds |
| `key_id`, `key_name` | Virtual key, when the request used one |
| `provider`, `model` | The upstream that was tried |
| `app`, `source` | The [app](#usage-per-app) that sent the request, and its `x-eay-source` tag. Null when unknown |
| `agent` | Saved agent, or a worker's role. Null for a raw model call |
| `team` | Roster id (`tm_…`) when the request was bound to one, including a worker the lead started. Null otherwise |
| `input_tokens`, `output_tokens` | |
| `duration_ms` | |
| `status` | `success` when a chat finished, `ok` for a passthrough (images, audio, embeddings), `error` for a failed attempt |
| `status_code` | |
| `error` | Upstream body on failure, otherwise null |
| `streaming` | Whether the response was a stream |
| `saved_chars` | Characters the [token saver](/configuration#token-saver) left out of the request |

Cached tokens and the estimated cost are stored on the row and returned by analytics. This list
does not include them.

`DELETE /gateway/usage` returns `{ "status": "cleared" }` and the stats and charts go back to zero.

`POST /gateway/usage/import` imports [Antigravity's own usage](/configuration#usage-of-antigravity) right
away and answers when it is done: `{ "imported": 12, "skipped": 0, "files": 3, "unreadable": [] }`.
`skipped` counts calls whose numbers were not understood, `files` those new or changed since the last
import, `unreadable` lists files with another format or that could not be read. **400** while the
`import_antigravity_usage` setting is off.

## Skills, Agents, Sessions & Live Activity

If `EAY_GATEWAY_ADMIN_TOKEN` (or `--admin-token`) is set, management routes (`/gateway/keys`, `/gateway/agents`, and the rest; not `/v1` or `/gateway/health`) require `Authorization: Bearer <token>` or `x-admin-token: <token>`.

Before 0.4 these routes were under `/gateway/admin/*` (for example `/gateway/admin/keys`). Those paths still work and behave exactly like `/gateway/*`; use `/gateway/*` in new code.
`EAY_GATEWAY_ADMIN_READ_TOKEN` (or `--admin-read-token`) adds a second token that can only make `GET` requests (stats, activity, lists), for dashboards and monitors; writes with it get `403`.
Without a token, those management routes only work for a request from this machine: the connection comes from a loopback address and the `Host` header is `localhost`, `127.0.0.1` or `[::1]` (blocks DNS-rebinding from web pages). Others get `403`.

### Admin callers on `/v1`

Projects, MCP servers, the `eay-assistant` agent, the skill library and GitHub act on the gateway's machine with its owner's accounts. A `/v1` request may use them only when it could use the management routes too:

- with an admin token set, it sends that token as `x-admin-token` (`Authorization` stays free for a virtual key; the read token is not enough). This also holds on the same machine, where a reverse proxy makes every caller look local;
- without one, it comes from this machine, as above. A read token alone also turns this off, so set the full token too.

Otherwise `x-eay-project`, a session that belongs to a project, and `agent/eay-assistant` answer `403`, and `x-eay-mcp`, an agent's `mcp` list, skill changes and GitHub tools are left out. The exception is a virtual key [linked to a project](#projects): it can always use that project. Plain chat, media and other agents need no admin access.

| | |
|---|---|
| `GET /gateway/skills` | List saved Context/Skill presets |
| `GET /gateway/skills/marketplace` | Browse `skills.sh` leaderboards (`?view=all-time\|trending\|hot\|search&official=true&q=&limit=20&offset=0`) with cached GitHub repo stats |
| `POST /gateway/skills/marketplace/fetch` | `{"source":"owner/repo","skillId":"…"}`: fetch and parse a remote `SKILL.md` ready for install |
| `POST /gateway/skills` | `{"name":"rust","description":"…","prompt":"…"}` |
| `PUT /gateway/skills/:name` | Create or update skill by name |
| `PATCH /gateway/skills/:name/toggle` | Enable / disable a skill |
| `DELETE /gateway/skills/:name` | Delete a skill |
| `GET /gateway/agents` | List saved Agent Personality profiles |
| `POST /gateway/agents` | `{"name":"senior-rust","model":"auto/coding","skills":["rust"],"personality":"…","temperature":0.2,"mcp":["filesystem"],"tool_policy":{"allow":["github/*"],"max_subagents":3}}` (usable via `model: "agent/senior-rust"`). `mcp` is the servers this agent uses for callers with [admin access](#admin-callers-on-v1) |
| `PUT /gateway/agents/:name` | Create or update agent by name |
| `DELETE /gateway/agents/:name` | Delete an agent profile |
| `GET /gateway/teams` | Rosters you assembled: `id` (`tm_…`), `name`, `lead`, `members`. Names may repeat |
| `POST /gateway/teams` | `{"name":"app","lead":"lead","members":["lead","frontend","reviewer"]}`. Every member must already be a saved agent. The lead defaults to the first member. Send `id` to update that team, including a rename; omit `id` to create a new one |
| `DELETE /gateway/teams/:id` | Delete a roster. Sessions that used it are left in place; their next request reports the team as missing |
| `GET /gateway/sessions` | Sessions, newest first: `id` (storage id), `session`, `owner` (`local` or `key:<id>`), message count, `team` (roster id `tm_…`, if one was bound), `updated_at`. `?limit=` (default 100, max 1000) |
| `GET /gateway/sessions/:id` | One session's `messages` and the `subagents` that ran in it. Use the `id` from the list; a bare session name finds the local (no-key) one |
| `PATCH /gateway/sessions/:id` | `{"title":"Fix login bug"}` renames a session (up to 200 characters; empty clears it). The title shows in the list and detail and survives new messages |
| `DELETE /gateway/sessions/:id` | Clear saved conversation history for a session id |
| `GET /gateway/events` | SSE stream of real-time request & subagent activity phases (`queued`, `preparing`, `routing`, `waiting_upstream`, `thinking`, `calling_tool`, `awaiting_approval`, `approved`, `denied`, `generating`, `failover`, `completed`, `failed`, `cancelled`), including structured `meta` (`action`, `file`, `lines`, `added`, `removed`, `command`, `duration_ms`) |
| `GET /gateway/activity` | JSON snapshot of recent `events` and `subagents` |
| `GET /gateway/subagents` | List active and recent background subagent runs |
| `POST /gateway/subagents` | Spawn a background subagent `{"role":"Reviewer","model":"auto","prompt":"…","skills":[…],"mcp":["*"],"parent_id":"sub_…","api_key":"gw-sk-…"}`. `mcp` gives it MCP tools, `parent_id` links it into an agent tree, `api_key` (or header `x-eay-key`) makes it run under that key's budget and limits. At most 8 run at once; the rest wait in `queued` |
| `GET /gateway/subagents/tree` | Runs nested by `parent_id` (`children` arrays). A request that delegates is the root, with its workers underneath |
| `GET /gateway/subagents/:id` | Get subagent status and output. `?wait=60` long-polls up to that many seconds (max 300) until it finishes, so an orchestrator can join on a child |
| `POST /gateway/subagents/:id/cancel` | Stop a queued or running subagent and every run it started (phase becomes `cancelled`) |
| `GET /gateway/approvals` | Tool calls waiting for a person: `id`, `run_id`, `agent`, `tool`, `arguments`, `expires_at` |
| `POST /gateway/approvals/:id` | `{"approve": true}` or `false`. `404` if already answered or expired |
| `DELETE /gateway/subagents/:id` | Cancel it if still running and remove it from history |
| `GET /gateway/mcp` | List registered external MCP servers (`mcp_servers`) and active built-in MCP servers (`builtin_servers` with tools & status) |
| `POST /gateway/mcp` | Save an MCP server (`{"name":"notion","transport":"http","url":"https://mcp.notion.com/mcp","headers":{"Authorization":"Bearer …"}}` or `stdio` with `command`, `args`, `env`) |
| `PATCH /gateway/mcp/:name/toggle` | Enable / disable an MCP server |
| `DELETE /gateway/mcp/:name` | Delete an MCP server |
| `POST /gateway/mcp/:name/tools` | Connect to the MCP server and list its available tools |

Tool names shown to the model are `mcp__<server>__<tool>`; names over 64 characters or with characters outside `[A-Za-z0-9_-]` are shortened to a stable `…_<hash>` form, which the gateway maps back to the real tool.

Remote (`http`) servers keep their `mcp-session-id` between calls and start a new session if the server answers `404`. Image results are passed to the model as images; audio and binary resources become a short note. When a local server fails, the error includes the last lines it wrote to stderr.

### Tool policies

A `tool_policy` on an agent or a virtual key decides which MCP tools the **gateway** runs for it
(`x-eay-mcp`, subagents with `mcp`). Tools that coding clients run themselves (Claude Code, Codex,
Cursor) are not affected; their permission modes stay in the client.

```json
{ "mode": "read_only", "allow": ["github/*", "fs/read_file"], "deny": ["delete_issue"] }
```

| Field | Effect |
|---|---|
| `mode` | `all` (default), `read_only` (only tools the server marks `readOnlyHint`), or `none` |
| `allow` | If set, only matching tools are offered: `server/tool`, `server/*`, or a bare `tool` name |
| `deny` | Matching tools are never offered |
| `approval` | `auto` (default) runs tools at once; `manual` waits for a person to approve every call; `manual_for_writes` waits only for tools the server does not mark read-only |
| `max_subagents` | Lets the model start subagents with the `eay_delegate` tool, up to this many per request. Unset or 0: off |

#### Approval & Interactive Follow-Up Questions (`eay_ask_user`)

A tool call that needs approval stops and emits an `awaiting_approval` event with the approval
`id`. Answer it with `POST /gateway/approvals/:id` (`eay-workspace` shows Approve/Deny buttons).
With no answer in 5 minutes it counts as denied, and the model is told not to retry.

Similarly, in interactive sessions (`x-eay-session-id`, `depth == 0`), the root agent can call the built-in `eay_ask_user` tool to pause execution and ask the user 1–5 structured follow-up questions (single-select, multi-select, or custom text). This emits an `awaiting_answer` SSE event:

- `GET /gateway/questions` lists pending follow-up question prompts (`id`, `run_id`, `agent`, `questions`, `created_at`, `expires_at`).
- `POST /gateway/questions/:id` with `{"answers": {"Question text": "Selected answer"}}` resumes the paused agent turn immediately and emits an `answered` SSE event containing the Q&A summary in `meta.output_preview`.

#### Subagents started by the model

With `max_subagents` set, the model gets an `eay_delegate` tool (`role`, `task`, optional `model` or
`agent`). Calling it starts a subagent, waits for it (up to 10 minutes) and returns its answer as the
tool result.

- **Rosters:** without `x-eay-team`, the tool lists your saved agents (name and description). With
  a roster, it lists only that roster's other members, and a call that names anyone else is rejected.
  With `agent: "tester"` the subagent runs as `agent/tester`, with that agent's model, skills,
  personality and tool policy. A saved agent is offered `delegate` only when its own policy sets
  `max_subagents` (a key can still cap it). It does not inherit the lead's budget. Its own subagents
  are temporary workers, not extra members of the roster.
- **Parallel:** every `eay_delegate` call in one model reply runs at the same time (still at most 8
  subagents active on the gateway), and the results come back in the order the model asked, each
  labelled with the worker's role and agent.
- **The tree:** once a request delegates, that request is the root of
  `GET /gateway/subagents/tree` and its workers are `children`. Cancelling a run stops every
  run under it. If the client disconnects, the workers it was waiting on are stopped too.
- **Team thread:** the lead and every worker it started share one thread through the `eay_say` tool
  (post a note, or omit `message` to read). A worker sees the thread so far when it starts, including
  what its siblings were asked to do. A different request cannot read it. The thread is dropped when
  the lead run finishes.

Subagents:

- run under the same key, so its budget and limits apply;
- get a policy at least as strict as their parent's (strictest mode and approval, intersected
  `allow`, all `deny`), and may lower the subagent budget but never raise it;
- stop at three levels deep;
- appear in `GET /gateway/subagents` with `parent_id` set to the run that started them.

When both the agent and the key have a policy, a tool must pass both. Disallowed tools are left
out of the request, and a call to one anyway is refused. `read_only` relies on the MCP server's own
`readOnlyHint`; a server that does not set it exposes nothing in that mode.

Local (`stdio`) MCP servers are started once and kept running between calls, so stateful servers (browsers, database sessions) keep their state. An idle process exits after 10 minutes; editing, disabling or deleting a server stops it. Calls to one server run one at a time; `tools/call` may take up to 120 s.
| `POST /gateway/mcp/:name/call` | Run one tool directly: `{"tool":"read_file","arguments":{…}}` → `{"ok":true,"output":"…","duration_ms":12}` |
| `POST /gateway/mcp/import` | Add every server from a Claude Desktop / Claude Code / Cursor (`mcpServers`) or VS Code (`servers`) config; returns `imported` and per-server `errors` |

## Coding tools

Connects Claude Code, Codex CLI and Antigravity on the gateway's own machine, like
[`eay-gateway connect`](integrations.md#coding-tools). `capabilities.tool_connect` in
`GET /gateway/health` tells whether a gateway has these routes.

| Method and path | |
|---|---|
| `GET /gateway/integrations/tools` | `{"tools":[{"id":"claude-code","name","config_path","installed","state","base_url","managed","error"}]}` |
| `POST /gateway/integrations/tools/:id/connect` | `{"key":"gw-sk-…","base_url":"http://127.0.0.1:20129"}`, both optional → `{"tool":{…}}`. Without `base_url`, the loopback address of this request is used; a request over another host name has to send it |
| `POST /gateway/integrations/tools/:id/disconnect` | `{"force":false}` → `{"tool":{…}}`. `409` if the tool was not connected this way, or if a value was edited since; `force` restores the old values anyway |

`state` is `connected` (uses this gateway), `not_connected`, `elsewhere` (another address, see `base_url`)
or `unreadable` (see `error`). `managed` means `disconnect` can undo it. A config file that cannot be
parsed gives `400` and is left as it is.

## GitHub integration

Credentials are stored AES-256-GCM encrypted in `gateway.db`. When connected, agents automatically receive 6 built-in `eay_github` tools (`github_list_repos`, `github_list_prs`, `github_list_issues`, `github_list_runs` as read-only; `github_create_issue` and `github_create_pr` guarded by `read_only` / `manual_for_writes` tool policies).

| | |
|---|---|
| `GET /gateway/integrations/github/status` | `{ connected, login, name, avatar_url, auth_method, scopes, client_id_configured }` |
| `POST /gateway/integrations/github/device/start` | Begin GitHub App OAuth Device Flow (defaults to official `EAY Workspace` public Client ID, overridable via `EAY_GITHUB_CLIENT_ID` or body `client_id`) → `{ device_code, user_code, verification_uri, expires_in, interval }` |
| `POST /gateway/integrations/github/device/poll` | `{"device_code":"…"}` → `{"status":"pending"|"slow_down"|"connected", "github":…}` |
| `POST /gateway/integrations/github/import-cli` | Import the active token from local `gh auth token` (loopback admin only) |
| `POST /gateway/integrations/github/connect` | `{"token":"github_pat_…"}` — verify and store a Personal Access Token |
| `DELETE /gateway/integrations/github/disconnect` | Remove stored GitHub credentials |
| `GET /gateway/integrations/github/repos?q=&page=1` | List accessible repositories sorted by `updated` |
| `POST /gateway/integrations/github/clone` | `{"full_name":"owner/repo","destination_parent":"/abs/path","folder_name":"…","create_project":true}` — clones via transient `http.extraheader` (no token written to `.git/config`) and optionally registers the folder as a project |
| `GET /gateway/projects/:id/github` | Auto-detect `git remote origin` (including nested multi-repo workspaces, returning `repos[]`) and return open PRs, open issues, and recent GitHub Actions workflow runs |

## Telegram account

The user's own Telegram account, not a bot: leave groups and channels, delete chats, manage folders.
See [Telegram account](integrations.md#telegram-account). No route returns the API hash, the login or a
message. Errors are `400` with a message for the user.

| | |
|---|---|
| `GET /gateway/integrations/telegram-account` | `{ connected, name, login_step, password_hint, job }`. `login_step` is `code` or `password` while a sign-in waits for it |
| `POST /gateway/integrations/telegram-account/login` | `{"api_id":1234,"api_hash":"…","phone":"+62…"}`: Telegram sends the user a code. `DELETE` cancels the sign-in |
| `POST /gateway/integrations/telegram-account/login/code` | `{"code":"12345"}` |
| `POST /gateway/integrations/telegram-account/login/password` | `{"password":"…"}`, only for accounts with a two-step password |
| `DELETE /gateway/integrations/telegram-account` | Sign out at Telegram and forget the login → `{ connected, warning }` |
| `GET /gateway/integrations/telegram-account/chats` | `{ chats: [{ id, name, kind, last_active, owner, archived, folders }], folders: [{ id, name }] }`. Kept in memory; `?refresh=true` reads it from Telegram again |
| `POST /gateway/integrations/telegram-account/cleanup` | `{"chat_ids":["c123","u456"]}`: leave these groups and channels and delete these private chats, in the background. Follow `job` in the status: `{ running, total, removed, skipped, failed, waiting_until, stopped }`. `DELETE` stops it |
| `POST /gateway/integrations/telegram-account/folders` | `{"name":"Work","add":["c123"],"remove":[]}`, or `id` for an existing folder. A new name makes a folder → the same body as `chats` |
| `DELETE /gateway/integrations/telegram-account/folders/:id` | Delete a folder; its chats stay |

## Telegram bot

What it does is in [Integrations](integrations.md#telegram). The bot token is stored AES-256-GCM encrypted in `gateway.db` and never returned.

| | |
|---|---|
| `GET /gateway/integrations/telegram` | `{ connected, bot_username, linked, linked_name, pairing, notify, error }`. `pairing`: a one-time link is waiting to be used. `error`: why the bot cannot read messages now, or `null` |
| `POST /gateway/integrations/telegram/connect` | `{"token":"123456:ABC…"}` checks and stores the token → the status plus `pair_link`. Replaces the bot and account connected before. `400` when Telegram refuses the token, or when the bot has a webhook |
| `POST /gateway/integrations/telegram/pair` | A new `pair_link`, for example to link another account. The old link stops working; the linked account stays until the new link is used |
| `PATCH /gateway/integrations/telegram` | `{"notify":false}`: report only what was started from Telegram |
| `DELETE /gateway/integrations/telegram` | Forget the bot |

Whoever opens `pair_link` first controls the bot, so treat it like a password.

## Project Tasks & Tickets

Project-scoped task management backed by SQLite with DAG cycle detection, human Review Gate, AI ticket generation, 2-way multi-repo GitHub Issues sync, and `.eay/tasks/` Markdown export. See the [Project Tasks guide](/tasks) for workflow details.

| | |
|---|---|
| `GET /gateway/projects/:id/tasks?frontier=true&status=` | List tasks for a project. `frontier=true` returns only unblocked `ready` tasks whose blockers are all `done`. |
| `POST /gateway/projects/:id/tasks` | Create a single task (`title`, optional `description`, `status`, `priority`, `labels`, `assignee_agent`, `blocked_by`, `acceptance_criteria`) |
| `POST /gateway/projects/:id/tasks/batch` | Atomically create multiple tasks (`{"tasks":[…]}`) with `temp_id` dependency resolution and BFS cycle validation |
| `GET /gateway/projects/:id/tasks/:task_id` | Full task detail including `blockers`, `blocking`, `comments`, and `runs` history |
| `PATCH /gateway/projects/:id/tasks/:task_id` | Update task fields (`title`, `description`, `status`, `priority`, `labels`, `assignee_agent`, `acceptance_criteria`, `github_repo`) |
| `DELETE /gateway/projects/:id/tasks/:task_id` | Delete a task and cascade its dependency links, comments, and run records |
| `POST /gateway/projects/:id/tasks/:task_id/dependencies` | `{"blocker_id":"…"}` — link a blocker with BFS cycle rejection |
| `DELETE /gateway/projects/:id/tasks/:task_id/dependencies/:blocker_id` | Remove a blocker dependency |
| `POST /gateway/projects/:id/tasks/:task_id/comments` | `{"body":"…","author_kind":"human"|"agent","author_name":"…"}` — append a comment |
| `POST /gateway/projects/:id/tasks/:task_id/run` | Launch a dedicated ticket execution subagent run (moves task to `in_progress`, transitions to `in_review` on completion) |
| `POST /gateway/projects/:id/tasks/:task_id/approve` | Approve an `in_review` task → `done`; supports optional `commit` and `commit_message`. With the project's Auto-run setting on, starts the next `ready` tasks that have an assignee (`auto_dispatched`) |
| `POST /gateway/projects/:id/tasks/:task_id/request-changes` | `{"feedback":"…","rerun":true}` — record review feedback and return task to `in_progress` |
| `POST /gateway/projects/:id/tasks/generate` | `{"prompt":"…","skill":"to-tickets","model":"auto"}` — generate structured draft tickets with dependency links |
| `POST /gateway/projects/:id/tasks/sync-github` | Optional `{"direction":"both","repo":"owner/repo","target_repo":"subfolder"}`. `both` (default) pushes unlinked tickets, pulls new issues, closes tickets whose issue is closed and deletes tickets whose issue was deleted (`404`/`410`). `pull` only reads from GitHub and never deletes a ticket |
| `POST /gateway/projects/:id/tasks/export-footprint` | Export deterministic `<KEY>-<slug>.md` files to `<project.root>/.eay/tasks/` and prune stale files |

## Skill Tools for Agents (`eay_skills`)

Runs the gateway serves can manage the skill library themselves:

| Tool | |
|---|---|
| `search_skills` | Installed skills that match `query`, plus installable ones from skills.sh (`installed_only`, `limit`) |
| `read_skill` | Full instructions of an enabled skill |
| `preview_skill` | Contents of a repository's skill (`source`, `skill_id`) without installing it |
| `create_skill` | `name`, `description`, `prompt`. Refused when the name is taken |
| `update_skill` | New `description` / `prompt`, or `from_source: true` to download the latest version from its repository (replaces local edits) |
| `install_skill` | `source` (`owner/repo`) and `skill_id`. Installing again from the same repository updates it; a same-named skill from elsewhere needs `overwrite: true` |

- **Who gets them:** `eay-assistant` always. Other runs get them when the message mentions skills, the caller has [admin access](#admin-callers-on-v1) and it runs as a saved agent, in a project or in a session. Runs that only see the skill catalog keep `read_skill` alone.
- **Approval:** a skill is lasting instructions for every agent, so `create_skill`, `update_skill` and `install_skill` wait for a person (`/gateway/approvals`) unless the agent or key sets `tool_policy.approval`, or the request sends `x-eay-approval`; `auto` runs them at once. The assistant follows its own approval setting, and its `read_only` mode has no write tools.
- **Turning them off:** `"tool_policy": {"deny": ["eay_skills/*"]}`, or `"mode": "read_only"` to keep search and read.
- Only `SKILL.md` is stored. Scripts and reference files next to it are not downloaded.

## Local Skills Discovery & Workspace Persistence

| | |
|---|---|
| `GET /gateway/skills/local/scan` | Scan local agent skill directories (`~/.agents/skills`, `~/.claude/skills`, `~/.cursor/skills`, `~/.codex/skills`, `~/.gemini/antigravity/skills`, `~/.config/opencode/skills`, `~/.windsurf/skills`) with symlink + name deduplication |
| `POST /gateway/skills/local/import` | Import selected local `SKILL.md` entries into `gateway.db` |
| `GET /gateway/battles?limit=` | Saved `eay-battle` matches, newest first. `limit` defaults to 50, max 500. Each row is `{ id, mode, category, data, created_at }` |
| `POST /gateway/battles` | `{"id":"btl_…","mode":"blind","category":"coding","data":{…}}`. `id` is optional; omit it to mint `btl_…`. `data` is the match JSON the arena stores |
| `DELETE /gateway/battles/:id` | `{ "status": "deleted" }` or `"not_found"` |
| `GET /gateway/elo` | `{ "ratings": [{ "fighter", "rating", "wins", "losses", "ties", "matches", "updated_at" }] }`, highest rating first. New fighters start at 1200 |
| `POST /gateway/elo/match` | `{"fighter_a":"…","fighter_b":"…","outcome":"a"|"b"|"tie"|"both_bad"}`. Pairwise only; fighters must be distinct. `both_bad` records a loss for both and leaves ratings unchanged |
| `DELETE /gateway/elo` | Clears every rating |
| `GET /gateway/benchmarks?limit=` | Saved benchmark snapshots, newest first. `limit` defaults to 50, max 200 |
| `POST /gateway/benchmarks` | `{"id":"…","suite_id":"…","name":"…","data":{…}}` |
| `DELETE /gateway/benchmarks/:id` | `{ "status": "deleted" }` or `"not_found"` |
| `GET /gateway/workspace/sessions` | List persistent `eay-workspace` UI chat sessions stored in SQLite |
| `PUT /gateway/workspace/sessions/:id` | Upsert full workspace chat session state |
| `DELETE /gateway/workspace/sessions/:id` | Delete a stored workspace chat session |
| `GET /gateway/workspace/prefs` | Read shared workspace UI preferences |

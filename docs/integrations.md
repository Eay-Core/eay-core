# Integrations

**`eay-core`** (running as the local `eay-gateway` daemon) is a local HTTP server. Anything that can call the OpenAI or Anthropic API can use it:
change the base URL, keep your code. The runtime picks a connected account, fails over when one is
rate-limited, and tracks usage.

| | Base URL | Protocol |
|---|---|---|
| OpenAI SDKs and most tools | `http://127.0.0.1:20129/v1` | `/v1/chat/completions`, `/v1/responses`, `/v1/embeddings`, images, audio |
| Anthropic SDKs, Claude Code | `http://127.0.0.1:20129` | `/v1/messages` |

**API key:** any value works on your own machine. To give an app its own budget and limits, create
a [virtual key](api.md#virtual-keys) (`gw-sk-…`) and use that.

**Model:** `auto` picks the best connected provider. Use `<alias>/auto`, a specific
[model id](routing.md#model-ids) like `cc/claude-sonnet-5-5`, a combo `auto/<name>`, or an agent
`agent/<name>`. `GET /v1/models` lists what is available right now.

## Coding tools

Claude Code, Codex CLI and Antigravity are connected with one command, on macOS, Windows and Linux:

```sh
eay-gateway connect                 # list the tools and their state
eay-gateway connect claude-code
eay-gateway connect codex --key gw-sk-…
eay-gateway connect antigravity
eay-gateway disconnect claude-code  # put the previous settings back
```

- Only the settings listed below are changed; the rest of the file stays, including comments in TOML.
- The previous values are kept next to the config file (`settings.eay-backup.json`,
  `config.eay-backup.json`) until you disconnect.
- Without `--key` the gateway sees an anonymous local caller. Connecting again without it keeps the key
  you gave before.
- If you edited one of the settings after connecting, `disconnect` stops and names it. `--force`
  restores the old value anyway.
- `--url` sets another address than `http://127.0.0.1:20129`.
- `CLAUDE_CONFIG_DIR` and `CODEX_HOME` are respected, if they are set where the command (or the gateway,
  for the [routes](api.md#coding-tools)) runs.

### Claude Code

`connect` sets these in the `env` block of `~/.claude/settings.json`. To do it for one shell only:

```sh
export ANTHROPIC_BASE_URL=http://127.0.0.1:20129
export ANTHROPIC_AUTH_TOKEN=gw-sk-…   # or any value locally
claude
```

Claude Code sends Claude model names. If a Claude subscription or Anthropic key is connected, they
go there; otherwise they are answered by `auto`, so Claude Code keeps working with other providers.

Claude Code's permission modes (plan, accept edits, bypass) run in Claude Code itself and work
unchanged. "Think" / "think hard" / "ultrathink" are forwarded as the matching reasoning effort to
whichever provider answers.

Auto mode needs Claude to check each action on its side. That works for requests the gateway
[passes through](api.md#claude-pass-through) to Claude. For translated requests, such as those answered by
another provider or changed by a skill, session or tool policy, Claude Code makes its own check requests, and
[from 16 February 2027](https://code.claude.com/docs/en/auto-mode-classifier-billing) it asks you or denies the
action instead. To see which applies, run `/status` in an auto mode session: **Auto mode server** should still
say `Enabled` after Claude ran a command.

### Codex CLI

`connect` writes this to `~/.codex/config.toml`, with your key as `experimental_bearer_token` if you
give one. A `model` that is already a gateway id, such as `cc/claude-sonnet-5-5`, stays. By hand, the key
can also come from a variable:

```toml
model = "auto"
model_provider = "eay"

[model_providers.eay]
name = "eay-gateway"
base_url = "http://127.0.0.1:20129/v1"
wire_api = "responses"
env_key = "EAY_GATEWAY_KEY"   # export EAY_GATEWAY_KEY=gw-sk-… (any value locally)
```

### Antigravity

`connect` turns on Antigravity's own gateway mode in `~/.gemini/config/config.json`; no certificate or
change to the hosts file is needed:

```json
{ "gateway": { "enabled": true, "url": "http://127.0.0.1:20129", "wireProtocol": "openai", "apiKey": "any value locally" } }
```

- Antigravity then lists the gateway's models instead of its own, and its requests count as usage of the
  app `antigravity`. Its Google login is not used in this mode; `disconnect` brings it back.
- To spread its work over several Google accounts, log each of them in at the gateway as provider
  `antigravity` and pick an `ag/…` model. When one runs out of quota, the next one answers.
- Checked with the Antigravity CLI 1.6.4 (`agy`), in the terminal and with the panel that Antigravity IDE
  2.10.0 shows (the IDE runs `~/.gemini/bin/agy`). Google names 1.2.15 as the first CLI version with this
  mode. The separate Antigravity app needs 2.15.0 and was not tried.
- Google meant this mode for company gateways. Sharing work between personal accounts may break its terms.

### Cursor

Settings → Models → OpenAI API key: turn on **Override OpenAI Base URL**, set it to
`http://127.0.0.1:20129/v1`, enter any key, and add `auto` (or another model id) as a custom
model.

### Cline, Roo Code, Continue, Zed, Open WebUI

Choose the **OpenAI Compatible** provider and set:

- Base URL: `http://127.0.0.1:20129/v1`
- API key: `gw-sk-…` (or any value locally)
- Model: `auto`

## Code

### Python

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:20129/v1", api_key="gw-sk-…")
reply = client.chat.completions.create(model="auto", messages=[{"role": "user", "content": "Hello"}])
print(reply.choices[0].message.content)
```

```python
from anthropic import Anthropic

client = Anthropic(base_url="http://127.0.0.1:20129", api_key="gw-sk-…")
msg = client.messages.create(model="auto", max_tokens=1024, messages=[{"role": "user", "content": "Hello"}])
print(msg.content[0].text)
```

### TypeScript / Node

```ts
import OpenAI from "openai";

const client = new OpenAI({ baseURL: "http://127.0.0.1:20129/v1", apiKey: "gw-sk-…" });
const stream = await client.chat.completions.create({
  model: "auto",
  messages: [{ role: "user", content: "Hello" }],
  stream: true,
});
for await (const chunk of stream) process.stdout.write(chunk.choices[0]?.delta?.content ?? "");
```

Vercel AI SDK:

```ts
import { createOpenAI } from "@ai-sdk/openai";
import { generateText } from "ai";

const eay = createOpenAI({ baseURL: "http://127.0.0.1:20129/v1", apiKey: "gw-sk-…" });
const { text } = await generateText({ model: eay.chat("auto"), prompt: "Hello" });
```

### LangChain

```python
from langchain_openai import ChatOpenAI

llm = ChatOpenAI(base_url="http://127.0.0.1:20129/v1", api_key="gw-sk-…", model="auto")
```

### Go

```go
client := openai.NewClient(
    option.WithBaseURL("http://127.0.0.1:20129/v1/"),
    option.WithAPIKey("gw-sk-…"),
)
```

### curl

```sh
curl http://127.0.0.1:20129/v1/chat/completions \
  -H 'content-type: application/json' -H 'authorization: Bearer gw-sk-…' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Hello"}]}'
```

## Gateway features over plain HTTP

Add these headers to any request; SDKs let you set default headers on the client.

| Header | Effect |
|---|---|
| `x-eay-session-id: <id>` | The gateway remembers the conversation; send only new messages |
| `x-eay-skills: rust,reviewer` | Adds saved [skills](api.md) to the system prompt |
| `x-eay-mcp: *` (or server names) | Gives the model your MCP tools and runs them for it. Needs [admin access](api.md#admin-callers-on-v1) |
| `x-eay-redact: true` | Strips API keys and tokens from messages and tool results before they leave |
| `x-eay-max-context-chars: 200000` | Drops the oldest messages beyond this size |
| `x-eay-app: my-app` | Shows your app by name in [usage per app](api.md#usage-per-app) |
| `x-eay-run-id: <id>` | Follow this request live on `GET /gateway/events` |

```python
client = OpenAI(
    base_url="http://127.0.0.1:20129/v1",
    api_key="gw-sk-…",
    default_headers={"x-eay-session-id": "support-chat-42", "x-eay-mcp": "filesystem"},
)
```

## Shipping the gateway with your app

Your users never install eay-gateway themselves; your app brings it.

| Your app | How it gets the gateway |
|---|---|
| Desktop or CLI app | Bundle the binary for each OS you ship (below) |
| Self-hosted web app (users install it on their own server) | Add the `ghcr.io/eay-core/eay-core` service to your `docker-compose.yml`, or have your installer download the static Linux binary |
| Hosted web app, mobile app, browser extension | Run one gateway on your server; your app calls your server |

Pin a version (for example `v0.3.1`) and check downloads against the release's `SHA256SUMS.txt`.
Each machine runs one gateway per data folder, so two of your apps on the same machine share it,
and the user signs in once. Give each app its own [virtual key](api.md#virtual-keys) to keep their
budgets and usage apart.

On a hosted server that serves other people, connect API keys, not personal subscription
accounts.

## Desktop apps

Ship the gateway binary with your app and talk to it over HTTP from native code. Several apps can
share one gateway; follow [Sharing one gateway between apps](configuration.md#sharing-one-gateway-between-apps):

1. `GET http://127.0.0.1:20129/health`. If it answers with `"service":"eay-gateway"`, use it.
2. Otherwise start the bundled binary with `--idle-exit 30` and don't stop it when your app quits.

Call management routes (`/gateway/accounts`, `/gateway/agents`, and the rest) from your app's native side (Rust, Swift, C#, Node main
process), not from a webview: requests without a browser `Origin` are not subject to the gateway's
browser rules. OpenNotchi works this way.

## Telegram

Chat with your agents and answer their approvals from your phone. The easiest way to set it up is
EAY Workspace: Gateway & Routing → Telegram Bot. Over the API:

1. In Telegram, send `/newbot` to [@BotFather](https://t.me/BotFather) and copy the token.
2. `POST /gateway/integrations/telegram/connect` with `{"token":"…"}`.
3. Open the `pair_link` from the answer and press **Start**. The link works once. After that, only your account can use the bot; messages and button presses from others are ignored, and so are groups.

| In the chat | |
|---|---|
| any text | Goes to the agent; `eay-assistant` until you choose another one. While an agent asks something, the text is the answer |
| `/projects`, `/agents` | Choose the project to work in and who answers. Both start a new conversation |
| `/new`, `/stop` | Start a new conversation; stop the running answer |

- In these chats every tool call that changes something waits for **Approve** or **Deny**, also when the agent itself never asks. An approval expires after 5 minutes.
- With `notify` on (the default) you also get approvals from other clients, and a message when a ticket's run finishes or fails. A finished ticket has **Approve & merge** and **Request changes** buttons.
- The gateway fetches messages itself, so it needs no public address, but it must be running. Telegram keeps messages for up to 24 hours; the bot answers them when the gateway is back. `--idle-exit` does not stop a gateway that has a bot.
- Telegram can read bot chats: they are not end-to-end encrypted. That includes the tool arguments in approvals.
- Use a bot of its own for each gateway. Two programs cannot read the same bot's messages.
- `EAY_TELEGRAM_API_BASE` points the bot at a self-hosted [Bot API server](https://github.com/tdlib/telegram-bot-api).

## Web apps

A page in the browser can call the gateway directly if its origin is allowed:

- `http://localhost:<port>` is always allowed (local development).
- Anything else needs `--console-origin https://your.app` when you start the gateway.
- Other sites get `403`, so a page you happen to visit cannot use your gateway.

[EAY Workspace](https://github.com/nannndev/eay-workspace) is the official desktop & web client
that manages providers, keys, MCP servers, projects, and agents through the admin API.

## Projects

When your app has separate workspaces (repos, customers, tenants), create one project for each
and either give each its own key linked to the project, or send `x-eay-project` with requests:

```sh
curl -X POST http://127.0.0.1:20129/gateway/projects -H 'content-type: application/json' \
  -d '{"name":"shop","instructions":"This is a Rust web shop. Prefer small changes.","metadata":{"repo":"/code/shop"}}'
# → {"project":{"id":"prj_…"}}

curl http://127.0.0.1:20129/v1/chat/completions -H 'content-type: application/json' \
  -H 'x-eay-project: prj_…' -H 'x-eay-session-id: chat-1' \
  -d '{"model":"agent/lead","messages":[{"role":"user","content":"Add a cart page"}]}'
```

Every agent in that request, and every subagent it starts, gets the project's instructions, and
`GET /gateway/projects/prj_…/usage` shows what the project spent. See [Projects](api.md#projects).

`x-eay-project` and `x-eay-mcp` work from the gateway's own machine. If an admin token is set, also
send it as `x-admin-token`; from other machines, prefer a key linked to the project. See
[Admin callers](api.md#admin-callers-on-v1).

## Agents and orchestration

Permission modes in coding tools (Claude Code's plan mode, Codex's approval modes, Cursor's
Ask/Agent) are handled by those tools and need nothing from the gateway. When the **gateway** runs
tools for you (`x-eay-mcp`, subagents), limit them with a [tool policy](api.md#tool-policies) on
the agent or key, for example a read-only reviewer:

```sh
curl -X POST http://127.0.0.1:20129/gateway/agents -H 'content-type: application/json' -d '{
  "name": "reviewer", "model": "auto", "personality": "Review code, never change it.",
  "tool_policy": { "mode": "read_only" }
}'
```

Let a model split work by itself: give its agent a subagent budget, and it gets an
`eay_delegate` tool. Save a few specialist agents and the lead can hand work to them, several at
once:

```sh
curl -X POST http://127.0.0.1:20129/gateway/agents -H 'content-type: application/json' \
  -d '{"name":"reviewer","model":"auto","description":"Reviews code for bugs","tool_policy":{"mode":"read_only"}}'
curl -X POST http://127.0.0.1:20129/gateway/agents -H 'content-type: application/json' \
  -d '{"name":"tester","model":"auto","description":"Writes unit tests"}'
```

EAY Workspace's Activity / Agent Tree view shows the run as a tree: the lead on top, then who it handed work to,
with live status and each result. Cancelling the lead stops its workers. A specialist delegates
further only if you set `max_subagents` on that agent too. Those extra workers are not members of
a roster. Workers in that run can post and read a shared thread (`eay_say`); a different request
cannot see it.

To choose the agents yourself, save a roster and send its id with the session. The name is a label:
renaming the team keeps the id, and the same id can back two sessions. Each session has its own
messages. Forgetting a session does not delete the roster.

```sh
curl -X POST http://127.0.0.1:20129/gateway/teams -H 'content-type: application/json' \
  -d '{"name":"app","lead":"reviewer","members":["reviewer","tester"]}'
# the response id looks like tm_ab12cd34ef56 — send that, not the label
curl http://127.0.0.1:20129/v1/chat/completions -H 'content-type: application/json' \
  -H 'x-eay-team: tm_ab12cd34ef56' -H 'x-eay-session-id: project-1' \
  -d '{"model":"agent/reviewer","messages":[{"role":"user","content":"Build the project"}]}'
```

Give a specialist its tools with
`mcp` (used for callers with [admin access](api.md#admin-callers-on-v1)):

```sh
curl -X POST http://127.0.0.1:20129/gateway/agents -H 'content-type: application/json' \
  -d '{"name":"tester","model":"auto","description":"Writes unit tests","mcp":["filesystem"]}'
```

Add approval so a team cannot change anything without you:

```sh
curl -X POST http://127.0.0.1:20129/gateway/agents -H 'content-type: application/json' -d '{
  "name": "lead", "model": "auto",
  "tool_policy": { "max_subagents": 3, "approval": "manual_for_writes" }
}'
```

Pending approvals show up at `GET /gateway/approvals` and in EAY Workspace's Activity view.

The admin API runs background agents for you:

```sh
# start a child agent with MCP tools, under a key's budget
curl -X POST http://127.0.0.1:20129/gateway/subagents -H 'content-type: application/json' -d '{
  "role": "Reviewer", "model": "auto", "prompt": "Review src/lib.rs",
  "mcp": ["filesystem"], "api_key": "gw-sk-…", "parent_id": "my-run-1"
}'

# wait up to 2 minutes for it to finish
curl 'http://127.0.0.1:20129/gateway/subagents/sub_…?wait=120'
```

See [HTTP API](api.md) for cancel, limits and the live event stream.

## Rust, in-process

Use `eay-gateway-core` directly, without HTTP. See
[Embedding the core in Rust](architecture.md#embedding-the-core-in-rust).

## Telegram account

Connect your own Telegram account to clean it up: leave groups and channels, delete old private chats
and sort the rest into folders. In EAY Workspace this is **Gateway → Telegram Chats**; the
[routes](api.md#telegram-account) do the same.

1. Sign in at [my.telegram.org/apps](https://my.telegram.org/apps) and create an app. Any name works.
2. Enter its API ID and API hash and your phone number, then the code Telegram sends you, and your
   two-step password if you have one.

What to know:

- **The login gives full access to your account**, like any Telegram app you sign in to. It is stored
  encrypted in the data folder. End it with **Sign out**, or in Telegram under Settings → Devices, where it
  is called "EAY Workspace".
- **Removing cannot be undone.** Private chats are deleted on your side only; the other person keeps
  theirs. Groups and channels you own are never left. Saved Messages and Telegram's own notices are not
  in the list.
- **It takes time on purpose**: one chat every 1.5 seconds. When Telegram asks for a longer pause the
  clean-up waits up to 15 minutes, and stops if Telegram wants more. It also stops when the gateway does;
  chats already removed stay removed.
- **Folders** show the chats that were added by name, not those a folder includes by a rule such as "all
  groups". Telegram allows 100 chats in a folder, 200 with Premium.

### With an agent

Mention Telegram in a chat, for example "find the slot groups in my Telegram and leave them". The agent
gets the `eay_telegram` tools: `telegram_list_chats`, `telegram_remove_chats`, `telegram_cleanup_status`,
`telegram_edit_folder` and `telegram_delete_folder`.

It sees names, types, dates and folders, so these go to the model you use. It never sees messages and
cannot send any. Every change waits for your approval and shows the real chat names, also when the
agent's approval mode is `auto`.

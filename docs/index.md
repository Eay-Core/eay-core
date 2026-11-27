---
layout: home

hero:
  name: "eay-core"
  text: "Every AI, Yours. One Core for Every AI Tool."
  tagline: "Own your AI stack. Point eay-workspace, Claude Code, Cursor, Codex, or any OpenAI/Anthropic client to one local Rust runtime with auto-failover across 19 subscriptions and 70+ providers."
  image:
    src: /logo.svg
    alt: eay-core logo
  actions:
    - theme: brand
      text: Quick Start →
      link: /getting-started
    - theme: alt
      text: Brand & Ecosystem
      link: /brand
    - theme: alt
      text: GitHub Repo
      link: https://github.com/Eay-Core/eay-core

features:
  - icon: ⇄
    title: Intelligent Auto-Routing
    details: Automatically routes requests with priority, round-robin, or fill-first. Rate-limited or exhausted accounts enter quarantine cooldown while healthy accounts take over seamlessly.
  - icon: ⌘
    title: 19 Subscriptions + 70+ Providers
    details: Mix subscription logins (Claude, ChatGPT/Codex, Copilot, Gemini, Antigravity, Kimi, Cline, Kiro...) with API keys, web search, and media providers under custom combos like auto/coding.
  - icon: ◈
    title: Real-Time Quotas & Cost Tracking
    details: Per-account quota windows and plans on /gateway/accounts/usage. All-time totals, daily charts, per-project breakdowns, and estimated USD cost on /gateway/stats and /gateway/analytics.
  - icon: ⚡
    title: Multi-Protocol, Search & Multimodal
    details: Speaks /v1/chat/completions, /v1/messages (Anthropic native), /v1/responses, /v1/embeddings, images, audio, and /v1/search. Translates images, PDFs, video, and thinking effort across every upstream.
  - icon: ⛨
    title: Budgets, Guardrails & Encryption
    details: AES-256-GCM encrypted credentials at rest, virtual keys with token/USD budgets, secret redaction, context compaction, and --admin-token protection.
  - icon: ◫
    title: Agentic Tasks, Skills & Workspaces
    details: Built-in DAG Project Tasks with Review Gate, AI ticket generation, 2-way multi-repo GitHub Issues sync, 8 pre-installed engineering skills, multi-repo Git/terminal tools, and live SSE activity trees.
---

<div class="custom-section">

## Quick Connect in Seconds

Point any client, SDK, or coding assistant to `http://127.0.0.1:20129/v1` and use model `auto`.

::: code-group

```sh [cURL]
# 1. Connect a provider
curl -X POST http://127.0.0.1:20129/gateway/providers/deepseek/connect \
  -H 'content-type: application/json' \
  -d '{"api_key":"sk-..."}'

# 2. Chat with auto-routing
curl http://127.0.0.1:20129/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{
    "model": "auto",
    "messages": [{"role": "user", "content": "Explain Rust ownership"}]
  }'
```

```json [Cursor / VS Code (.cursorrules)]
{
  "openai_base_url": "http://127.0.0.1:20129/v1",
  "openai_api_key": "gw-sk-local",
  "model": "auto/coding"
}
```

```sh [Claude Code CLI]
export ANTHROPIC_BASE_URL="http://127.0.0.1:20129"
export ANTHROPIC_API_KEY="gw-sk-local"
claude
```

```python [Python (OpenAI SDK)]
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:20129/v1",
    api_key="gw-sk-local"
)

response = client.chat.completions.create(
    model="auto",
    messages=[{"role": "user", "content": "Hello eay-core!"}]
)
print(response.choices[0].message.content)
```

:::

</div>

<div class="custom-section">

## Comprehensive Provider Support

Mix and rotate dozens of accounts across both subscription logins and pay-per-token API providers.

<div class="provider-chips">
  <span class="provider-chip highlight">◆ Claude Pro / Max</span>
  <span class="provider-chip highlight">◆ ChatGPT Plus / Pro</span>
  <span class="provider-chip highlight">◆ GitHub Copilot</span>
  <span class="provider-chip highlight">◆ Gemini CLI &amp; Antigravity</span>
  <span class="provider-chip highlight">◆ Kimi / Moonshot</span>
  <span class="provider-chip highlight">◆ Cline, Kiro &amp; Zed</span>
  <span class="provider-chip">OpenAI</span>
  <span class="provider-chip">Anthropic</span>
  <span class="provider-chip">DeepSeek</span>
  <span class="provider-chip">OpenRouter</span>
  <span class="provider-chip">Groq</span>
  <span class="provider-chip">Mistral</span>
  <span class="provider-chip">NVIDIA NIM</span>
  <span class="provider-chip">AWS Bedrock</span>
  <span class="provider-chip">Together AI</span>
  <span class="provider-chip">Azure OpenAI</span>
  <span class="provider-chip">Cloudflare Workers AI</span>
  <span class="provider-chip">+ 55 more</span>
</div>

</div>

<div class="custom-section">

## How Request Routing Works

Requests arrive from your tools in standard OpenAI `/v1`, Anthropic `/v1/messages`, or Responses `/v1/responses` format. `eay-core` resolves model intent, checks live quota & cooldown state, and routes to the healthiest backend.

```
Client (eay-workspace, Claude Code, Cursor, SDKs)
                       │
                       ▼
┌──────────────────────────────────────────────┐
│         eay-core (127.0.0.1:20129)           │
│                                              │
│  1. Format Translation (OpenAI/Anthropic/...)│
│  2. Strategy (Priority / Round-Robin / Fill) │
│  3. Cooldown, Live Quota & Tool Loop Engine  │
└──────────────────────┬───────────────────────┘
                       │
         ┌─────────────┼─────────────┐
         ▼             ▼             ▼
  [Claude Login]  [DeepSeek API] [OpenAI Key 2]
    (Cooldown)     (Successful)     (Standby)
```

</div>

<div class="custom-section">

## The `eay-*` Ecosystem

`eay-core` is the foundational runtime powering the **EAY** product family (**Every AI, Yours**).

<div class="roadmap-grid">
  <div class="roadmap-card">
    <span class="tag tag-ready">Core Runtime</span>
    <h3>eay-core</h3>
    <p>Single Rust binary and embeddable library with AES-256-GCM store, multi-protocol inference, multimodal routing, web search, and project workspace APIs.</p>
  </div>

  <div class="roadmap-card">
    <span class="tag tag-ready">Flagship App</span>
    <h3>eay-workspace</h3>
    <p>Full-featured vibe coding, research, and writing workspace with live preview canvas, file explorer, Git integration, and interactive follow-up cards.</p>
  </div>

  <div class="roadmap-card">
    <span class="tag tag-ready">Multi-Agent</span>
    <h3>Agents, Skills &amp; Orchestration</h3>
    <p>Agent profiles (agent/&lt;name&gt;), progressive on-demand SKILL.md catalog, parallel subagent delegation, interactive eay_ask_user prompts, and real-time SSE activity.</p>
  </div>

  <div class="roadmap-card">
    <span class="tag tag-ready">Local &amp; Cloud</span>
    <h3>Local + Cloud Unified</h3>
    <p>Ollama and any OpenAI-compatible local server (vLLM, llama.cpp, LM Studio) sit in the same routing tables and fallback combos as cloud subscriptions.</p>
  </div>
</div>

</div>

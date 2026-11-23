# Providers

Model ids are `<alias>/<model>`. The **alias** column below is what goes before the `/`.
Providers not supported yet, and why, are on the [roadmap](roadmap.md).

## Subscription providers (OAuth)

Connect with `POST /gateway/accounts/<id>/start` (see [Getting started](getting-started.md#log-in-with-a-subscription)).

| Provider | Id | Alias | Login | Live quota |
|---|---|---|---|---|
| Claude (Pro / Max) | `claude` | `cc` | Browser | 5-hour and weekly windows |
| ChatGPT / Codex (Plus / Pro) | `codex` | `cx` | Browser, or import from Codex CLI | Session and weekly windows |
| GitHub Copilot | `copilot` | `gh` | Device code | Chat, completions, premium requests |
| Gemini CLI (Google) | `gemini-cli` | `gc` | Browser, with your own Google OAuth client | Per model |
| Kimi Code | `kimi` | `km` | Device code | Weekly and rate limit |
| Muse Code (Meta) | `muse` | `mu` | Device code | – |
| Nous Research | `nous` | `ns` | Device code | – |
| Kilo Code | `kilocode` | `kc` | Device code | – |
| Cline | `cline` | `cl` | Browser | 5-hour, weekly, monthly |
| MiniMax Code (China) ⚠ | `minimax-code` | `mmc` | Device code | – |
| MiniMax Code (Global) ⚠ | `minimax-code-global` | `mmcg` | Device code | – |
| Antigravity ⚠ | `antigravity` | `ag` | Browser | Gemini and Claude & GPT windows |
| Grok CLI ⚠ | `grok-cli` | `gcli` | Device code | Monthly and weekly credits |
| CodeBuddy China ⚠ | `codebuddy-cn` | `cbcn` | Browser (polled, no code to type) | – |
| CodeBuddy ⚠ | `codebuddy-intl` | `cbi` | Browser (polled, no code to type) | – |
| Z.ai GLM Coding Plan | `glm-coding` | `zc` | Browser (polled); mints a `zcode-api-key` on your account | – |
| Trae SOLO ⚠ | `trae` | `trae` | Browser | – |
| Zed ⚠ | `zed` | `zed` | Browser (zed.dev sign-in, token encrypted to a local keypair) | – |
| Kiro ⚠ | `kiro` | `kr` | AWS Builder ID device code, or import from Kiro IDE | Per resource |

⚠ Experimental: these impersonate the official client. See the README.

**Cline Pass** models need no separate login: they are served by the `cline` account as `cl/cline-pass/<model>`.

**Zed** fronts Claude, GPT, Gemini and Grok through cloud.zed.dev. The login callback lands on
local port 54548. The upstream is picked from the model name (`claude-*`, `gemini-*`, `grok-*`,
anything else as OpenAI). Accounts on a blocked trial can list models but not chat.

**Trae SOLO** runs each request as a fresh remote agent session. Text only: the conversation
is flattened into one prompt and tool calls are not forwarded. `trae/auto` lets Trae pick the
model, and `trae/work` uses its fast mode. The login callback lands on local port 54549.

**GLM Coding Plan** has no refresh token. The minted plan key is long-lived; if it stops working, log in again.

**Gemini CLI** needs your own Google OAuth client (Desktop type). Save it once with
`POST /gateway/settings` `{"gemini_oauth_client_id":"…","gemini_oauth_client_secret":"…"}`.

**Imports** read a login the official tool already saved, including its refresh token:

| Provider | Endpoint | Reads |
|---|---|---|
| Codex | `POST /gateway/providers/codex/import` | `~/.codex/auth.json` (or `$CODEX_HOME`) |
| Kiro | `POST /gateway/providers/kiro/import` | `~/.aws/sso/cache/` and the Kiro profile |

## API-key providers

Connect with `POST /gateway/providers/<id>/connect` `{"api_key":"…","base_url":"…"}`.
Add more keys with `POST /gateway/providers/<id>/keys` `{"api_key":"…"}`.

| Provider | Id | Alias | Notes |
|---|---|---|---|
| OpenAI | `openai` | `oa` | |
| Anthropic | `anthropic` | `an` | Native Messages API |
| DeepSeek | `deepseek` | `ds` | |
| Google Gemini | `gemini` | `gm` | OpenAI-compatible endpoint |
| OpenRouter | `openrouter` | `or` | |
| Groq | `groq` | `gq` | |
| Mistral AI | `mistral` | `ms` | |
| Together AI | `together` | `tg` | |
| xAI (Grok) | `xai` | `xa` | |
| Cohere | `cohere` | `co` | Compatibility API |
| Fireworks AI | `fireworks` | `fw` | |
| Perplexity | `perplexity` | `pp` | |
| Perplexity Agent | `perplexity-agent` | `pa` | Responses API |
| Cerebras | `cerebras` | `cb` | |
| Hyperbolic | `hyperbolic` | `hb` | |
| SambaNova | `sambanova` | `sn` | |
| Novita AI | `novita` | `nv` | |
| SiliconFlow | `siliconflow` | `sf` | |
| GitHub Models | `github` | `gh_api` | GitHub token |
| Ollama (local) | `ollama` | `ol` | No key needed |
| Azure OpenAI | `azure-openai` | `az` | v1 API; base URL required: `https://<resource>.openai.azure.com/openai/v1` |
| Moonshot Kimi | `moonshot` | `moonshot` | |
| Alibaba Qwen (DashScope) | `dashscope` | `dashscope` | |
| Z.ai GLM | `zai` | `zai` | |
| GLM Coding (China) | `glm-cn` | `glm-cn` | |
| MiniMax | `minimax` | `minimax` | |
| MiniMax (China) | `minimax-cn` | `minimax-cn` | |
| NVIDIA NIM | `nvidia` | `nvidia` | |
| DeepInfra | `deepinfra` | `deepinfra` | |
| Nebius AI Studio | `nebius` | `nebius` | |
| Venice AI | `venice` | `vn` | |
| Chutes | `chutes` | `ch` | |
| Featherless | `featherless` | `fl` | |
| Hugging Face Router | `huggingface` | `hf` | |
| Vercel AI Gateway | `vercel-ai-gateway` | `vercel` | |
| Blackbox AI | `blackbox` | `bb` | |
| Poolside | `poolside` | `ps` | |
| Runcrate | `runcrate` | `rc` | |
| TokenHarbor | `tokenharbor` | `th` | |
| Agnes AI | `agnes` | `agnes` | |
| Atria | `atria` | `atria` | |
| Dahl Inference | `dahl` | `dahl` | |
| OpenCode Go | `opencode-go` | `ocg` | |
| OpenCode Zen | `opencode-zen` | `ocz` | |
| Kimchi | `kimchi` | `kimchi` | Free tier |
| Volcengine Ark (Coding) | `volcengine-ark` | `ark` | |
| BytePlus ModelArk (Coding) | `byteplus` | `bpm` | |
| Xiaomi MiMo | `xiaomi-mimo` | `mimo` | Or import from MiMo Desktop |
| Xiaomi MiMo Token Plan | `xiaomi-tokenplan` | `xmtp` | |
| Cloudflare Workers AI | `cloudflare-ai` | `cf` | Base URL required: `https://api.cloudflare.com/client/v4/accounts/<account-id>/ai/v1` |
| Command Code | `commandcode` | `cmc` | Native generate API; or import from `~/.commandcode/auth.json` |
| Alibaba Coding | `alicode` | `alicode` | |
| Alibaba Coding (Intl) | `alicode-intl` | `alicode-intl` | |
| Alibaba Model Studio (Intl) | `alims-intl` | `alims-intl` | |
| Alibaba Token Plan (Intl) | `alitp-intl` | `alitp-intl` | |
| API.airforce | `api-airforce` | `af` | |
| B.AI | `bai` | `bai` | |
| Baidu Qianfan | `baidu` | `qianfan` | |
| Bazaarlink | `bazaarlink` | `bzl` | |
| BluesMinds | `bluesminds` | `bm` | |
| DeepRelay | `deeprelay` | `deeprelay` | |
| Kilo Gateway | `kilo-gateway` | `kgw` | |
| LLM7 | `llm7` | `llm7` | |
| Morph | `morph` | `morph` | |
| OpenDesign Go | `opendesign-go` | `opendesign-go` | |
| QwenCloud Token Plan | `qwencloud` | `qwencloud` | |
| SenseNova | `sensenova` | `sensenova` | |
| SenseNova (Intl) | `sensenova-intl` | `sensenova-intl` | |
| Synthetic | `synthetic` | `synthetic` | |
| Tencent Hunyuan | `tencent` | `hunyuan` | |
| TokenRouter | `tokenrouter` | `tokenrouter` | |
| AWS Bedrock | `bedrock` | `br` | Bedrock API key; OpenAI-compatible endpoint (gpt-oss models). Base URL required: `https://bedrock-runtime.<region>.amazonaws.com/openai/v1` |
| Custom | `custom` | `custom` | Any OpenAI-compatible server; base URL required |

## Embedding and audio providers

Served only by `/v1/embeddings` and `/v1/audio/*`; `auto` and chat never pick them.
Connect them like API-key providers and call them as `<alias>/<model>`, e.g. `voyage/voyage-3.5`.

| Provider | Id | Alias | Notes |
|---|---|---|---|
| Voyage AI | `voyage-ai` | `voyage` | Embeddings |
| Jina AI | `jina-ai` | `jina` | Embeddings |
| Self-hosted Embedding | `selfhosted-embedding` | `she` | Base URL required, e.g. `http://host:8080/v1`; no key needed |
| Self-hosted STT | `selfhosted-stt` | `shs` | Whisper-compatible; base URL required, e.g. `http://host:8080/v1` |
| Self-hosted TTS | `selfhosted-tts` | `sht` | OpenAI speech-compatible (Kokoro, …); base URL required, e.g. `http://host:8880/v1` |
| ElevenLabs | `elevenlabs` | `el` | TTS (`el/eleven_v3` + `voice` = voice id) and STT (`el/scribe_v1`) |
| Cartesia | `cartesia` | `cart` | TTS; `voice` = voice id |
| PlayHT | `playht` | `playht` | TTS; key is `<user-id>:<api-key>`, `voice` = voice manifest URL |
| Fish Audio | `fish-audio` | `fish` | TTS; `voice` = reference id |
| Inworld TTS | `inworld` | `inworld` | TTS; key is the Base64 Basic credential |
| Deepgram | `deepgram` | `dg` | STT (`dg/nova-3`) and TTS (`dg/aura-2-thalia-en`) |
| AssemblyAI | `assemblyai` | `aai` | STT (upload + poll, up to 3 min) |
| Coqui TTS | `coqui` | `coqui` | Local server, default `http://localhost:5002` |
| Tortoise TTS | `tortoise` | `tortoise` | Local server, default `http://localhost:5000` |
| Black Forest Labs | `black-forest-labs` | `bfl` | Images (FLUX) |
| Stability AI | `stability-ai` | `stab` | Images |
| fal.ai | `fal-ai` | `fal` | Images; model is the fal app path, e.g. `fal/fal-ai/flux/dev` |
| Runway | `runwayml` | `runway` | Images |
| Stable Diffusion WebUI | `sdwebui` | `sdw` | Local AUTOMATIC1111, default `http://localhost:7860` |
| NanoBanana API | `nanobanana` | `nb` | Images |
| Recraft | `recraft` | `recraft` | Images (OpenAI-compatible) |

The native-API providers above (everything but Voyage, Jina, Recraft and the self-hosted ones) are
translated to and from the OpenAI shape, so clients call `/v1/audio/speech`, `/v1/audio/transcriptions`
or `/v1/images/generations` the same way for all of them. Their keys are not checked on connect.

## Search and fetch providers

Served by [`/v1/search` and `/v1/fetch`](api.md#post-v1search). The key is not checked on connect;
a bad key shows up on the first search.

| Provider | Id | Alias | Search | Fetch | Notes |
|---|---|---|---|---|---|
| Tavily | `tavily` | `tvly` | ✓ | ✓ | |
| Exa | `exa` | `exa` | ✓ | ✓ | |
| Brave Search | `brave-search` | `brave` | ✓ | | |
| Serper | `serper` | `serper` | ✓ | | |
| SearchAPI | `searchapi` | `searchapi` | ✓ | | |
| Google Programmable Search | `google-pse` | `gpse` | ✓ | | Base URL must carry your engine id: `https://www.googleapis.com/customsearch/v1?cx=<id>` |
| Linkup | `linkup` | `linkup` | ✓ | | |
| You.com Search | `youcom` | `you` | ✓ | | |
| SearXNG | `searxng` | `searxng` | ✓ | | Self-hosted, no key; default `http://localhost:8888` |
| TinyFish | `tinyfish` | `tinyfish` | ✓ | ✓ | |
| Ollama Web Search | `ollama-search` | `ols` | ✓ | | Ollama account key |
| Xquik | `xquik` | `xquik` | ✓ | | Searches X posts |
| Jina Reader | `jina-reader` | `jinar` | | ✓ | Key optional (higher rate limit with one) |
| Firecrawl | `firecrawl` | `fc` | | ✓ | |

## Models

Each provider starts with a short built-in list. Once connected, the gateway fetches the provider's
own list (`/models`, or the provider's equivalent) and refreshes it daily, or on demand with
`POST /gateway/providers/<id>/models/sync`. Subscription providers with a model API
(Copilot, Kimi, Kilo Code, Nous, Cline, Grok CLI, Antigravity) sync the same way.

Add models the provider doesn't list with `POST /gateway/providers/<id>/models`
`{"model":"…"}`. Custom models are tried first in `auto`.

## Cost

Requests log input, output and cached tokens, plus an estimated cost from a built-in price table
(what the request would cost on the provider's API). Subscriptions don't bill per token, so treat
it as a usage comparison, not an invoice. Models missing from the table count as $0.

Daily totals and that estimate are `GET /gateway/analytics`. The raw log (`GET /gateway/usage`)
lists each attempt and leaves cached tokens and cost off the row. See [Usage and analytics](api.md#usage-and-analytics).

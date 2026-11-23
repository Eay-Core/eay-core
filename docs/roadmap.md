# Provider roadmap

Providers that other gateways support but eay-gateway does not yet, and why. Everything already
supported is listed under [Providers](providers.md).

## Next up

- [ ] **Edge TTS** (`edge-tts`): free Microsoft voices. It scrapes a session token from the Bing
  Translator page, so it breaks whenever that page changes.
- [ ] **Google TTS** (`google-tts`): free voices through Google Translate's internal RPC. Fragile for the same reason as Edge TTS.
- [ ] **Vertex AI** (`vertex`, `vertex-partner`): needs Google service-account sign-in (a signed
  JWT exchanged for an access token) and per-project URLs.
- [ ] **AWS Bedrock (Anthropic models)**: the current `bedrock` provider uses Bedrock's
  OpenAI-compatible endpoint, which serves only gpt-oss. Claude on Bedrock needs AWS SigV4 request signing
  and AWS event-stream decoding.
- [ ] **Ollama local extras** (`ollama-local`): Ollama's native `/api/chat` and its TTS/embedding
  models. Chat already works through the `ollama` provider's OpenAI-compatible endpoint.
- [ ] **iFlow** (`iflow`): browser login that returns an API key. Hidden upstream in other gateways, so
  its status is unclear.
- [ ] **GitLab Duo** (`gitlab`): needs your own GitLab OAuth application, and the chat endpoint is not confirmed to be OpenAI-compatible.

## Large, high-maintenance

These work by reproducing an IDE's private protocol. Each needs a lot of code and breaks when the IDE updates.

- [ ] **Cursor** (`cursor`): protobuf-over-HTTP/2 chat plus a reverse-engineered checksum header.
- [ ] **Windsurf** (`windsurf`): Codeium language-server RPC in protobuf.

## Not planned

- **Qoder** (`qoder`, `qoder-cn`): requests must be signed with Qoder's private "COSY" scheme and
  passed through an encoder built to get past its firewall. That defeats an access control, so eay-gateway won't ship it.
- **MiMo Free** (`mimo-free`, `mmf`): gets past Xiaomi's anti-abuse check with a forged client
  fingerprint and a magic system prompt. Use the `xiaomi-mimo` provider with your own account instead.
- **Consumer web sessions** (`chatgpt-web`, `gemini-web`, `grok-web`, `perplexity-web`, `deepseek-web`,
  `muse-web`, `uc-web`, `veoaifree-web`): drive a consumer chat website with a copied browser cookie.
  This breaks those services' terms, risks account bans, and stops working whenever the site
  changes. Use the matching API or subscription provider.
- **Topaz** (`topaz`), **ComfyUI** (`comfyui`): no stable public generation API to target.
  ComfyUI workflows are graph-specific; call ComfyUI directly.
- **Local device TTS** (`local-device`), **v1m / Nace** (`v1m`, `nace`): these depend on 9router's own
  runtime ("System One"), not on an upstream API.

# Development

## Build and check

The flagship web workspace is a separate app: [eay-workspace](https://github.com/Eay-Core/eay-workspace).

```sh
cargo build --workspace
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

CI runs the same checks on macOS, Windows and Linux. Lints forbid `unsafe` and warn on
`unwrap`/`expect` outside tests (they are errors in CI).

Run a throwaway gateway that can't touch your real accounts:

```sh
cargo run --bin eay-gateway -- --port 20199 --data-dir "$(mktemp -d)"
```

## Tests

- **Unit tests** sit next to the code (`#[cfg(test)] mod tests`), grouped by function with
  sentence-style names, one behaviour per test.
- **HTTP tests** in `crates/eay-gateway/tests/http_api.rs` drive the router in-process with
  `tower::ServiceExt::oneshot`: no network, no real providers.
- **End-to-end tests** in `crates/eay-gateway/tests/e2e_mock_upstream.rs` start a fake
  OpenAI-compatible upstream and fake MCP servers on local ports, then drive the real router:
  streaming, failover, `/v1/messages` and `/v1/responses` tool calls, session memory and MCP
  tool loops. Add a case there when you change a request path end to end.
- Nothing calls a real provider.

## Releasing

1. Bump `version` in the root `Cargo.toml` (`[workspace.package]`).
2. Commit, then tag and push: `git tag v0.2.0 && git push --tags`.
3. The release workflow builds `eay-gateway` for `aarch64-apple-darwin`, `x86_64-apple-darwin`
   (plus a universal binary), `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu`, and
   publishes them with `SHA256SUMS.txt` and a `.minisig` signature for each binary.

Apps share one installed gateway instead of bundling it; see
[Sharing one gateway between apps](configuration.md#sharing-one-gateway-between-apps).

### Signing key

`eay-gateway update` and the apps' install buttons refuse a binary that is not signed with the release
key, so the release workflow stops early until this is set up. One person does this once, on their own
computer:

1. `brew install minisign`, then `minisign -G -E -p eay-core.pub -s eay-core.key` and choose a password.
2. Replace the content of `crates/eay-gateway/release-key.pub` with `eay-core.pub`. Do the same in every
   app that installs the gateway (`eay-workspace/src-tauri/core-release-key.pub`).
3. In the GitHub settings of eay-core, under Secrets and variables → Actions, add `MINISIGN_SECRET_KEY`
   (the whole content of `eay-core.key`) and `MINISIGN_PASSWORD`.
4. Keep `eay-core.key` and the password in a password manager, and nowhere in a repository.

If the key is lost, installed gateways cannot verify new releases any more and people have to install
again. If it leaks, whoever has it can sign a binary that every install accepts: make a new key and
release the apps with it.

## Adding an API-key provider

OpenAI-compatible providers need one entry in `PROVIDERS` (`crates/eay-gateway-core/src/providers/catalog.rs`):

```rust
Provider {
    id: "example",
    alias: "ex",            // unique; becomes ex/<model>
    name: "Example AI",
    family: OPENAI,         // OPENAI, ANTHROPIC, "openai-responses" or "commandcode"
    base_url: "https://api.example.com/v1",
    needs_key: true,
    seed_models: &["example-large", "example-small"],
},
```

The connect check, model sync, routing and request path all work from that entry. A new wire
format needs a branch in `engine.rs` (request) and a stream kind in `translate.rs` (response).

## Adding a subscription provider

1. Add an `OAuthProviderMeta` to `OAUTH_PROVIDERS` (id, alias, flow, preferred models).
2. Login: a device flow can often reuse `start_device_flow` / `poll_device_flow` with a
   `device_cfg` entry. Browser logins need a `start_*` / `complete_*` pair and a callback port.
3. Refresh: a branch in `fresh_credential`.
4. Chat: a branch in `subscription_request` returning the request and its stream kind.
5. Optional: `subscription_models_request` (model list) and `quota.rs` (live quota).
6. Tests for any parsing or translation you add.

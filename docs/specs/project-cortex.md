# Specification: Project Cortex (`eay-core`)

> Status: **Approved Design (Ready for Implementation)**
> Repositories: `Eay-Core/eay-core` (index, store, prompt injection, tools) & `nannndev/eay-workspace` (Cortex tab, toggles, review inbox, usage comparison)

Cortex is a compact, always-current model of a project that agents read instead of re-exploring the repository every session. It cuts input tokens (less `list_dir` / `read_file` / `grep` at the start of each task) and makes agents sharper (they inherit conventions and lessons from earlier sessions).

---

## Domain Glossary

| Term | Definition |
|---|---|
| **Cortex** | The per-project knowledge store under `<project_root>/.eay/cortex/`, built and served by `eay-core`. |
| **Map** (layer 1) | Deterministic, LLM-free index: directory tree, file sizes and content hashes, and top-level symbols (functions, types, modules) for Rust, TypeScript/JavaScript and Python. Other languages are indexed at file level only. |
| **Summary** (layer 2) | One short LLM-written description per file or module ("what it does, what it depends on"), keyed by the source content hash. |
| **Knowledge** (layer 3) | Human-approved entries: conventions, architecture decisions, pitfalls, lessons. Not derivable from code. |
| **Core** | The small (1,200 tokens by default) digest of Map + Knowledge that is prepended to the system prompt on every turn and stays the same during a session. |
| **Stale entry** | A Summary or Knowledge entry whose source file hash changed since it was written. Served with a `stale` flag until refreshed. |
| **Proposal** | A Knowledge entry suggested by an agent at the end of a session, pending user approval. |

---

## Architecture Decision Records (ADRs)

### ADR-001: `.eay/cortex/` files are the source of truth; SQLite is a rebuildable cache
- **Context**: Cortex memories currently live in `projects.metadata.cortex` (an opaque blob the gateway never reads), while agents only see `.eay/memory.md`, and only after a manual "Sync to disk".
- **Decision**: Cortex lives in `<project_root>/.eay/cortex/` (`map.json`, `summaries/*.md`, `knowledge/*.md`), committed with the repo so it is reviewable in PRs, shared with the team, and survives machine changes. `eay-core` builds, reads and serves it. SQLite holds only derived indexes (search, hashes) and can be rebuilt from the files. The workspace UI becomes a viewer/editor over `eay-core` APIs; the in-browser `buildCortexGraph` stops being the source of data.
- **Consequences**: One source of truth; existing `metadata.cortex` memories and `.eay/memory.md` are migrated into `knowledge/` once.

### ADR-002: Incremental, hash-based freshness
- **Decision**: The Map is rebuilt incrementally from file content hashes at the start of each agent turn (cheap, no LLM). Summaries are regenerated only for files whose hash changed. Entries whose source changed are marked `stale` and served with that flag, so the agent knows to read the real file. A manual **Rebuild** is available as a fallback.
- **Nested worktrees**: a linked git worktree inside the project is left out of the Map when its files are already there: its main checkout is in the project, or the project is a worktree of the same repository. In a folder of several repositories, copies under `.claude/worktrees/` were 13% of the files and inflated importer counts. A worktree that is the only checkout stays in, and a worktree opened as its own project is indexed as usual.
- **Consequences**: A stale Cortex is never presented as current.

### ADR-003: Core in prompt, detail on demand
- **Decision**: A bounded Core (default budget 3k tokens, configurable) is prepended to the system prompt in a fixed position so provider prompt caching applies. Details are fetched through one read-only tool, `cortex(q)`: an exact file path, symbol or `knowledge/<id>` returns its detail, anything else is a search. The project tool note instructs agents to consult Cortex before reading files.
- **Consequences**: Stable prefix → high cache hit rate; detail tokens are paid only when relevant.

### ADR-003b: What the Core lists
- **Context**: Folders were sorted by file count, so icon folders came first. Markdown headings took the place of symbols. A Go import counts for every file of a package, so Key Modules listed five files of one package.
- **Decision**: Folders are sorted by how many files outside them import them, then by how many symbols they have. Up to six different symbol names per folder, those of its most imported files first and at most three per file, so a folder shows more than one file; headings, config keys, CSS rules and `mod` lines are left out. Files of one folder with the same importers count once in Key Modules. The Core has no counts: they change with almost every edit and tell the agent little.
- **Every symbol is shown under its file, without a line, and `…` marks what is left out**: in a benchmark (6 location questions, 3 repeats) with only the folder next to each symbol, `gpt-4.1` answered 14 of 18 runs without looking anything up and all 14 were wrong, for example `src/lib.rs` for a function in `src/mcp.rs`. The Core and the project note now also say that the Core is partial and that a location it does not name must be looked up.
- **Measured after that change (`gpt-4.1`, 1,200-token Core, 2 repeats)**: on six new questions about randomly drawn functions (five not in the Core), Cortex was right in 11 of 12 runs with 4,872 input tokens per correct answer; without Cortex it was 12 of 12 with 3,397. The six older questions were right in 11 of 12 runs, up from 4 of 18. Answers without a lookup fell from 14 of 18 runs to 10 of 24, 2 of them wrong. So the guessing mostly stopped, but on short location questions Cortex costs more tokens than it saves: the Core and the tool schema are sent on every call. Long tasks are not measured.

### ADR-003c: A session keeps its first Core
- **Context**: The Core is in the first system message. When an edit between two messages changed it, the provider's prompt cache was lost for the whole history.
- **Decision**: A session keeps the Core of its first turn, byte for byte. Knowledge that became `(stale)`, was added, edited or removed since then is listed at the end of the newest user message, and is not saved with the session. The Map itself stays current, so the `cortex` tool always answers from the latest files.
- **Limits**: A new Core is rendered when the Cortex settings change, after 24 hours without a request, and after a gateway restart (Cores are kept in memory). Requests without a session id get a current Core each time.

### ADR-003a: Skip Cortex in small projects
- **Context**: In a 2-file repo a live run with Cortex cost ~11% more input tokens than without it: the Core and tool schema are a fixed per-request cost that small repos never earn back.
- **Decision**: Cortex is injected only when the Map has at least `min_files` files (default 40, per-project setting, 0 = always). The Map is still refreshed so the Cortex tab stays current, and such runs count as Cortex off in usage. The three tools were merged into one (`cortex`) and the Core header shortened to cut the fixed cost.
- **Measured (6 location questions on eay-core, 150 files, 1 run per mode; `scripts/cortex_bench.py`)**: with `gpt-4.1` the agent used the `cortex` tool and file reads fell from 11 to 3, with total input tokens roughly unchanged; cheap models routed by `auto` ignored the tool. Listing every `symbol:line` in the Core made the model answer without checking and guess wrong paths (1/6 correct at a 3k budget, 4/6 at 9k), so the Core stays a per-folder overview. Token savings on multi-step tasks are not measured yet.

### ADR-004: Knowledge is proposed by agents and approved by humans
- **Decision**: At the end of a session an agent may emit Proposals. They land in a review inbox; nothing enters `knowledge/` without approval (one-click approve / edit / reject). Existing `save_memory` tool writes Proposals instead of appending directly.
- **Consequences**: Prevents confidently-wrong memory from spreading to every future session.

### ADR-005: Summaries are opt-in with a cost preview
- **Decision**: Map and Core are on by default. Summaries require per-project opt-in after showing an estimate (files, tokens). They use a cheap model selected by the router and respect a daily token cap.

### ADR-006: Toggleable at project and session level
- **Decision**: Cortex is on by default per project. It can be disabled per project (Cortex tab switch) or per session (composer chip). When disabled, no Cortex content is injected and `cortex_*` tools are hidden; the agent behaves as today.
- **Consequences**: Sessions without Cortex double as the baseline for measuring savings.

### ADR-007: Measure savings per prompt section
- **Decision**: Usage is recorded per prompt section (cortex core, rules, memory, history, tool outputs) plus count of file-read tool calls and turns per task. The Usage tab shows a toggleable with/without-Cortex comparison.
- **Per run, not per request**: Cortex makes fewer but larger requests, so the average request looks like a loss even when the run used less. `usage.run` and `cortex_runs.run` hold the id of the client request, which its subagents share, and the comparison reports input tokens, uncached input tokens and cost per run. Rows from before have no run id and are left out of these numbers.

### Out of scope (follow-ups)
- Exposing Cortex to external clients (Claude Code, Codex, Cursor) through an MCP server.
- User-level memory shared across projects.
- Embedding-based retrieval (start with lexical + symbol search).

---

## Storage layout

```
<project_root>/.eay/cortex/
├── map.json              # tree, hashes, sizes, symbols (generated)
├── summaries/<path>.md   # one per file/module; front matter: source_hash, model, updated_at
└── knowledge/<id>.md     # front matter: kind (convention|decision|pitfall|lesson), sources, approved_at
```

## API (eay-core)

| Route | Purpose |
|---|---|
| `GET /gateway/projects/:id/cortex` | Status: enabled, map stats, stale count, budget, last build |
| `POST /gateway/projects/:id/cortex/rebuild` | Full rebuild |
| `PATCH /gateway/projects/:id/cortex/settings` | Enable/disable, Core budget, summaries opt-in, daily cap |
| `GET /gateway/projects/:id/cortex/core` | Current Core, as a new session gets it |
| `GET /gateway/projects/:id/cortex/search?q=` | Search map, summaries, knowledge |
| `GET/PUT/DELETE /gateway/projects/:id/cortex/knowledge/:entry` | Knowledge CRUD |
| `GET /gateway/projects/:id/cortex/proposals` · `POST …/:pid/approve` · `POST …/:pid/reject` | Review inbox |
| `GET /gateway/projects/:id/cortex/summaries/estimate` | Cost preview before opt-in |

Session-level disable: request header `x-eay-cortex: off`.

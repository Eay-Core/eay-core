# Specification: Agentic Project Tasks & Tickets (`eay-core`)

> Status: **Approved Design (Ready for Implementation)**
> Repositories: `Eay-Core/eay-core` (Backend, Store, Tools, Execution, Sync) & `nannndev/eay-workspace` (Interactive Board, DAG, Drawer UI)

---

## Domain Glossary

| Term | Definition |
|---|---|
| **Task / Ticket** | An atomic, assignable unit of work scoped to a single `Project` (`tsk_<id>`), with a sequential human-readable key per project (e.g. `EAY-1`, `EAY-2`). |
| **Status Lifecycle** | The finite state machine of a Ticket: `backlog` → `ready` → `in_progress` → `in_review` → `done` (plus `cancelled`). |
| **Blocking Edge** | A directed dependency `A blocks B` (equivalently `B blocked_by A`). A Ticket is **unblocked** only when every Ticket in its `blocked_by` set is `done`. |
| **Assignee** | Either a **Single Agent** (`agent:<name>`), a **Team Roster** (`team:<id>`), a **Direct Model** (`model:<id>`), or `unassigned` (human/manual). |
| **Ticket Run** | A dedicated gateway `Session` + `Run` linked to a Ticket (`ticket_id`), executing the Ticket's prompt, acceptance criteria, and attached skills inside the Project's root folder. |
| **Review Gate** | The mandatory human-in-the-loop checkpoint (`in_review`) entered automatically when an Agent finishes a Ticket Run. Displays run summary, acceptance criteria checklist, and Git diff before the user approves (`done`). |
| **Frontier** | The set of `ready` Tickets whose `blocked_by` dependencies are all `done` (eligible for immediate manual or auto-run execution). |
| **Footprint Export** | Mirroring Project Tickets as human-readable Markdown files under `<project_root>/.eay/tasks/<KEY>-<slug>.md` alongside SQLite storage. |

---

## Architecture Decision Records (ADRs)

### ADR-001: Hybrid Storage (SQLite Primary + Optional 2-Way GitHub Issues Sync + `.eay/tasks/` Export)
- **Context**: Projects in EAY may be local folders without GitHub remotes, multi-repo parent folders, or GitHub-backed repositories.
- **Decision**: SQLite in `eay-core` (`tasks`, `task_dependencies`, `task_runs`, `task_comments`) is the primary source of truth so every project works offline with millisecond reads and transactional DAG integrity. For GitHub-linked projects, an optional 2-way sync maps `github_issue_number` + `github_repo` via the existing `EAY Workspace` GitHub App token. A deterministic Markdown exporter writes snapshots to `.eay/tasks/`.
- **Consequences**: Zero hard dependency on network/GitHub; conflict resolution on 2-way sync uses `updated_at` / GitHub `updated_at` with explicit sync status badges.

### ADR-002: Dedicated Run/Session per Ticket with Review Gate & Optional Git Branch
- **Context**: Running an agent on a ticket must not pollute the user's active ad-hoc chat session, nor silently mark broken work as `done`.
- **Decision**: Triggering **Run Agent** on a Ticket creates (or resumes) a dedicated gateway `Session` bound to `project_id` and `ticket_id`, transitions the Ticket to `in_progress`, and streams live events over the existing SSE bus. Optionally, if `branch_name` is configured and the project is a Git repo, the gateway checks out/creates the branch before running. When the agent finishes cleanly, the Ticket transitions to `in_review` (never directly to `done`). A human reviews the summary, acceptance criteria, and Git diff, then clicks **Approve & Done** (with optional 1-click Commit / Open PR). An optional per-project **Auto-run Frontier** mode can automatically dispatch unblocked `ready` Tickets up to a configurable concurrency cap.
- **Consequences**: Safe human-in-the-loop review, full auditability of cost/tokens per ticket, and clean isolation between concurrent tickets.

### ADR-003: Dual Creation Paths (Built-in `eay_tasks` Tools + Interactive AI Generation with Preview/Approval)
- **Context**: Users want both manual ticket creation and AI-generated breakdowns using skills like `to-tickets` or `to-spec`, without runaway agents flooding the board with unwanted tickets.
- **Decision**: Expose structured `eay_tasks` tools (`list_tasks`, `get_task`, `create_task`, `update_task`, `link_blocker`, `add_comment`) to project agents (with write operations respecting tool policies). For bulk generation from a spec/prompt + selected skill, expose a stateless **Generate Draft** endpoint that returns a structured JSON DAG of proposed tickets (`title`, `description`, `acceptance_criteria`, `priority`, `suggested_assignee`, `blocked_by_temp_ids`). The UI renders an interactive preview where the user edits, prunes, or re-assigns tickets before committing them atomically in a single batch call.
- **Consequences**: High trust and zero board spam while keeping full agentic automation when desired.

---

## Problem Statement

Developers using EAY Workspace currently manage complex multi-step engineering work inside long, linear chat threads. Once a conversation grows past a few turns, specs, subtasks, blocking dependencies, and agent progress become hard to track, context windows bloat past 150K+ tokens, and there is no structured way to break work into vertical slices, assign different tasks to specialized agents or teams (`agent/app-lead`, `agent/app-builder`, `agent/app-reviewer`), review each task's diff independently, or sync progress with GitHub Issues.

## Solution

Introduce a first-class, project-scoped **Tasks & Tickets** system powered by `eay-core` and surfaced in `eay-workspace`. Every Project gains a persistent, DAG-aware task store with full CRUD, dependency tracking, built-in `eay_tasks` agent tools, skill-driven AI ticket generation with preview/approval, dedicated per-ticket Agent Runs with a human Review Gate, optional Git branch/PR integration, `.eay/tasks/` Markdown export, and optional 2-way GitHub Issues synchronization.

## User Stories

1. As a developer, I want to create a task manually inside a project with title, markdown description, acceptance criteria checklist, priority, labels, and optional target repo (for multi-repo workspaces), so that I can track work outside of ephemeral chat threads.
2. As a developer, I want each task to receive a short sequential project key (e.g. `EAY-12`), so that I can reference tasks concisely in commits, PRs, and chats.
3. As a developer, I want to assign a task to a single agent (e.g. `agent/app-builder`), a team roster (e.g. `team:app`), a specific model, or leave it unassigned, so that the right AI specialist handles each slice.
4. As a developer, I want to attach specific skills (e.g. `rust-testing`, `ui-taste`) to a task, so that the assigned agent automatically loads those instructions when executing the task.
5. As a developer, I want to define `blocked_by` relationships between tasks and have the backend reject cycles, so that work order is guaranteed to be a valid DAG.
6. As a developer, I want to generate a set of vertical-slice tickets from a prompt, spec, or chat summary using a chosen skill (such as `to-tickets`), so that I can turn high-level ideas into actionable work in seconds.
7. As a developer, I want to preview, edit, reorder, assign, and remove AI-generated draft tickets before committing them to the board, so that I stay in control of the backlog.
8. As a developer, I want to click **Run Agent** on any unblocked task to launch a dedicated background session/run, so that the agent executes the task without polluting my main chat.
9. As a developer, I want the task status to move automatically to `in_progress` when an agent starts and to `in_review` when the agent finishes, so that the board always reflects real execution state.
10. As a developer, I want to enable optional **Auto-run Frontier** on a project (with a max concurrency limit), so that when a blocking ticket is approved and marked `done`, newly unblocked `ready` tickets can start automatically.
11. As a developer, I want to inspect live agent logs, tool calls, token usage, estimated USD cost, acceptance criteria progress, and exact Git diffs inside a task's detail view, so that I can verify quality before approving.
12. As a developer, I want to click **Approve & Done** (or **Request Changes** with feedback that resumes the ticket's agent session), so that I have a clean human review gate.
13. As a developer, I want an optional per-ticket Git branch (e.g. `feat/eay-12-task-slug`) and 1-click Commit / Open PR from the review gate, so that agent edits stay isolated and shippable.
14. As a developer, I want agents running inside a project to have built-in `eay_tasks` tools (`list_tasks`, `get_task`, `create_task`, `update_task`, `link_blocker`, `add_comment`), so that a lead agent can create follow-up tickets or check off acceptance criteria programmatically.
15. As a developer, I want to sync project tickets two-way with GitHub Issues (push new tickets as issues, pull existing issues as tickets, sync open/closed state and comments), so that my local agentic board stays aligned with my team's GitHub repository.
16. As a developer, I want tickets exported as readable Markdown files under `.eay/tasks/`, so that task state is inspectable in Git or external editors.

## Implementation Decisions

### Data Model (SQLite in `eay-gateway-core`)
- **`tasks` table**: `id` (`tsk_…`), `project_id`, `seq_num` (monotonic per project), `key` (e.g. `EAY-1`), `title`, `description`, `acceptance_criteria` (JSON array of `{ id, text, done }`), `status` (`backlog | ready | in_progress | in_review | done | cancelled`), `priority` (`urgent | high | medium | low`), `labels` (JSON string array), `assignee_kind` (`none | agent | team | model`), `assignee_id`, `skills` (JSON string array), `target_repo` (optional sub-repo path for multi-repo projects), `branch_name` (optional), `session_id` (linked dedicated session), `active_run_id`, `github_repo`, `github_issue_number`, `github_synced_at`, `position` (float/int for Kanban column ordering), `created_by` (`user | agent`), `created_at`, `updated_at`.
- **`task_dependencies` table**: `(blocker_id, blocked_id)` composite primary key with cycle detection (DFS/BFS) enforced in store before insert.
- **`task_comments` table**: `id`, `task_id`, `author_kind` (`user | agent | system`), `author_name`, `body`, `created_at`.
- **`task_runs` table**: links `task_id`, `run_id`, `session_id`, `started_at`, `finished_at`, `outcome` (`running | succeeded | failed | cancelled`), `summary`, `tokens`, `cost_usd`.

### State Machine & Concurrency Rules
- Valid transitions: any manual drag/move by user is allowed (with warning badge if moving a blocked task into `in_progress`).
- Automated execution transitions:
  - `Run Agent` → requires task not already `running`; sets `status = in_progress`, records `active_run_id`, emits SSE `task_updated` event.
  - Run completes without error → sets `status = in_review`, clears `active_run_id`, appends summary comment, emits `task_updated`.
  - Run fails/cancelled → keeps `in_progress` (or `ready`) with error banner comment and clears `active_run_id`.
  - `Approve & Done` → sets `status = done`; if project has `auto_run_frontier` enabled, evaluates newly unblocked `ready` tasks with an assignee and dispatches up to `max_concurrent_task_runs`.
  - `Request Changes` → appends user feedback comment, transitions back to `in_progress`, and resumes the task's `session_id` with the feedback prompt.

### HTTP API Contract (`eay-gateway`)
- `GET /gateway/projects/:id/tasks` — list tasks with computed `is_blocked`, `blocked_by`, `blocks`, and latest run summary.
- `POST /gateway/projects/:id/tasks` — create single task.
- `POST /gateway/projects/:id/tasks/batch` — atomically create multiple tasks + their blocking edges (used when approving AI-generated drafts).
- `GET /gateway/projects/:id/tasks/:task_id` — full task detail (comments, run history, dependencies).
- `PATCH /gateway/projects/:id/tasks/:task_id` — update fields, status, position, acceptance criteria, assignee, skills.
- `DELETE /gateway/projects/:id/tasks/:task_id` — delete task and cascade its dependency edges.
- `POST /gateway/projects/:id/tasks/:task_id/dependencies` & `DELETE .../dependencies/:blocker_id` — add/remove blocking edges with cycle rejection (`400 Bad Request`).
- `POST /gateway/projects/:id/tasks/:task_id/comments` — add comment.
- `POST /gateway/projects/:id/tasks/:task_id/run` — launch/resume dedicated agent run for this task.
- `POST /gateway/projects/:id/tasks/:task_id/approve` — approve review gate (`done`), optional `commit_message` / `open_pr`.
- `POST /gateway/projects/:id/tasks/:task_id/request-changes` — post review feedback and re-run agent.
- `POST /gateway/projects/:id/tasks/generate` — invoke LLM with chosen `skill` (e.g. `to-tickets`) + `prompt`/`spec` to return structured draft tickets + edges without persisting yet.
- `POST /gateway/projects/:id/tasks/sync-github` — optional 2-way GitHub Issues sync (`direction: push | pull | both`, `repo` optional for multi-repo).
- `POST /gateway/projects/:id/tasks/export-footprint` — export Markdown files to `.eay/tasks/`.

### Built-in Agent Tools (`eay_tasks`)
- Registered automatically for project-scoped runs (parallel to `eay_project` and `eay_github`):
  - Read-only: `eay_tasks/list_tasks`, `eay_tasks/get_task`
  - Write (policy-guarded): `eay_tasks/create_task`, `eay_tasks/update_task`, `eay_tasks/link_blocker`, `eay_tasks/add_comment`

### Real-Time Events
- Emit `task_created`, `task_updated`, `task_deleted`, `task_run_started`, `task_run_finished` on the existing gateway SSE event stream so Kanban, List, DAG, and Detail Drawer stay live without polling.

## Testing Decisions

- **Good tests verify external behavior at the highest seam**: HTTP API tests against an in-memory SQLite `GatewayStore` + mock upstream LLM, plus store-level unit tests for DAG cycle detection and frontier calculation.
- **Modules to test**:
  - Store layer (`tasks` CRUD, sequential keys, DAG cycle rejection, frontier unblocking query, batch creation atomicity).
  - HTTP API routes (`/gateway/projects/:id/tasks*`, run lifecycle transitions with mock upstream, review gate approve/request-changes, AI draft generation schema parsing).
  - `eay_tasks` tool dispatch inside engine E2E tests (prior art: existing `e2e_mock_upstream.rs` and `http_api.rs` test suites).

## Out of Scope

- Sprint/velocity burndown charts, time tracking, or billing/invoicing per ticket.
- Third-party trackers other than GitHub Issues (Linear, Jira, Notion) in v1 — the sync interface should remain clean enough to add them later.
- Multi-user RBAC / permissions across remote teams (EAY is single-developer local-first).

## Further Notes

- For multi-repo projects (like `eay-corp`), each ticket's optional `target_repo` field integrates directly with the multi-repo Git layer (`git_action(..., repo)` and `git_file_diff`) so diffs, branch creation, commits, and GitHub Issue sync target the exact sub-repository.

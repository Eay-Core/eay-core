# Agentic Project Tasks

`eay-core` ships a built-in, local-first **Project Tasks & Tickets** engine (`v0.12.0+`) backed by SQLite, designed for both human planning and autonomous agent execution.

Every project (`prj_…`) gets monotonic ticket keys (e.g. `EAY-1`, `EAY-2`), DAG blocker dependencies, a dedicated execution & human **Review Gate**, skill-driven AI ticket generation, optional 2-way **GitHub Issues** sync (including multi-repo workspaces), and deterministic `.eay/tasks/` Markdown export.

---

## Ticket Lifecycle

```
backlog ──▶ ready ──▶ in_progress ──▶ in_review ──▶ done
                           ▲               │
                           └── request ────┘
                               changes
```

| Status | Meaning |
|---|---|
| `backlog` | Captured idea or future work, not yet queued for execution |
| `ready` | Scoped and eligible for execution once all blockers are `done` |
| `in_progress` | Actively being executed by an agent or human |
| `in_review` | Agent finished execution; paused at the **Human Review Gate** |
| `done` | Approved and completed (unblocks downstream dependent tickets) |
| `cancelled` | Explicitly dropped |

---

## DAG Dependencies & Unblocked Frontier

Tickets can declare `blocked_by` relationships forming a Directed Acyclic Graph (DAG):

- **Cycle detection:** Adding a blocker runs a BFS cycle check and rejects circular graphs (`400 Bad Request`).
- **Atomic batch creation:** `POST /gateway/projects/:id/tasks/batch` accepts temporary IDs (`temp_id`) so an AI planner can emit a full multi-ticket dependency graph in one transaction.
- **Unblocked frontier:** `GET /gateway/projects/:id/tasks?frontier=true` returns only `ready` tickets whose blockers are all `done` — the exact queue of work safe to dispatch in parallel.

---

## Dedicated Execution & Human Review Gate

1. **Run a ticket:** `POST /gateway/projects/:id/tasks/:task_id/run` launches a project-scoped subagent run pre-loaded with the ticket description, acceptance criteria, project instructions, and recent comments. While running, the ticket moves to `in_progress` and streams live progress over `GET /gateway/events` (`task_run_started`, `task_updated`).
   In a Git repository the run works in its own worktree, `.eay/worktrees/<KEY>`, on the ticket's branch. A branch that already exists is continued, with its commits. If the worktree cannot be made (for example because that branch is checked out in the project folder), the run does not start.
   A run that failed or was stopped leaves the ticket `in_progress`; run it again the same way. `runs` in the ticket detail has the tokens and estimated cost of every run, subagents included.
2. **Review Gate:** When the agent finishes, the ticket transitions to `in_review` so a human can inspect the diff and run output before merging.
3. **Approve:** `POST /gateway/projects/:id/tasks/:task_id/approve` marks the ticket `done`, optionally commits staged/working changes (`commit: true`, `commit_message`), and, with Auto-run on, starts the unblocked `ready` tickets that have an agent, team or model assigned. Auto-run is a project setting: `"metadata": {"tasks": {"auto_run_frontier": true, "max_concurrent_runs": 2}}` (1 to 5 runs at once).
4. **Request Changes:** `POST /gateway/projects/:id/tasks/:task_id/request-changes` appends review feedback as a comment and moves the ticket back to `in_progress` (optionally re-running the agent immediately).

---

## Skill-Driven AI Ticket Generation

`POST /gateway/projects/:id/tasks/generate` turns a feature prompt or spec into a structured, dependency-linked set of draft tickets.

- Uses a configurable planning skill (defaults to `to-tickets`) and model/combo.
- Parses fenced JSON output, validates dependencies, and strips self-cycles before returning reviewable drafts.

### Pre-installed Standard Skills

On startup, `eay-core` idempotently seeds 8 engineering workflow skills (`INSERT OR IGNORE`, `source = 'mattpocock/skills'`) so they are available out of the box without overriding user edits:

- `to-tickets` — break a spec or PRD into dependency-ordered tickets
- `to-spec` — convert rough requirements into a structured engineering spec
- `grill-me` / `grill-with-docs` — stress-test architecture decisions via structured Q&A
- `implement-spec` — execute a spec cleanly against the codebase
- `tdd` — red-green-refactor test-driven development loop
- `code-review` — audit diffs for correctness, safety, and maintainability
- `diagnosing-bugs` — systematic root-cause debugging loop

---

## Built-in `eay_tasks` Agent Tools

Whenever an agent runs inside a project that has a folder `root` or existing tasks, `eay-core` automatically exposes 6 built-in `eay_tasks` tools:

| Tool | Policy | Description |
|---|---|---|
| `list_tasks` | Read-only | List project tickets (optionally filtered by `status` or `frontier`) |
| `get_task` | Read-only | Fetch full ticket detail, blockers, comments, and run history |
| `create_task` | Write | Create a new ticket in the project |
| `update_task` | Write | Update title, description, status, priority, labels, or assignee |
| `link_blocker` | Write | Add a DAG blocker edge between two tickets (cycle-checked) |
| `add_comment` | Write | Post a progress note or review comment on a ticket |

Write tools respect `read_only` and `manual_for_writes` tool policies.

---

## 2-Way Multi-Repo GitHub Issues Sync

`POST /gateway/projects/:id/tasks/sync-github` synchronizes local tickets with GitHub Issues (requires GitHub connected via `/gateway/integrations/github/*`):

- **Multi-repo auto-discovery:** Automatically detects `git remote origin` in the project root and nested sub-repositories (up to 2 levels deep). Pass `"target_repo": "owner/repo"` to scope sync to a specific repository in monorepo or multi-repo workspaces.
- **Pull only:** `"direction": "pull"` reads from GitHub without writing to it and never deletes a ticket, so it is safe to run on a timer. A sync reads the newest 1,000 issues and pull requests; linked tickets with an older issue are checked one by one.
- **Bidirectional sync:** Pushes unlinked local tickets as new GitHub Issues, pulls new remote Issues into local tickets, reconciles open/closed status transitions, and cleans up local tickets whose remote GitHub Issues were permanently deleted (`HTTP 404` / `410`).

---

## Portable `.eay/tasks/` Markdown Footprint

`POST /gateway/projects/:id/tasks/export-footprint` exports all project tickets as deterministic Markdown files (`<KEY>-<slug>.md` with YAML frontmatter) inside `<project.root>/.eay/tasks/` and removes stale files for deleted tickets — making your task board versionable in Git alongside your code.

See [HTTP & Admin API](/api#project-tasks-tickets) for full endpoint schemas.

# Factory and Claude Code bridge, job orchestration

Date: 2026-12-08

## 1. Purpose

Software Factory provides the framework, definitions and management; **Claude Code is the engine that does the work.**
This document defines how the two talk to each other (the `sf` CLI) and how Factory moves jobs forward
stage by stage with Claude processes (orchestration).

The main goal is **saving tokens**: mechanical work done in bash (worktree, setup, starting the app,
running tests, commit, cleanup) is not left to Claude. Claude makes one short `sf` call, Factory does
the work and returns **a short summary**.

Out of scope (comes later): Factory memory layer; PR / deploy stage (see §12).

## 2. Goals, non-goals, what counts as failure

**Goals**
- A real job and task model on the server; `web/src/mocks/jobs.ts` in the frontend is removed.
- `sf` CLI: read jobs/tasks, move state, take/release/assign slots, have Factory run the bash work.
- Slot lock: a slot belongs to one job at a time; no other process or session can take it. Activity is tracked; when the time limit is exceeded the process is killed and the slot is released.
- When a slot is released, the cleanup policy from settings is applied.
- Orchestration: the analysis → planning → development (dev → review → test) stages are run by Claude processes that Factory starts; each transition is automatic or manual according to settings.
- When Factory is added to a project, it installs its own skill and subagent definitions under `.claude/`.

**Non-goals**
- An MCP server (can be added later as a thin layer on top of the CLI; not now).
- PR / deploy / syncing jobs with external integrations (Jira etc.).
- Remote or multi-user operation; the server is localhost only.

**Counts as failure (even if it works)**
- Claude spending tokens on reading long bash output for test/setup/commit.
- Two jobs landing in the same slot (race condition).
- A crashed Claude process keeping a slot locked forever.
- Factory writing its prompts to Claude in Turkish (CLAUDE.md rule: prompts are in English, only the output language follows the UI language).

## 3. Constraints

- Backend Rust/axum (`server/`), frontend Vue 3 + shadcn-vue (`web/`).
- Everything Factory writes to a project goes under `.claude/` inside the project; nothing is ever written to the global `~/.claude`.
- Worktrees live in `<project>/.worktrees/<slot>/` (or the configured `worktree_root`), listed in `.gitignore`.
- Server on `127.0.0.1:7171` (`SF_PORT`), data in `~/.softwarefactory` (`SF_DATA_DIR`).
- Existing patterns are kept: `Store::update` + SSE publish, `tr!(tr, en)` messages, `ApiError`, the stream-json process reading pattern in `analysis.rs`.

## 4. Chosen approaches

| Topic | Options | Chosen |
|---|---|---|
| Interface | a) CLI only · b) MCP · c) CLI first, thin MCP later | **c**: only the `sf` CLI for now |
| Who starts | A) Factory starts · B) Claude asks on its own · C) both | **A** (Factory starts); manual intervention later |
| Questions and answers | a) question + turn ends, resume with the answer · b) session kept open all the time | **a**, but the process stays open waiting for the answer for **30 min (configurable)**; when the time runs out it closes, and when the answer arrives it resumes with `--resume` |
| Running the tasks | A) one slot, one branch, sequential · B) each task in its own slot, parallel | **A by default**, B selectable by setting (written in the last phase) |
| Development stage | separate stages · dev→review→test in one stage | **one stage**; review and test are called as **fresh subagents**, not from the main context; the main agent reports the step with `sf phase` |
| Owner of the slot | Claude process · job | **job**: the slot is taken when the job enters development and released when the job ends; every step uses the same worktree and running app |
| Lock duration | fixed time · activity check | **both**: a "stuck" warning when there is no activity; when the per-slot **time limit** in minutes runs out, the process is killed and the slot is freed |

## 5. Concepts and data model

### 5.1 Job
A request opened by the user. Fields (proposal; as a `jobs.rs` module next to Rust `model.rs`):

```
Job {
  id: String (uuid), key: String ("SF-12"; number increasing per project, prefix is a project setting, default "SF"),
  title, kind: feature|bug|improvement, priority: low|normal|high,
  stage: Analysis | Planning | Development | Done,
  state: Waiting | Running | Question | Approval | Blocked | Done | Failed,
  phase: Option<Dev | Review | Test>,          // only in Development
  note: String,                                // short status line shown in the panel
  requirement: { text, criteria[], repos[] },  // written by the user
  spec: Option<String>,                        // request refined by analysis (markdown)
  questions: Vec<Question>,                    // analysis/planning questions and answers
  tasks: Vec<Task>,                            // tasks produced by planning
  slot: Option<String>, branch: Option<String>,
  sessions: Vec<AgentSession>,                 // each Claude process (stage, session_id, status, cost, tokens)
  events: Vec<JobEvent>,                       // timeline (at most ~200)
  created_at, updated_at, cost_usd
}
Question { id, topic, question, why, options[{label, detail?, recommended?}], multi, answer: Option<Vec<String>> }
Task { id, key ("SF-12-1"), title, plan: String (markdown), state: Todo|Active|Done|Failed, depends_on: Vec<String>, commit: Option<String> }
```

Meaning of the states: `Waiting` is waiting for the next stage to start (e.g. a free slot); `Approval`
is waiting for the user's approval on a manual transition; `Question` means the agent asked a question;
`Blocked` means the agent or Factory could not proceed (reason in `note`).

**Stage transition rules live in one place in Factory** (a pure function, unit tested). Claude only
requests "advance / ask a question / done"; an invalid transition returns 409.

### 5.2 Storage
- Jobs: `~/.softwarefactory/jobs/<projectId>.json` (separate, so projects.json does not grow; same atomic write + SSE pattern).
- Plan and spec texts are kept inside the job record; Claude reaches them through `sf` instead of a file path (independent of the worktree).

### 5.3 Slot lease
```
SlotLease { slot_id, job_id, token, acquired_at, last_activity_at, status: Preparing|Ready|Busy|Stale|Releasing,
            pid: Option<u32>, app_pids: Vec<u32> }
```
- Leasing is atomic inside the `Store` write lock: picking a free slot and assigning it are one operation. A taken slot cannot be given to anyone else.
- `token`: a random 32 bytes (hex) per job. Factory passes it as `SF_TOKEN` when starting Claude; job-scoped CLI calls require it.
- Activity: every `sf` call and every stream-json event of the agent updates `last_activity_at`.
- Watchdog (every 30 s): no activity for `idle_minutes` (default 15) gives `Stale` + a job event/notification; when the slot's `max_minutes` limit (per slot, empty = unlimited) runs out, the Claude process is killed, the job becomes `Blocked` ("time limit reached") and the slot is released with the cleanup policy.
- If the server restarts: leases are kept but the processes are dead, so the related jobs become `Blocked` ("server restarted") and the slot `Stale`. The user resumes or releases from the panel. There is no automatic deletion, because there may be unfinished work.

### 5.4 New settings (project settings)
In `SlotSettings`:
- `SlotDef.max_minutes: Option<u32>`: a minutes box next to the slot name.
- `idle_minutes: u32` (default 15).
- `teardown: Teardown { stop_app: bool (true), compose_down: bool (true; meaningful if runtime is docker/mixed), remove_worktree: bool (true), delete_branch: bool (false), command: String (empty; placeholders {project} {slot} {port} {db} {path}) }`.

New `PipelineSettings` (a `pipeline` field on Project):
- `analysis_to_planning: Auto|Manual` (default Manual), `planning_to_development: Auto|Manual` (Manual), `development_to_done: Auto|Manual` (Auto). With Manual the job waits in the `Approval` state.
- `parts_mode: Sequential|Parallel` (Sequential).
- `question_wait_minutes: u32` (30).
- `key_prefix: String` ("SF").

## 6. The `sf` CLI

### 6.1 General
- A second binary in the same Cargo package: `server/src/bin/sf.rs` (split into `lib.rs` if needed for shared types). The existing `reqwest` is used as the HTTP client.
- Connection: `SF_URL` (default `http://127.0.0.1:7171`). Job context: the `SF_JOB`, `SF_SLOT`, `SF_TOKEN` environment variables.
- Project resolution (when there is no token): match the project path or worktree walking up from the cwd (`GET /api/projects/resolve?path=`).
- **Output is short plain text** (default); the `--json` flag gives machine-readable output. Long outputs (tests, logs) are trimmed on the server: summary + last N error lines.
- Exit codes: 0 success, 1 user/validation error (one line message on stderr), 2 connection error.

### 6.2 Commands
Job scoped (token required):
| Command | What it does |
|---|---|
| `sf status` | job, stage/step, active task, slot, ports, app URLs (≤10 lines) |
| `sf job show` | request text + spec + task list summary |
| `sf ask` | JSON question list from stdin; the job becomes `Question`. The agent then ends its turn |
| `sf spec set` | stdin markdown: the refined request (analysis output) |
| `sf task add --title T [--after KEY]` | stdin markdown plan; new task (planning) |
| `sf task list` / `sf task show [KEY]` | tasks / the plan of one task (default: active) |
| `sf task next` | makes the next task `Active` and prints its plan; otherwise "no tasks left" |
| `sf task done [KEY]` | finishes the task (Factory commits first, see `sf commit`) |
| `sf phase dev\|review\|test` | reports the development step |
| `sf note "text"` | short status line shown in the panel + event |
| `sf block "reason"` | job becomes `Blocked` |
| `sf done` | reports that the stage is finished (analysis/planning/development); Factory does the transition |
| `sf test [filter]` | Factory runs the slot's `test_command`; summary + a short tail of failed tests |
| `sf app start\|stop\|restart\|status` | Factory manages the app (`start_command`, background process) |
| `sf app logs [--tail N]` | last N lines (default 40) |
| `sf commit -m "message"` | Factory runs `git add -A && git commit` in the worktree (every repo in a multi-repo project); short result |

Management (no token needed; local user/session):
| Command | What it does |
|---|---|
| `sf jobs [--stage S]` | job list (one line per job) |
| `sf move KEY STAGE` | moves the stage (according to the rules) |
| `sf slots` | slots: free/taken, job, status, time |
| `sf slot assign KEY [SLOT]` | assign a slot to a job (atomic; error if taken) |
| `sf slot release SLOT` | release the slot (with the cleanup policy) |
| `sf approve KEY` / `sf answer KEY` (stdin JSON) | manual approval / answering questions (what the panel does, from the CLI) |

Note: management commands use the same atomic leasing path, so the guarantee that nobody else can take a busy slot holds.

## 7. Server API

- For the panel: `GET/POST /api/projects/{id}/jobs`, `GET/PATCH/DELETE /api/projects/{id}/jobs/{jobId}`, `POST …/jobs/{jobId}/answer`, `…/approve`, `…/start` (start the stage by hand), `…/stop`, `GET /api/projects/{id}/slots` (including leases), `POST …/slots/{slot}/release`.
- For the CLI: `/api/agent/*`, job-scoped endpoints with `Authorization: Bearer <SF_TOKEN>` (the server maps token → job). Management commands use the panel endpoints.
- SSE: job changes are also published on the existing `/api/events` stream (event types: `project` / `job`). The addition must be backward compatible with the event format of the existing client.

## 8. Orchestration

### 8.1 Agent runner
The process spawn/read pattern in `analysis.rs` is generalized under `agent.rs`:
- `claude -p` + `--output-format stream-json --input-format stream-json --verbose`; stdin is kept open (to write messages while waiting on a question).
- Model/effort: `workspace::agent_for(project, Step::…)`.
- `--setting-sources project` (so project skills and `.claude/agents` load), `--strict-mcp-config`.
- Permissions: `--permission-mode acceptEdits` + an `--allowedTools` list: `Read Edit Write Glob Grep Task TodoWrite Bash(sf:*) Bash(git status:*) Bash(git diff:*) Bash(git log:*)`. No `Edit/Write` in analysis and planning. A field for extra bash patterns in project settings may come later.
- Environment: `SF_URL SF_JOB SF_SLOT SF_TOKEN` + the slot env (`SlotSettings.env` with placeholders expanded).
- `--append-system-prompt`: stage-specific **English** instructions (+ "Write user-facing text in <UI language>").
- Stream events: tool calls → job event/activity (like the existing `describe_tool`), `result` → cost/tokens, `session_id` is stored.
- Session persistence is on (for resume).

### 8.2 Waiting for an answer
When the agent calls `sf ask` and ends its turn (`result` event), the job becomes `Question` and the process **stays open**.
If the user answers within `question_wait_minutes`, the answer is written to stdin as a user message.
When the time runs out, stdin is closed / the process is terminated; if the answer comes later, a new process is started with `claude -p --resume <session_id>`.

### 8.3 Stages
1. **Analysis** (at the project root, read-only + `sf`): request + code scan → questions via `sf ask` → answers → `sf spec set` → `sf done`.
2. **Planning** (at the project root, read-only + `sf`): a complete plan from the spec; split into tasks if needed (`sf task add` × N) → `sf done`.
3. **Development** (in the slot worktree): Factory first leases a slot (otherwise the job is `Waiting` "waiting for a free slot"; when a slot frees up it is taken automatically by priority and order), prepares the worktree (`git worktree add <slot path> -b sf/<key> <default branch>`; in a multi-repo project, each repo at the same relative path), runs `setup_command` and, if needed, `start_command`. Then it starts the dev agent. Agent loop:
   `sf task next` → `sf phase dev` → code → `sf phase review` → **`sf-reviewer` subagent** (Task tool, zero context; only the task plan + diff) → fix the findings → `sf phase test` → **`sf-tester` subagent** (zero context; `sf test`, plus `sf app` and a browser if needed) → `sf commit` → `sf task done` → next task… → when all are done, `sf done`.
4. **Finish:** if `development_to_done` is Auto the job is `Done` and the slot is released with the cleanup policy (the branch stays). If Manual it waits in `Approval` and is released on approval.

### 8.4 Parallel tasks (B)
`parts_mode = Parallel`: tasks without dependencies run in separate slots, on `sf/<key>-<n>` branches opened from the job branch; when a task finishes Factory merges it into the job branch, and on a conflict the task becomes `Failed` and the job `Blocked`. Implemented in the last phase.

## 9. Factory files installed into the project

Factory writes these when a project is created or opened and at server startup (like the existing `sync_gitignore`). Content is in English:
- `.claude/skills/software-factory/SKILL.md`: "This project is managed by Software Factory"; `sf` command summary; rules: use `sf`, not bash, for test/app/commit/cleanup; report steps with `sf phase`; do not write outside the slot.
- `.claude/agents/sf-reviewer.md`, `.claude/agents/sf-tester.md`: subagent definitions; the frontmatter `model:` is written from the project's Review/Test stage setting, and the file is resynced when the setting changes.
- A `<!-- managed by Software Factory vN -->` marker at the top of each file: if the marker is there and the version is old, the file is overwritten; if the marker has been removed (the user took ownership), it is left alone.
- No extra folder such as `.claude/jobs/` (job data is on the server).

## 10. Frontend

- `web/src/mocks/jobs.ts` is removed; `ProjectJobsView`, `JobDetail`, `AnalysisPanel`, `ChatPanel`, `SlotBar`, `NewJobDialog`, `PipelineStrip` work with the real API + SSE. Mock types (`Job`, `Slot`, `AnalysisQuestion` …) move to `api/types.ts` and are adapted to the backend model.
- Buttons for answering questions, manual approval, starting/stopping a stage, releasing a slot.
- Settings > Slots: "max" minutes next to the slot name, `idle_minutes`, cleanup policy checkboxes. A new "Process" card: automatic/manual transitions, task execution mode, question wait time, job key prefix.
- Compact design (tight padding/gap, small controls); i18n `tr.ts` + `en.ts`.

## 11. Testing

- Rust unit tests: transition rules, lease atomicity (two concurrent leases → one fails), watchdog timeout logic, cleanup command generation, CLI output formatting, managed file version check. Integration tests for the API on the `axum` router with `tower::ServiceExt::oneshot` (temporary `SF_DATA_DIR`).
- The real `claude` is not called: orchestration is tested by pointing `SF_CLAUDE_BIN` at a fake script (that writes stream-json).
- Frontend: `npm run build` (vue-tsc) is clean; browser tests are given to a separate subagent with only the scenarios.

## 12. Open topics (later)

- **PR or deploy:** the last step after review/test depends on the type of user (company → PR + approval; individual → deploy). To be handled when those stages are reached.
- Factory memory layer.
- Thin MCP layer (on top of the CLI commands).
- The user connecting to a slot from their own terminal and carrying on (handing the lease over to them).

## 13. Left to implementation

Module/file layout, exact HTTP endpoint names, exact format of CLI output (as long as it stays short), watchdog interval, event list trimming limits, UI layout details (keeping the existing mock design).

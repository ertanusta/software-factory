# Splitting independent work, a fresh session per task, and cost accounting

Date: 2026-12-10

## 1. Purpose

Reduce the cost and duration of a single job. In sequential mode today, one agent session does all the
tasks of the plan (SF-1-1 … SF-1-n) one after another; context piles up from task to task. In SF-1 a
single session ran from SF-1-1 to SF-1-5 for about 1 h 50 min, cost $13.29 and got stuck at the end.

Requirements:
1. If planning produces work groups that are **independent** of each other, they should be **separate
   jobs**. Factory **must offer** the split. Split jobs already have their plans, so they go straight to
   the development queue.
2. Tasks that **depend on each other** stay in one job, but each task starts with a **fresh session**.
   Context from earlier tasks is not carried over.
3. **Cost accounting must be right** under this new method: the user only wants to see **correct
   numbers** (task, stage, job and project totals). No separate "old vs new method" comparison screen
   is wanted.

## 2. Goals, non-goals, what counts as failure

**Goals**
- When planning finishes, independent groups are computed from the dependency graph; if there is more
  than one group, the user is offered a split (even if automatic transition is on).
- In development each task runs in a new `claude` session; the only thing carried between tasks is a
  short handoff note.
- Parallel task mode (`parts_mode = parallel`) is removed entirely.
- Cost and tokens are summed and shown correctly along the chain session → task → stage → job →
  project dashboard.

**Non-goals**
- Dependency/order management between split jobs (the groups are independent by definition).
- Distributing analysis/planning cost across the split jobs.
- Assigning sessions of old jobs to tasks retroactively (old records have no task information; they are
  shown as sessions without a task).

**Counts as failure**
- A job moving to development without the split offer ever being shown, in any situation.
- The agent redoing or breaking something on a task switch because it does not know the previous task's
  work (the handoff note + git history must prevent this).
- The total cost not matching the sum of sessions, or job costs not appearing on the dashboard.

## 3. Current state (relevant parts)

- The planning prompt (`server/src/agent/prompts.rs` `PLANNING`) has tasks added with `task_add`;
  `Task.depends_on` exists but only parallel mode uses it.
- When planning finishes and `planning_to_development` is `Manual`, the job moves to `Approval`
  (`server/src/jobs/rules.rs`) and goes to development when the user approves.
- Sequential development: `Orchestrator::launch` starts one agent per job; with the `DEVELOPMENT_HEAD`
  instructions the agent runs the `task_next` → dev/review/test → `commit` → `task_done` loop for all
  tasks in the same session.
- The fresh session machinery exists: the agent leaves a `Job.handoff` note with the `handoff` tool
  (`/api/agent/handoff`); `resume_plan` + `prompts::handoff_message` open a fresh session after an
  answer/message if the context is large.
- Parallel mode: `server/src/orchestrator/parallel.rs`, `server/src/slots/merge.rs`, `task_key` on the
  slot lease, `task_key` in the `agent_api` token scope, `prompts::PART_SCOPE` / `part_message`,
  `PipelineSettings.parts_mode`, `web/src/components/settings/PipelineSettingsCard.vue`, i18n.
- Cost: in `runner.rs`, `total_cost_usd` from the `result` event (cumulative within the process) is
  written to the session and the difference is added to the job's `cost_usd`. The job total matches the
  sum of sessions (SF-1: $17.12 = $17.12).
  Gaps:
  - A session does not record which task it worked on → no cost per task.
  - `s.usage = usage` is **overwritten** on every turn; token counts are incomplete in multi-turn
    sessions (in SF-1's $13 session usage and `contextTokens` are 0).
  - The cost/token panel on the dashboard only sums `project.runs` (project analysis); job costs do not
    appear at all.

## 4. Approaches

**Split offer**
- **A: Factory computes the groups from dependencies and always asks (chosen).** The planning agent
  writes `depends_on` completely; Factory computes the connected components of the dependency graph. If
  there is more than one component, the job stops in `Approval` and a split card appears in the chat.
  The offer is deterministic and does not depend on the agent remembering. Risk: if the agent forgets a
  dependency, an unnecessary split is offered; acceptable because the user has to confirm.
- B: The agent asks about splitting as a question and calls a split tool. The agent may forget; this
  contradicts the "must offer" requirement. Rejected.

**A fresh session per task**
- **The only sensible way (chosen):** Factory closes the session after every `task_done` and opens a new
  one for the next ready task. Renewing only when a context threshold is exceeded was rejected because
  it does not meet the "start clean at every step" requirement.

**Parallel mode:** for the user, "parallel" means **several jobs running at the same time**. Slots
already provide this: as many jobs are developed at once as the project has free slots (3 in one
project, 4 in another), and this behavior **stays**. What is removed is only the "task mode = parallel"
setting, that is, the mechanism that ran **the tasks of a single job** in separate slots and then merged
them. With splitting, independent tasks become separate jobs anyway and run in slots at the same time.

**Distributing cost to split jobs:** analysis + planning cost stays on the source job; new jobs carry
only their own development cost and link back to the source. Distributing it was rejected because it
would give false precision.

## 5. Design

### 5.1 Planning: dependencies and groups

- Instruction to add to the `PLANNING` prompt (in English): `depends_on` is written completely for every
  task. A task depends on another if it builds on that task's code/schema/API **or changes the same
  files**. Independent tasks are left independent; Factory will offer to split them into separate jobs.
  The `depends_on` description in the `task_add` input is updated accordingly.
- Group computation (server, pure function): tasks are nodes, `depends_on` is an undirected edge →
  connected components. Groups are ordered by the plan order of their first task; task order within a
  group is preserved.

### 5.2 The split offer and applying it

- When the planning agent says `done` and there is more than one group, the job moves to `Approval`
  regardless of the `planning_to_development` setting, and a split proposal is saved on the job
  (e.g. `Job.split_proposal: Option<Vec<Vec<String>>>`, task keys per group).
- A split card in the chat (`ChatPanel.vue`, where stage question/approval cards are): task keys and
  titles for each group. Buttons: **"Split and start development"** and **"Keep as one job"**.
- **Split:** the first group stays in the source job. A new job is created for every other group
  (`JobStore::create`, next key with the same `key_prefix`):
  - copied: `title` (a short summary of the group or the first task title may be appended, left to the
    implementer), `kind`, `priority`, `requirement`, `spec`;
  - moved: the tasks in the group. Task keys are renumbered under the new job's key
    (SF-1-3 → SF-2-1) and `depends_on` is rewritten to match;
  - `split_from: Some(<source job key/id>)`; a `split_into` list and an event are written on the source job;
  - the new job is `Stage::Development`, `JobState::Waiting` → it enters the normal queue and starts when
    a slot frees up.
  - The source job also counts as approved and moves to development.
- **Keep as one job:** the proposal is cleared and development starts as with a normal approval.
- A split job is not merged with another job; there is no undo (the user deletes jobs if they want).
- **Other ways out while the proposal is pending:** while the card is visible in the chat, `/approve` or
  dragging on the board (`/move`) counts as "Keep as one job" and the proposal is cleared. If a chat
  message from the user reruns the planner, the proposal is cleared and groups are recomputed when the
  planner says `done` again. If the plan's tasks change (`task_add` etc.), the pending proposal is also
  cleared.

### 5.3 Development: a fresh session per task

- The development agent is now given **a single task**. `DEVELOPMENT_HEAD` changes to: "In this session
  do only task X; read the plan with `task_show X`; dev → review → test → `commit` → `task_done`; then
  finish." The `task_next` loop goes away.
- An optional short `note` is added to the `task_done` input (e.g. ≤ 2 KB): what the next task needs to
  know (files added, interfaces changed, things to watch out for). It is saved on the task as
  `Task.note`. The prompt tells the agent to write it.
- Orchestrator:
  - Makes the job's first ready task `Active` and starts the session; the first message has the job key,
    the task key, the `note`s of the finished tasks it depends on (only those in this task's
    `depends_on` chain) and "Code from earlier tasks is committed; use `git log` / `git show` if needed."
  - On `task_done` the session is closed (when the turn ends); the slot is **not released**. If there is
    a next ready task a new session is opened, otherwise the job is `StageDone`.
  - `task_key` is written on the session record (see 5.5).
- The existing resume on answer/message (`resume_plan`) stays valid within the same task: the session
  resumed after a question/message is the last session of the task that is `Active` at that moment.
- Stuck/blocked/limit behavior does not change; a restarted job continues from the `Active` task with a
  fresh session.

### 5.4 Removing parallel mode

- Deleted: `orchestrator/parallel.rs`, `slots/merge.rs` (if nothing else uses it), `PART_SCOPE`,
  `part_message`, `PartsMode` and `PipelineSettings.parts_mode`, the `task_key` branches in the slot
  lease / token scope, the task branch logic in `teardown`, the choice in the settings card and its
  i18n keys, the related tests.
- The `partsMode` field may remain in a saved `projects.json`: serde ignores unknown fields
  (to be verified; no problem without `deny_unknown_fields`).
- A half-finished job from parallel mode continues with the sequential flow (task states are already shared).

### 5.5 Cost and token accounting

- `AgentSession.task_key: Option<String>` is added (filled for development sessions).
- Usage fix: whether `result.usage` is per turn or cumulative is verified during implementation with
  real `claude -p` output. If per turn, session usage is **summed** over turns; if cumulative, it is
  written as today. `context_tokens` keeps coming from the last assistant message; the reason it stays 0
  is found in the same investigation.
- Totals (may be computed on the server or the client, left to the implementer; sessions are the only source):
  - Task: cost + token sum of that task's sessions, session count.
  - Stage: analysis / planning / development totals.
  - Job: all sessions (must match today's `Job.cost_usd`).
- UI:
  - Cost, tokens and session count next to each task in the plan/task list.
  - Stage breakdown in the job detail; a "Split from SF-1" link on a split job, and "Split into: SF-2,
    SF-3" links on the source.
  - Dashboard cost/token panel: project analysis `runs` + sessions of all jobs in the project.
    (The running processes card already shows jobs since `c89bd55`.) The total is computed from existing
    jobs, so a deleted job's cost drops out of it (a persistent cost ledger is out of scope).
- The before/after memory cleanup card in settings (`budget_history::eval` / `EvalCard.vue`) takes a
  per-job average; split jobs (which carry only development cost) would lower it wrongly. So jobs with
  `split_from` set are excluded from those averages. No other change.

## 6. Constraints

- All prompt text sent to the agent is in English (CLAUDE.md rule); only the output language follows the
  UI language.
- Factory writes nothing outside the project (no global `~/.claude`).
- Compact UI (tight padding/gap, small controls).

## 7. Left to implementation

- The data shape of the split proposal and the API endpoint names; how the new job title is derived.
- Whether totals are computed on the server or the client.
- The `note` size limit and the exact rule for which notes go into the first message (suggested: the
  `depends_on` chain).
- UI layout details (following the existing component patterns).

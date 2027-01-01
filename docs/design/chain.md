# User-defined chain (PR, merge, script and wait nodes): design

Date: 2026-12-24

Previous step: the Test stage.

## 1. Purpose and rationale

Where a job goes after Development (and Test, if enabled) differs from project to project:

- **Hobby project:** tests passed → merge into main → my own script runs `git pull` on the server over ssh → done.
- **Company project:** tests passed → open a PR → done (approval and merge of the PR happen in the company's own flow; SF's job ends).
- **Project with team approval:** tests passed → someone on the team gives test approval in Jira; if approved, go to the next node; if rejected, back to development.

The user defines these links **themselves**: each node is a prompt (an agent does it), a script (a command runs), a built-in action (open PR, merge), or waits for an external state. The failure rule is the same as in the Test stage.

No framework such as LangGraph/LangChain is **used**: SF's Rust state machine (`jobs/rules.rs`), approval waiting, session resume and send-back mechanism (`jobs/gate.rs`) already exist; what is missing is a node format the user can define.

## 2. Goals / non-goals / what counts as failure

Goals:
- One chain per project; a node list edited **through a form** under Settings > Process (add / edit / delete / reorder).
- Node types: **Prompt**, **Script**, **Open PR**, **Merge**, **Wait**.
- Each node's outputs are picked from a dropdown: another node, Development, Done or Stop. The data model is a graph (back edges are possible).
- The failure rule is the same for all nodes (the `gate` shared with Test): if the output is "Development", in full auto the job returns to development with a fix task (project round limit N); otherwise the job stops at the node and a "Send to development" button appears. After development finishes, the job returns to the chain (passing through Test if enabled) and the chain runs from the start (§9.1).
- The Wait node checks the external state itself **every 2 minutes** (no webhook: SF runs on the user's computer and cannot be reached from outside).
- The job remembers the external item it came from (Jira item / GitHub or GitLab issue, etc.) and the PR that was opened.

Non-goals (not in this design):
- A visual node editor (option C). The data model is ready for it, but it is out of scope here.
- Writing the chain into the project as a file (YAML): SF files must not enter git history.
- Webhooks, parallel branches (two nodes at once), a different chain per job, placing the chain before Development.
- Merging the PR through the API from SF (in a company flow, merging is the PR's own process).
- A memory distillation link (may become a chain node later).

Counts as failure:
- A job in a Wait node holds a slot for days.
- Because of the chain, SF files enter the project or its git history, or the project's `.gitignore` changes.
- The agent gets into an infinite loop and burns tokens (the round limit must stop this).
- Tokens leak to the frontend or into the agent environment.

## 3. Constraints

- CLAUDE.md rules: every prompt/schema text SF sends to Claude is English; prompt text written by the user is passed as is (user content). Project files do not enter git history; nothing is written to the global `~/.claude`.
- The chain definition is stored in SF's project record (next to `PipelineSettings`).
- Integration tokens stay in `secrets.json` (`integrations/secrets.rs`) and are not returned to the frontend.
- Compact UI, i18n tr + en. Work happens on the main branch, with a commit at the end of each task.

## 4. Chosen approaches

| Topic | Options | Chosen | Why |
|---|---|---|---|
| Where the chain is defined | A) form + node list in Settings; B) YAML in the project; C) visual editor | **A** | Same place as the existing settings, nothing enters git, fastest to build; the model is a graph, so C can be added on top later. B's real advantage (versioning with the code) is gone because of the git rule. |
| Failure behaviour | only notify / return to development | **In full auto return to development (N rounds), otherwise stop at the node + button** | |
| Tracking external state | webhook / periodic check | **Check every 2 minutes** | A webhook cannot reach a locally running SF. |
| Who opens the PR | a) built-in "Open PR" node (integration API); b) Prompt node + `gh` | **a**, the Prompt node remains for special cases | `git` alone cannot open a PR; the connections already exist in SF; the PR number is reliably recorded on the job and the Wait node tracks it; no tokens spent. |
| Merge | built-in / prompt | **Built-in "Merge" node** | The "merge into main" step of the hobby flow is agentless and deterministic. |

## 5. Concepts and data model

### 5.1 Chain definition (project setting)

`PipelineSettings.chain: Vec<ChainNode>` (empty = no chain, current behaviour).

```
ChainNode {
  id: String,              // stable identity (output references survive reordering)
  name: String,            // name given by the user: "Merge into main", "Deploy to server"
  kind: NodeKind,
  on_pass: Target,         // not used by the Wait node (it has a mapping)
  on_fail: Target,
}
Target = Node(id) | Development | Done | Stop
NodeKind =
  Prompt  { prompt: String, model/effort: project Development setting (can be overridden on the node), allowed_commands: Vec<String> }
  Script  { command: String, timeout_minutes: u32 }
  OpenPr  { target_branch: String (empty = default branch), draft: bool }
  Merge   { target_branch: String (empty = default branch), push: bool }
  Wait    { source: WaitSource, rules: Vec<(value: String, target: Target)>, timeout_hours: Option<u32> }
WaitSource = PrState | ExternalIssueStatus
```

- `Stop` = the job stops at the node (Blocked) and the user decides.
- Default outputs: `on_pass` = the next node in the list (Done for the last node), `on_fail` = Development.
- Validation: ids are unique, `Node(id)` targets must exist, a node cannot point back to itself with `on_pass`, Wait must have at least one rule. A cycle (A→B→A) must only be possible through a Wait node (otherwise it is an infinite loop without the 2 minute wait). All are 422.

### 5.2 Entering the chain

If the chain is not empty, the job enters `Stage::Chain` after Test (after Development if Test is off); the first node is the first in the list. This transition follows the existing "Test → Done" / "Development → Done" Auto/Manual setting (with a chain the label becomes "Test → Chain"). The chain ends with `Done`/`Stop`; `Done` → job Done.

Additions to `Job`: `chain_node: Option<String>` (current node), `chain_runs: Vec<NodeRun>` (node, round, result, summary/output tail, time; similar to `CheckRun`, and `CheckRun` is generalised if possible), `pr: Option<PrRef>` (provider, connection, repo, number, url), `external: Option<ExternalRef>` (§5.4).

### 5.3 How each node type runs

- **Prompt:** a fresh agent session in the slot worktree. The system instruction is English (written by SF), the user's prompt text is added as the task. The agent reports the result with the `node_result { passed, summary }` tool (the `test_report` pattern from Test). Bash: only the `allowed_commands` prefixes on the node + project `agent_commands`; others go through the existing permission flow. Model/effort: the project's Development setting, changeable on the node.
- **Script:** in the slot worktree, with the existing slot command environment (`command_env`: env lines + `SF_PATH`, `SF_DB`) plus `SF_JOB_KEY`, `SF_BRANCH`, `SF_TARGET_BRANCH`, `SF_PR_URL` (if any). Exit code 0 = passed. The tail of the output is written to `NodeRun`. Timeout = failed. Placeholders are expanded by the same rules as slot commands (`{path}` → `${SF_PATH}`).
- **Open PR:** the job's branch is pushed to the remote (`git push -u origin sf/<key>`; the user's git credentials), then the PR is opened through the API of the project's repository connection (GitHub / GitLab / Bitbucket / Azure). Title: the job title; body: spec summary + task list + test report summary (in the UI language). `PrRef` is written to the job. If a PR already exists, no new one is opened and the existing one is recorded. A push or API error = failed.
- **Merge:** the target branch is updated in the worktree and the job branch is merged (ff if fast-forward is possible, otherwise a merge commit); if `push` is on, the target branch is pushed. Conflict = failed (report: the conflicting files; the output is usually Development → the agent resolves the conflict).
- **Wait:** the slot is **released**. The source is read every 2 minutes:
  - `PrState`: `open | approved | changes_requested | merged | closed` (mapped per provider).
  - `ExternalIssueStatus`: the status name of the job's linked external item (Jira status, GitHub issue open/closed, etc.).
  When the value matches one of the rules (case insensitive), the job goes to that target. With no match it keeps waiting. When `timeout_hours` expires, `on_fail`. A read error (network, token) does not fail the job: an event is written and it is tried again on the next cycle; consecutive errors show as a warning in the UI.

Slot: Prompt / Script / Open PR / Merge nodes need a slot. When the job leaves Wait for a node that needs a slot, a slot is leased again and the worktree is set up from the job's branch (the existing lease/queue rules apply; with no free slot the job is "Waiting for a free slot").

### 5.4 The job's external item

`ExternalRef { provider, connection_id, item_id, key, url }`. Filled automatically for an imported job; for a manually created job it can be linked from the job detail (search/select from the connected integrations). If a job without an external item reaches a Wait node that uses `ExternalIssueStatus`, the node fails (`on_fail`), with the event "This job is not linked to an external item".

### 5.5 Failure and send-back

`jobs/gate.rs` is generalised: a node's failed result goes to its `on_fail` target.
- Target **Development**: if the `test_failure_to_development` setting (its label becomes "Failure → Development") is Auto and the round limit is not reached, a fix task (from the report, in the UI language) is added and the job returns to development; otherwise the job stays Blocked at the node, with a "Send to development" button. When development finishes, the job returns to the chain (passing through Test if enabled) and the chain runs again **from the first node** (§9.1). The round counter is shared with Test.
- Target **Stop**: Blocked; buttons "Retry" (same node), "Send to development", plus a manual move from the stage menu.
- Target **another node / Done**: goes there directly.

## 6. UI

- **Settings > Process > Chain** card: node rows (name, type badge, "pass → …", "fail → …"), up/down, edit, delete; "+ Add node" opens the fields for the type (Prompt: text + allowed commands + model; Script: command + timeout; Open PR: target branch + draft; Merge: target branch + push; Wait: source + "value → target" rules + timeout). Validation errors are shown on the row on save. Compact design.
- **Job board:** a "Chain" column if there is a chain; the job card shows the current node's name.
- **Job detail:** a "Chain" tab: node order, the latest runs of each node (result, summary/output, time), for Wait the last check time and the value read, the PR link, the external item link (link/change). Buttons: "Retry", "Send to development".
- In the cost breakdown, Prompt nodes appear as the "Chain" stage.

## 7. Integrations (writing and reading state)

Additions to the existing `integrations` module (only what is needed):
- GitHub / GitLab / Bitbucket (Cloud + Server) / Azure DevOps: open a PR, find an existing PR (source branch → target branch), read the PR state (approval/changes requested/merged/closed).
- Jira (+ GitHub/GitLab issue, Azure work item): read the status name of a single item. Trello: the list name counts as the status (if feasible; if not, it is marked out of scope).
- The required token scopes are added to the hint on the connection screen (write scope is needed).
- Which connection the project uses as its "repository connection" is chosen in the project settings (the repo mapping is suggested from the origin URL).

## 8. Implementation order (two suggested phases)

1. **Chain engine + Prompt / Script / Merge nodes + Settings card + job detail tab.** The hobby flow works end to end.
2. **Open PR + Wait node + external item linking + the 2 minute check loop + the write/state endpoints of the integrations.** The company and team approval flows.

## 9. Clarifications after review

1. **Return point from development to the chain:** instead of "returns to the node where it stopped", **the chain runs again from the start (the first node)**. Reason: for a PR rejected at Wait, the new commits must be pushed (the Open PR node finds the existing PR, pushes the branch and does not open a new PR); when a Script deploy fails, the merge must include the new fix. So nodes are written to be re-runnable (idempotent): Open PR → use the existing PR + push; Merge → if there is no new commit, "already up to date" = passed.
2. **Content of the fix task:** `gate::fix_task` is generalised: the source is a `NodeRun` (Prompt: the agent's summary; Script: the tail of the output; Merge: the conflicting files). For rejections coming from Wait (phase 2), the source is the PR review comments (read from the provider) or the latest comments of the external item + the status name.
3. **Multiple repos:** Merge and Open PR run separately **for every repo** that has commits on the job branch; `Job.prs: Vec<PrRef>` (one per repo). Wait/`PrState`: for `approved`/`merged` **all** PRs must match; for `changes_requested`/`closed` **any one** is enough. `SF_PR_URL` is a space-separated list. The repository connection is chosen per repo (suggested from the origin URL).
4. **Where Merge runs (safety):** Merge is done in the slot worktree, at the tip of the target branch (detached); the user's working copy is **never** touched by force.
   - `push` on: the result is pushed to the remote target branch (the ssh + `git pull` of the hobby flow pulls from the remote). If the remote has moved ahead, first fetch + merge again; if that also fails, failed.
   - Local target branch: if it is not checked out in another worktree, the ref is moved forward. If it is checked out in the main folder, `git merge --ff-only` runs there only if the working copy is **clean**; if it is dirty, the local branch is not updated and the event "local main was not updated: the working copy has uncommitted changes" is written (the node still passes, because the remote is up to date).
   - If `push` is off and the local branch cannot be updated: failed (with a clear message).
5. **Importing a job from an external item** does not exist today (the settings screen only lists items). Scope: phase 2 has **manual linking** from the job detail; a "create job from external item" flow is separate work.
6. **Releasing the slot at Wait:** the "delete branch" step of the cleanup policy is **not applied** when releasing the slot here; the local branch stays (the worktree may be removed). When a slot is leased again, the worktree is set up from the local branch.
7. **A Prompt node may change code:** the agent gets the `commit` tool ("<KEY>: <node name>"). If the working tree is dirty when the node finishes, the node fails ("uncommitted changes"). Later Merge/PR nodes naturally include these commits.

## 10. Left to the implementer

Module/file split, how `CheckRun` is generalised, the internal structure of the check loop (single task, per-project queue, error backoff), details of the provider API endpoints, the exact format of the PR body, UI layout details (as long as it stays compact), event texts.

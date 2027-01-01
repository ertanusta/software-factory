# Filling memory from an existing project (seeding): design

Date: 2026-12-26

Related: [project-memory.md](project-memory.md) (project job memory). This document builds on it;
concepts defined there (note kinds, distill queue, checks, masking, search) are not explained again.

## 1. Purpose and why

The memory fills only from jobs finished in SF (distilling), and "filling from history" only looks at
old `Done` jobs in SF. When you add an existing project to SF there are no jobs in SF, so the memory
starts empty; in the first weeks the agents do not know the decisions the project made before or the
pitfalls it fell into.

The request: when a project is added, an automatic fill that extracts notes from the project's
**documents** (plans, specs, README, ADRs, CLAUDE.md) and **git history** (commit messages, PR
descriptions and review comments); **by asking the user**, in two places (A + B):
- **A, before starting:** SF asks, the user picks the sources and starts it.
- **B, before writing:** the extracted notes do not go into memory right away, they land in a
  suggestion list; the user approves, edits or discards them one by one or in bulk. Only an approved
  note enters the memory (search).

## 2. Goals / non-goals / what counts as failure

Goals:
- A card after project analysis finishes: "Fill memory from the existing project?" Source choice
  (Documents / Git history), estimated package count, Start / Not now.
- The same action can be started later from the Project > Memory page (e.g. for PRs after a
  connection is added).
- Extracted notes are written as **suggestions** (they do not enter search). In the "Notes from the
  project" list on the Memory page each note has Approve / Edit / Discard; plus "Approve all" and
  "Discard all". An approved note becomes active with a mark that shows its source (the "project"
  badge in the UI).
- Only lessons that will help in other jobs: `decision`, `pitfall`, `reuse`, `review_finding` (from
  PR review comments). No `summary` and no `test_finding`.
- Pause / resume / retry a failed package; progress on the queue screen.
- Running again does not process the same source twice (the processed document version and PR number
  are kept).

Non-goals:
- Turning the project's structure/stack into notes: that is already in the project analysis's
  `PROJECT.md`. A note that describes structure is a failure (see below).
- Reading the code itself to extract notes (only documents + git history).
- An agent that roams on its own with tools (approach 2, not chosen).

Counts as failure (even if it works):
- Writing folder structure, stack, or "module X does Y" summaries as notes.
- Writing a plan/roadmap from a document as if it were a decision (a plan not carried out is not a
  decision).
- Secrets or personal data getting into a package or a note.
- Running without the user starting it; eating quota in a way that disrupts daytime jobs.
- An unapproved suggestion entering search, an agent prompt or a rule proposal.
- The same lesson written again in every package (seed notes repeating each other).

## 3. Constraints

- All constraints of the memory design apply: data only in `<SF_DATA_DIR>/memory/<project-id>.db`;
  nothing is written to the project's git history or tracked files; prompts are English, note text is
  English.
- Distill timing rules as they are: while there is no agent session in any project, inside the distill
  window, one distilling at a time across all of SF. Job distilling comes before seed packages.
- PR data can be fetched only if the project has a GitHub/GitLab/Bitbucket connection; otherwise the
  git source is only commit messages.
- PR descriptions and review comments are **external and untrusted text** (guardrail design,
  [guardrails.md](guardrails.md)): comments from unverifiable authors follow the
  `forward_unverified_feedback` rule; notes extracted from these sources are marked `source_tainted`
  (the existing "from external feedback" badge) and cannot replace a clean note.

## 4. Approaches

1. **The existing distill pipeline (chosen).** SF collects the documents and PRs itself and builds
   packages; the packages enter the distill queue as a new type and the existing distiller (Sonnet, no
   tools, `--json-schema`) extracts notes from them. Timing, masking, checks, 3 attempts and the queue
   screen come for free; the cost is known in advance (package count).
2. **Roaming agent.** A Claude session with read/search tools roams the project itself. It finds the
   important file on its own, but the cost is unpredictable, it can read secrets without masking, and
   the queue/pause would be written from scratch. Not chosen.

Reason for the choice: it inherits the memory's security and quota rules as they are.

## 5. Sources and packages

### 5.1 Documents
- Candidate files (for each repo/subproject, from tracked files, `git ls-files`):
  `README*`, `CONTRIBUTING*`, `ARCHITECTURE*`, `CHANGELOG*` (only the last ~200 lines), `docs/**`,
  `doc/**`, `adr/**` / `**/adr/**` / `**/decisions/**`, `CLAUDE.md` / `AGENTS.md` at the root and in
  subfolders; extensions `.md`, `.mdx`, `.rst`, `.txt`, `.adoc`.
- Excluded: SF's own files (`workspace::SF_FILES`, `.claude/**`), `node_modules`, `vendor`,
  `.worktrees`, generated/very large files (a single file > 100 KB is skipped or shortened from the
  start), binary files, license files.
- Packaging: files are filled in folder order into 40,000-character packages; each file goes in with
  its heading (repo:path). One package = one queue record.
- The Claude Code auto memory on the user's machine (`~/.claude/projects/.../memory`) does **not**
  go into this source (it is already loaded in every session).

### 5.2 Git history
- **With a connection:** the last N merged PRs (default 50, 10–200 selectable on the card): title,
  description, review state and review/line comments, changed file list. 10 PRs = 1 package. Authors
  are turned into role labels (memory design §13.4). Comments from unverifiable authors do not enter
  the package if `forward_unverified_feedback` is off.
- **Without a connection:** messages of the last N commits from the default branch + changed file list
  (`git log` without `--no-merges`, so merge commit messages are included); 100 commits = 1 package.
  Uninformative one-line messages such as "fix" or "wip" are removed from the package.
- Git commands run through the pinned, read-only git runner from the guardrail work.

### 5.3 Common package rules
- Secret masking and personal data conversion come from the same helpers as job distilling.
- Similar existing notes in memory are added to the package (as in job distilling, with the §7
  search), so the distiller does not write repeats; seed notes do not repeat among themselves either
  (packages are processed in order, the notes of the previous one enter the "existing notes" section
  of the next).
- The glossary is added to the package; the distiller's glossary suggestions are added as `auto`, as
  in job distilling.

## 6. Distiller instruction and checks

- The same distiller call, with a separate English instruction and schema variant:
  - Only lessons that will be needed in other jobs and cannot easily be seen from the code itself:
    decisions that were made and still look valid (with their reason), known pitfalls and the right
    way, ready parts to reuse, bug patterns found and fixed in PR reviews.
  - Do not write structure/stack/module summaries; do not write unbuilt plans, roadmaps or TODOs as
    decisions; do not write a decision that looks old (clearly changed later).
  - At most 6 notes per package, no `summary`, kinds limited to the four in §2.
  - Each note carries its source (document path, or PR number/commit short hash), shown in the UI.
- Checks (in addition to the existing ones): is the kind allowed; do the file links exist in the
  current tree (if not, the link is dropped, the note is not rejected); `replaces` only on `auto`
  notes of the same seeding run or not at all (it cannot replace clean user/job notes); the personal
  data check as it is.
- After 3 failed attempts the package is `failed`; it is retried from the UI.

## 7. Data model changes

- New value for `notes.status`: `proposed` (excluded from search, health counts, scorecard and rule
  proposals). Approve → `active`; Discard → permanently deleted (a suggestion has not entered the
  memory yet; it is the user's explicit action). Edit → text/kind/tags change, it stays a suggestion
  (or "Save and approve").
- New value for `notes.origin`: `seed`. `job_id` is empty; `job_key` shows the source (`DOC`,
  `PR#123`, `GIT`). Scorecard, retiring and suspect marking follow the same rules as `auto` notes (a
  seed note shown in 5 jobs and never found useful is retired).
- For the note source, `note_sources` (or a `source_ref` column on the note):
  `doc:<repo>:<path>@<blob>` / `pr:<n>` / `commit:<sha>`; the implementer chooses.
- `distill_queue` must be able to carry non-job records: record type `job` | `seed`, and for a seed
  record the package definition (source type + item list: document paths and blob hashes / PR numbers
  / commit range). The existing "job_id unique" constraint is solved with a separate key for seed
  records.
- `seed_runs`: run id, chosen sources, N, start/end, state (running / paused / finished), package
  counts. `seed_seen`: processed document (repo, path, blob hash) and PR number / commit sha; these
  are skipped on a rerun (if a document changed its blob hash differs and it is processed again).

## 8. Flow and interface

1. The project is added and project analysis finishes. If memory is on and there is no `seed_runs`
   record for the project, a compact card appears on the project page (below the analysis summary):

   ```
   Fill memory from the existing project
   Decision, pitfall and reuse notes are extracted from documents and git history.
   [x] Documents       23 files · ≈4 packages
   [x] Git history     last [50] PRs · ≈5 packages      (no connection: last [200] commits · ≈2 packages)
   Processed while no agent is running, inside the distillation window.
   [Start]  [Not now]
   ```
   "Not now" closes the card (remembered per project); the action can always be started from the
   Memory page.
2. Start → packages are built and queued. Under Memory > Distillation queue there is a "filling from
   the project" group: progress (n/m packages), pause/resume, retry a failed one.
3. As notes are written they collect in the "Notes from the project" card on the Memory page (count
   badge, also linked from the card on the project page). Each row: kind, text, source (document path /
   PR number), the "from external feedback" badge if any; Approve / Edit / Discard. At the top
   "Approve all" / "Discard all". An approved note moves to the normal note list with the "project"
   badge. Pending suggestions enter the "existing notes" section of later packages (to prevent
   repeats), but never reach agents by any route.
4. The "Fill memory from the existing project" button on the Memory page opens the same card (rerun:
   only new or changed sources; the card says so with counts, "3 new files, 12 PRs").
5. Settings: no separate switch; if memory is off, the card does not appear either.

The UI follows the compact design rule; labels are tr/en.

## 9. API (draft)

- `GET /api/projects/{id}/memory/seed`: estimate for the card (source counts, package estimate,
  whether there is a connection, last run state, whether the card was closed).
- `POST /api/projects/{id}/memory/seed`: start with `{ docs: bool, git: bool, limit: n }`.
- `POST /api/projects/{id}/memory/seed/pause|resume|dismiss`.
- `GET /api/projects/{id}/memory/seed/proposals`; `POST .../seed/proposals/{nid}` (`approve` |
  `discard`, optionally edited text/kind/tags); `POST .../seed/proposals/bulk`
  (`approve_all` | `discard_all`).
- The queue endpoints (`queue`, `retry`) also return/accept seed records.
- State-changing requests go through the existing Origin check.

## 10. Clarifications (design decisions)

1. **Replacing (`replaces`):**
   - A seed package may point with `replaces` only to (a) pending suggestions of the same run or
     (b) approved `seed` notes from earlier runs of the same source (same document path / same PR).
     Never to clean job or user notes.
   - (a) If a pending suggestion is replaced, the old suggestion is **deleted** (it never entered the
     memory; it does not become `superseded`, so it does not fall into archive search either).
   - (b) If an approved note is replaced, the new note arrives as a suggestion and its row says
     "replaces M-12"; when the user approves, the old note becomes `superseded`. If it is discarded,
     the old note stays as it is.
   - `proposed` notes are always excluded from search (archive included), health counts, scorecard and
     rule proposals.
   - Later job distilling can replace active `seed` notes like `auto` notes (same `replaces` rule).
   - For this, notes carry the run id (`seed_run_id`) and the source link (§7 `source_ref`).
2. **Taint spread:** **Pending suggestions** that enter the "existing notes" section do not spread
   taint; only the `source_tainted` mark of active (approved) notes spreads under the existing rule.
   Also, within a run document packages are processed before git packages. Notes from PRs are always
   `source_tainted`; those from commit messages are clean (the project's own history).
3. **Azure DevOps:** included because it has an existing integration; listing merged PRs is added to
   the Azure client too. A repo without a connection uses commit messages.
4. Small decisions: an edited seed note stays `seed` (does not become `manual`); the N limit is per
   repo, the PR key is (repo, number); a package is written to `seed_seen` only when it finishes
   successfully; projects already in SF (with no `seed_runs`) also get the card once; "Approve
   all/Discard all" covers all pending suggestions shown in the list at that moment; "Not now" is
   stored in the project settings.

## 11. Left to the implementer

- The full list of document candidate patterns and the strategy for shortening large files.
- A separate table or a column for `source_ref`.
- How the queue table carries seed records (a separate table is also fine).
- Fetching PR data per provider (the existing integration clients are extended).
- Precision of the package estimate (an approximate number is enough).

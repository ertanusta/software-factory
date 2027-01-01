# Project job memory (distill + search + upkeep): design

Date: 2026-12-24

The model is the job memory of an earlier project.

## 1. Purpose and why

The lessons of a job finished in SF (Product/user decisions, pitfalls that were caught, test and
review findings) stay in the job record and do not carry over to the next job. A new job asks the same
question again and can make the same mistake again. Claude starts from zero in every session.

The fix is a "craftsman's notebook": a few **short, self-contained notes** are extracted from a
finished job (distill), later jobs get only the 3 most relevant notes at most put in front of the
agent during analysis, planning and fixes (search), and notes get a scorecard as they are used and are
weeded out on their own (upkeep).

A memory note is a **hint**, not an order: if a note conflicts with the code or a rule, the code and
the rule win. The agent first checks the note against the code.

## 2. Goals / non-goals / what counts as failure

Goals:
- Each project's memory is **separate**. No sharing between projects.
- Memory lives **in a database**: SQLite, one file per project.
- Automatic distilling when a job becomes "Done"; adding/editing/deleting notes by hand; distilling a
  job again.
- Analysis, planning and fix rounds search the memory; development does not search, it reads the
  "From memory" line in the plan.
- Scorecard (useful/irrelevant), retiring, superseding with a newer note, rule proposals.
- A Memory screen on the project page and a Memory tab in the job detail.

Non-goals (not in this design; next steps in §10):
- A trust index. A separate design topic.
- Local semantic search and reranking models (llama.cpp + multilingual-e5-small +
  bge-reranker; ~730 MB). The search pipeline leaves room for them, but the first version works
  without them.
- Nightly code comparison of suspect notes, a measurement set of trial questions.
- Moving the rest of SF's data (projects, jobs, settings) to SQLite. The database layer is built ready
  for it, but the move is separate work.
- A shared pitfall pool across projects.

Counts as failure (even if it works):
- Every memory search call returning 3 notes (forcing notes on the agent sends it the wrong way;
  "no relevant history" is a normal answer).
- Notes written long like a story, or a job's own notes showing up in that job's search.
- Memory data written into project files (anywhere that could enter git history).
- Secrets (token, password) or personal data getting into notes or the distill package.
- Distilling that eats the user's Claude quota in a way that disrupts daytime jobs.
- A note being permanently deleted or turned into a rule without the user's approval.

## 3. Constraints

- CLAUDE.md rules: every prompt, system prompt and JSON schema description sent to the agent is
  **English**. Notes are also stored in English (plans and searches are English). A job-specific
  Turkish term stays in parentheses. UI texts are tr/en i18n.
- Nothing SF writes enters the project's git history: the database file is not in the project, it sits
  under `SF_DATA_DIR`. The file written when a rule proposal is approved must be one of the places SF
  already hides (`workspace::SF_FILES`).
- The user's global `~/.claude` is not written to. The existing
  `memory_audit`/`memory_lint`/`memory_guard` (Claude Code auto-memory checks) are **separate** from
  this design and do not change.
- Agents reach the memory only through SF's MCP tools (`sf mcp`); the token scope follows the existing
  `TokenScope` rules (only its own project, its own job).
- Embedded SQLite on the Rust side (`rusqlite`, `bundled` + FTS5); no separate database server.

## 4. Approaches

| | A. Only memory in SQLite (chosen) | B. All SF data to SQLite first | C. JSON + in-memory search |
|---|---|---|---|
| What | Memory in a SQLite file per project; jobs/projects stay in JSON | Move Store to SQLite, then build memory on top | Keep notes in JSON, search in memory |
| Pro | Independent, low risk; FTS5 trigram, counters, queue come naturally | One data layer | Zero dependencies |
| Con | Two storage formats side by side for a while | Memory is delayed by weeks; all job/test code moves | Rejected; word search, counters, queue by hand |

A database was preferred over JSON. **A** was chosen: `server/src/db.rs` (connection, WAL, schema
version/migration) is written as a general layer; jobs can move to the same layer later.

A separate file per project (instead of one file + a `project_id` column): deleting a project deletes
the file, leaks between projects are structurally impossible, backup/moving is easy.

## 5. Data model

File: `<SF_DATA_DIR>/memory/<project-id>.db` (WAL; 0600). No connection pool; one write connection per
project + read connections as needed (left to the implementer, `tokio::task::spawn_blocking`).

Tables (names are suggestions):

- `notes`: `id` (incrementing within the project, `M-<n>` in the UI), `kind`, `text` (English), `tags`
  (comma-separated topic tags), `job_id`, `job_key` (e.g. `SF-12`), `origin` (`auto` | `manual`),
  `status` (`active` | `retired` | `superseded` | `suspect`), `superseded_by`, `created_at`,
  `updated_at`, `useful_count`, `irrelevant_count`, `shown_count`.
- `note_files`: `note_id`, `repo` (relative root for multi-repo), `path`.
- `notes_fts`: FTS5 virtual table, `tokenize='trigram'`, `text` + `tags` (also catches Turkish
  suffixes and file names).
- `note_uses`: `note_id`, `job_id`, `stage`, `query`, `at`, `verdict` (`useful` | `irrelevant` | null).
- `distill_queue`: `job_id` (unique), `state` (`queued` | `running` | `done` | `failed` |
  `skipped`), `attempts`, `last_error`, `queued_at`, `finished_at`.
- `glossary`: `term` (Turkish), `english`, `note`, `origin` (`auto` | `manual`).
- `rule_proposals`: `note_id`, `state` (`open` | `accepted` | `kept_as_note` | `dismissed`), `at`.
- `meta`: schema version.

Note kinds (six kinds):

| Kind | Meaning | Limit |
|---|---|---|
| `pitfall` | A trap in the code, data or flow, and the right way | ≤ 400 characters |
| `decision` | A user/Product decision that also binds other jobs | ≤ 400 |
| `summary` | What the job did; exactly one per job | ≤ 300 |
| `reuse` | A ready part: "don't write this from scratch, it is there" | ≤ 400 |
| `review_finding` | A bug found and fixed in PR review or in Wait rejections | ≤ 400 |
| `test_finding` | A bug found and fixed in the SF Test stage or in external test approval | ≤ 400 |

## 6. Distilling (how the memory fills)

1. **Queuing:** When a job becomes `Done` (automatically or by hand) it is added to `distill_queue`.
   A deleted job, a job left "Stopped" or one cancelled by hand is not distilled. If the project
   setting `memory.enabled` is off, it is not queued.
2. **Timing:** The orchestrator looks at the queue every 2 minutes. All of these are needed to start:
   - **No agent session running at that moment** in the project (no agent in the slots). SF has no
     quota measurement, so this is used instead of a "70% quota" rule.
   - We are inside the distill window in the project settings. Default: **always** (if there is no
     job); option: "off-hours only" (weekdays 18:00–08:00 + weekends, local time).
   - Only one distilling at a time across all of SF.
3. **Package:** SF prepares a single text package (40,000 characters at most; if it does not fit,
   sections are shortened from the end):
   - The job's request text, analysis/spec, plan, tasks (title + status + plan summary)
   - Test reports and fix rounds (`CheckRun` reports, failures)
   - Chain node results; PRs and review comments; status and comments of the linked external record
     (from Wait reads; comments from unverifiable authors follow the `forward_unverified_feedback`
     rule)
   - Job event history (summary)
   - Changed files: for the job's branch, the `merge-base..tip` file list and `--stat` (each repo)
   - Glossary
   - Similar older notes in memory (with the §7 search, using the job's changed files + request text)
   - Secrets are masked before they enter the package (existing masking helpers; token, password,
     URL userinfo).
4. **Distiller:** `claude -p`, model Sonnet, no tools (the package is in the prompt), structured
   output with `--json-schema`. Instruction (English): write only lessons that will be needed in
   another job; no stories; no personal data or secrets; at most 6 notes, exactly one `summary`; each
   note is self-contained; if it corrects an existing note, `replaces: M-<n>`; glossary suggestions
   for new terms.
5. **Check:** SF checks the output: kind valid, exactly one `summary`, length limits, at most 6 notes,
   file paths among the files the job actually changed, `replaces` points to an existing active note.
   If it is wrong, the errors are listed and a fix is requested by resuming the same session. After 3
   failed attempts the queue record becomes `failed` (can be retried from the UI).
6. **Write:** Notes are written in one transaction; the old ones named by `replaces` become
   `superseded` (withdrawn from search, not deleted). Glossary suggestions are added as `auto` (a
   hand-entered translation of the same term is left alone).

Two more ways of filling:
- **By hand:** Notes are added/edited/deleted from the Memory tab in the job detail. "Distill again"
  replaces that job's `auto` notes with new ones, `manual` notes stay.
- **Filling from history:** A button on the Memory screen queues old jobs that are already `Done` in
  SF (newest to oldest). Off by default; the user starts it and can pause it.

## 7. Search (funnel)

Input: a 1–2 sentence question in English ("what am I doing, what kind of trap am I looking for"),
optional file paths and a kind filter. The job's own notes do not enter the result.

1. **Collect candidates** (40 at most):
   - Same file: the files given, via `note_files` (exact match scores high, same folder low).
   - Word: FTS5 trigram; Turkish terms in the question are also expanded to English with the glossary.
   - (Next step) Meaning: a local embedding model. The interface is built now with an abstraction
     like `CandidateSource`; the first version does not have this source.
2. **Scoring:** source scores are added up; `pitfall` and `reuse` move up, `decision` and `summary`
   down; notes older than a year and notes with a high `irrelevant` ratio move down; `suspect` notes
   come back with a "check against the code first" warning.
3. **Narrowing:** at most 2 notes from the same job, at most 8 candidates.
4. **Final cut:** Haiku ("Would this really change something in this job?"), structured output with at
   most 3 notes or none. If Haiku does not answer, the first 3 notes in the ranking (those above the
   score threshold) are returned.
5. **Archive:** if no note comes out, `retired`/`superseded` notes go through the same funnel and are
   marked "from archive".

The result reaches the agent with note number, kind, text, related files, source job and (if any) a
warning. Every returned note is written to `note_uses`.

## 8. Who uses it, and when

MCP tools (`sf mcp`, `tools_for` by stage):
- `memory_search(question, files?, kinds?)`: Analysis, Planning, fix rounds (including development
  sessions opened with Test/chain fix tasks). At most 2 searches per session.
- `memory_feedback(note_id, verdict)`: the searching session marks every returned note `useful` or
  `irrelevant`. "Useful" only if the note really changed something.

Prompt changes (English):
- Analysis and Planning: "Before finalizing, search project memory for similar past work…" A
  `From memory:` line at the end of the plan: which note, what it changed; a relevant pitfall becomes
  a test item. If there are no notes, the line is "none".
- Development: does not search; reads the `From memory:` line in the plan and follows it.
- Fix rounds: search for whether the cause of the finding has been seen before.

## 9. Upkeep (how the memory stays clean)

- **Scorecard:** `memory_feedback` updates the counters.
- **Retire:** an `auto` note shown in at least 5 separate jobs and never found useful becomes
  `retired`. `manual` notes are not retired.
- **A newer one written:** `replaces` in distilling → the old note is `superseded`.
- **Suspect:** during distilling, if more than half of the files a note is linked to no longer exist
  in the project (deleted/moved), the note becomes `suspect` and is returned with a warning. (Nightly
  code comparison is in §10.)
- **Rule proposal:** if a note was found useful in 2 or more separate jobs, a proposal opens. The
  user: makes it a rule (added to SF's project rule file, the note is withdrawn from search) / keeps
  it as a note / deletes it. The location of the rule file is left to the implementer, but it must be
  a place hidden by `SF_FILES` and already read by every agent session.
- **Delete:** SF never deletes a note on its own, it only withdraws it from search; a withdrawn note
  is restored from the Memory health screen. Permanent deletion only when the user deletes the note.

## 10. Next steps (not in this design)

1. **Done (2026-12-29, [local-memory-models.md](local-memory-models.md)):** Local semantic search +
   reranking (llama.cpp, optional install, from Settings; if not enabled, search continues with file +
   words as it does today).
2. Measurement: trial questions (is it in the top 5) and a panel for the real useful rate.
3. Off-hours code comparison of suspect notes (at most 5 per day).
4. Trust index.
5. Moving SF job/project data to SQLite.

## 11. Interface

- **Project > Memory** (new page, compact design):
  - Search box + filters (file, kind, status); score details in the results. The final Haiku cut is
    not applied here (raw ranking).
  - Distillation queue: waiting / running / finished / failed; retry a failed one; start/pause filling
    from history.
  - Memory health: counts by status, restore a withdrawn note.
  - Rule proposals: Make it a rule / Keep as note / Delete.
  - Glossary: add / edit / delete.
  - Simple metrics: total notes, times shown, useful rate (last 30 days).
- **Job detail > Memory tab:** this job's notes (add, edit, delete, distill again) and the older notes
  this job used (with their verdicts).
- **Settings > Process:** a "Job memory" switch (on by default) and the distillation window
  (always / off-hours only).
- Note texts are shown in English; UI labels are tr/en.

## 12. API (draft)

- `GET /api/projects/{id}/memory/search?q=&files=&kinds=&status=` (raw ranking for the UI)
- `GET/POST/PATCH/DELETE /api/projects/{id}/memory/notes[/{nid}]`
- `GET /api/projects/{id}/memory/queue`, `POST .../queue/{job}/retry`, `POST .../backfill` (start/pause)
- `GET/POST/PATCH/DELETE /api/projects/{id}/memory/glossary[/{tid}]`
- `GET /api/projects/{id}/memory/proposals`, `POST .../proposals/{nid}` (accept/keep/dismiss)
- `GET /api/projects/{id}/memory/health`, `POST .../notes/{nid}/restore`
- `GET /api/jobs/{id}/memory`, `POST /api/jobs/{id}/memory/redistill`
- Agent endpoints: `POST /api/agent/memory/search`, `POST /api/agent/memory/feedback` (token scope:
  own project + own job; the job's own notes are excluded from search).

State-changing requests go through the existing Origin check.

## 13. Clarifications (design decisions)

1. **The "no running agent" condition applies to all of SF** (not only that project): there is one
   Claude quota per user. Distilling starts while no agent session is running in any project. The
   reason for waiting ("a job is running in another project", "waiting for the off-hours window") is
   kept on the queue record and shown in the UI. If a new job starts while distilling runs, the
   distilling is not cut off; the next one waits.
2. **Done again:** if a job is taken back and becomes `Done` again, the queue record returns to
   `queued` and distilling behaves like "Distill again" (that job's `auto` notes are replaced, `manual`
   notes stay). A job moved to `Done` by hand, skipping Test/chain, is also distilled (summary and
   decisions are still worth having; with no findings, no finding notes come out).
3. **Changed files are recorded at the moment of `Done`:** as the job moves to `Done` (before teardown
   deletes the branch), the `merge-base..tip` file list and `--stat` of each repo are written to the
   job record (`job.changed_files`). Distilling uses this. If there is no list (old jobs, filling from
   history, could not be obtained), the PR's file list is tried next (if linked, provider API); if
   that is missing too, distilling runs **without files**: no file links are written to the notes, the
   file check in §6.5 is skipped, and the package says "file list unavailable".
4. **Personal data:** while the package is built, comment authors' names and emails are turned into
   role labels (`reviewer-1`, `commenter-2`, the job owner `requester`); email addresses in the
   package are masked. The distiller is told "do not write personal data", and the check step rejects
   notes in the output that contain an email / known author name (asks for a fix).

## 14. Left to the implementer

- Module split (like `server/src/memory/{db,distill,search,hygiene}.rs`), `rusqlite` version,
  connection management, migration format.
- Scoring weights and thresholds (reasonable first values, constants in one place).
- Package shortening order, reuse of the masking helpers.
- Fitting the Haiku and Sonnet calls into the existing `claude -p` invocation setup; the fake
  `SF_CLAUDE_BIN` binary in tests.
- UI component layout (existing shadcn-vue patterns, compact design).

# Thin project wiki: design

Date: 2027-01-01. Status: built.

Builds on: [project-memory.md](project-memory.md), [plan-split-and-fresh-sessions.md](plan-split-and-fresh-sessions.md).

## Purpose

Every task runs in a fresh session, and every session finds its way around the code again. The wiki keeps
one short page per area of the project (where it starts, which files matter, what must hold, what else is
affected) and gives the matching page to the agent, so it searches less. **The goal is fewer tokens per
task at the same quality.** A readable overview for people is a welcome side effect.

It is inspired by Andrej Karpathy's "LLM Wiki" note, but is much smaller: no page graph, no separate upkeep
agent, no import of outside sources.

**Goals**

- Less searching at the start of development, review and planning sessions.
- No extra Claude call: pages are written by the distill call that already runs after a job.
- A result that can be measured, and a switch to turn it off.

**Non-goals (first version):** scanning the whole project up front, approval screen, editing pages by hand,
Obsidian export, graph view, semantic search over pages.

**Counts as failure:** a stale page sending an agent to the wrong place; a page problem losing a job's
notes; the wiki costing more than it saves; text from outside the project reaching a page.

## What we know

Only one finished job is on record (SF-1, 9 tasks, 9-10 December 2026):

| Stage | Cost | Share |
|---|---|---|
| Analysis | $1.68 | 7% |
| Planning | $1.03 | 4% |
| Development | $22.62 | 89% |

- Its largest development session ran 230 turns and read about 243k tokens of context per turn. That came
  from a long session, not from searching. Tasks now run in fresh sessions; no job has been measured since.
- So a wiki used only in planning could touch at most 11% of the cost. Development and review must get it.
- The saving is limited: an agent still has to read the files it changes. Expect a moderate gain, mostly in
  large projects and in areas that several jobs touch.
- The recorded numbers of that job are not exact. Token counts then held only the last turn of a session (fixed
  before this work) and left out subagents; the cost of a resumed session was counted again, because Claude
  Code reports totals from the very start of the session. Both are fixed now (`modelUsage`, `resume_base`), so
  only jobs from 2027-01-01 on can be compared.

## Approaches

1. **Thin wiki on top of the job memory (chosen):** reuses the distill call, its queue and checks, and the
   memory database. Pages appear only where jobs work.
2. Growing `PROJECT.md`: cheapest to build, but every agent reads all of it, and one large file is hard to
   keep current.
3. Full LLM wiki with an agent that maintains it: the richest result, but it costs tokens on every change
   and small mistakes spread from page to page.

## A page

```
# Refunds
Does:      Refunds an order in full or in part.
Flow:      api/refund.rs → services/refund.rs → jobs/refund_sync.rs
Files:     services/refund.rs: amount rules; jobs/refund_sync.rs: provider sync
Rules:     Amounts are stored in minor units. [M-41]
Affects:   invoices, mobile order screen
```

- At most 2,400 characters (about 600 tokens) and 8 files. English, like the notes.
- Rules and decisions must name the note (`M-12`) or job (`SF-3`) they come from.
- Not allowed: full file lists, signatures, code, line numbers, job status, personal data, secrets.
- Overview, stack and commands stay in `PROJECT.md` and are not repeated.

**Storage:** the table `wiki_pages` in `~/.softwarefactory/memory/<project-id>.db`; nothing is written to the
project. The distiller returns the fields of a page and SF writes the text, so the limits and sources can be
checked. Each file keeps its git blob id from when the page was written.

- The previous text of a page is kept, so one bad update can be undone.

## Writing pages

1. A job finishes and enters the distill queue as today.
2. The job package gets one more section: at most 2 existing pages that share files with the job, and the
   task plans with a higher limit than today's 400 characters, because plans name the entry points and
   consumers. The total package limit of 40,000 characters stays.
3. The output schema gets `pages`, 0 to 2 items, each a complete page. The instructions ask for a page only
   if the job shows how an area works, and for no statement that the package does not support.
4. SF checks each page: length, sources exist, every file exists in the repository, no personal data or
   secrets.
5. **A bad page never blocks notes.** Page errors alone do not trigger another attempt; the page is dropped.
   If the notes need a retry anyway, the page errors go along.

A job that handled external feedback (`tainted`) neither creates nor updates pages, and tainted notes are
left out of the package of a job that writes pages. Neither does a job whose agents
were ever shown a tainted note, and its own notes count as tainted as well.
Such a package also leaves out the title of a linked issue and glossary terms the user did not write, because
both can carry text from outside. What the user puts in the request or the spec counts as the user's own.

## Giving pages to agents

| Session | What it gets |
|---|---|
| Development, reviewer, tester | At most 2 pages, added to the `task_show` result |
| Analysis, planning | A list of pages (title and one line, at most 30) in the first message, and a `wiki_read` tool |
| Chain and acceptance test | Nothing |

- `task_show` is already how these agents read the task plan, so the page costs no extra turn.
- SF picks pages by files: paths named in the task plan that exist in the worktree are matched against
  `wiki_files`. Most shared files first, then the newest. No match adds nothing.
- The text says that pages are hints, and that the code and project rules win.

## Stale pages

Checked when a page is about to be given, against the files in that job's worktree, without Claude:

- A listed file is missing, or more than 30% of its lines changed since the page was written: the page is
  **stale** and is not given.
- If the old version can no longer be read from git, a changed file counts as stale.
- A stale page stays visible in the interface, marked as such. The next job that touches its files rewrites
  it. There is no separate refresh run.

## Interface

- Project settings, next to memory: a "Project wiki" switch, **on by default** (since 2027-01-01, also for existing projects). It needs memory to be on.
- Memory page: a "Wiki" tab with the page list, the page, its state, its source job, "Undo last update" and
  "Delete".

## Measuring

1. Count tokens correctly, subagents included (done).
2. Each session records which pages it got, its turns and its Read, Grep and Glob calls, subagents included.
   Searches through Bash are not counted.
3. Run a few normal jobs with the wiki off, then a few with it on. The switch also pauses page writing, so
   the first jobs with it on mostly fill the wiki; only sessions that got a page count as "with".
4. Compare per task: cost, tokens, turns, search calls, and fix rounds after review or test. Distill cost is
   included.

Keep it if the median cost per task falls by at least 10% and fix rounds do not rise. With this few jobs the
result is a direction, not proof, since tasks differ in size. If there is no clear gain, the switch stays
off and the code is removed.

## Order of work

1. Correct token counts and per-session measures.
2. Tables, page checks and the distill change.
3. Page selection, stale check, `task_show`, page list and `wiki_read`.
4. Switch and "Wiki" tab.

Step 1 is useful by itself and starts collecting the "off" numbers while the rest is built.

## Left to the implementer

Table details, the exact prompt text, how paths are found in a plan, and the look of the tab within the
existing compact style.

# Design notes

Each note explains why a part of Software Factory works the way it does. They are dated and describe the
decision at that time. Where two notes disagree, the later one is right; where a note and the code disagree,
the code is right.

| Note | Date | |
|---|---|---|
| [orchestration.md](orchestration.md) | 2026-12-08 | Jobs, slots, the `sf` tool and how agents are started |
| [plan-split-and-fresh-sessions.md](plan-split-and-fresh-sessions.md) | 2026-12-10 | Splitting a plan and running each task in a new session |
| [chain.md](chain.md) | 2026-12-24 | Steps after development: PR, merge, script, wait |
| [project-memory.md](project-memory.md) | 2026-12-24 | Notes from finished jobs and how they are searched |
| [guardrails.md](guardrails.md) | 2026-12-25 | Handling text and changes that come from outside |
| [memory-seeding.md](memory-seeding.md) | 2026-12-26 | Filling the memory from docs and git history |
| [local-memory-models.md](local-memory-models.md) | 2026-12-29 | Semantic search with two local models |
| [model-catalog.md](model-catalog.md) | 2026-12-29 | Where the list of Claude models comes from |
| [project-wiki.md](project-wiki.md) | 2027-01-01 | Draft: short pages per area, so agents search less |

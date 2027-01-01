# Software Factory

Rust (axum) backend in `server/`, Vue 3 + shadcn-vue frontend in `web/`.

## Critical rules

- **All prompts that Software Factory sends to Claude Code (`claude -p …`, system prompts,
  JSON schema descriptions, appended instructions) MUST be written in English.** Only the
  *output language* requested from the agent follows the user's UI language setting
  (e.g. "Write the markdown in Turkish"). Never write Turkish prompt text.
- Everything Software Factory writes for a project is project-scoped: `.claude/` inside the
  project folder (CLAUDE.md, PROJECT.md, subprojects/, commands/, skills/, agents/).
  Never write to the user's global `~/.claude`. **Single exception:** the Memory Manager may
  edit/delete files in the project's Claude Code auto-memory folder
  (`~/.claude/projects/<encoded-path>/memory/`) only when applying a proposal the user approved
  one by one in the UI, after backing the files up under `~/.softwarefactory`.
- Slot worktrees live inside the project folder (`<project>/.worktrees/` by default), not under
  `~/.softwarefactory`.
- Nothing Software Factory writes may ever enter the project's git history, and SF must not edit
  the project's tracked `.gitignore` either. SF hides its files (worktree folder, `.claude/PROJECT.md`,
  `.claude/subprojects/`, `sf-*` agents, the `software-factory` skill, `settings.local.json`) via the
  repo's local `.git/info/exclude` (`workspace::SF_FILES`), and copies them into each slot worktree.

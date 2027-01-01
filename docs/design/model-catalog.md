# Getting the model list from Claude Code

Date: 2026-12-29

**Goal:** when Claude Code gets a new model, SF notices it without a code change and shows it in the
model pickers.

**Approaches:**
1. **Ask the CLI (chosen):** send an `initialize` control request to a
   `claude -p --input-format stream-json` process; no prompt is sent. The `models` in the response is the
   list the account can actually use.
2. Read the `~/.claude/cache/model-catalog` file: an undocumented internal file with several copies.
3. Anthropic Models API: needs a separate API key and may not reflect the account's list in Claude Code.

**Behavior:**
- Refresh: at startup, once an hour (after 10 min on error), when the UI asks for the list and it is
  older than 10 minutes, and manually. The CLI caches its own catalog for about 1 hour, so a model can
  take 1-2 hours to show up.
- The last successful list is in `<SF_DATA_DIR>/models.json`; if that is missing too, the fallback list
  in the code.
- Stage models and the chain Prompt node use the same list; old ones are in the "Previous versions" group.
- Only effort levels the model supports can be picked (levels SF does not know are dropped).
- New model: one notification per browser, a "new" label for 7 days. The first list received does not
  count as new.
- Selected models never change on their own.
- The Opus/Sonnet 5.5 → 5.6 migration now runs once per project (`Project.models_migrated`); otherwise a
  5.5 picked from the list would be reverted at every startup.

**Out of scope:** memory, guardrail and memory audit models (`SF_*_MODEL`), default models.

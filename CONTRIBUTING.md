# Contributing

Bug reports, questions and pull requests are welcome. For anything larger than a fix, open an issue first so we
can agree on the approach before you spend time on it.

## Setup

Follow [Building from source](README.md#building-from-source). To keep test data away from your real projects, run the
server with its own port and data folder, and start the UI with the same port:

```bash
SF_PORT=7272 SF_DATA_DIR=/tmp/sf-dev ./target/debug/sf-server
SF_PORT=7272 npm run dev
```

## Before you open a pull request

```bash
cd server && cargo test && cargo clippy --all-targets
cd web && npm run build
```

Tests use a fake `claude` script, so they cost nothing and need no account.

Add a test for the behavior you change. Keep a pull request to one topic.

## Where things are

| Path | |
|---|---|
| `server/src/orchestrator.rs` | Starts agents, follows their turns, manages the slot queue |
| `server/src/jobs/` | Job model, stage rules, job API |
| `server/src/agent/` | Claude Code process, prompts, browser tools for the test stage |
| `server/src/slots/` | Worktrees, app processes, cleanup |
| `server/src/chain/` | Open PR, merge, script and wait steps |
| `server/src/guardrails/`, `server/src/permissions.rs` | Checks on outside text and agent commands |
| `server/src/memory/` | Project memory: notes, search, local models |
| `server/src/update.rs` | Update from GitHub releases |
| `server/src/integrations/` | GitHub, GitLab, Bitbucket, Azure DevOps, Jira, Trello |
| `server/src/bin/sf/` | `sf`, the command line tool and MCP server the agents use |
| `web/src/` | Vue UI |
| `docs/design/` | Why things work the way they do |

## Releasing

1. Run the checks above, then set the new version in `server/Cargo.toml` and run `cargo check` so that
   `Cargo.lock` follows.
2. Commit, tag and push: `git tag v0.2.0 && git push origin main v0.2.0`.

The tag starts `.github/workflows/release.yml`, which builds the macOS and Linux packages and publishes the
release. Installed copies offer it as an update from then on. The tag and the version must match.

## Rules

- Code, comments, logs, tests and docs are in English.
- The UI is in English and Turkish. Server messages shown to users go through `tr!("Turkish", "English")`, UI
  text through `web/src/i18n/en.ts` and `tr.ts`. If you don't speak Turkish, put the English text in both and
  say so in the pull request.
- Prompts sent to Claude Code are always in English. Only the output language follows the UI setting.
- Software Factory must not write to the user's global `~/.claude`, and nothing it creates may end up in a
  project's git history. See [CLAUDE.md](CLAUDE.md) for the details.
- Changes to guardrails or permissions need a test that shows the blocked case.

By contributing you agree that your work is licensed under the [Apache License 2.0](LICENSE).

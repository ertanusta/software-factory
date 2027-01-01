# Software Factory

Software Factory runs several Claude Code jobs at once on your own machine. Point it at a project, give it
tasks or pull in issues from your tracker, and it takes each one through planning, coding, review and
testing. You answer the questions that come up and approve the plan. What you get at the end is a tested
branch, or a pull request if you set one up.

Claude Code still writes the code. Software Factory does the work around it: queueing jobs, giving each
one its own git worktree, moving it through the stages, and stopping when it needs a decision from you.

It runs on macOS and Linux and is free to use. The project is young, so try it on something small before
you point it at a repository you care about.

## How a job runs

```
Analysis  →  Planning  →  Development                →  Test     →  Chain
questions    tasks        code, review, task tests      API, UI     PR, merge, script, wait
```

1. **Analysis.** The agent reads the code, asks about anything unclear, and writes a spec with acceptance
   criteria.
2. **Planning.** The spec is split into small tasks. By default a job waits for your approval after analysis
   and again after planning.
3. **Development.** Each task gets a fresh Claude Code session. The code is written, reviewed and tested
   before the next task starts.
4. **Test** (optional). The app is started and its API and UI are tried against the acceptance criteria. If
   something fails, the job goes back to development.
5. **Chain** (optional). You decide what happens next: open a PR, merge, run a script, prompt an agent, or
   wait for an outside approval.

Pull requests are not opened until you add an **Open PR** step to the chain, in the project's
**Settings > Process**.

## What's in it

- **Backlog and board.** Keep ideas as cards until you start them, or close them as done by hand. Analysis and
  planning can be skipped per job.
- **Parallel jobs.** Every job in development has its own worktree, called a slot. A project can have up to
  16 slots. Analysis and planning run two jobs at a time.
- **Integrations.** GitHub, GitLab, Bitbucket, Azure DevOps, Jira and Trello.
- **Project memory.** Finished jobs leave short notes behind: decisions, pitfalls, things worth reusing. Later
  jobs only see the notes that matter to them. You can also fill the memory from existing docs and git
  history; those notes are proposals until you accept them.
- **Project wiki.** Finished jobs also keep one short page per area of the project:
  where it starts, which files matter, what must hold. Agents get the pages that match their task, so they
  search less. Turn it off in **Settings > Process**.
- **Project documents.** The first analysis writes `.claude/PROJECT.md` for the agents. After five finished jobs
  the overview offers to refresh it; a project can also do that by itself (**Settings > Process**, off by default).
- **Semantic search (optional).** Two small local models find related notes even when the wording is
  different. They take about 750 MB and nothing leaves your machine. Install them from **General settings**.
  Without them, search uses file paths and keywords.
- **Screening of outside text.** PR and issue comments are checked before an agent sees them. Suspicious ones
  are quarantined, and a round started by an outside comment runs with fewer permissions.
- **Costs.** See what each task, stage, job and project cost, and pick a model per stage.
- **Review on the diff.** The **Changes** tab of a job shows what it changed. Leave notes on lines and send
  them to the agent together.
- **Not merged yet.** A finished job whose branch is not in your checked out branch carries a label, with other
  such jobs that changed the same files.
- **Autonomous mode (off by default).** After planning, everyday commands are allowed and questions are answered with the
  recommended option, without asking you. Risky or unknown commands still ask. It is a filter, not a sandbox.
- **Usage limits.** The board shows how much of your Claude limits is used. New jobs can wait once a limit
  you set is reached.
- **Notifications (optional).** The browser tells you when a job needs an answer or stops.
- **English and Turkish UI.**

## Requirements

- macOS, or Linux with glibc 2.35 or newer (Ubuntu 22.04, Debian 12)
- [Claude Code](https://code.claude.com/docs), installed and logged in
- Git
- Node.js and npm, for the browser used in the test stage

Claude usage is billed to your own subscription or API account.

Semantic search needs an Apple Silicon Mac, or Ubuntu 24.04, Debian 13 or newer with `libgomp1` and `libssl3`.

## Getting started

Install the latest release and start it:

```bash
curl -fsSL https://raw.githubusercontent.com/ertanusta/software-factory/main/install.sh | sh
software-factory
```

The files go to `~/.local/share/software-factory` and the `software-factory` command to `~/.local/bin`. If the
command is not found, that folder is not on your `PATH`; the installer prints the full path to use.

Open <http://localhost:7171> and add a project. The UI is in English; you can switch to Turkish
under the gear icon in the top bar.

On first start the server downloads Chromium in the background. The test stage uses it.

### Updating

Open **General settings** and press **Update**. Software Factory downloads the latest release from GitHub,
checks it, replaces the server, the `sf` tool and the UI, and restarts. It asks you to wait if a job is
running. Projects, jobs and settings are not touched. The version you had is kept in the `.previous` folder of
the install.

GitHub is asked for the latest version only when you open that page.

### Building from source

This needs a recent stable Rust toolchain (2024 edition) as well.

```bash
git clone https://github.com/ertanusta/software-factory.git
cd software-factory/server
cargo build --release
./target/release/sf-server
```

Use `cargo build`, not `cargo run`. The build also produces `sf`, the command line tool the agents call.

Start the UI in a second terminal, from the repository root, and open <http://localhost:5173>:

```bash
cd web
npm ci
npm run dev
```

A copy built from source is updated with `git pull` and a new build, not from the settings page.

## Configuration

| Variable | Default | |
|---|---|---|
| `SF_PORT` | `7171` | Server port |
| `SF_DATA_DIR` | `~/.softwarefactory` | Where jobs, memory and settings are stored |
| `SF_CLAUDE_BIN` | `claude` | Claude Code command |

Everything else is set in the UI.

## Security and your data

- Jobs, memory and settings stay on your machine. The code and text an agent reads go to Anthropic through
  Claude Code.
- Integration tokens are stored **unencrypted** in `secrets.json` in the data folder, readable only by your
  user.
- The server listens on `127.0.0.1` only, but it has no login. Other programs on the same machine can reach
  it. Do not expose it to the internet.
- Agents run commands on your computer. The permission rules and checks lower the risk; they do not remove it.
- Software Factory's own files in your project are hidden through `.git/info/exclude`, so they don't end up in
  your git history.

## Development

```bash
cd server && cargo test
cd web && npm run build
```

The server is Rust with axum, the UI is Vue 3 with shadcn-vue. Design notes are in `docs/design/`.
See [CONTRIBUTING.md](CONTRIBUTING.md) before you send a pull request.

## License

[Apache License 2.0](LICENSE)

Software Factory is an independent project and is not affiliated with Anthropic.

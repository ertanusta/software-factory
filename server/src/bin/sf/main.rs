//! `sf`: the Software Factory CLI that Claude Code calls from Bash.
//! Output is short and English; `--json` prints the server's JSON as is.

mod client;
mod format;
mod mcp;

use std::io::{IsTerminal, Read};

use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

use client::{Client, CliError};

#[derive(Parser)]
#[command(name = "sf", about = "Software Factory CLI for agent sessions")]
struct Cli {
    /// Print the server's JSON response as-is
    #[arg(long, global = true)]
    json: bool,
    /// Software Factory server URL
    #[arg(long, env = "SF_URL", default_value = "http://127.0.0.1:7171", global = true)]
    url: String,
    /// Agent session token
    #[arg(long, env = "SF_TOKEN", global = true, hide_env_values = true)]
    token: Option<String>,
    /// Project id (default: detected from the current directory)
    #[arg(long, global = true)]
    project: Option<String>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the current job status
    Status,
    /// Job details
    Job {
        #[command(subcommand)]
        cmd: JobCmd,
    },
    /// Ask the user questions (JSON on stdin)
    Ask,
    /// Analysis spec
    Spec {
        #[command(subcommand)]
        cmd: SpecCmd,
    },
    /// Plan tasks
    Task {
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// Set the development phase
    Phase { phase: PhaseArg },
    /// Set a short progress note
    Note {
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Save a handoff note for a fresh session (markdown on stdin)
    Handoff,
    /// Stop the job and explain why
    Block {
        #[arg(required = true)]
        reason: Vec<String>,
    },
    /// Finish the current stage
    Done,
    /// List the project's jobs
    Jobs {
        #[arg(long)]
        stage: Option<StageArg>,
    },
    /// Move a job to another stage
    Move { key: String, stage: StageArg },
    /// Approve a job waiting for approval
    Approve { key: String },
    /// Answer a job's questions (JSON [{id, answer:[...]}] on stdin)
    Answer { key: String },
    /// Run the project's unit tests in this job's slot
    Test {
        /// Appended to the test command (e.g. a test name)
        filter: Option<String>,
    },
    /// Control this job's app instance
    App {
        #[command(subcommand)]
        cmd: AppCmd,
    },
    /// Commit all changes in this job's slot (one commit per repository)
    Commit {
        #[arg(short, long)]
        message: String,
    },
    /// List the project's slots
    Slots,
    /// Assign or release a slot
    Slot {
        #[command(subcommand)]
        cmd: SlotCmd,
    },
    /// Start a browser MCP server inside DIR (internal; used by the test stage)
    BrowserMcp {
        /// Working directory for the server (created if missing)
        #[arg(long)]
        dir: std::path::PathBuf,
        /// Command and arguments to exec
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Serve the agent tools over MCP (stdio) for one stage
    Mcp {
        #[arg(long, value_enum)]
        stage: mcp::Stage,
        /// Also serve the project memory tools (memory_search, memory_feedback)
        #[arg(long)]
        memory: bool,
        /// Also serve the project wiki tool (wiki_read)
        #[arg(long)]
        wiki: bool,
    },
    /// Auto-memory tools
    Memory {
        #[command(subcommand)]
        cmd: MemoryCmd,
    },
}

#[derive(Subcommand)]
enum MemoryCmd {
    /// Claude Code PostToolUse hook: lint the memory file named in the hook JSON on stdin
    Check,
}

#[derive(Subcommand)]
enum AppCmd {
    /// Start the app (no-op if it is already running)
    Start,
    /// Stop the app
    Stop,
    /// Restart the app
    Restart,
    /// Show whether the app is running
    Status,
    /// Show the app log tail
    Logs {
        /// Number of lines (default 40, max 400)
        #[arg(long, default_value_t = 40)]
        tail: usize,
    },
}

#[derive(Subcommand)]
enum SlotCmd {
    /// Assign a slot to a job (default: first free slot)
    Assign { key: String, slot: Option<String> },
    /// Release a slot and clean it up
    Release { slot: String },
}

#[derive(Subcommand)]
enum JobCmd {
    /// Show requirement, criteria and answered questions
    Show,
}

#[derive(Subcommand)]
enum SpecCmd {
    /// Save the spec (markdown on stdin)
    Set,
}

#[derive(Subcommand)]
enum TaskCmd {
    /// Add a task (plan markdown on stdin)
    Add {
        #[arg(long)]
        title: String,
        /// Insert after this task key
        #[arg(long)]
        after: Option<String>,
        /// Comma-separated task keys this task depends on
        #[arg(long, value_delimiter = ',')]
        depends: Vec<String>,
    },
    /// List tasks
    List,
    /// Show a task (default: the active one)
    Show { key: Option<String> },
    /// Start the next ready task (or return the active one)
    Next,
    /// Mark a task done (default: the active one)
    Done {
        key: Option<String>,
        #[arg(long)]
        commit: Option<String>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum PhaseArg {
    Dev,
    Review,
    Test,
}

#[derive(Clone, Copy, ValueEnum)]
enum StageArg {
    Backlog,
    Analysis,
    Planning,
    Development,
    Test,
    Chain,
    Done,
}

impl StageArg {
    fn as_str(self) -> &'static str {
        match self {
            StageArg::Backlog => "backlog",
            StageArg::Analysis => "analysis",
            StageArg::Planning => "planning",
            StageArg::Development => "development",
            StageArg::Test => "test",
            StageArg::Chain => "chain",
            StageArg::Done => "done",
        }
    }
}

impl PhaseArg {
    fn as_str(self) -> &'static str {
        match self {
            PhaseArg::Dev => "dev",
            PhaseArg::Review => "review",
            PhaseArg::Test => "test",
        }
    }
}

fn read_stdin() -> Result<String, CliError> {
    let mut stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(CliError::Usage("expected input on stdin (pipe or heredoc)".into()));
    }
    let mut buf = String::new();
    stdin.read_to_string(&mut buf).map_err(|e| CliError::Usage(format!("cannot read stdin: {e}")))?;
    Ok(buf)
}

fn agent_client(cli: &Cli) -> Result<Client, CliError> {
    match cli.token.as_deref().filter(|t| !t.is_empty()) {
        Some(t) => Ok(Client::new(&cli.url, Some(t.to_string()))),
        None => Err(CliError::Usage("this command must run inside a Software Factory agent session (SF_TOKEN missing)".into())),
    }
}

/// For management commands (no token needed): finds the project from `--project` or the cwd.
fn project_id(cli: &Cli, c: &Client) -> Result<String, CliError> {
    if let Some(p) = cli.project.as_deref().filter(|p| !p.is_empty()) {
        return Ok(p.to_string());
    }
    let not_inside = || CliError::Usage("not inside a Software Factory project (use --project)".into());
    let cwd = std::env::current_dir().map_err(|_| not_inside())?;
    match c.get_query("/api/projects/resolve", &[("path", &cwd.to_string_lossy())]) {
        Ok(v) => v["projectId"].as_str().map(str::to_string).ok_or_else(not_inside),
        Err(CliError::Api { status: 404, .. }) => Err(not_inside()),
        Err(e) => Err(e),
    }
}

/// Turns a key (`SF-12`, case-insensitive) into a job id.
fn find_job_id(c: &Client, project: &str, key: &str) -> Result<String, CliError> {
    let list = c.get(&format!("/api/projects/{project}/jobs"))?;
    list.as_array()
        .and_then(|a| a.iter().find(|j| j["key"].as_str().is_some_and(|k| k.eq_ignore_ascii_case(key))))
        .and_then(|j| j["id"].as_str().map(str::to_string))
        .ok_or_else(|| CliError::Usage(format!("job not found: {key}")))
}

/// If a management command's 403 is because the CLI token could not be read (e.g. a different
/// `SF_DATA_DIR` in another shell), a hint is added
fn manage_hint(e: CliError, token_loaded: bool) -> CliError {
    match e {
        CliError::Api { status: 403, message } if !token_loaded => CliError::Api {
            status: 403,
            message: format!("{message} (the sf CLI could not read the server's cli-token: check that SF_DATA_DIR points to the server's data folder)"),
        },
        e => e,
    }
}

fn run_manage(cli: &Cli) -> Result<String, CliError> {
    // In an agent session (SF_TOKEN set) the CLI token is not loaded: a job agent cannot approve/move its own
    // job
    let c = Client::new(&cli.url, None);
    let c = if cli.token.as_deref().is_some_and(|t| !t.is_empty()) { c } else { c.with_cli_token() };
    let loaded = c.has_cli_token();
    run_manage_with(cli, &c).map_err(|e| manage_hint(e, loaded))
}

fn run_manage_with(cli: &Cli, c: &Client) -> Result<String, CliError> {
    let pid = project_id(cli, c)?;
    match &cli.command {
        Cmd::Jobs { stage } => {
            let mut v = c.get(&format!("/api/projects/{pid}/jobs"))?;
            if let (Some(st), Some(list)) = (stage, v.as_array_mut()) {
                list.retain(|j| j["stage"].as_str() == Some(st.as_str()));
            }
            Ok(out(cli, &v, format::format_jobs))
        }
        Cmd::Move { key, stage } => {
            let jid = find_job_id(c, &pid, key)?;
            let v = c.post(&format!("/api/projects/{pid}/jobs/{jid}/move"), Some(&json!({ "stage": stage.as_str() })))?;
            Ok(out(cli, &v, |_| format!("ok: {key} -> {}", stage.as_str())))
        }
        Cmd::Approve { key } => {
            let jid = find_job_id(c, &pid, key)?;
            let v = c.post(&format!("/api/projects/{pid}/jobs/{jid}/approve"), None)?;
            Ok(out(cli, &v, |j| format!("ok: {key} -> stage={} state={}", j["stage"].as_str().unwrap_or("?"), j["state"].as_str().unwrap_or("?"))))
        }
        Cmd::Answer { key } => {
            let body = format::parse_answers(&read_stdin()?)?;
            let jid = find_job_id(c, &pid, key)?;
            let v = c.post(&format!("/api/projects/{pid}/jobs/{jid}/answer"), Some(&body))?;
            Ok(out(cli, &v, |j| format!("ok: answers saved (state={})", j["state"].as_str().unwrap_or("?"))))
        }
        Cmd::Slots => {
            let v = c.get(&format!("/api/projects/{pid}/slots"))?;
            Ok(out(cli, &v, |v| format::format_slots(v, chrono::Utc::now())))
        }
        Cmd::Slot { cmd: SlotCmd::Assign { key, slot } } => {
            let jid = find_job_id(c, &pid, key)?;
            let v = c.post_slow(&format!("/api/projects/{pid}/slots/assign"), Some(&json!({ "jobId": jid, "slot": slot })), SLOW_SECS)?;
            Ok(out(cli, &v, |l| format!("ok: {key} assigned to slot {}", l["slotId"].as_str().unwrap_or("?"))))
        }
        Cmd::Slot { cmd: SlotCmd::Release { slot } } => {
            let v = c.post_slow(&format!("/api/projects/{pid}/slots/{slot}/release"), None, SLOW_SECS)?;
            Ok(out(cli, &v, |_| format!("ok: slot {slot} released")))
        }
        _ => unreachable!("management commands only"),
    }
}

/// Request timeout (s) for long work such as tests and slot setup/cleanup
const SLOW_SECS: u64 = 3600;

/// Returns the server JSON with `--json`, otherwise the formatted text.
fn out(cli: &Cli, v: &Value, text: impl FnOnce(&Value) -> String) -> String {
    if cli.json { v.to_string() } else { text(v) }
}

fn run(cli: &Cli) -> Result<String, CliError> {
    match &cli.command {
        Cmd::Status => {
            let v = agent_client(cli)?.get("/api/agent/status")?;
            Ok(out(cli, &v, format::format_status))
        }
        Cmd::Job { cmd: JobCmd::Show } => {
            let v = agent_client(cli)?.get("/api/agent/job")?;
            Ok(out(cli, &v, format::format_job))
        }
        Cmd::Ask => {
            let c = agent_client(cli)?;
            let body = format::parse_questions(&read_stdin()?)?;
            let n = body["questions"].as_array().map_or(0, Vec::len);
            let v = c.post("/api/agent/ask", Some(&body))?;
            Ok(out(cli, &v, |_| format!("ok: {n} question(s) asked; stop now and wait for the answers")))
        }
        Cmd::Spec { cmd: SpecCmd::Set } => {
            let c = agent_client(cli)?;
            let md = format::require_body(&read_stdin()?, "spec")?;
            let v = c.put("/api/agent/spec", &json!({ "markdown": md }))?;
            Ok(out(cli, &v, |_| "ok: spec saved".into()))
        }
        Cmd::Task { cmd } => run_task(cli, cmd),
        Cmd::Phase { phase } => {
            let v = agent_client(cli)?.post("/api/agent/phase", Some(&json!({ "phase": phase.as_str() })))?;
            Ok(out(cli, &v, |_| format!("ok: phase={}", phase.as_str())))
        }
        Cmd::Note { text } => {
            let v = agent_client(cli)?.post("/api/agent/note", Some(&json!({ "text": text.join(" ") })))?;
            Ok(out(cli, &v, |_| "ok".into()))
        }
        Cmd::Handoff => {
            let c = agent_client(cli)?;
            let md = format::require_body(&read_stdin()?, "handoff")?;
            let v = c.post("/api/agent/handoff", Some(&json!({ "markdown": md })))?;
            Ok(out(cli, &v, |_| "ok: handoff note saved".into()))
        }
        Cmd::Block { reason } => {
            let v = agent_client(cli)?.post("/api/agent/block", Some(&json!({ "reason": reason.join(" ") })))?;
            Ok(out(cli, &v, |_| "ok: blocked".into()))
        }
        Cmd::Done => {
            let v = agent_client(cli)?.post("/api/agent/done", None)?;
            Ok(out(cli, &v, |j| format!("ok: stage={} state={}", j["stage"].as_str().unwrap_or("?"), j["state"].as_str().unwrap_or("?"))))
        }
        Cmd::Test { filter } => {
            let v = agent_client(cli)?.post_slow("/api/agent/test", Some(&json!({ "filter": filter })), SLOW_SECS)?;
            let text = out(cli, &v, format::format_test);
            if v["ok"].as_bool().unwrap_or(false) { Ok(text) } else { Err(CliError::Failed(text)) }
        }
        Cmd::App { cmd } => run_app(cli, cmd),
        Cmd::Commit { message } => {
            let v = agent_client(cli)?.post("/api/agent/commit", Some(&json!({ "message": message })))?;
            Ok(out(cli, &v, format::format_commit))
        }
        // The hook command is handled inside main() and never gets here
        Cmd::Memory { .. } | Cmd::Mcp { .. } | Cmd::BrowserMcp { .. } => Ok(String::new()),
        Cmd::Jobs { .. } | Cmd::Move { .. } | Cmd::Approve { .. } | Cmd::Answer { .. } | Cmd::Slots | Cmd::Slot { .. } => run_manage(cli),
    }
}

fn run_app(cli: &Cli, cmd: &AppCmd) -> Result<String, CliError> {
    let c = agent_client(cli)?;
    let now = chrono::Utc::now;
    match cmd {
        AppCmd::Start | AppCmd::Restart => {
            let action = if matches!(cmd, AppCmd::Start) { "start" } else { "restart" };
            let v = c.post(&format!("/api/agent/app/{action}"), None)?;
            Ok(out(cli, &v, |v| format::format_app(v, now())))
        }
        AppCmd::Stop => {
            let v = c.post("/api/agent/app/stop", None)?;
            Ok(out(cli, &v, |_| "ok: app stopped".into()))
        }
        AppCmd::Status => {
            let v = c.get("/api/agent/app")?;
            Ok(out(cli, &v, |v| format::format_app(v, now())))
        }
        AppCmd::Logs { tail } => {
            let v = c.get_query("/api/agent/app/logs", &[("tail", &tail.to_string())])?;
            Ok(out(cli, &v, |v| v["text"].as_str().unwrap_or("").to_string()))
        }
    }
}

fn run_task(cli: &Cli, cmd: &TaskCmd) -> Result<String, CliError> {
    let c = agent_client(cli)?;
    match cmd {
        TaskCmd::Add { title, after, depends } => {
            let plan = format::require_body(&read_stdin()?, "task plan")?;
            let body = json!({ "title": title, "plan": plan, "after": after, "dependsOn": depends });
            let v = c.post("/api/agent/tasks", Some(&body))?;
            Ok(out(cli, &v, |t| format!("ok: {} added", t["key"].as_str().unwrap_or("?"))))
        }
        TaskCmd::List => {
            let v = c.get("/api/agent/tasks")?;
            Ok(out(cli, &v, format::format_tasks))
        }
        TaskCmd::Show { key } => {
            let v = c.get(&format!("/api/agent/tasks/{}", key.as_deref().unwrap_or("current")))?;
            Ok(out(cli, &v, format::format_task))
        }
        TaskCmd::Next => {
            let v = c.post("/api/agent/tasks/next", None)?;
            Ok(out(cli, &v, format::format_task))
        }
        TaskCmd::Done { key, commit } => {
            let v = c.post(&format!("/api/agent/tasks/{}/done", key.as_deref().unwrap_or("current")), Some(&json!({ "commit": commit })))?;
            Ok(out(cli, &v, |t| format!("ok: {} done", t["key"].as_str().unwrap_or("?"))))
        }
    }
}

/// Hook flow: `None` (exit 0) on error or uncertainty; stderr text (exit 2) if there is a finding.
fn memory_check_message(cli: &Cli) -> Option<String> {
    let mut stdin = std::io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    let mut buf = String::new();
    stdin.read_to_string(&mut buf).ok()?;
    let input: Value = serde_json::from_str(&buf).ok()?;
    let file = input["tool_input"]["file_path"].as_str().filter(|f| !f.is_empty())?;
    let body = json!({ "filePath": file, "cwd": input["cwd"].as_str() });
    let v = match Client::new(&cli.url, None).with_cli_token().post_slow("/api/memory-lint/check", Some(&body), 3) {
        Ok(v) => v,
        // Token unreadable or stale: the gate must not close silently, warning to stderr (exit still 0)
        Err(CliError::Api { status: 403, .. }) => {
            eprintln!("warning: Software Factory memory check was rejected (403): the sf CLI could not read the server's cli-token (check SF_DATA_DIR); memory lint is skipped");
            return None;
        }
        Err(_) => return None,
    };
    if v["applies"].as_bool() != Some(true) {
        return None;
    }
    let messages: Vec<&str> = v["messages"].as_array()?.iter().filter_map(Value::as_str).collect();
    if messages.is_empty() {
        return None;
    }
    let mut text = format!("Memory check: {file} has issues. Fix them now (edit the file), keep memory small and factual:");
    for m in messages {
        text.push_str("\n- ");
        text.push_str(m);
    }
    Some(text)
}

/// The gate never locks Claude up: exits only with 0 or 2, never panics.
fn run_memory_check(cli: &Cli) -> ! {
    let msg = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| memory_check_message(cli))).ok().flatten();
    match msg {
        Some(text) => {
            eprintln!("{text}");
            std::process::exit(2);
        }
        None => std::process::exit(0),
    }
}

/// Creates `dir`, changes into it and execs the command: Playwright's working root and file writes are
/// this folder instead of the slot worktree. The agent token is not passed to the child process.
fn browser_mcp(dir: &std::path::Path, cmd: &[String]) -> ! {
    let fail = |what: &str, e: std::io::Error| -> ! {
        eprintln!("error: {what}: {e}");
        std::process::exit(1);
    };
    if let Err(e) = std::fs::create_dir_all(dir) {
        fail("cannot create dir", e);
    }
    if let Err(e) = std::env::set_current_dir(dir) {
        fail("cannot enter dir", e);
    }
    let mut c = std::process::Command::new(&cmd[0]);
    c.args(&cmd[1..]).env_remove("SF_TOKEN");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = c.exec();
        fail("cannot exec", e);
    }
    #[cfg(not(unix))]
    match c.status() {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(e) => fail("cannot run", e),
    }
}

fn main() {
    let cli = Cli::parse();
    if matches!(cli.command, Cmd::Memory { cmd: MemoryCmd::Check }) {
        run_memory_check(&cli);
    }
    if let Cmd::BrowserMcp { dir, cmd } = &cli.command {
        browser_mcp(dir, cmd);
    }
    if let Cmd::Mcp { stage, memory, wiki } = cli.command {
        match agent_client(&cli) {
            Ok(c) => mcp::serve(&c, stage, mcp::Extra { memory, wiki }),
            Err(e) => {
                eprintln!("error: {}", e.message());
                std::process::exit(e.exit_code());
            }
        }
        return;
    }
    match run(&cli) {
        Ok(text) => {
            if !text.is_empty() {
                println!("{text}");
            }
        }
        Err(client::CliError::Failed(text)) => {
            println!("{text}");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("error: {}", e.message());
            std::process::exit(e.exit_code());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_arg_includes_test() {
        assert_eq!(StageArg::Test.as_str(), "test");
        assert_eq!(StageArg::Chain.as_str(), "chain");
        assert!(StageArg::from_str("test", true).is_ok());
    }

    #[test]
    fn manage_403_without_cli_token_gets_a_hint() {
        let e = || CliError::Api { status: 403, message: "This decision can only be made from the UI".into() };
        match manage_hint(e(), false) {
            CliError::Api { status: 403, message } => assert!(message.contains("cli-token") && message.contains("SF_DATA_DIR"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(manage_hint(e(), true), CliError::Api { message, .. } if !message.contains("SF_DATA_DIR")), "token loaded: unchanged");
        assert!(matches!(manage_hint(CliError::Api { status: 404, message: "x".into() }, false), CliError::Api { message, .. } if message == "x"));
    }
}

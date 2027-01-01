//! Generic Claude Code agent runner: starts the process with `stream-json` input/output, reads events
//! into the transcript and the job, tracks the session in `job.sessions`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::Utc;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, Notify};

use crate::agent::orphans;
use crate::agent::prompts::AgentStage;
use crate::agent::transcript::{TranscriptItem, Transcripts};
use crate::analysis::{describe_tool, parse_usage};
use crate::api::AppState;
use crate::jobs::model::{AgentSession, Stage};
use crate::model::{RunStatus, TokenUsage};

/// Analysis/Planning: read-only tools + `sf` MCP tools. No Bash: its definition costs thousands of
/// tokens on every request and these stages do not need it.
pub const DESK_TOOLS: &str = "Read,Glob,Grep,TodoWrite";
pub const DESK_ALLOWED: &str = "Read Glob Grep TodoWrite mcp__sf";
/// Development: editing tools, subagents + `sf` MCP tools. Every Bash command, including read-only git
/// (status/diff/log), goes through the permission tool (`permissions::approve`).
pub const DEV_TOOLS: &str = "Read,Edit,Write,Glob,Grep,Task,TodoWrite,Bash";
pub const DEV_ALLOWED: &str = "Read Edit Write Glob Grep Task TodoWrite mcp__sf";

/// Test: read tools + `sf` MCP tools only (`http`, `app`, `test`, `test_report` …).
/// No Bash, editing or subagents; anything not on the list is silently rejected.
pub const TEST_TOOLS: &str = "Read,Glob,Grep,TodoWrite";
pub const TEST_ALLOWED: &str = "Read Glob Grep TodoWrite mcp__sf";

/// Chain Prompt node: Development tools, no subagent (Task)
pub const CHAIN_TOOLS: &str = "Read,Edit,Write,Glob,Grep,TodoWrite,Bash";
const CHAIN_ALLOWED: &str = "Read Edit Write Glob Grep TodoWrite mcp__sf";

/// Permissions of the chain Prompt node: only fixed safe tools and read-only git. The node's
/// `allowed_commands` and the project commands are not given as `Bash(<prefix>:*)`: every command goes
/// through the server's permission tool (`permissions::approve` auto-approves it or asks the user).
pub fn chain_allowed() -> String {
    CHAIN_ALLOWED.to_string()
}

/// Development permissions: only fixed safe tools and read-only git (project commands via the permission
/// tool)
pub fn dev_allowed() -> String {
    DEV_ALLOWED.to_string()
}

/// `--disallowedTools` list of every agent session: no reading/writing in the SF data folder. In Claude
/// Code the `//` prefix is an absolute path; a symlinked path (e.g. macOS `/var` → `/private/var`) is
/// written in both forms.
pub fn data_dir_denied(data_dir: &std::path::Path) -> String {
    let mut dirs = vec![data_dir.to_path_buf()];
    if let Ok(c) = std::fs::canonicalize(data_dir)
        && c != data_dir
    {
        dirs.push(c);
    }
    let mut out = vec![];
    for d in dirs {
        let d = d.to_string_lossy().trim_end_matches('/').to_string();
        for tool in ["Read", "Edit", "Write"] {
            out.push(format!("{tool}(/{d}/**)"));
        }
    }
    out.join(" ")
}

/// Edit ban for the installed release package (`update::package_dir`, lexical and canonical): whatever is in
/// its `web/` runs with the user's rights to approve, and its binaries are what SF starts.
fn package_denied(dir: &std::path::Path) -> String {
    let forms = crate::guardrails::paths::path_forms(dir);
    forms.iter().flat_map(|f| ["Edit", "Write"].map(|t| format!("{t}(/{f}/**)"))).collect::<Vec<_>>().join(" ")
}

/// The session's single `--disallowedTools` value: data folder ban + package folder ban + (if any) the
/// tainted round path ban. The lists are merged because a second flag could override the first.
pub fn disallowed_value(data_dir: &std::path::Path, package: Option<&std::path::Path>, extra: Option<&str>) -> String {
    let mut base = data_dir_denied(data_dir);
    if let Some(p) = package {
        base = format!("{base} {}", package_denied(p));
    }
    match extra.map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => format!("{base} {e}"),
        None => base,
    }
}

/// Edit permission of every session: instead of bare `Edit`/`Write`, which Claude Code also takes for paths
/// outside the working folder, only under the session folder (slot, with all its repos; `//<folder>/**`). An
/// allow rule has to match both the path as it was asked for and where it leads, so the folder is given as
/// configured and with links resolved. Claude Code rules cannot express "forbidden outside this folder" (a deny
/// beats every permission); instead, an edit outside the folder falls to the permission tool and the user is
/// asked. The rules are gitignore patterns: special characters of the folder name are escaped.
pub fn scope_edits(allowed: &str, dir: &std::path::Path) -> String {
    let escape = |f: String| f.chars().flat_map(|c| ['\\', c].into_iter().skip(usize::from(!"[]*?\\".contains(c)))).collect::<String>();
    let forms: Vec<String> = crate::guardrails::paths::path_forms(dir).into_iter().map(escape).collect();
    allowed
        .split(' ')
        .flat_map(|w| match w {
            "Edit" | "Write" => forms.iter().map(|f| format!("{w}(/{f}/**)")).collect::<Vec<_>>(),
            _ => vec![w.to_string()],
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The server's data folder: `SF_DATA_DIR`, otherwise `~/.softwarefactory` (`main` uses this too)
pub fn server_data_dir() -> std::path::PathBuf {
    std::env::var("SF_DATA_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| dirs::home_dir().unwrap_or_default().join(".softwarefactory"))
}

/// Data folder ban for one-off `claude -p` calls too (analysis, memory audit, structured calls)
pub fn data_dir_deny_args() -> [String; 2] {
    ["--disallowedTools".into(), data_dir_denied(&server_data_dir())]
}

/// Development: a command not on the list is put to the user (`sf mcp permission`);
/// analysis/planning: anything not on the list is silently rejected.
fn permission_args(stage: AgentStage) -> &'static [&'static str] {
    match stage {
        AgentStage::Development | AgentStage::Chain => &["--permission-mode", "manual", "--permission-prompt-tool", "mcp__sf__permission"],
        _ => &["--permission-mode", "dontAsk"],
    }
}

/// Timeout (ms) of an `sf` MCP tool call; tests can take long
const MCP_TOOL_TIMEOUT_MS: &str = "3600000";

/// `--mcp-config` JSON for the `sf mcp` server that provides the stage's tools.
/// The server inherits `SF_URL`/`SF_TOKEN` from the agent process; the token is not put on the command line.
/// `browser`: the Playwright MCP entry in a Test session (`agent::browser::server_entry`).
pub fn mcp_config(sf: &str, stage: AgentStage, browser: Option<&Value>, memory: bool, wiki: bool) -> String {
    let mut args = vec!["mcp", "--stage", stage.name()];
    if memory {
        args.push("--memory");
    }
    if wiki {
        args.push("--wiki");
    }
    let mut servers = json!({ "sf": { "type": "stdio", "command": sf, "args": args } });
    if let Some(b) = browser {
        servers["playwright"] = b.clone();
    }
    json!({ "mcpServers": servers }).to_string()
}

/// MCP server startup timeout (ms): the first `npx -y` can take long while downloading the package
const MCP_STARTUP_TIMEOUT_MS: &str = "120000";

/// The `sf` binary next to the server; if not found, `sf` on PATH.
pub fn sf_command() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("sf")))
        .filter(|p| p.is_file())
        .map_or_else(|| "sf".to_string(), |p| p.to_string_lossy().into_owned())
}

const STDERR_TAIL_BYTES: usize = 2000;
const TOOL_OUTPUT_CHARS: usize = 300;

pub struct AgentSpec {
    pub project_id: String,
    pub job_id: String,
    pub stage: AgentStage,
    pub cwd: PathBuf,
    pub model: String,
    pub effort: String,
    pub system_prompt: String,
    pub first_message: String,
    /// Whether the first message is text the user typed in chat (otherwise a system note)
    pub first_from_user: bool,
    pub resume: Option<String>,
    pub env: Vec<(String, String)>,
    pub tools: &'static str,
    pub allowed: String,
    /// The task the development session works on (written to the session row)
    pub task_key: Option<String>,
    /// Playwright MCP server added in a Test session
    pub browser_mcp: Option<Value>,
    /// Node of a chain Prompt node session (written to the session row)
    pub node: Option<String>,
    /// The session gets the project memory tools (`memory_search`, `memory_feedback`)
    pub memory: bool,
    /// The session gets the `wiki_read` tool
    pub wiki: bool,
    /// Write ban on protected paths in a tainted round (`guardrails::paths::disallowed_tools`); merged with
    /// the data folder ban into a single `--disallowedTools` value
    pub disallowed: Option<String>,
}

/// The turn hit the Claude usage limit (5-hour / weekly).
#[derive(Debug, Clone, PartialEq)]
pub struct RateLimit {
    /// When the limit resets (`None` if unknown)
    pub resets_at: Option<chrono::DateTime<Utc>>,
    /// `five_hour`, `seven_day` …
    pub kind: Option<String>,
}

/// `rate_limit_event` event: only a `rejected` limit counts.
fn rate_limit_from_event(ev: &Value) -> Option<Option<RateLimit>> {
    let info = ev.get("rate_limit_info")?;
    let status = info.get("status").and_then(Value::as_str)?;
    if status != "rejected" {
        return Some(None);
    }
    let resets_at = info.get("resetsAt").and_then(Value::as_i64).and_then(|t| chrono::DateTime::from_timestamp(t, 0));
    let kind = info.get("rateLimitType").and_then(Value::as_str).map(str::to_string);
    Some(Some(RateLimit { resets_at, kind }))
}

/// Fallback: the CLI's limit text ("You've hit your 5-hour limit · resets 12am (…)",
/// old format "Claude AI usage limit reached|<epoch>").
fn rate_limit_from_text(text: &str) -> Option<RateLimit> {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("Claude AI usage limit reached") {
        let resets_at = rest.strip_prefix('|').and_then(|n| n.trim().parse::<i64>().ok()).and_then(|n| chrono::DateTime::from_timestamp(n, 0));
        return Some(RateLimit { resets_at, kind: None });
    }
    let lower = t.to_lowercase();
    if !(lower.starts_with("you've hit your") || lower.starts_with("you\u{2019}ve hit your")) || !lower.contains("limit") || t.len() > 300 {
        return None;
    }
    let kind = if lower.contains("5-hour") || lower.contains("session") {
        Some("five_hour".to_string())
    } else if lower.contains("weekly") {
        Some("seven_day".to_string())
    } else {
        None
    };
    Some(RateLimit { resets_at: None, kind })
}

#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// The agent finished a turn (`result` event). `rate_limit`: the turn hit the usage limit.
    TurnEnded { session_id: Option<String>, cost_usd: Option<f64>, usage: Option<TokenUsage>, is_error: bool, rate_limit: Option<RateLimit> },
    /// The process exited
    Exited { code: Option<i32>, stderr_tail: String },
}

enum Stdin {
    Text(String),
    Close,
}

#[derive(Clone)]
pub struct AgentHandle {
    /// id of the row in `job.sessions`
    pub session_row_id: String,
    pub pid: Option<u32>,
    tx: mpsc::Sender<Stdin>,
    kill: Arc<Notify>,
    transcripts: Transcripts,
    job_id: String,
    /// Last message from or to the agent
    activity: Arc<Mutex<Instant>>,
}

impl AgentHandle {
    /// Factory's message to the agent (answer list, nudge …); shows as a system note in the transcript.
    pub async fn send(&self, text: &str) -> bool {
        self.send_as(text, true).await
    }

    /// A message the user typed in chat.
    pub async fn send_user(&self, text: &str) -> bool {
        self.send_as(text, false).await
    }

    /// Sends the message (also written to the transcript). `false` if the process has exited.
    async fn send_as(&self, text: &str, system: bool) -> bool {
        let ok = self.tx.send(Stdin::Text(text.to_string())).await.is_ok();
        if ok {
            *self.activity.lock().unwrap() = Instant::now();
            self.transcripts.append(&self.job_id, TranscriptItem::User { text: text.to_string(), at: Utc::now(), system }).await;
        }
        ok
    }

    /// How long the agent has been silent. Time the computer was asleep does not count.
    pub fn silent_for(&self) -> Duration {
        self.activity.lock().unwrap().elapsed()
    }

    /// Closes stdin: the agent finishes pending work and exits.
    pub async fn close(&self) {
        let _ = self.tx.send(Stdin::Close).await;
    }

    pub async fn kill(&self) {
        self.kill.notify_one();
    }
}

fn to_stage(s: AgentStage) -> Stage {
    match s {
        AgentStage::Analysis => Stage::Analysis,
        AgentStage::Planning => Stage::Planning,
        AgentStage::Development => Stage::Development,
        AgentStage::Test => Stage::Test,
        AgentStage::Chain => Stage::Chain,
    }
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

const PREVIEW_LINES: usize = 14;
const PREVIEW_LINE_CHARS: usize = 160;

/// Short diff streamed in chat for Edit/Write: removed lines `-`, added lines `+`.
fn edit_preview(name: &str, input: &Value) -> Option<String> {
    let get = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    let side = |text: &str, sign: char, out: &mut Vec<String>| {
        let lines: Vec<&str> = text.lines().collect();
        for l in lines.iter().take(PREVIEW_LINES) {
            out.push(format!("{sign}{}", clip(l, PREVIEW_LINE_CHARS)));
        }
        if lines.len() > PREVIEW_LINES {
            out.push(format!("{sign}… +{}", lines.len() - PREVIEW_LINES));
        }
    };
    let mut out = Vec::new();
    match name {
        "Edit" => {
            side(get("old_string"), '-', &mut out);
            side(get("new_string"), '+', &mut out);
        }
        "Write" => side(get("content"), '+', &mut out),
        _ => return None,
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

/// Short target shown on the tool line in the transcript
fn tool_target(name: &str, input: &Value, root: &str) -> String {
    let get = |k: &str| input.get(k).and_then(Value::as_str);
    let rel = |s: &str| s.strip_prefix(root).map(|r| r.trim_start_matches('/')).filter(|r| !r.is_empty()).unwrap_or(s).to_string();
    match name {
        "Read" | "Edit" | "Write" => get("file_path").map(rel).unwrap_or_default(),
        "Bash" => get("command").map(|c| clip(c, 200)).unwrap_or_default(),
        "Grep" | "Glob" => get("pattern").map(str::to_string).unwrap_or_default(),
        _ => name.strip_prefix("mcp__sf__").map(|t| sf_tool_target(t, input)).unwrap_or_default(),
    }
}

/// Short target for `sf` MCP tools: headings for questions, first line for texts, the main field otherwise.
fn sf_tool_target(tool: &str, input: &Value) -> String {
    let get = |k: &str| input.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("");
    let first_line = |k: &str| clip(get(k).lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim_start_matches('#').trim(), 120);
    match tool {
        "ask" => {
            let topics: Vec<&str> = input
                .get("questions")
                .and_then(Value::as_array)
                .map(|qs| qs.iter().map(|q| q.get("topic").or_else(|| q.get("question")).and_then(Value::as_str).unwrap_or("?")).collect())
                .unwrap_or_default();
            clip(&format!("{}: {}", topics.len(), topics.join(", ")), 200)
        }
        "spec_set" => first_line("markdown"),
        "task_add" => clip(get("title"), 120),
        "note" => clip(get("text"), 200),
        "block" => clip(get("reason"), 200),
        "commit" => clip(get("message"), 120),
        "phase" => get("phase").to_string(),
        "test" => get("filter").to_string(),
        "app" => get("action").to_string(),
        "task_show" | "task_done" => get("key").to_string(),
        "memory_search" => clip(get("question"), 120),
        "memory_feedback" => format!("{} {}", get("note"), get("verdict")).trim().to_string(),
        _ => String::new(),
    }
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Commits an agent makes in the user's project carry no Claude signature. The user's own setting for this
/// is not read (`--setting-sources project`).
const AGENT_SETTINGS: &str = r#"{"attribution":{"commit":""}}"#;

/// Starts the agent. Returns `Err` if `claude` is not found (the caller marks the job `Failed`).
pub async fn spawn(state: &AppState, spec: AgentSpec, events: mpsc::Sender<(String, AgentEvent)>) -> anyhow::Result<AgentHandle> {
    let bin = state.analysis.claude_bin.clone();
    let mut cmd = Command::new(&bin);
    cmd.current_dir(&spec.cwd)
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .args(["--model", &spec.model, "--effort", &spec.effort])
        .args(["--setting-sources", "project", "--strict-mcp-config"])
        .args(["--settings", AGENT_SETTINGS])
        .args(permission_args(spec.stage))
        .args(["--mcp-config", &mcp_config(&sf_command(), spec.stage, spec.browser_mcp.as_ref(), spec.memory, spec.wiki)])
        .args(["--tools", spec.tools, "--allowedTools", &spec.allowed])
        // The SF data folder (CLI token, secrets, job records) is closed to the agent
        // The write ban on protected paths in a tainted round is added to the same value
        .args(["--disallowedTools", &disallowed_value(&state.data_dir, state.update.package(), spec.disallowed.as_deref())])
        .args(["--append-system-prompt", &spec.system_prompt]);
    // The data folder path is not passed into the agent environment (so the path is not announced to the
    // agent). This does not hide the token: in a default install the `sf` CLI still finds it via the
    // `~/.softwarefactory` fallback (the memory hook relies on this); the agent is kept from reading it by
    // `--disallowedTools` and by `sf` commands never being auto-approved. With a custom `SF_DATA_DIR` the
    // hook cannot find the token and writes a warning on 403.
    cmd.env_remove("SF_DATA_DIR");
    if let Some(r) = &spec.resume {
        cmd.args(["--resume", r]);
    }
    cmd.envs(spec.env.iter().map(|(k, v)| (k, v)));
    cmd.env("MCP_TOOL_TIMEOUT", MCP_TOOL_TIMEOUT_MS);
    if spec.browser_mcp.is_some() {
        cmd.env("MCP_TIMEOUT", MCP_STARTUP_TIMEOUT_MS);
    }
    // the `sf` binary sits next to the server
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        let mut paths = vec![dir];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = cmd.spawn().with_context(|| {
        tr!("'{bin}' çalıştırılamadı. Claude Code kurulu ve PATH'te mi?", "Could not run '{bin}'. Is Claude Code installed and on PATH?")
    })?;
    let pid = child.id();
    let stdout = child.stdout.take().context("stdout")?;
    let mut stderr = child.stderr.take().context("stderr")?;
    let mut stdin = child.stdin.take().context("stdin")?;

    let row_id = uuid::Uuid::new_v4().to_string();
    let stage = to_stage(spec.stage);
    let row = AgentSession {
        id: row_id.clone(),
        stage,
        session_id: None,
        status: RunStatus::Running,
        model: Some(spec.model.clone()),
        effort: Some(spec.effort.clone()),
        started_at: Utc::now(),
        finished_at: None,
        cost_usd: None,
        usage: None,
        error: None,
        context_tokens: None,
        task_key: spec.task_key.clone(),
        round: None,
        node: spec.node.clone(),
        turns: None,
        searches: None,
        wiki_pages: vec![],
    };
    state
        .jobs
        .update(&spec.project_id, &spec.job_id, |j| {
            let round = matches!(stage, Stage::Test | Stage::Chain).then_some(j.fix_rounds);
            j.sessions.push(AgentSession { round, ..row })
        })
        .await?;

    // stdin writer
    let (tx, mut rx) = mpsc::channel::<Stdin>(16);
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            match msg {
                Stdin::Text(t) => {
                    let line = json!({ "type": "user", "message": { "role": "user", "content": t } }).to_string();
                    if stdin.write_all(line.as_bytes()).await.is_err() || stdin.write_all(b"\n").await.is_err() || stdin.flush().await.is_err() {
                        break;
                    }
                }
                Stdin::Close => break,
            }
        }
        // stdin is dropped and closed
    });

    let handle = AgentHandle {
        session_row_id: row_id.clone(),
        pid,
        tx,
        kill: Arc::new(Notify::new()),
        transcripts: state.transcripts.clone(),
        job_id: spec.job_id.clone(),
        activity: Arc::new(Mutex::new(Instant::now())),
    };
    if let Some(pid) = pid {
        orphans::remember(&state.data_dir, pid).await;
    }
    handle.send_as(&spec.first_message, !spec.first_from_user).await;

    let stderr_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        let start = s.len().saturating_sub(STDERR_TAIL_BYTES);
        s[s.ceil_char_boundary(start)..].trim().to_string()
    });

    let key = spec.job_id.clone();
    let reader = tokio::spawn(read_stdout(
        state.clone(),
        (spec.project_id.clone(), spec.job_id.clone()),
        key.clone(),
        row_id.clone(),
        spec.cwd.to_string_lossy().into_owned(),
        stdout,
        events.clone(),
        handle.activity.clone(),
    ));

    let supervised = state.clone();
    let kill = handle.kill.clone();
    let (project_id, job_id) = (spec.project_id.clone(), spec.job_id.clone());
    tokio::spawn(async move {
        let mut killed = false;
        let status = tokio::select! {
            s = child.wait() => s.ok(),
            _ = kill.notified() => {
                killed = true;
                let _ = child.kill().await;
                child.wait().await.ok()
            }
        };
        if let Some(pid) = pid {
            orphans::forget(&supervised.data_dir, pid).await;
        }
        // Let the remaining stdout lines be processed (so the last `result` is not lost)
        let _ = tokio::time::timeout(Duration::from_secs(3), reader).await;
        let tail = tokio::time::timeout(Duration::from_secs(1), stderr_task).await.ok().and_then(Result::ok).unwrap_or_default();
        let code = status.and_then(|s| s.code());
        let ok = code == Some(0) || killed;
        let err = (!ok).then(|| if tail.is_empty() { format!("exit {code:?}") } else { tail.clone() });
        let _ = supervised
            .jobs
            .update(&project_id, &job_id, |j| {
                if let Some(s) = j.sessions.iter_mut().find(|s| s.id == row_id) {
                    s.status = if ok { RunStatus::Done } else { RunStatus::Failed };
                    s.finished_at = Some(Utc::now());
                    s.error = err;
                }
            })
            .await;
        let _ = events.send((key, AgentEvent::Exited { code, stderr_tail: tail })).await;
    });

    Ok(handle)
}

#[allow(clippy::too_many_arguments)]
async fn read_stdout(
    state: AppState,
    ids: (String, String),
    key: String,
    row_id: String,
    root: String,
    stdout: tokio::process::ChildStdout,
    events: mpsc::Sender<(String, AgentEvent)>,
    activity: Arc<Mutex<Instant>>,
) {
    let (project_id, job_id) = ids;
    let mut lines = BufReader::new(stdout).lines();
    let mut session_id: Option<String> = None;
    // context size of the last assistant message
    let mut context_tokens: Option<u64> = None;
    let mut replies: std::collections::HashSet<String> = Default::default();
    let mut searches = 0u32;
    // What earlier rows of the same Claude session recorded; settled at the first result
    let mut base: Option<(f64, TokenUsage)> = None;
    // whether the usage limit was hit in this turn
    let mut rate_limit: Option<RateLimit> = None;
    // tool_use id → (tool, target, is subagent, diff preview)
    let mut pending: HashMap<String, (String, String, bool, Option<String>)> = HashMap::new();
    let tr_add = |item: TranscriptItem| {
        let t = state.transcripts.clone();
        let j = job_id.clone();
        async move { t.append(&j, item).await }
    };
    while let Ok(Some(line)) = lines.next_line().await {
        *activity.lock().unwrap() = Instant::now();
        let Ok(ev) = serde_json::from_str::<Value>(&line) else { continue };
        match ev.get("type").and_then(Value::as_str) {
            Some("system") if ev.get("subtype").and_then(Value::as_str) == Some("init") => {
                if let Some(sid) = ev.get("session_id").and_then(Value::as_str) {
                    session_id = Some(sid.to_string());
                    let sid = sid.to_string();
                    let _ = state
                        .jobs
                        .update(&project_id, &job_id, |j| {
                            if let Some(s) = j.sessions.iter_mut().find(|s| s.id == row_id) {
                                s.session_id = Some(sid);
                            }
                        })
                        .await;
                }
            }
            Some("rate_limit_event") => {
                state.usage.record(&ev);
                if let Some(rl) = rate_limit_from_event(&ev) {
                    rate_limit = rl;
                }
            }
            Some("assistant") => {
                // Subagent messages and (synthetic) messages with zero usage are not the main session's context
                let main_agent = ev.get("parent_tool_use_id").is_none_or(Value::is_null);
                if let Some(u) = ev.pointer("/message/usage").filter(|_| main_agent) {
                    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let total = n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
                    if total > 0 {
                        context_tokens = Some(total);
                        if let Some(id) = ev.pointer("/message/id").and_then(Value::as_str) {
                            replies.insert(id.to_string());
                        }
                    }
                }
                let content = ev.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                for c in content {
                    match c.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let text = c.get("text").and_then(Value::as_str).unwrap_or_default().trim().to_string();
                            if rate_limit.is_none() {
                                rate_limit = rate_limit_from_text(&text);
                            }
                            if !text.is_empty() {
                                tr_add(TranscriptItem::Assistant { text, at: Utc::now() }).await;
                            }
                        }
                        Some("tool_use") => {
                            let name = c.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                            let input = c.get("input").cloned().unwrap_or(Value::Null);
                            let id = c.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                            if matches!(name.as_str(), "Read" | "Grep" | "Glob") {
                                searches += 1;
                            }
                            // Activity: keep the slot lease alive, let the job note show live progress
                            if let Some(slot) = state.jobs.get(&project_id, &job_id).await.and_then(|j| j.slot) {
                                state.leases.touch(&project_id, &slot).await;
                            }
                            if let Some(text) = describe_tool(&name, &input, &root) {
                                let _ = state.jobs.update(&project_id, &job_id, |j| j.note = text).await;
                            }
                            if matches!(name.as_str(), "Task" | "Agent") {
                                let sub = input.get("subagent_type").and_then(Value::as_str).unwrap_or("subagent").to_string();
                                let task = clip(input.get("description").or_else(|| input.get("prompt")).and_then(Value::as_str).unwrap_or_default(), 200);
                                tr_add(TranscriptItem::Subagent { name: sub.clone(), task: task.clone(), status: "running".into() }).await;
                                pending.insert(id, (sub, task, true, None));
                            } else {
                                pending.insert(id, (name.clone(), tool_target(&name, &input, &root), false, edit_preview(&name, &input)));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                let content = ev.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                for c in content.iter().filter(|c| c.get("type").and_then(Value::as_str) == Some("tool_result")) {
                    let Some((name, target, is_sub, preview)) = c.get("tool_use_id").and_then(Value::as_str).and_then(|id| pending.remove(id)) else { continue };
                    if is_sub {
                        tr_add(TranscriptItem::Subagent { name, task: target, status: "done".into() }).await;
                    } else {
                        let is_err = c.get("is_error").and_then(Value::as_bool) == Some(true);
                        let output = (name == "Bash").then(|| clip(&result_text(c.get("content").unwrap_or(&Value::Null)), TOOL_OUTPUT_CHARS)).filter(|o| !o.is_empty());
                        tr_add(TranscriptItem::Tool { tool: name, target, status: if is_err { "error" } else { "ok" }.into(), output, preview }).await;
                    }
                }
            }
            Some("result") => {
                if let Some(sid) = ev.get("session_id").and_then(Value::as_str) {
                    session_id = Some(sid.to_string());
                }
                let cost = ev.get("total_cost_usd").and_then(Value::as_f64);
                let usage = parse_usage(&ev);
                let total = parse_model_usage(&ev);
                let turns = replies.len() as u32;
                let is_error = ev.get("is_error").and_then(Value::as_bool) == Some(true);
                let sid = session_id.clone();
                if base.is_none() && cost.is_some() {
                    base = state.jobs.get(&project_id, &job_id).await.map(|j| resume_base(&j.sessions, &row_id, sid.as_deref(), cost));
                }
                let (base_cost, base_usage) = base.unwrap_or_default();
                let _ = state
                    .jobs
                    .update(&project_id, &job_id, |j| {
                        let mut delta = 0.0;
                        if let Some(s) = j.sessions.iter_mut().find(|s| s.id == row_id) {
                            if let Some(c) = cost.map(|c| c - base_cost) {
                                delta = c - s.cost_usd.unwrap_or(0.0);
                                s.cost_usd = Some(c);
                            }
                            s.turns = Some(turns);
                            s.searches = Some(searches);
                            // `modelUsage` is cumulative like the cost and includes subagents. Without it, `usage`
                            // (main agent, one turn) is summed.
                            if let Some(t) = &total {
                                s.usage = Some(t.since(&base_usage));
                            } else if let Some(u) = usage.filter(|u| !u.is_zero()) {
                                s.usage.get_or_insert_with(Default::default).add(&u);
                            }
                            if s.session_id.is_none() {
                                s.session_id = sid.clone();
                            }
                            if context_tokens.is_some() {
                                s.context_tokens = context_tokens;
                            }
                        }
                        // It got through a turn: after another restart it may continue again
                        j.auto_resumed = false;
                        if delta > 0.0 {
                            j.cost_usd = Some(j.cost_usd.unwrap_or(0.0) + delta);
                        }
                    })
                    .await;
                let _ = events.send((key.clone(), AgentEvent::TurnEnded { session_id: session_id.clone(), cost_usd: cost, usage, is_error, rate_limit: rate_limit.take() })).await;
            }
            _ => {}
        }
    }
}

/// Tokens of the whole Claude session so far: all models, subagents included
fn parse_model_usage(result: &Value) -> Option<TokenUsage> {
    let mut sum = TokenUsage::default();
    for m in result.get("modelUsage")?.as_object()?.values() {
        let n = |k: &str| m.get(k).and_then(Value::as_u64).unwrap_or(0);
        sum.add(&TokenUsage { input: n("inputTokens"), output: n("outputTokens"), cache_read: n("cacheReadInputTokens"), cache_write: n("cacheCreationInputTokens") });
    }
    (!sum.is_zero()).then_some(sum)
}

/// What earlier rows of the same Claude session already recorded. A resumed session reports totals from its
/// very start, so this part must not be counted again.
/// A total below the recorded sum means old rows that each hold a running total (then the largest one
/// counts), or a session that did not carry its totals over (then nothing is subtracted).
fn resume_base(rows: &[AgentSession], row_id: &str, sid: Option<&str>, total: Option<f64>) -> (f64, TokenUsage) {
    const EPS: f64 = 1e-9;
    let none = (0.0, TokenUsage::default());
    let (Some(sid), Some(total)) = (sid, total) else { return none };
    let earlier: Vec<(f64, TokenUsage)> =
        rows.iter().filter(|s| s.id != row_id && s.session_id.as_deref() == Some(sid)).map(|s| (s.cost_usd.unwrap_or(0.0), s.usage.unwrap_or_default())).collect();
    let mut sum = none;
    for (c, u) in &earlier {
        sum.0 += c;
        sum.1.add(u);
    }
    if total + EPS >= sum.0 {
        return sum;
    }
    earlier.into_iter().max_by(|a, b| a.0.total_cmp(&b.0)).filter(|m| total + EPS >= m.0).unwrap_or(none)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::testutil::harness_with;
    use crate::jobs::model::JobState;
    use crate::jobs::routes::apply_action;
    use crate::jobs::rules::Action;
    use crate::agent::prompts::AgentStage;

    fn spec(h: &crate::agent::testutil::Harness, job: &crate::jobs::model::Job, token: String) -> AgentSpec {
        AgentSpec {
            project_id: "p1".into(),
            job_id: job.id.clone(),
            stage: AgentStage::Analysis,
            cwd: h.dir.path().join("proj"),
            model: "m".into(),
            effort: "low".into(),
            system_prompt: "sys".into(),
            first_message: "go".into(),
            first_from_user: false,
            resume: None,
            env: vec![("SF_URL".into(), h.url.clone()), ("SF_TOKEN".into(), token), ("SF_JOB".into(), job.key.clone())],
            tools: DESK_TOOLS,
            allowed: DESK_ALLOWED.into(),
            task_key: None,
            browser_mcp: None,
            node: None,
            memory: false,
            wiki: false,
            disallowed: None,
        }
    }

    #[tokio::test]
    async fn spawn_records_session_and_cost() {
        let h = harness_with("analysis-done", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |_| {}).await.unwrap();
        apply_action(&h.state, "p1", &job.id, Action::Start).await.unwrap();
        let token = h.state.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, None)).await;
        let (tx, mut rx) = mpsc::channel(16);
        let handle = spawn(&h.state, spec(&h, &job, token), tx).await.unwrap();
        let mut turn_ended = false;
        loop {
            let (jid, ev) = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("timeout").expect("channel closed");
            assert_eq!(jid, job.id);
            match ev {
                AgentEvent::TurnEnded { .. } => {
                    turn_ended = true;
                    handle.close().await;
                }
                AgentEvent::Exited { code, .. } => {
                    assert_eq!(code, Some(0));
                    break;
                }
            }
        }
        assert!(turn_ended);
        let j = h.state.jobs.get("p1", &job.id).await.unwrap();
        assert_eq!(j.state, JobState::Approval);
        assert_eq!(j.sessions.len(), 1);
        let s = &j.sessions[0];
        assert_eq!((s.status, s.session_id.as_deref()), (RunStatus::Done, Some("fake-1")));
        assert_eq!(s.cost_usd, Some(0.01));
        assert_eq!(s.usage.map(|u| u.output), Some(5));
        assert_eq!(j.cost_usd, Some(0.01));
        // transcript: user message, assistant text, Bash tool
        let t = h.state.transcripts.read(&job.id, 50).await;
        assert!(matches!(&t[0], TranscriptItem::User { text, .. } if text == "go"));
        assert!(t.iter().any(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text == "working on it")));
        assert!(t.iter().any(|i| matches!(i, TranscriptItem::Tool { tool, target, output, .. } if tool == "Bash" && target == "echo hi" && output.as_deref() == Some("hi"))));
    }

    #[tokio::test]
    async fn records_context_tokens_from_last_assistant_event() {
        let h = harness_with("ctx", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |_| {}).await.unwrap();
        apply_action(&h.state, "p1", &job.id, Action::Start).await.unwrap();
        let token = h.state.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, None)).await;
        let (tx, mut rx) = mpsc::channel(16);
        let handle = spawn(&h.state, spec(&h, &job, token), tx).await.unwrap();
        loop {
            let (_, ev) = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("timeout").expect("channel closed");
            match ev {
                AgentEvent::TurnEnded { .. } => handle.close().await,
                AgentEvent::Exited { .. } => break,
            }
        }
        let j = h.state.jobs.get("p1", &job.id).await.unwrap();
        assert_eq!(j.sessions[0].context_tokens, Some(5500));
    }

    #[tokio::test]
    async fn resumed_session_records_only_its_own_part() {
        let h = harness_with("totals", |_, _, _| {}).await;
        let old = past("old", "fake-1", 1.0, 100);
        let job = h
            .state
            .jobs
            .create("p1", "SF", move |j| {
                j.cost_usd = Some(1.0);
                j.sessions.push(old);
            })
            .await
            .unwrap();
        apply_action(&h.state, "p1", &job.id, Action::Start).await.unwrap();
        let token = h.state.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, None)).await;
        let (tx, mut rx) = mpsc::channel(16);
        let handle = spawn(&h.state, spec(&h, &job, token), tx).await.unwrap();
        loop {
            let (_, ev) = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("timeout").expect("channel closed");
            match ev {
                AgentEvent::TurnEnded { .. } => handle.close().await,
                AgentEvent::Exited { .. } => break,
            }
        }
        let j = h.state.jobs.get("p1", &job.id).await.unwrap();
        let s = &j.sessions[1];
        assert_eq!(s.usage, Some(TokenUsage { input: 11, output: 22, cache_read: 203, cache_write: 44 }));
        assert_eq!((s.cost_usd, j.cost_usd), (Some(0.5), Some(1.5)));
        assert_eq!((s.turns, s.searches), (Some(1), Some(2)), "one reply in two events; the subagent's search counts");
    }

    #[tokio::test]
    async fn resume_base_does_not_move_between_turns() {
        // Totals start at 0.01 although an earlier row holds 0.015: nothing was carried over, also not when the
        // second turn passes that amount
        let h = harness_with("multi", |_, _, _| {}).await;
        let old = past("old", "fake-1", 0.015, 100);
        let job = h.state.jobs.create("p1", "SF", move |j| j.sessions.push(old)).await.unwrap();
        apply_action(&h.state, "p1", &job.id, Action::Start).await.unwrap();
        let token = h.state.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, None)).await;
        let (tx, mut rx) = mpsc::channel(16);
        let handle = spawn(&h.state, spec(&h, &job, token), tx).await.unwrap();
        let mut turns = 0;
        loop {
            let (_, ev) = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("timeout").expect("channel closed");
            match ev {
                AgentEvent::TurnEnded { .. } => {
                    turns += 1;
                    if turns == 3 {
                        handle.close().await;
                    }
                }
                AgentEvent::Exited { .. } => break,
            }
        }
        let j = h.state.jobs.get("p1", &job.id).await.unwrap();
        assert_eq!((j.sessions[1].cost_usd, j.cost_usd), (Some(0.02), Some(0.02)));
    }

    #[tokio::test]
    async fn sums_per_turn_usage_and_ignores_zero_and_subagent_usage() {
        let h = harness_with("multi", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |_| {}).await.unwrap();
        apply_action(&h.state, "p1", &job.id, Action::Start).await.unwrap();
        let token = h.state.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, None)).await;
        let (tx, mut rx) = mpsc::channel(16);
        let handle = spawn(&h.state, spec(&h, &job, token), tx).await.unwrap();
        let mut turns = 0;
        loop {
            let (_, ev) = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await.expect("timeout").expect("channel closed");
            match ev {
                AgentEvent::TurnEnded { .. } => {
                    turns += 1;
                    if turns == 3 {
                        handle.close().await;
                    }
                }
                AgentEvent::Exited { .. } => break,
            }
        }
        let j = h.state.jobs.get("p1", &job.id).await.unwrap();
        let s = &j.sessions[0];
        // result.usage is per turn (verified with a real `claude -p`): turns are summed
        assert_eq!(s.usage, Some(crate::model::TokenUsage { input: 15, output: 7, cache_read: 300, cache_write: 50 }));
        // only the main agent's last non-zero message (200+6000+300)
        assert_eq!(s.context_tokens, Some(6500));
        assert_eq!(s.cost_usd, Some(0.02));
        assert_eq!(j.cost_usd, Some(0.02));
    }

    fn past(id: &str, sid: &str, cost: f64, read: u64) -> AgentSession {
        AgentSession {
            id: id.into(),
            stage: Stage::Development,
            session_id: Some(sid.into()),
            status: RunStatus::Done,
            model: None,
            effort: None,
            started_at: Utc::now(),
            finished_at: None,
            cost_usd: Some(cost),
            usage: Some(TokenUsage { cache_read: read, ..Default::default() }),
            error: None,
            context_tokens: None,
            task_key: None,
            round: None,
            node: None,
            turns: None,
            searches: None,
            wiki_pages: vec![],
        }
    }

    #[test]
    fn resumed_totals_are_not_counted_twice() {
        let base = |rows: &[AgentSession], total| {
            let (c, u) = resume_base(rows, "now", Some("s"), Some(total));
            ((c * 100.0).round() as i64, u.cache_read)
        };
        assert_eq!(base(&[past("a", "other", 9.0, 9), past("now", "s", 5.0, 5)], 6.0), (0, 0), "other session and own row");
        assert_eq!(base(&[past("a", "s", 1.0, 10), past("b", "s", 2.0, 20)], 5.0), (300, 30));
        assert_eq!(base(&[past("a", "s", 2.0, 10), past("b", "s", 3.0, 20)], 4.0), (300, 20), "old rows with running totals");
        assert_eq!(base(&[past("a", "s", 3.0, 10)], 0.5), (0, 0), "totals not carried over");
        assert_eq!(resume_base(&[past("a", "s", 3.0, 10)], "now", None, Some(9.0)).0, 0.0);
    }

    #[test]
    fn model_usage_covers_all_models() {
        let ev = json!({ "modelUsage": {
            "a": { "inputTokens": 1, "outputTokens": 2, "cacheReadInputTokens": 3, "cacheCreationInputTokens": 4 },
            "b": { "inputTokens": 10, "outputTokens": 20, "cacheReadInputTokens": 30, "cacheCreationInputTokens": 40 }
        }});
        assert_eq!(parse_model_usage(&ev), Some(TokenUsage { input: 11, output: 22, cache_read: 33, cache_write: 44 }));
        assert_eq!(parse_model_usage(&json!({ "modelUsage": {} })), None);
        assert_eq!(parse_model_usage(&json!({})), None);
    }

    #[test]
    fn sf_tool_targets_are_short() {
        let ask = json!({ "questions": [{ "topic": "Auth", "question": "?" }, { "question": "Which DB?" }], "handoff": "x" });
        assert_eq!(tool_target("mcp__sf__ask", &ask, "/r"), "2: Auth, Which DB?");
        assert_eq!(tool_target("mcp__sf__spec_set", &json!({ "markdown": "\n# SF-1: Bot API\n\nbody" }), "/r"), "SF-1: Bot API");
        assert_eq!(tool_target("mcp__sf__commit", &json!({ "message": "SF-1: x" }), "/r"), "SF-1: x");
        assert_eq!(tool_target("mcp__sf__done", &json!({}), "/r"), "");
        assert_eq!(tool_target("mcp__other__x", &json!({ "text": "a" }), "/r"), "");
    }

    #[test]
    fn mcp_config_runs_sf_for_the_stage() {
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Planning, None, false, false)).unwrap();
        assert_eq!(v["mcpServers"]["sf"]["command"], "/bin/sf");
        assert_eq!(v["mcpServers"]["sf"]["args"], json!(["mcp", "--stage", "planning"]));
        // the token is not written to the config (command line)
        assert!(v["mcpServers"]["sf"].get("env").is_none());
        assert!(!DESK_TOOLS.contains("Bash") && DESK_ALLOWED.contains("mcp__sf") && DEV_ALLOWED.contains("mcp__sf"));
        assert!(!DEV_ALLOWED.contains("Bash(sf"));
    }

    #[test]
    fn test_stage_has_no_bash() {
        let tools: Vec<&str> = TEST_TOOLS.split(',').collect();
        for t in ["Bash", "Edit", "Write", "Task"] {
            assert!(!tools.contains(&t), "{t}");
        }
        assert!(TEST_ALLOWED.contains("mcp__sf") && !TEST_ALLOWED.contains("Bash"));
        assert_eq!(permission_args(AgentStage::Test), ["--permission-mode", "dontAsk"]);
        assert_eq!(to_stage(AgentStage::Test), Stage::Test);
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Test, None, false, false)).unwrap();
        assert_eq!(v["mcpServers"]["sf"]["args"], json!(["mcp", "--stage", "test"]));
    }

    #[test]
    fn chain_permissions() {
        let a = chain_allowed();
        assert!(!a.contains("Bash(make") && !a.contains("Bash(composer"), "{a}");
        assert!(a.contains("mcp__sf") && !a.contains("Bash("), "{a}");
        assert!(!a.split(' ').any(|t| t == "Task") && !CHAIN_TOOLS.split(',').any(|t| t == "Task"));
        assert!(permission_args(AgentStage::Chain).contains(&"mcp__sf__permission"));
        assert_eq!(to_stage(AgentStage::Chain), Stage::Chain);
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Chain, None, false, false)).unwrap();
        assert_eq!(v["mcpServers"]["sf"]["args"], json!(["mcp", "--stage", "chain"]));
    }

    #[test]
    fn project_commands_never_reach_allowed_tools() {
        assert_eq!(dev_allowed(), DEV_ALLOWED);
        assert_eq!(chain_allowed(), CHAIN_ALLOWED);
        assert!(!DEV_ALLOWED.contains("Bash(") && !CHAIN_ALLOWED.contains("Bash("), "git goes through the permission tool too");
    }

    #[test]
    fn data_dir_is_denied_to_agents() {
        let d = tempfile::tempdir().unwrap();
        let s = data_dir_denied(d.path());
        let abs = d.path().to_string_lossy().to_string();
        for tool in ["Read", "Edit", "Write"] {
            assert!(s.contains(&format!("{tool}(/{abs}/**)")), "{s}");
        }
    }

    #[test]
    fn scoped_edits_replace_bare_edit_and_write() {
        let d = tempfile::tempdir().unwrap();
        let s = scope_edits(DEV_ALLOWED, d.path());
        let lit = d.path().to_string_lossy().to_string();
        let canon = std::fs::canonicalize(d.path()).unwrap().to_string_lossy().to_string();
        for p in [&lit, &canon] {
            assert!(s.contains(&format!("Edit(/{p}/**)")) && s.contains(&format!("Write(/{p}/**)")), "{s}");
        }
        let words: Vec<&str> = s.split(' ').collect();
        assert!(!words.contains(&"Edit") && !words.contains(&"Write") && words.contains(&"Read") && words.contains(&"mcp__sf"), "{s}");
        // sessions that do not edit get no edit permission
        for other in [TEST_ALLOWED, DESK_ALLOWED] {
            assert_eq!(scope_edits(other, d.path()), other);
        }
        // the path is a pattern in the rule
        assert!(scope_edits("Edit", std::path::Path::new("/x/a[1] *b/s")).contains("Edit(//x/a\\[1\\] \\*b/s/**)"));
    }

    #[test]
    fn tainted_disallowed_merges_into_data_dir_list() {
        let d = tempfile::tempdir().unwrap();
        let base = data_dir_denied(d.path());
        assert_eq!(disallowed_value(d.path(), None, None), base);
        let merged = disallowed_value(d.path(), None, Some("Edit(.github/**) Write(.github/**)"));
        assert_eq!(merged, format!("{base} Edit(.github/**) Write(.github/**)"));
        // the installed package: no edits, through either form of the path
        let pkg = d.path().join("app");
        std::fs::create_dir(&pkg).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&pkg, &link).unwrap();
        let v = disallowed_value(d.path(), Some(&link), Some("Edit(.github/**)"));
        assert!(v.starts_with(&base) && v.ends_with(" Edit(.github/**)"));
        for dir in [link, std::fs::canonicalize(&pkg).unwrap()] {
            for tool in ["Edit", "Write"] {
                assert!(v.contains(&format!("{tool}(/{}/**)", dir.display())), "{tool} {}: {v}", dir.display());
            }
        }
    }

    #[test]
    fn mcp_config_memory_flag() {
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Planning, None, false, true)).unwrap();
        assert_eq!(v["mcpServers"]["sf"]["args"], json!(["mcp", "--stage", "planning", "--wiki"]));
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Planning, None, true, false)).unwrap();
        assert_eq!(v["mcpServers"]["sf"]["args"], json!(["mcp", "--stage", "planning", "--memory"]));
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Planning, None, false, false)).unwrap();
        assert_eq!(v["mcpServers"]["sf"]["args"], json!(["mcp", "--stage", "planning"]));
        assert_eq!(tool_target("mcp__sf__memory_search", &json!({ "question": "refund flow" }), "/r"), "refund flow");
    }

    #[test]
    fn mcp_config_adds_browser_only_when_given() {
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Test, None, false, false)).unwrap();
        assert_eq!(v["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["sf"]);
        let entry = json!({ "type": "stdio", "command": "/bin/sf", "args": ["browser-mcp"] });
        let v: Value = serde_json::from_str(&mcp_config("/bin/sf", AgentStage::Test, Some(&entry), false, false)).unwrap();
        assert_eq!(v["mcpServers"]["playwright"], entry);
        assert_eq!(v["mcpServers"]["sf"]["args"], json!(["mcp", "--stage", "test"]));
    }

    #[test]
    fn detects_rate_limits() {
        let ev = json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "rejected", "resetsAt": 1796900400, "rateLimitType": "five_hour" } });
        let rl = rate_limit_from_event(&ev).unwrap().unwrap();
        assert_eq!(rl.resets_at.map(|t| t.timestamp()), Some(1796900400));
        assert_eq!(rl.kind.as_deref(), Some("five_hour"));
        let ok = json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed", "resetsAt": 1 } });
        assert_eq!(rate_limit_from_event(&ok), Some(None));
        let t = rate_limit_from_text("You've hit your 5-hour limit · resets 12am (Europe/Istanbul)").unwrap();
        assert_eq!((t.kind.as_deref(), t.resets_at), (Some("five_hour"), None));
        assert_eq!(rate_limit_from_text("You've hit your weekly limit · resets Dec 12").unwrap().kind.as_deref(), Some("seven_day"));
        assert_eq!(rate_limit_from_text("Claude AI usage limit reached|1796900400").unwrap().resets_at.map(|t| t.timestamp()), Some(1796900400));
        assert!(rate_limit_from_text("working on it").is_none());
        assert!(rate_limit_from_text("I checked the rate limit code").is_none());
    }

    #[test]
    fn edit_preview_shows_diff_lines() {
        let p = edit_preview("Edit", &json!({ "old_string": "a\nb", "new_string": "c" })).unwrap();
        assert_eq!(p, "-a\n-b\n+c");
        let long: String = (0..20).map(|i| format!("l{i}\n")).collect();
        let w = edit_preview("Write", &json!({ "content": long })).unwrap();
        assert!(w.starts_with("+l0") && w.ends_with("+… +6"), "{w}");
        assert!(edit_preview("Read", &json!({})).is_none());
    }

    #[test]
    fn project_commands_extend_dev_permissions() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.slots.agent_commands = "vendor/bin/sail\ncomposer".into();
        // allowed commands are not put into --allowedTools; the agent sees the list in its system prompt
        assert_eq!(dev_allowed(), DEV_ALLOWED);
        let sp = crate::agent::prompts::system_prompt(AgentStage::Development, &p, crate::i18n::Language::En, "m1", "m2");
        assert!(sp.contains("`vendor/bin/sail`, `composer`"));
    }

    #[tokio::test]
    async fn missing_binary_fails_job() {
        let h = harness_with("analysis-done", |s, _, _| s.analysis.claude_bin = "/nonexistent/claude".into()).await;
        let job = h.state.jobs.create("p1", "SF", |_| {}).await.unwrap();
        let (tx, _rx) = mpsc::channel(4);
        let err = spawn(&h.state, spec(&h, &job, "t".into()), tx).await.err().expect("must fail");
        assert!(format!("{err:#}").contains("/nonexistent/claude"));
        // a failed start leaves no session row
        assert!(h.state.jobs.get("p1", &job.id).await.unwrap().sessions.is_empty());
    }
}

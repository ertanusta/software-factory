//! Project analysis agent: starts Claude Code in read-only mode, writes its live steps to the project and
//! produces PROJECT.md at the end.
//!
//! To save tokens:
//! - User/project settings, hooks, MCP and skills are not loaded
//!   (`--setting-sources ""`, `--strict-mcp-config`, `--disable-slash-commands`).
//!   This also keeps hooks in the analyzed repo from running.
//! - The folder tree and git info are handed to the agent ready; it spends no tokens exploring.
//! - Only the Read/Glob/Grep tools are on; the agent cannot write files.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::jobs::JobStore;
use crate::claude_files;
use crate::git::MAX_DEPTH;
use crate::model::{ActivityItem, Analysis, AnalysisStatus, Project, Relation, RepoInfo, Run, RunKind, RunStatus, SubProject, TokenUsage};
use crate::workspace::WorkspaceSuggestion;
use crate::store::Store;

const MAX_ACTIVITY: usize = 8;
const TREE_MAX_ENTRIES: usize = 400;
const TREE_DEPTH: usize = 3;

#[derive(Clone, Debug)]
pub struct AnalysisConfig {
    pub claude_bin: String,
    pub model: String,
    pub effort: String,
    pub timeout: Duration,
}

impl AnalysisConfig {
    pub fn from_env() -> Self {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        Self {
            claude_bin: env("SF_CLAUDE_BIN", "claude"),
            model: env("SF_ANALYSIS_MODEL", "claude-opus-5-6"),
            effort: env("SF_ANALYSIS_EFFORT", "medium"),
            timeout: Duration::from_secs(env("SF_ANALYSIS_TIMEOUT_SECS", "1200").parse().unwrap_or(1200)),
        }
    }

    /// Model and effort the project chose for the "project analysis" stage.
    /// SF_ANALYSIS_MODEL / SF_ANALYSIS_EFFORT take precedence if set.
    pub fn for_project(&self, project: &Project) -> Self {
        let m = crate::workspace::agent_for(project, crate::workspace::Step::ProjectAnalysis);
        Self {
            model: std::env::var("SF_ANALYSIS_MODEL").unwrap_or(m.model),
            effort: std::env::var("SF_ANALYSIS_EFFORT").unwrap_or(m.effort),
            ..self.clone()
        }
    }

}

#[derive(Deserialize)]
struct AgentSubProject {
    name: String,
    path: String,
    role: String,
    #[serde(default)]
    stack: Vec<String>,
    description: String,
    #[serde(default)]
    markdown: String,
}

#[derive(Deserialize)]
struct AgentOutput {
    summary: String,
    layout: String,
    #[serde(default)]
    stack: Vec<String>,
    #[serde(default)]
    subprojects: Vec<AgentSubProject>,
    #[serde(default)]
    relations: Vec<Relation>,
    #[serde(default)]
    workspace: Option<WorkspaceSuggestion>,
    markdown: String,
}

/// Result of the analysis, saved to the project
struct Outcome {
    summary: String,
    layout: String,
    stack: Vec<String>,
    subprojects: Vec<SubProject>,
    relations: Vec<Relation>,
    workspace: Option<WorkspaceSuggestion>,
    doc: PathBuf,
    cost: Option<f64>,
}

fn output_schema() -> Value {
    let str_arr = json!({ "type": "array", "items": { "type": "string" } });
    let s = |d: &str| json!({ "type": "string", "description": d });
    json!({
        "type": "object",
        "required": ["summary", "layout", "stack", "subprojects", "relations", "workspace", "markdown"],
        "properties": {
            "summary": s("2-3 sentence overview"),
            "layout": { "type": "string", "enum": ["single", "multi"] },
            "stack": str_arr,
            "subprojects": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["name", "path", "role", "stack", "description", "markdown"],
                    "properties": {
                        "name": { "type": "string" },
                        "path": s("Path relative to the project root"),
                        "role": { "type": "string" },
                        "stack": str_arr,
                        "description": s("1-2 sentences"),
                        "markdown": s("Full content of this subproject's own document")
                    }
                }
            },
            "relations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["from", "to", "kind", "description"],
                    "properties": {
                        "from": s("Subproject name"),
                        "to": s("Subproject name"),
                        "kind": s("api | shared-package | database | queue | build | deploy | other"),
                        "description": s("One sentence: how `from` uses `to`")
                    }
                }
            },
            "workspace": {
                "type": "object",
                "required": ["runtime", "dbMode", "dbEngine", "services", "env", "setupCommand", "startCommand", "testCommand", "agentCommands", "notes"],
                "properties": {
                    "runtime": { "type": "string", "enum": ["native", "docker", "mixed"] },
                    "dbMode": { "type": "string", "enum": ["per-slot", "shared", "none"] },
                    "dbEngine": s("postgres | mysql | mariadb | mongodb | mssql | sqlite | redis, or empty"),
                    "services": s("Extra named ports, one name=offset line each; empty if none"),
                    "env": s("KEY=value lines for one slot, using placeholders"),
                    "setupCommand": s("Run once after the worktree is created; empty if none"),
                    "startCommand": s("Starts the app for this slot; empty if none"),
                    "testCommand": s("Runs unit tests; empty if none"),
                    "agentCommands": s("Command prefixes the development agent may run in bash, one per line"),
                    "notes": s("Short reasoning: which files these were derived from")
                }
            },
            "markdown": s("Full content of PROJECT.md")
        }
    })
}

/// File name of a subproject document: path → lowercase, '/' → '-'
fn sub_slug(path: &str, name: &str) -> String {
    let src = if path.trim_matches(['.', '/']).is_empty() { name } else { path };
    let mut out = String::new();
    for c in src.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(60).collect();
    if out.is_empty() { "subproject".into() } else { out }
}

/// Renders the folder tree as compact text (so the agent spends no tokens exploring).
fn build_tree(root: &Path) -> String {
    fn skip(name: &str) -> bool {
        name.starts_with('.') && name != ".github"
            || matches!(name, "node_modules" | "target" | "vendor" | "dist" | "build" | "out" | "venv"
                | "__pycache__" | "Pods" | "DerivedData" | "coverage" | "bin" | "obj")
    }
    fn walk(dir: &Path, depth: usize, prefix: &str, out: &mut Vec<String>) {
        if out.len() >= TREE_MAX_ENTRIES {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().filter(|e| !skip(&e.file_name().to_string_lossy())).collect();
        entries.sort_by_key(|e| (!e.path().is_dir(), e.file_name()));
        let total = entries.len();
        for (i, e) in entries.into_iter().enumerate() {
            if out.len() >= TREE_MAX_ENTRIES {
                out.push(format!("{prefix}… (truncated)"));
                return;
            }
            // In very crowded folders the first 40 entries are enough
            if i >= 40 {
                out.push(format!("{prefix}… (+{} entries)", total - i));
                break;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() {
                let git = if e.path().join(".git").exists() { "  [git]" } else { "" };
                out.push(format!("{prefix}{name}/{git}"));
                if depth + 1 < TREE_DEPTH {
                    walk(&e.path(), depth + 1, &format!("{prefix}  "), out);
                }
            } else {
                out.push(format!("{prefix}{name}"));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 0, "", &mut out);
    out.join("\n")
}

fn repos_block(repos: &[RepoInfo]) -> String {
    if repos.is_empty() {
        return "No git repository found.".into();
    }
    repos
        .iter()
        .map(|r| {
            let commit = r.last_commit.as_ref().map(|c| format!("{} \"{}\" ({})", c.hash, c.message, c.date)).unwrap_or_else(|| "no commits".into());
            format!(
                "- {} (path: {}) branch: {} · remote: {} · last commit: {}{}",
                r.name,
                r.rel_path,
                r.branch.as_deref().unwrap_or("?"),
                r.remote_url.as_deref().unwrap_or("none"),
                commit,
                if r.dirty { " · has uncommitted changes" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Documents left from the previous analysis (which the user may have edited); when updating them the agent
/// keeps correct information that was added by hand.
fn existing_docs(root: &Path, project: &Project) -> String {
    const MAIN_MAX: usize = 16 * 1024;
    const SUB_MAX: usize = 6 * 1024;
    let clip = |s: String, max: usize| if s.len() > max { format!("{}\n… (truncated)", &s[..s.floor_char_boundary(max)]) } else { s };
    let mut out = String::new();
    if let Ok(doc) = claude_files::read(root, claude_files::PROJECT_DOC) {
        out.push_str(&format!("\n--- {} ---\n{}\n", claude_files::PROJECT_DOC, clip(doc, MAIN_MAX)));
    }
    for sp in &project.analysis.subprojects {
        if let Some(rel) = &sp.doc_path
            && let Ok(doc) = claude_files::read(root, rel) {
                out.push_str(&format!("\n--- {rel} ---\n{}\n", clip(doc, SUB_MAX)));
            }
    }
    out
}

fn build_prompt(p: &Project, tree: &str, existing: &str) -> String {
    let lang = if crate::i18n::is_en() { "English" } else { "Turkish" };
    let multi_hint = if p.git.repos.iter().filter(|r| r.rel_path != ".").count() > 1 {
        "\nNOTE: This folder contains several separate git repositories. They are most likely parts of one product (e.g. backend, frontend, mobile, admin). Treat each repository as its own subproject and work out how they relate.\n"
    } else {
        ""
    };
    let existing_block = if existing.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\nEXISTING DOCUMENTS from a previous analysis. The user may have edited them by hand. Update them instead of starting over: keep manually added information that is still correct, fix what is outdated, and keep the same section structure.\n{existing}\n"
        )
    };
    format!(
r#"You are a software project analysis agent. Your job is to study the project "{name}" and produce (1) a compact PROJECT.md describing its purpose, structure and technology, (2) one document per subproject, and (3) the configuration for running it in parallel development slots. These documents will be given to other AI agents as context, so they must be dense, accurate and free of filler.

Project root: {path}  (this is your working directory)
Git repositories (scanned up to {depth} levels deep):
{repos}
{multi_hint}
Folder tree ({tree_depth} levels, noisy folders removed; [git] = separate repository):
```
{tree}
```
{existing_block}
WORKING RULES (token efficiency matters):
- You already have the tree above; do not run broad Glob scans.
- Read manifest and doc files first: README*, package.json, Cargo.toml, go.mod, pyproject.toml, requirements.txt, pom.xml, build.gradle*, composer.json, Gemfile, *.csproj, pubspec.yaml, Dockerfile, docker-compose*, compose*.yml, Makefile, justfile, Procfile, .env.example / .env.sample, .github/workflows.
- Do not read all source code. Look at no more than 2-3 entry-point files per subproject (main, app, index, router …).
- Stay around 30 files in total. Read only the beginning of large files.
- Use targeted Grep to find how one subproject uses another (API base URLs, shared packages, environment variables).

SLOT CONFIGURATION ("workspace" field):
Software Factory develops several jobs in parallel. Each slot is a separate git worktree at <project>/.worktrees/<slot>/ with the same layout as the project root (for multi-repo folders each repository sits at its same relative path). Every slot gets its own range of {step} consecutive ports starting at {{port}}, and optionally its own database.
- runtime: "docker" if the app is meant to run through docker compose; "mixed" if only services (database, cache, queue) run in docker and the app runs on the host; otherwise "native".
- dbMode: "per-slot" if the project uses a database that tests write to; "shared" only if a per-slot database is impractical; "none" if there is no database. dbEngine: the engine you found (empty if none).
- services: extra named ports of one slot, one "name=offset" line each (name: lowercase letters, digits, - or _; offset 1..{max_offset}); the slot port of service name+offset is {{port}} + offset. The main app port is {{port}} (reserved name "app"); empty if the project has a single service. Example: "web=1" for a separate frontend dev server.
- env: KEY=value lines that make one slot run in isolation. Use the variable names the project actually reads (from .env.example, config files, docker-compose). Placeholders: {{project}} {{slot}} {{port}} {{port:<name>}} (a name from services) {{db}} {{path}}. Give each service its own port (e.g. API on {{port}}, web on {{port:web}} with services "web=1") and point clients at the right one. For docker include COMPOSE_PROJECT_NAME={{project}}_{{slot}}.
- setupCommand / startCommand / testCommand: real shell commands run from the slot root. For multi-repo folders chain per-subproject commands, e.g. "(cd api && cargo build) && (cd web && npm ci)". Make the start command honour the env ports (e.g. "npm run dev -- --port $WEB_PORT"). Only use scripts that exist; leave a field empty if nothing fits.
- agentCommands: suggested command prefixes (one per line, no wildcards) for everyday project work: installing or adding dependencies, code generators, migrations, linters and formatters. They are never saved automatically; the user reviews them and adds them in the UI. In a normal round a bash command that starts with an entry runs without approval (e.g. "npm" covers "npm install x" and "npm run build"; "vendor/bin/sail" covers "vendor/bin/sail artisan migrate"). In a round opened by external review feedback the rules are stricter: package manager and make commands only run without approval in a known build/test form (e.g. "npm test", "npm run <script>", "cargo build", "make <target>"), installs always ask, and the command is pinned to the repository folder. Use the entry points the project really uses, e.g. "vendor/bin/sail" for Laravel Sail, "composer" for plain Laravel, "npm" / "pnpm" / "yarn" for Node, "cargo" for Rust, "make" when there is a Makefile. Never suggest programs that are refused as entries: shells and interpreters (bash, sh, python, node, php, so not "php artisan"), package runners (npx, npm exec, uvx), wrappers that run other commands (env, timeout, xargs, find), container and remote tools (docker, docker compose, kubectl, ssh), git, sf, or destructive and network commands (rm, sudo, curl, wget).
- notes: one or two sentences on which files you based this on.

OUTPUT (structured):
OUTPUT LANGUAGE: write summary, role, description, notes, relation descriptions and every markdown document in {lang}.

- summary: 2-3 sentences on what the project is.
- layout: "single" for one application; "multi" if it contains several independent apps/repos/packages (multi-repo folder or monorepo).
- stack: main technologies (e.g. "Rust", "Axum", "Vue 3", "PostgreSQL"). At most 12.
- subprojects: when layout is "multi", one entry per subproject with name, path (relative to the root), role (backend, frontend, mobile, admin panel, library, infrastructure, documentation …), stack, description (1-2 sentences) and markdown. Empty array for "single".
  Each subproject markdown is that subproject's own document (max ~120 lines): # <name>, then Overview, Tech stack, Running (install/dev/test/build commands inside that folder), Key directories and entry points, Dependencies on other subprojects, Notes.
- relations: for "multi", how subprojects depend on each other (from, to, kind, description). Empty array otherwise.
- markdown: the full PROJECT.md with these sections:
  # {name}
  {sections}
  For "multi", the Subprojects section must link each subproject document as [name](subprojects/<file>.md) where <file> is: {files}.
  Keep it under 250 lines. Mark guesses with "{probably}"; do not invent facts.
"#,
        name = p.name,
        path = p.path,
        depth = MAX_DEPTH,
        repos = repos_block(&p.git.repos),
        tree_depth = TREE_DEPTH,
        step = p.slots.port_step,
        max_offset = p.slots.port_step.saturating_sub(1),
        probably = if crate::i18n::is_en() { "probably" } else { "muhtemelen" },
        files = "the subproject path lower-cased with every character other than a-z, 0-9 and _ replaced by '-' (e.g. apps/web → apps-web)",
        sections = SECTIONS,
    )
}

const SECTIONS: &str = "## Overview
  ## Subprojects     (only for multi: table name | path | role | tech | document link)
  ## Relations       (only for multi: how subprojects talk to each other — API calls, shared packages, shared database, build/deploy order)
  ## Tech stack
  ## Running         (real commands you found: install, dev, test, build; say so if none)
  ## Parallel slots  (runtime, ports and database isolation you chose for the workspace, one short paragraph)
  ## Key directories and entry points
  ## Git repositories (repo | branch | remote)
  ## Notes           (notable risks, missing docs, inconsistencies; keep short if none)";

/// Turns the agent's tool use into a short text to show the user, in the UI language.
pub(crate) fn describe_tool(name: &str, input: &Value, root: &str) -> Option<String> {
    let rel = |s: &str| s.strip_prefix(root).map(|r| r.trim_start_matches('/')).filter(|r| !r.is_empty()).unwrap_or(s).to_string();
    let get = |k: &str| input.get(k).and_then(Value::as_str);
    match name {
        "Read" => get("file_path").map(|f| { let f = rel(f); tr!("{f} okunuyor", "Reading {f}") }),
        "Glob" => get("pattern").map(|p| tr!("Dosyalar aranıyor: {p}", "Searching files: {p}")),
        "Grep" => get("pattern").map(|p| match get("path") {
            Some(d) => { let d = rel(d); tr!("\"{p}\" aranıyor ({d})", "Searching \"{p}\" ({d})") }
            None => tr!("\"{p}\" aranıyor", "Searching \"{p}\""),
        }),
        "StructuredOutput" => Some(tr!("Özet ve PROJECT.md yazılıyor", "Writing summary and PROJECT.md")),
        _ => None,
    }
}

async fn push_activity(store: &Store, id: &str, text: String) {
    let _ = store
        .update(id, |p| {
            p.analysis.activity.push(ActivityItem { at: Utc::now(), text });
            let n = p.analysis.activity.len();
            if n > MAX_ACTIVITY {
                p.analysis.activity.drain(..n - MAX_ACTIVITY);
            }
        })
        .await;
}

pub(crate) fn parse_usage(result: &Value) -> Option<TokenUsage> {
    let u = result.get("usage")?;
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    Some(TokenUsage {
        input: n("input_tokens"),
        output: n("output_tokens"),
        cache_read: n("cache_read_input_tokens"),
        cache_write: n("cache_creation_input_tokens"),
    })
}

/// `claude -p` arguments of the analysis agent (read-only tools, data folder ban, JSON schema)
fn claude_args(cfg: &AnalysisConfig, prompt: &str) -> Vec<String> {
    let mut a: Vec<String> = ["-p", prompt, "--model", &cfg.model, "--effort", &cfg.effort, "--output-format", "stream-json", "--verbose"].map(String::from).to_vec();
    a.extend(["--no-session-persistence", "--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands"].map(String::from));
    a.extend(["--tools", "Read,Glob,Grep", "--permission-mode", "dontAsk"].map(String::from));
    a.extend(crate::agent::runner::data_dir_deny_args());
    a.extend(["--json-schema".to_string(), output_schema().to_string()]);
    a
}

/// Starts the analysis in the background. Returns false if it is already running.
pub async fn start(store: Store, jobs: JobStore, cfg: AnalysisConfig, id: String) -> anyhow::Result<bool> {
    launch(store, jobs, cfg, id, false).await
}

/// The same analysis started by SF itself (`doc_refresh`): it renews the documents only. The slot settings and
/// the last suggestion stay as they are, and if it fails the previous result does too.
pub async fn refresh(store: Store, jobs: JobStore, cfg: AnalysisConfig, id: String) -> anyhow::Result<bool> {
    launch(store, jobs, cfg, id, true).await
}

async fn launch(store: Store, jobs: JobStore, cfg: AnalysisConfig, id: String, auto: bool) -> anyhow::Result<bool> {
    let mut already_running = false;
    let run_id = uuid::Uuid::new_v4().to_string();
    store
        .update(&id, |p| {
            if p.analysis.status == AnalysisStatus::Running {
                already_running = true;
                return;
            }
            let now = Utc::now();
            p.push_run(Run {
                id: run_id.clone(),
                kind: RunKind::Analysis,
                title: "Project analysis".into(),
                status: RunStatus::Running,
                model: Some(cfg.model.clone()),
                effort: Some(cfg.effort.clone()),
                queued_at: now,
                started_at: Some(now),
                finished_at: None,
                duration_ms: None,
                cost_usd: None,
                usage: None,
                error: None,
            });
            let previous = auto.then(|| Box::new(p.analysis.clone()));
            p.analysis = Analysis {
                status: AnalysisStatus::Running,
                model: Some(cfg.model.clone()),
                effort: Some(cfg.effort.clone()),
                started_at: Some(Utc::now()),
                activity: vec![ActivityItem { at: Utc::now(), text: tr!("Klasör yapısı çıkarılıyor", "Mapping folder structure") }],
                // Keep the results of the previous successful analysis visible until the new one arrives;
                // subproject documents are also given to the agent as "existing document"
                doc_path: p.analysis.doc_path.clone(),
                subprojects: p.analysis.subprojects.clone(),
                relations: p.analysis.relations.clone(),
                workspace: p.analysis.workspace.clone(),
                workspace_applied: p.analysis.workspace_applied,
                documented_at: p.analysis.documented_at,
                unmerged_jobs: p.analysis.unmerged_jobs.clone(),
                previous,
                ..Default::default()
            };
        })
        .await?
        .with_context(|| tr!("Proje bulunamadı", "Project not found"))?;
    if already_running {
        return Ok(false);
    }

    tokio::spawn(async move {
        // Before the agent reads the folder: what is merged while it works may or may not get into the documents
        let unmerged = match store.get(&id).await {
            Some(p) => crate::doc_refresh::unmerged_jobs(&p, &jobs.list(&id).await).await,
            None => vec![],
        };
        let result = run(&store, &cfg, &id, &run_id).await;
        let finished = Utc::now();
        let _ = store
            .update(&id, |p| {
                let a = &mut p.analysis;
                let previous = a.previous.take();
                a.finished_at = Some(finished);
                a.duration_ms = a.started_at.map(|s| (finished - s).num_milliseconds().max(0) as u64);
                let duration_ms = a.duration_ms;
                let ok = result.is_ok();
                let err_text = result.as_ref().err().map(|e| format!("{e:#}"));
                match result {
                    Ok(out) => {
                        a.status = AnalysisStatus::Done;
                        a.summary = Some(out.summary);
                        a.layout = Some(out.layout);
                        a.stack = out.stack;
                        a.subprojects = out.subprojects;
                        a.relations = out.relations;
                        a.doc_path = Some(out.doc.to_string_lossy().into_owned());
                        a.cost_usd = out.cost;
                        a.documented_at = a.started_at;
                        a.unmerged_jobs = unmerged;
                        a.activity.push(ActivityItem { at: finished, text: tr!("Analiz tamamlandı", "Analysis complete") });
                        if !auto {
                            // Slot layout: the suggestion is applied directly if the user has not set it by hand
                            a.workspace_applied = false;
                            let mut suggestion = out.workspace;
                            if let Some(w) = suggestion.as_mut() {
                                crate::workspace::clean_suggestion(w);
                            }
                            if let Some(w) = &suggestion
                                && !p.slots_customized {
                                    match p.slots.apply(w) {
                                        Ok(()) => a.workspace_applied = true,
                                        Err(e) => tracing::warn!(project = %p.id, "could not apply slot suggestion: {}", e.message),
                                    }
                                }
                            p.analysis.workspace = suggestion;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(project = %p.id, "analysis failed: {e:#}");
                        match previous {
                            // The run keeps the error
                            Some(before) => *a = *before,
                            None => {
                                a.status = AnalysisStatus::Failed;
                                a.error = Some(format!("{e:#}"));
                            }
                        }
                    }
                }
                if let Some(r) = p.run_mut(&run_id) {
                    r.status = if ok { RunStatus::Done } else { RunStatus::Failed };
                    r.finished_at = Some(finished);
                    r.duration_ms = duration_ms;
                    r.error = err_text;
                }
            })
            .await;
    });
    Ok(true)
}

async fn run(store: &Store, cfg: &AnalysisConfig, id: &str, run_id: &str) -> anyhow::Result<Outcome> {
    let project = store.get(id).await.with_context(|| tr!("Proje bulunamadı", "Project not found"))?;
    let root = PathBuf::from(&project.path);
    let (tree, existing) = tokio::task::spawn_blocking({
        let root = root.clone();
        let project = project.clone();
        move || (build_tree(&root), existing_docs(&root, &project))
    })
    .await?;
    let prompt = build_prompt(&project, &tree, &existing);
    push_activity(store, id, tr!("Analiz ajanı başlatılıyor", "Starting analysis agent")).await;

    let mut child = Command::new(&cfg.claude_bin)
        .current_dir(&root)
        .args(claude_args(cfg, &prompt))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| { let b = &cfg.claude_bin; tr!("'{b}' çalıştırılamadı. Claude Code kurulu ve PATH'te mi?", "Could not run '{b}'. Is Claude Code installed and on PATH?") })?;

    let stdout = child.stdout.take().with_context(|| tr!("stdout alınamadı", "Could not capture stdout"))?;
    let mut stderr = child.stderr.take().with_context(|| tr!("stderr alınamadı", "Could not capture stderr"))?;
    let stderr_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut final_result: Option<Value> = None;
    let read_loop = async {
        while let Some(line) = lines.next_line().await? {
            let Ok(ev) = serde_json::from_str::<Value>(&line) else { continue };
            match ev.get("type").and_then(Value::as_str) {
                Some("assistant") => {
                    let content = ev.pointer("/message/content").and_then(Value::as_array).cloned().unwrap_or_default();
                    for c in content {
                        if c.get("type").and_then(Value::as_str) == Some("tool_use") {
                            let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
                            if let Some(t) = describe_tool(name, c.get("input").unwrap_or(&Value::Null), &project.path) {
                                push_activity(store, id, t).await;
                            }
                        }
                    }
                }
                Some("result") => final_result = Some(ev),
                _ => {}
            }
        }
        anyhow::Ok(())
    };

    match tokio::time::timeout(cfg.timeout, read_loop).await {
        Ok(r) => r?,
        Err(_) => {
            let _ = child.kill().await;
            let mins = cfg.timeout.as_secs() / 60;
            bail!(tr!("Analiz {mins} dakikada tamamlanamadı ve durduruldu.", "Analysis did not finish within {mins} minutes and was stopped."));
        }
    }
    let status = child.wait().await?;
    let stderr = stderr_task.await.unwrap_or_default();

    let result = final_result.ok_or_else(|| {
        let tail: String = stderr.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        anyhow!(tr!("Ajan sonuç üretmeden kapandı (çıkış: {status}). {tail}", "Agent exited without a result (exit: {status}). {tail}"))
    })?;
    // Cost and token usage are recorded even if the agent fails
    let cost = result.get("total_cost_usd").and_then(Value::as_f64);
    let usage = parse_usage(&result);
    store
        .update(id, |p| {
            if let Some(r) = p.run_mut(run_id) {
                r.cost_usd = cost;
                r.usage = usage;
            }
        })
        .await?;
    if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        let msg = result.get("result").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| tr!("bilinmeyen hata", "unknown error"));
        bail!(tr!("Ajan hata verdi: {msg}", "Agent reported an error: {msg}"));
    }
    let structured = result.get("structured_output").cloned().with_context(|| tr!("Ajan yapılandırılmış çıktı döndürmedi", "Agent returned no structured output"))?;
    let out: AgentOutput = serde_json::from_value(structured).with_context(|| tr!("Ajan çıktısı beklenen biçimde değil", "Agent output is not in the expected format"))?;

    // The documents live inside the project, where Claude Code can read them too
    let doc = root.join(claude_files::PROJECT_DOC);
    let AgentOutput { summary, layout, stack, subprojects, relations, workspace, markdown } = out;
    let subprojects = tokio::task::spawn_blocking(move || write_docs(&root, &markdown, subprojects)).await??;
    Ok(Outcome { summary, layout, stack, subprojects, relations, workspace, doc, cost })
}

/// Writes PROJECT.md and the subproject documents. If the agent forgot the subproject links in the main
/// document, a link list is appended.
fn write_docs(root: &Path, markdown: &str, subs: Vec<AgentSubProject>) -> anyhow::Result<Vec<SubProject>> {
    use claude_files::WriteMode::Overwrite;
    let mut used: Vec<String> = vec![];
    let mut out = vec![];
    for s in subs {
        let mut slug = sub_slug(&s.path, &s.name);
        let base = slug.clone();
        let mut n = 2;
        while used.contains(&slug) {
            slug = format!("{base}-{n}");
            n += 1;
        }
        used.push(slug.clone());
        let doc_path = (!s.markdown.trim().is_empty()).then(|| format!("{}/{slug}.md", claude_files::SUBPROJECT_DIR));
        if let Some(rel) = &doc_path {
            claude_files::write(root, rel, &s.markdown, Overwrite)?;
        }
        out.push(SubProject { name: s.name, path: s.path, role: s.role, stack: s.stack, description: s.description, doc_path });
    }
    let mut main = markdown.to_string();
    let missing: Vec<_> = out
        .iter()
        .filter_map(|s| s.doc_path.as_ref().map(|d| (s, d.trim_start_matches(".claude/").to_string())))
        .filter(|(_, rel)| !main.contains(rel.as_str()))
        .collect();
    if !missing.is_empty() {
        main.push_str(if crate::i18n::is_en() { "\n\n## Subproject documents\n\n" } else { "\n\n## Alt proje belgeleri\n\n" });
        for (s, rel) in missing {
            main.push_str(&format!("- [{}]({rel}) — {}\n", s.name, s.role));
        }
    }
    claude_files::write(root, claude_files::PROJECT_DOC, &main, Overwrite)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_spawn_denies_the_data_dir() {
        let a = claude_args(&AnalysisConfig::from_env(), "p");
        let i = a.iter().position(|x| x == "--disallowedTools").expect("deny args");
        assert_eq!(a[i + 1], crate::agent::runner::data_dir_denied(&crate::agent::runner::server_data_dir()));
        let t = a.iter().position(|x| x == "--tools").unwrap();
        assert_eq!(a[t + 1], "Read,Glob,Grep");
    }

    #[test]
    fn subproject_slugs() {
        assert_eq!(sub_slug("apps/web", "Web"), "apps-web");
        assert_eq!(sub_slug(".", "Main App"), "main-app");
        assert_eq!(sub_slug("Mobile_App", "x"), "mobile_app");
    }

    #[test]
    fn docs_are_written_and_linked() {
        let root = std::env::temp_dir().join(format!("sf-an-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let sub = |path: &str| AgentSubProject {
            name: path.into(), path: path.into(), role: "backend".into(), stack: vec![], description: "d".into(), markdown: format!("# {path}"),
        };
        let out = write_docs(&root, "# P\n\n[api](subprojects/api.md)", vec![sub("api"), sub("web")]).unwrap();
        assert_eq!(out[1].doc_path.as_deref(), Some(".claude/subprojects/web.md"));
        assert_eq!(std::fs::read_to_string(root.join(".claude/subprojects/web.md")).unwrap(), "# web");
        let main = std::fs::read_to_string(root.join(".claude/PROJECT.md")).unwrap();
        assert_eq!(main.matches("subprojects/api.md").count(), 1);
        assert!(main.contains("(subprojects/web.md)"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_output_parses() {
        let v = json!({
            "summary": "s", "layout": "multi", "stack": [], "subprojects": [], "relations": [], "markdown": "m",
            "workspace": { "runtime": "mixed", "dbMode": "per-slot", "dbEngine": "postgres", "env": "PORT={port}\nWEB_PORT={port:web}",
                "services": "web=1", "setupCommand": "npm ci", "startCommand": "", "testCommand": "npm test", "agentCommands": "npm\nnpx prisma", "notes": "n" }
        });
        let out: AgentOutput = serde_json::from_value(v).unwrap();
        let w = out.workspace.unwrap();
        let mut slots = crate::workspace::SlotSettings::default();
        slots.apply(&w).unwrap();
        assert_eq!(slots.runtime, crate::workspace::SlotRuntime::Mixed);
        assert_eq!(slots.test_command, "npm test");
        // Agent commands are not saved automatically from the suggestion (the user adds them in the UI)
        assert!(slots.agent_command_list().is_empty());
        assert_eq!(slots.slots.len(), 3);
        assert_eq!(slots.services, "web=1");
    }

    #[test]
    fn agent_command_advice_matches_the_permission_rules() {
        let p = crate::slots::env::tests::project("/tmp/x");
        let prompt = build_prompt(&p, "tree", "");
        let line = prompt.lines().find(|l| l.starts_with("- agentCommands:")).unwrap();
        let (suggest, refuse) = line.split_once("Never suggest").unwrap();
        let entries = suggest.split_once("Use the entry points").unwrap().1;
        // every suggested entry must be allowable; rejected ones are really rejected
        for e in entries.split('"').skip(1).step_by(2) {
            assert!(!crate::permissions::never_allowed(e), "{e}");
        }
        for e in ["php artisan", "docker compose", "npx", "bash", "git", "sf", "timeout", "rm", "curl"] {
            assert!(crate::permissions::never_allowed(e) && refuse.contains(e), "{e}");
        }
    }

    #[test]
    fn prompt_uses_named_ports() {
        let p = crate::slots::env::tests::project("/tmp/x");
        let prompt = build_prompt(&p, "tree", "");
        assert!(!prompt.contains("{port+"), "{prompt}");
        assert!(prompt.contains("{port:web}") && prompt.contains("- services:"), "{prompt}");
        let schema = output_schema();
        let ws = &schema["properties"]["workspace"];
        assert!(ws["properties"]["services"].is_object());
        assert!(ws["required"].as_array().unwrap().iter().any(|v| v == "services"));
    }
}

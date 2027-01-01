//! Project work layout: parallel development slots and model/effort choice per stage.
//!
//! Each slot is a separate git worktree. A slot has its own ports and (if wanted) its own database for
//! browser tests and unit tests; these settings become environment variables when the slot is created.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::model::Project;

pub const MAX_SLOTS: usize = 16;
/// Default worktree folder (relative to the project root)
pub const WORKTREE_DIR: &str = ".worktrees";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SlotRuntime {
    /// Brought up with docker compose (each slot is a separate compose project)
    Docker,
    /// Runs directly on the machine (npm run dev, cargo run …)
    #[default]
    Native,
    /// Some services in docker (e.g. the database), the app on the machine
    Mixed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DbMode {
    /// No database needed
    None,
    /// All slots use the same database
    Shared,
    /// A separate database per slot (tests do not break each other)
    #[default]
    PerSlot,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotDef {
    /// Short id: a-z, 0-9, '-' (becomes the worktree folder and compose name)
    pub id: String,
    pub name: String,
    /// How many minutes at most a job can hold this slot; None = unlimited
    #[serde(default)]
    pub max_minutes: Option<u32>,
}

/// Cleanup to run in the slot when the job ends/is dropped
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Teardown {
    pub stop_app: bool,
    pub compose_down: bool,
    pub remove_worktree: bool,
    pub delete_branch: bool,
    /// Extra cleanup command (in the slot worktree, placeholders are expanded)
    pub command: String,
}

impl Default for Teardown {
    fn default() -> Self {
        Self { stop_app: true, compose_down: true, remove_worktree: true, delete_branch: false, command: String::new() }
    }
}

fn default_idle_minutes() -> u32 {
    15
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotSettings {
    pub slots: Vec<SlotDef>,
    pub runtime: SlotRuntime,
    /// Root folder of worktrees; if empty `<project>/.worktrees` (added to the repo's .git/info/exclude list)
    pub worktree_root: Option<String>,
    /// First port of the first slot; base + i*step for slot i
    pub base_port: u16,
    pub port_step: u16,
    pub db_mode: DbMode,
    /// postgres, mysql, mariadb, mongodb, sqlite, mssql …
    pub db_engine: String,
    /// Placeholders: {project} {slot}
    pub db_name: String,
    /// Slot environment variables (KEY=value lines). Placeholders: {project} {slot} {port} {db} {path}
    pub env: String,
    /// Once, when the worktree is created (npm ci, migrate …)
    pub setup_command: String,
    /// Brings the app up (docker compose up -d, npm run dev …)
    pub start_command: String,
    /// Unit tests
    pub test_command: String,
    /// Extra command prefixes the development agent may run in Bash (one per line;
    /// e.g. `vendor/bin/sail`, `composer`). Default: read-only git only.
    #[serde(default)]
    pub agent_commands: String,
    /// Computed by the server: old records in `agent_commands` whose program can no longer be allowed
    /// (the UI shows a warning badge; they are not auto-approved in a tainted round). Recomputed on read.
    #[serde(default)]
    pub blocked_agent_commands: Vec<String>,
    /// Computed by the server: records that cannot get any command auto-approved because of the package
    /// manager rules (e.g. `uv run pytest`, `yarn build`, `npm publish`); asked every time
    #[serde(default)]
    pub never_auto_agent_commands: Vec<String>,
    /// Extra service ports: `name=offset` per line (port = slot port + offset). The main port is always `app`.
    #[serde(default)]
    pub services: String,
    /// A slot with no agent activity for this many minutes counts as "stale"
    #[serde(default = "default_idle_minutes")]
    pub idle_minutes: u32,
    #[serde(default)]
    pub teardown: Teardown,
}

impl Default for SlotSettings {
    fn default() -> Self {
        Self {
            slots: ["a", "b", "c"].iter().map(|id| SlotDef { id: id.to_string(), name: format!("Slot {}", id.to_uppercase()), max_minutes: None }).collect(),
            runtime: SlotRuntime::Native,
            worktree_root: None,
            base_port: 5100,
            port_step: 10,
            db_mode: DbMode::PerSlot,
            db_engine: "postgres".into(),
            db_name: "{project}_{slot}".into(),
            env: "PORT={port}\nDATABASE_URL=postgres://localhost:5432/{db}".into(),
            setup_command: String::new(),
            start_command: String::new(),
            test_command: String::new(),
            agent_commands: String::new(),
            blocked_agent_commands: vec![],
            never_auto_agent_commands: vec![],
            services: String::new(),
            idle_minutes: default_idle_minutes(),
            teardown: Teardown::default(),
        }
    }
}

/// Service name of the main app port (offset 0, reserved)
pub const APP_SERVICE: &str = "app";
const MAX_SERVICES: usize = 10;

fn service_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'))
}

fn parse_services(text: &str, port_step: u16) -> Result<(), ApiError> {
    let mut seen: Vec<String> = vec![];
    for line in service_lines(text) {
        let bad = || ApiError::invalid(tr!(
            "Geçersiz servis satırı: '{line}' (ad=offset; ad a-z ile başlar, a-z 0-9 _ -, en fazla 20 karakter)",
            "Invalid service line: '{line}' (name=offset; name starts with a-z, then a-z 0-9 _ -, at most 20 characters)"
        ));
        let (name, offset) = line.split_once('=').ok_or_else(bad)?;
        let name = name.trim();
        let name_ok = name.len() <= 20
            && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if !name_ok {
            return Err(bad());
        }
        if name == APP_SERVICE {
            return Err(ApiError::invalid(tr!("'app' ayrılmış servis adıdır (ana port)", "'app' is the reserved name of the main port")));
        }
        let offset: u16 = offset.trim().parse().map_err(|_| bad())?;
        if offset == 0 || offset >= port_step {
            return Err(ApiError::invalid(tr!(
                "Servis offset'i 1 ile {} arasında olmalı: {line}",
                "Service offset must be between 1 and {}: {line}",
                port_step.saturating_sub(1)
            )));
        }
        if seen.iter().any(|s| s == name) {
            return Err(ApiError::invalid(tr!("Servis adı tekrarlanıyor: {name}", "Duplicate service name: {name}")));
        }
        seen.push(name.to_string());
    }
    if seen.len() > MAX_SERVICES {
        return Err(ApiError::invalid(tr!("En fazla {MAX_SERVICES} servis tanımlanabilir", "At most {MAX_SERVICES} services can be defined")));
    }
    Ok(())
}

impl SlotSettings {
    pub fn validate(mut self) -> Result<Self, ApiError> {
        if self.slots.is_empty() || self.slots.len() > MAX_SLOTS {
            return Err(ApiError::invalid(tr!("Slot sayısı 1 ile {} arasında olmalı", "Slot count must be between 1 and {}", MAX_SLOTS)));
        }
        let mut seen = vec![];
        for s in &mut self.slots {
            s.id = s.id.trim().to_lowercase();
            s.name = s.name.trim().to_string();
            let ok = !s.id.is_empty()
                && s.id.len() <= 16
                && s.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !s.id.starts_with('-');
            if !ok {
                let id = &s.id;
                return Err(ApiError::invalid(tr!(
                    "Geçersiz slot kimliği: '{id}' (a-z, 0-9, '-'; en fazla 16 karakter)",
                    "Invalid slot id: '{id}' (a-z, 0-9, '-'; at most 16 characters)"
                )));
            }
            if seen.contains(&s.id) {
                let id = &s.id;
                return Err(ApiError::invalid(tr!("Slot kimliği tekrarlanıyor: {id}", "Duplicate slot id: {id}")));
            }
            seen.push(s.id.clone());
            if s.name.is_empty() {
                s.name = format!("Slot {}", s.id.to_uppercase());
            }
            s.name = s.name.chars().take(40).collect();
            if s.max_minutes.is_some_and(|m| !(1..=1440).contains(&m)) {
                return Err(ApiError::invalid(tr!("Azami slot süresi 1–1440 dakika olmalı", "Max slot time must be 1–1440 minutes")));
            }
        }
        if self.port_step == 0 {
            return Err(ApiError::invalid(tr!("Port aralığı 0 olamaz", "Port step cannot be 0")));
        }
        let last = self.base_port as u32 + (self.slots.len() as u32 - 1) * self.port_step as u32;
        if self.base_port < 1024 || last + self.port_step as u32 > 65535 {
            return Err(ApiError::invalid(tr!("Portlar 1024–65535 aralığında kalmalı", "Ports must stay within 1024–65535")));
        }
        if !(1..=240).contains(&self.idle_minutes) {
            return Err(ApiError::invalid(tr!("Hareketsizlik süresi 1–240 dakika olmalı", "Idle time must be 1–240 minutes")));
        }
        if self.teardown.command.len() > 2000 {
            return Err(ApiError::invalid(tr!("Alan çok uzun", "Field is too long")));
        }
        self.teardown.command = self.teardown.command.trim().to_string();
        self.worktree_root = self.worktree_root.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        if let Some(r) = &self.worktree_root
            && !Path::new(r).is_absolute() {
                return Err(ApiError::invalid(tr!("Worktree klasörü mutlak yol olmalı", "Worktree folder must be an absolute path")));
            }
        self.db_engine = self.db_engine.trim().chars().take(30).collect();
        self.db_name = self.db_name.trim().chars().take(80).collect();
        // The database name goes into commands and the environment: only safe characters and {project}/{slot}
        let bare = self.db_name.replace("{project}", "").replace("{slot}", "");
        if !bare.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            let n = &self.db_name;
            return Err(ApiError::invalid(tr!(
                "Geçersiz veritabanı adı: '{n}' (A-Z, a-z, 0-9, _ ve -; yer tutucular {{project}} {{slot}})",
                "Invalid database name: '{n}' (A-Z, a-z, 0-9, _ and -; placeholders {{project}} {{slot}})"
            )));
        }
        for (field, max) in [(&mut self.env, 8000), (&mut self.setup_command, 2000), (&mut self.start_command, 2000), (&mut self.test_command, 2000), (&mut self.agent_commands, 2000)] {
            if field.len() > max {
                return Err(ApiError::invalid(tr!("Alan çok uzun", "Field is too long")));
            }
            *field = field.trim().to_string();
        }
        let cmds: Vec<String> = self.agent_commands.lines().map(|l| l.trim().trim_end_matches(":*").trim().to_string()).filter(|l| !l.is_empty()).collect();
        if let Some(bad) = cmds.iter().find(|c| c.contains(['(', ')', ',', '"', '\'', '*'])) {
            return Err(ApiError::invalid(tr!("Geçersiz ajan komutu: {bad}", "Invalid agent command: {bad}")));
        }
        self.agent_commands = cmds.join("\n");
        self.refresh_blocked();
        self.services = self.services.trim().to_string();
        parse_services(&self.services, self.port_step)?;
        Ok(self)
    }

    /// Named services (name, offset); the first is always `("app", 0)`, then definition order.
    pub fn services(&self) -> Vec<(String, u16)> {
        let mut out = vec![(APP_SERVICE.to_string(), 0)];
        for l in service_lines(&self.services) {
            if let Some((n, o)) = l.split_once('=')
                && let Ok(o) = o.trim().parse::<u16>()
            {
                out.push((n.trim().to_string(), o));
            }
        }
        out
    }

    /// Worktree root. Default is `.worktrees/` inside the project folder, so slots stay with the project
    /// (not written to the Software Factory data folder).
    pub fn root(&self, project: &Project) -> PathBuf {
        match &self.worktree_root {
            Some(r) => PathBuf::from(r),
            None => Path::new(&project.path).join(WORKTREE_DIR),
        }
    }

    /// Extra command prefixes allowed to the agent
    pub fn agent_command_list(&self) -> Vec<&str> {
        self.agent_commands.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
    }

    pub fn slot_path(&self, project: &Project, slot: &str) -> PathBuf {
        self.root(project).join(slot)
    }

    pub fn port(&self, index: usize) -> u32 {
        self.base_port as u32 + index as u32 * self.port_step as u32
    }
}

/// Slot work layout the analysis agent suggests after looking at the project
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSuggestion {
    pub runtime: SlotRuntime,
    pub db_mode: DbMode,
    #[serde(default)]
    pub db_engine: String,
    /// Named service ports (`name=offset` lines)
    #[serde(default)]
    pub services: String,
    #[serde(default)]
    pub env: String,
    #[serde(default)]
    pub setup_command: String,
    #[serde(default)]
    pub start_command: String,
    #[serde(default)]
    pub test_command: String,
    /// Command prefixes the development agent may run without approval
    #[serde(default)]
    pub agent_commands: String,
    /// Short rationale (which files the decision was based on)
    #[serde(default)]
    pub notes: String,
}

impl SlotSettings {
    /// Applies the suggestion; the slot list, worktree folder and ports are kept.
    pub fn apply(&mut self, w: &WorkspaceSuggestion) -> Result<(), ApiError> {
        let mut next = self.clone();
        next.runtime = w.runtime;
        next.db_mode = w.db_mode;
        if !w.db_engine.trim().is_empty() {
            next.db_engine = w.db_engine.clone();
        }
        next.services = w.services.clone();
        next.env = w.env.clone();
        next.setup_command = w.setup_command.clone();
        next.start_command = w.start_command.clone();
        next.test_command = w.test_command.clone();
        // Agent command permissions are never saved automatically from a suggestion: the user adds them
        // explicitly in the UI
        *self = next.validate()?;
        Ok(())
    }

    /// Recomputes `blocked_agent_commands` and `never_auto_agent_commands`
    pub fn refresh_blocked(&mut self) {
        let list: Vec<String> = self.agent_command_list().into_iter().map(str::to_string).collect();
        self.blocked_agent_commands = list.iter().filter(|c| never_allowed(c)).cloned().collect();
        self.never_auto_agent_commands = list.into_iter().filter(|c| !never_allowed(c) && crate::permissions::never_auto_entry(c)).collect();
    }

    /// On update only newly added prefixes are checked: a program that cannot be allowed cannot be added.
    /// Saved old records keep working in normal rounds (skipped in a tainted round, warned in the UI).
    pub fn check_new_commands(&self, stored: &SlotSettings) -> Result<(), ApiError> {
        let old = stored.agent_command_list();
        if let Some(bad) = self.agent_command_list().into_iter().find(|c| !old.contains(c) && never_allowed(c)) {
            return Err(ApiError::invalid(tr!(
                "Bu program ajan komutu olarak izinli olamaz: {bad}",
                "This program cannot be an allowed agent command: {bad}"
            )));
        }
        Ok(())
    }
}

/// Drops agent commands in the suggestion that cannot be allowed (the UI only suggests addable ones)
pub fn clean_suggestion(w: &mut WorkspaceSuggestion) {
    w.agent_commands = w.agent_commands.lines().map(str::trim).filter(|c| !c.is_empty() && !never_allowed(c)).collect::<Vec<_>>().join("\n");
}

fn never_allowed(cmd: &str) -> bool {
    crate::permissions::never_allowed(cmd)
}

/// Files Software Factory writes into the project folder (relative to the project root). None of them
/// enter the repo: they are hidden via `.git/info/exclude` and copied into slot worktrees.
pub const SF_FILES: &[&str] = &[
    ".claude/PROJECT.md",
    ".claude/subprojects/",
    ".claude/agents/sf-reviewer.md",
    ".claude/agents/sf-tester.md",
    ".claude/skills/software-factory/",
    ".claude/settings.local.json",
    ".claude/sf-rules.md",
];

/// Adds the SF files and (if inside the project) the worktree folder to `.git/info/exclude` of the repo
/// containing the project. This file is local: not committed, not pushed, and applies to all worktrees,
/// so the project's `.gitignore` does not change. If the project is not inside a git repo (e.g. a
/// multi-repo folder) there is nothing to do.
/// Returns: true if the file changed (blocking IO).
pub fn ensure_excludes(project: &Project) -> std::io::Result<bool> {
    let base = Path::new(&project.path);
    let mut rels: Vec<String> = SF_FILES.iter().map(|s| s.to_string()).collect();
    if let Ok(rel) = project.slots.root(project).strip_prefix(base)
        && !rel.as_os_str().is_empty()
    {
        rels.insert(0, format!("{}/", rel.to_string_lossy().replace('\\', "/").trim_matches('/')));
    }
    ensure_exclude_paths(base, &rels)
}

/// Adds the `rels` paths under `root` (project root) to the local exclude file of the repo containing
/// root; missing ones are written under a single comment block.
pub fn ensure_exclude_paths(root: &Path, rels: &[String]) -> std::io::Result<bool> {
    let git = |args: &[&str]| crate::git::git_out_blocking(root, args).ok().filter(|s| !s.is_empty());
    if !root.is_dir() {
        return Ok(false);
    }
    let (Some(top), Some(common)) = (git(&["rev-parse", "--show-toplevel"]), git(&["rev-parse", "--git-common-dir"])) else {
        return Ok(false);
    };
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let Ok(prefix) = canon(root).strip_prefix(canon(Path::new(&top))).map(Path::to_path_buf) else { return Ok(false) };
    let prefix = prefix.to_string_lossy().replace('\\', "/");
    let common = Path::new(&common);
    let file = if common.is_absolute() { common.to_path_buf() } else { root.join(common) }.join("info/exclude");
    if std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(false);
    }
    let current = match std::fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let missing: Vec<String> = rels
        .iter()
        .map(|r| if prefix.is_empty() { format!("/{r}") } else { format!("/{prefix}/{r}") })
        .filter(|p| !current.lines().any(|l| l.trim() == p))
        .collect();
    if missing.is_empty() {
        return Ok(false);
    }
    let mut next = current;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&format!("\n# Software Factory (local only, never committed)\n{}\n", missing.join("\n")));
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, next)?;
    Ok(true)
}

/// Copies the SF files from the project root to the slot worktree (they are not in the repo, so
/// `git worktree add` does not bring them). Those missing at the source are skipped, existing ones at the
/// target are overwritten.
pub fn copy_sf_files(project_root: &Path, slot_root: &Path) -> std::io::Result<()> {
    fn copy(src: &Path, dst: &Path) -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(src)?;
        if meta.file_type().is_symlink() {
            return Ok(());
        }
        if meta.is_dir() {
            std::fs::create_dir_all(dst)?;
            for e in std::fs::read_dir(src)? {
                let e = e?;
                copy(&e.path(), &dst.join(e.file_name()))?;
            }
        } else {
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(src, dst)?;
        }
        Ok(())
    }
    for rel in SF_FILES {
        let rel = rel.trim_end_matches('/');
        let src = project_root.join(rel);
        if src.exists() {
            copy(&src, &slot_root.join(rel))?;
        }
    }
    Ok(())
}

// ---------- model per stage ----------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    /// Discovery analysis run when a project is linked
    ProjectAnalysis,
    /// Analysis turn that clarifies the job's request text
    Analysis,
    Planning,
    Development,
    Review,
    /// The `sf-tester` subagent that tests each task during development
    TaskTest,
    /// Test stage (acceptance test) agent
    Test,
    Deploy,
}

pub const STEPS: [Step; 8] =
    [Step::ProjectAnalysis, Step::Analysis, Step::Planning, Step::Development, Step::Review, Step::TaskTest, Step::Test, Step::Deploy];

pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StepModel {
    pub step: Step,
    pub model: String,
    pub effort: String,
}

fn default_for(step: Step) -> StepModel {
    let (model, effort) = match step {
        Step::ProjectAnalysis => ("claude-opus-5-6", "medium"),
        Step::Analysis => ("claude-opus-5-6", "high"),
        Step::Planning => ("claude-opus-5-6", "high"),
        Step::Development => ("claude-sonnet-5-6", "medium"),
        Step::Review => ("claude-opus-5-6", "medium"),
        Step::TaskTest => ("claude-sonnet-5-6", "low"),
        Step::Test => ("claude-sonnet-5-6", "low"),
        Step::Deploy => ("claude-haiku-5-5", "low"),
    };
    StepModel { step, model: model.into(), effort: effort.into() }
}

/// Setting of a stage missing from the list: in old projects the task test is derived from the Test
/// setting (the user's choice is kept), others get the default
fn fallback_for(step: Step, list: &[StepModel]) -> StepModel {
    match list.iter().find(|m| m.step == Step::Test) {
        Some(t) if step == Step::TaskTest => StepModel { step, ..t.clone() },
        _ => default_for(step),
    }
}

pub fn default_agents() -> Vec<StepModel> {
    STEPS.iter().map(|s| default_for(*s)).collect()
}

/// Model name rule (shared by stage settings and the chain Prompt node)
pub fn valid_model_name(model: &str) -> bool {
    !model.is_empty() && model.len() <= 80 && model.chars().all(|c| c.is_ascii_alphanumeric() || "-._[]".contains(c))
}

/// Completes the incoming list so it includes all stages, and validates it.
pub fn validate_agents(input: Vec<StepModel>) -> Result<Vec<StepModel>, ApiError> {
    let mut out = vec![];
    for step in STEPS {
        let m = input.iter().find(|m| m.step == step).cloned().unwrap_or_else(|| fallback_for(step, &input));
        let model = m.model.trim().to_string();
        if !valid_model_name(&model) {
            return Err(ApiError::invalid(tr!("Geçersiz model adı: {model}", "Invalid model name: {model}")));
        }
        if !EFFORTS.contains(&m.effort.as_str()) {
            let e = &m.effort;
            return Err(ApiError::invalid(tr!("Geçersiz effort: {e}", "Invalid effort: {e}")));
        }
        out.push(StepModel { step, model, effort: m.effort });
    }
    Ok(out)
}

/// Old model ids → new ones (converted when saved project settings are loaded)
const MODEL_RENAMES: [(&str, &str); 2] = [("claude-opus-5-5", "claude-opus-5-6"), ("claude-sonnet-5-5", "claude-sonnet-5-6")];

/// New id for an old model id; an id that does not match exactly (e.g. `claude-haiku-5-5`, with `[1m]`)
/// is unchanged
fn renamed_model(model: &str) -> Option<&'static str> {
    MODEL_RENAMES.iter().find(|(old, _)| *old == model).map(|(_, new)| *new)
}

/// Migrates a saved project's model settings: old ids in stage models and chain Prompt nodes are updated;
/// if there is no task test setting, it is added from the project's Test setting (after Review).
/// Returns: whether anything changed.
pub fn migrate_models(project: &mut Project) -> bool {
    let mut changed = false;
    if !project.agents.iter().any(|m| m.step == Step::TaskTest) {
        let task_test = fallback_for(Step::TaskTest, &project.agents);
        let at = project.agents.iter().position(|m| m.step == Step::Review).map_or(project.agents.len(), |i| i + 1);
        project.agents.insert(at, task_test);
        changed = true;
    }
    // Id migration runs once per project: old versions can also be picked from the list on purpose
    if project.models_migrated {
        return changed;
    }
    project.models_migrated = true;
    changed = true;
    for m in &mut project.agents {
        if let Some(new) = renamed_model(&m.model) {
            m.model = new.into();
            changed = true;
        }
    }
    for node in &mut project.pipeline.chain {
        if let crate::jobs::chain::NodeKind::Prompt { model: Some(model), .. } = &mut node.kind
            && let Some(new) = renamed_model(model)
        {
            *model = new.into();
            changed = true;
        }
    }
    changed
}

/// Model chosen for that stage in the project (default if none)
pub fn agent_for(project: &Project, step: Step) -> StepModel {
    project.agents.iter().find(|m| m.step == step).cloned().unwrap_or_else(|| fallback_for(step, &project.agents))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_parse_and_validate() {
        let ok = SlotSettings { services: "web=1\n# c\napi=2".into(), ..Default::default() }.validate().unwrap();
        assert_eq!(ok.services(), vec![("app".to_string(), 0), ("web".to_string(), 1), ("api".to_string(), 2)]);
        let eleven: String = (0..11).map(|i| format!("s{i}=1\n")).collect();
        for bad in ["app=1", "web=0", "web=10", "Web=1", "web=1\nweb=2", "web", eleven.as_str()] {
            assert!(SlotSettings { services: bad.into(), ..Default::default() }.validate().is_err(), "{bad}");
        }
        let mut v = serde_json::to_value(SlotSettings::default()).unwrap();
        v.as_object_mut().unwrap().remove("services");
        let legacy: SlotSettings = serde_json::from_value(v).unwrap();
        assert_eq!(legacy.services, "");
        assert_eq!(legacy.services(), vec![("app".to_string(), 0)]);
    }

    #[test]
    fn db_name_is_restricted() {
        for ok in ["{project}_{slot}", "app-db_1", "x{slot}"] {
            assert!(SlotSettings { db_name: ok.into(), ..Default::default() }.validate().is_ok(), "{ok}");
        }
        for bad in ["a b", "a'b", "db;rm", "$(x)", "{path}", "a/b"] {
            assert!(SlotSettings { db_name: bad.into(), ..Default::default() }.validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn agent_commands_are_normalized() {
        let ok = SlotSettings { agent_commands: "  vendor/bin/sail \n\ncomposer:*\n".into(), ..Default::default() }.validate().unwrap();
        assert_eq!(ok.agent_command_list(), vec!["vendor/bin/sail", "composer"]);
        for bad in ["rm -rf *", "git status) Bash(rm", "a,b"] {
            assert!(SlotSettings { agent_commands: bad.into(), ..Default::default() }.validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn only_newly_added_commands_are_checked() {
        let stored = SlotSettings { agent_commands: "composer\ngit".into(), ..Default::default() }.validate().unwrap();
        assert_eq!(stored.blocked_agent_commands, vec!["git"], "legacy entry is flagged for the UI");
        let inert = SlotSettings { agent_commands: "npm\npnpm lint\nyarn build\nnpm publish\ngit\nuv run pytest".into(), ..Default::default() }.validate().unwrap();
        assert_eq!(inert.never_auto_agent_commands, vec!["pnpm lint", "yarn build"], "package entries that always ask are flagged");
        assert_eq!(inert.blocked_agent_commands, vec!["npm publish", "git", "uv run pytest"], "package runners and unsafe npm subcommands are blocked entries");
        for bad in ["FOO=1 bash", "BASH", "python3.12", "npx prisma", "/usr/bin/curl", "sf"] {
            let next = SlotSettings { agent_commands: format!("composer\ngit\n{bad}"), ..Default::default() }.validate().unwrap();
            let e = next.check_new_commands(&stored).unwrap_err();
            assert!(e.message.contains(bad), "{bad}: {}", e.message);
        }
        // an old record can be kept, a clean record can be added
        let next = SlotSettings { agent_commands: "composer\ngit\nmake".into(), ..Default::default() }.validate().unwrap();
        assert!(next.check_new_commands(&stored).is_ok());
    }

    #[test]
    fn suggestions_never_save_agent_commands() {
        let mut s = SlotSettings { agent_commands: "composer".into(), ..Default::default() };
        s.apply(&WorkspaceSuggestion { agent_commands: "npm\nmake".into(), test_command: "npm test".into(), ..Default::default() }).unwrap();
        assert_eq!(s.agent_command_list(), vec!["composer"]);
        assert_eq!(s.test_command, "npm test");
        let mut w = WorkspaceSuggestion { agent_commands: "npm\nnpx prisma\ndocker compose\nmake".into(), ..Default::default() };
        clean_suggestion(&mut w);
        assert_eq!(w.agent_commands, "npm\nmake");
    }

    #[test]
    fn slot_validation() {
        let ok = SlotSettings::default().validate().unwrap();
        assert_eq!(ok.slots.len(), 3);
        assert_eq!(ok.port(2), 5120);

        let mut dup = SlotSettings::default();
        dup.slots[1].id = "A ".into();
        assert!(dup.validate().is_err());

        let mut bad = SlotSettings::default();
        bad.slots[0].id = "../x".into();
        assert!(bad.validate().is_err());

        let ports = SlotSettings { base_port: 65530, ..Default::default() };
        assert!(ports.validate().is_err());

        let rel = SlotSettings { worktree_root: Some("wt".into()), ..Default::default() };
        assert!(rel.validate().is_err());
    }

    #[test]
    fn teardown_defaults_and_limits() {
        let d = SlotSettings::default();
        assert_eq!(d.idle_minutes, 15);
        assert!(d.slots.iter().all(|s| s.max_minutes.is_none()));
        assert_eq!(d.teardown, Teardown { stop_app: true, compose_down: true, remove_worktree: true, delete_branch: false, command: String::new() });
        // old records (without the new fields) can be read
        let old: SlotSettings = serde_json::from_value({
            let mut v = serde_json::to_value(&d).unwrap();
            let o = v.as_object_mut().unwrap();
            o.remove("idleMinutes");
            o.remove("teardown");
            v
        })
        .unwrap();
        assert_eq!(old.idle_minutes, 15);
        let mut m = SlotSettings::default();
        m.slots[0].max_minutes = Some(0);
        assert!(m.validate().is_err());
        let mut m = SlotSettings::default();
        m.slots[0].max_minutes = Some(1441);
        assert!(m.validate().is_err());
        let i = SlotSettings { idle_minutes: 241, ..Default::default() };
        assert!(i.validate().is_err());
        let t = SlotSettings { teardown: Teardown { command: "x".repeat(2001), ..Default::default() }, ..Default::default() };
        assert!(t.validate().is_err());
    }

    #[test]
    fn agents_fill_missing_steps() {
        let a = validate_agents(vec![StepModel { step: Step::Test, model: "claude-haiku-5-5".into(), effort: "low".into() }]).unwrap();
        assert_eq!(a.len(), STEPS.len());
        assert_eq!(a.iter().find(|m| m.step == Step::Test).unwrap().model, "claude-haiku-5-5");
        // missing stages are filled with the default
        assert_eq!(a.iter().find(|m| m.step == Step::Review).unwrap().model, "claude-opus-5-6");
        assert_eq!(a.iter().find(|m| m.step == Step::Development).unwrap().model, "claude-sonnet-5-6");
        assert!(validate_agents(vec![StepModel { step: Step::Test, model: "x y".into(), effort: "low".into() }]).is_err());
        assert!(validate_agents(vec![StepModel { step: Step::Test, model: "x".into(), effort: "turbo".into() }]).is_err());
    }

    #[test]
    fn migrate_models_renames_exact_old_ids() {
        use crate::jobs::chain::{ChainNode, NodeKind, Target};
        let mut p = crate::slots::env::tests::project("/tmp/x");
        let set = |p: &mut Project, step: Step, model: &str| p.agents.iter_mut().find(|m| m.step == step).unwrap().model = model.into();
        set(&mut p, Step::Analysis, "claude-opus-5-5");
        set(&mut p, Step::Development, "claude-sonnet-5-5");
        set(&mut p, Step::Review, "claude-opus-5-5[1m]");
        set(&mut p, Step::Deploy, "claude-haiku-5-5");
        let kind = NodeKind::Prompt { prompt: "x".into(), model: Some("claude-sonnet-5-5".into()), effort: None, allowed_commands: vec![] };
        p.pipeline.chain = vec![ChainNode { id: "a".into(), name: "A".into(), kind, on_pass: Target::Next, on_fail: Target::Development }];
        assert!(migrate_models(&mut p));
        assert_eq!(agent_for(&p, Step::Analysis).model, "claude-opus-5-6");
        assert_eq!(agent_for(&p, Step::Development).model, "claude-sonnet-5-6");
        // ids that do not match exactly and Haiku ids are unchanged
        assert_eq!(agent_for(&p, Step::Review).model, "claude-opus-5-5[1m]");
        assert_eq!(agent_for(&p, Step::Deploy).model, "claude-haiku-5-5");
        assert!(matches!(&p.pipeline.chain[0].kind, NodeKind::Prompt { model: Some(m), .. } if m == "claude-sonnet-5-6"));
        // no change on the second call; an old model picked on purpose afterwards is kept
        assert!(!migrate_models(&mut p));
        set(&mut p, Step::Analysis, "claude-opus-5-5");
        assert!(!migrate_models(&mut p));
        assert_eq!(agent_for(&p, Step::Analysis).model, "claude-opus-5-5");
    }

    #[test]
    fn task_test_migrates_from_test_entry() {
        let mut p = crate::slots::env::tests::project("/tmp/x");
        p.agents.retain(|m| m.step != Step::TaskTest);
        let t = p.agents.iter_mut().find(|m| m.step == Step::Test).unwrap();
        t.model = "claude-haiku-5-5".into();
        t.effort = "high".into();
        // the Test setting applies even before saving
        assert_eq!(agent_for(&p, Step::TaskTest), StepModel { step: Step::TaskTest, model: "claude-haiku-5-5".into(), effort: "high".into() });
        assert!(migrate_models(&mut p));
        let steps: Vec<Step> = p.agents.iter().map(|m| m.step).collect();
        assert_eq!(steps, STEPS.to_vec(), "inserted after Review");
        assert_eq!(agent_for(&p, Step::TaskTest), StepModel { step: Step::TaskTest, model: "claude-haiku-5-5".into(), effort: "high".into() });
        assert!(!migrate_models(&mut p));
        // a list from the old UI without task-test also copies the Test setting; without Test, the default
        let a = validate_agents(vec![StepModel { step: Step::Test, model: "claude-haiku-5-5".into(), effort: "max".into() }]).unwrap();
        assert_eq!(a.iter().find(|m| m.step == Step::TaskTest).unwrap().effort, "max");
        let d = validate_agents(vec![]).unwrap();
        assert_eq!(d.iter().find(|m| m.step == Step::TaskTest).unwrap(), &StepModel { step: Step::TaskTest, model: "claude-sonnet-5-6".into(), effort: "low".into() });
        assert_eq!(serde_json::to_value(Step::TaskTest).unwrap(), "task-test");
    }

    fn git_repo(dir: &Path) {
        crate::git::git_out_blocking(dir, &["init", "-q"]).unwrap();
    }

    #[test]
    fn excludes_go_to_local_exclude_not_gitignore() {
        let d = tempfile::tempdir().unwrap();
        git_repo(d.path());
        std::fs::write(d.path().join(".gitignore"), "node_modules\n").unwrap();
        let p = crate::slots::env::tests::project(&d.path().to_string_lossy());
        assert!(ensure_excludes(&p).unwrap());
        let ex = std::fs::read_to_string(d.path().join(".git/info/exclude")).unwrap();
        assert!(ex.lines().any(|l| l == "/.worktrees/"));
        assert!(ex.lines().any(|l| l == "/.claude/PROJECT.md"));
        assert!(ex.lines().any(|l| l == "/.claude/skills/software-factory/"));
        assert_eq!(std::fs::read_to_string(d.path().join(".gitignore")).unwrap(), "node_modules\n");
        // the second call changes nothing
        assert!(!ensure_excludes(&p).unwrap());
        // really ignored as far as git is concerned
        std::fs::create_dir_all(d.path().join(".claude")).unwrap();
        std::fs::write(d.path().join(".claude/PROJECT.md"), "x").unwrap();
        std::fs::write(d.path().join(".claude/team.md"), "x").unwrap();
        let st = crate::git::git_out_blocking(d.path(), &["status", "--porcelain", "-uall"]).unwrap();
        assert!(!st.contains("PROJECT.md"), "{st}");
        assert!(st.contains("team.md"), "{st}");
    }

    #[test]
    fn excludes_use_prefix_when_project_is_a_subfolder() {
        let d = tempfile::tempdir().unwrap();
        git_repo(d.path());
        let sub = d.path().join("apps/game");
        std::fs::create_dir_all(&sub).unwrap();
        let p = crate::slots::env::tests::project(&sub.to_string_lossy());
        ensure_excludes(&p).unwrap();
        let ex = std::fs::read_to_string(d.path().join(".git/info/exclude")).unwrap();
        assert!(ex.lines().any(|l| l == "/apps/game/.worktrees/"), "{ex}");
    }

    #[test]
    fn excludes_skip_non_repo() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::env::tests::project(&d.path().to_string_lossy());
        assert!(!ensure_excludes(&p).unwrap());
    }

    #[test]
    fn sf_files_include_rules() {
        assert!(SF_FILES.contains(&crate::memory::hygiene::RULES_FILE));
    }

    #[test]
    fn sf_files_are_copied_into_slot() {
        let d = tempfile::tempdir().unwrap();
        let (root, slot) = (d.path().join("p"), d.path().join("s"));
        std::fs::create_dir_all(root.join(".claude/skills/software-factory")).unwrap();
        std::fs::write(root.join(".claude/PROJECT.md"), "doc").unwrap();
        std::fs::write(root.join(".claude/skills/software-factory/SKILL.md"), "skill").unwrap();
        std::fs::write(root.join(".claude/team.md"), "not ours").unwrap();
        copy_sf_files(&root, &slot).unwrap();
        assert_eq!(std::fs::read_to_string(slot.join(".claude/PROJECT.md")).unwrap(), "doc");
        assert!(slot.join(".claude/skills/software-factory/SKILL.md").is_file());
        assert!(!slot.join(".claude/team.md").exists());
    }
}

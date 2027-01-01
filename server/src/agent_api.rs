//! Agent (Claude Code) endpoints: `/api/agent/*`. The `sf` CLI calls them with
//! `Authorization: Bearer <token>`; the token is bound to a (project, job, slot) scope.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{FromRequestParts, Path as UrlPath, State};
use axum::http::{header, request::Parts, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::jobs::model::*;
use crate::jobs::routes::pipeline_of;
use crate::jobs::rules::{self, Action};

/// spec / plan can be at most this many bytes
const MAX_BODY_BYTES: usize = 200_000;
const MAX_NOTE_CHARS: usize = 300;
const MAX_TITLE_CHARS: usize = 200;

/// Text returned to the agent (to Claude over MCP) is always English, whatever the UI language:
/// everything sent to Claude is written in English. The Turkish counterpart sits next to it for readers.
/// Job events (`push_event`) and gate findings stay on `tr!` because they are shown to the user.
macro_rules! agent_text {
    ($tr:literal, $en:literal $(, $a:expr)* $(,)?) => {
        format!($en $(, $a)*)
    };
}

#[derive(Debug, Clone)]
pub struct TokenScope {
    pub project_id: String,
    pub job_id: String,
    pub slot: Option<String>,
    /// The job's stage, chain node and fix round at the time the token was issued: stage-specific result
    /// endpoints (`test-report`, `node-result`) accept it only while these still match the job's.
    pub stage: Stage,
    pub node: Option<String>,
    pub round: u32,
    /// May this session search project memory (Analysis, Planning, fix task)
    pub memory: bool,
    /// Agent session id (new on every `for_job`; the search quota is counted per session)
    pub session: String,
}

impl TokenScope {
    pub fn for_job(project_id: &str, job: &Job, slot: Option<String>) -> Self {
        TokenScope {
            project_id: project_id.to_string(),
            job_id: job.id.clone(),
            slot,
            stage: job.stage,
            node: job.chain_node.clone().filter(|_| job.stage == Stage::Chain),
            round: job.fix_rounds,
            memory: false,
            session: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub fn with_memory(mut self, on: bool) -> Self {
        self.memory = on;
        self
    }
}

/// In-memory token registry (tokens become invalid when the server restarts).
#[derive(Clone, Default)]
pub struct AgentTokens(Arc<RwLock<HashMap<String, TokenScope>>>);

impl AgentTokens {
    pub async fn issue(&self, scope: TokenScope) -> String {
        let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        self.0.write().await.insert(token.clone(), scope);
        token
    }

    /// Invalidates all tokens of the job; returns the closed session ids (for the memory counter)
    pub async fn revoke_job(&self, job_id: &str) -> Vec<String> {
        let mut m = self.0.write().await;
        let sessions = m.values().filter(|s| s.job_id == job_id).map(|s| s.session.clone()).collect();
        m.retain(|_, s| s.job_id != job_id);
        sessions
    }

    pub async fn revoke(&self, token: &str) -> Vec<String> {
        self.0.write().await.remove(token).map(|s| s.session).into_iter().collect()
    }

    #[cfg(test)]
    pub async fn scopes_for_job(&self, job_id: &str) -> Vec<TokenScope> {
        self.0.read().await.values().filter(|s| s.job_id == job_id).cloned().collect()
    }

    #[cfg(test)]
    pub async fn count_for_job(&self, job_id: &str) -> usize {
        self.0.read().await.values().filter(|s| s.job_id == job_id).count()
    }

    pub async fn resolve(&self, token: &str) -> Option<TokenScope> {
        self.0.read().await.get(token).cloned()
    }
}

/// Called on every successful agent request: updates the slot lease's activity time.
pub async fn on_activity(state: &AppState, scope: &TokenScope) {
    // The token may have been issued before a slot was assigned; then find the lease from the job
    let slot = match &scope.slot {
        Some(s) => Some(s.clone()),
        None => state.leases.for_job(&scope.project_id, &scope.job_id).await.map(|l| l.slot_id),
    };
    if let Some(slot) = slot {
        state.leases.touch(&scope.project_id, &slot).await;
    }
}

pub struct AgentCtx {
    pub scope: TokenScope,
}

impl FromRequestParts<AppState> for AgentCtx {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let unauthorized = || ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", agent_text!("Geçersiz veya süresi dolmuş token", "Invalid or expired token"));
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .ok_or_else(unauthorized)?;
        let scope = state.tokens.resolve(token).await.ok_or_else(unauthorized)?;
        on_activity(state, &scope).await;
        Ok(AgentCtx { scope })
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/agent/status", get(status))
        .route("/api/agent/job", get(job))
        .route("/api/agent/ask", post(ask))
        .route("/api/agent/spec", axum::routing::put(set_spec))
        .route("/api/agent/tasks", get(list_tasks).post(add_task))
        .route("/api/agent/tasks/next", post(next_task))
        .route("/api/agent/tasks/{key}", get(show_task).put(update_task))
        .route("/api/agent/tasks/{key}/done", post(done_task))
        .route("/api/agent/phase", post(set_phase))
        .route("/api/agent/note", post(note))
        .route("/api/agent/handoff", post(handoff))
        .route("/api/agent/block", post(block))
        .route("/api/agent/done", post(stage_done))
        .route("/api/agent/test-report", post(test_report))
        .route("/api/agent/node-result", post(node_result))
        .route("/api/agent/test", post(run_test))
        .route("/api/agent/app", get(app_status))
        .route("/api/agent/app/logs", get(app_logs))
        .route("/api/agent/app/{action}", post(app_action))
        .route("/api/agent/commit", post(commit))
        .route("/api/agent/http", post(http))
        .route("/api/agent/memory/search", post(memory_search))
        .route("/api/agent/memory/feedback", post(memory_feedback))
        .route("/api/agent/wiki/{slug}", get(wiki_read))
        // Errors returned from other modules (rules, slot runner …) should also reach the agent in English
        .layer(axum::middleware::from_fn(|req: axum::extract::Request, next: axum::middleware::Next| crate::i18n::agent_scope(next.run(req))))
}

// ---------- project memory ----------

#[derive(Deserialize)]
struct MemorySearchInput {
    question: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    kinds: Vec<crate::memory::store::NoteKind>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentNote {
    id: String,
    kind: crate::memory::store::NoteKind,
    text: String,
    /// `"repo:path"` (just `"path"` in the main repo)
    files: Vec<String>,
    job: Option<String>,
    warning: Option<String>,
    from_archive: bool,
}

#[derive(Serialize)]
struct MemorySearchOutput {
    notes: Vec<AgentNote>,
    remaining: u8,
}

fn memory_off() -> ApiError {
    ApiError::forbidden(agent_text!("Bu oturumda hafıza araması yok", "Memory search is not available in this session"))
}

/// Is the session memory-scoped and is project memory on
async fn memory_project(s: &AppState, ctx: &AgentCtx) -> ApiResult<crate::model::Project> {
    if !ctx.scope.memory {
        return Err(memory_off());
    }
    let project = s.store.get(&ctx.scope.project_id).await.ok_or_else(job_gone)?;
    if !project.pipeline.memory.enabled {
        return Err(memory_off());
    }
    Ok(project)
}

fn stage_str(stage: Stage) -> String {
    serde_json::to_value(stage).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

async fn memory_search(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<MemorySearchInput>) -> ApiResult<Json<MemorySearchOutput>> {
    use crate::memory::{search, store};
    let project = memory_project(&s, &ctx).await?;
    let question = input.question.trim().to_string();
    if !(10..=500).contains(&question.chars().count()) {
        return Err(ApiError::invalid(agent_text!("Soru 10–500 karakter olmalı", "The question must be 10–500 characters")));
    }
    if input.files.len() > 50 {
        return Err(ApiError::invalid(agent_text!("En fazla 50 dosya verilebilir", "At most 50 files can be given")));
    }
    let remaining = s
        .memory
        .take_search(&ctx.scope.session)
        .ok_or_else(|| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", agent_text!("Oturum başına en fazla 2 arama", "At most 2 searches per session")))?;
    let files = input.files.iter().filter(|f| !f.trim().is_empty()).map(|f| search::split_path(&project, f)).collect();
    let q = search::Query { text: question.clone(), files, kinds: input.kinds, exclude_job: Some(ctx.scope.job_id.clone()), ..Default::default() };
    let pid = project.id.clone();
    let shortlist = match s.memory.find(&pid, q).await {
        Ok((_, v)) => v,
        Err(e) => {
            // The quota is only spent on a successful search
            s.memory.refund_search(&ctx.scope.session);
            return Err(e.into());
        }
    };
    let picked = search::final_pick(s.memory.config(), &s.memory.work_dir(), &question, shortlist).await;
    if !picked.is_empty() {
        let (job_id, session, stage) = (ctx.scope.job_id.clone(), ctx.scope.session.clone(), stage_str(ctx.scope.stage));
        let groups: Vec<(bool, Vec<i64>)> = [true, false].into_iter().map(|a| (a, picked.iter().filter(|p| p.from_archive == a).map(|p| p.note.id).collect())).collect();
        let q = question.clone();
        s.memory
            .with(&pid, move |c| {
                let now = chrono::Utc::now();
                let mut all = vec![];
                for (from_archive, ids) in groups {
                    let u = store::Use { job_id: &job_id, session: &session, stage: &stage, query: &q, from_archive };
                    store::record_uses(c, &ids, &u, now)?;
                    all.extend(ids);
                }
                crate::memory::hygiene::after_uses(c, &all, now)?;
                Ok(())
            })
            .await
            ?;
    }
    let notes = picked
        .into_iter()
        .map(|p| AgentNote {
            id: p.note.label.clone(),
            kind: p.note.kind,
            text: p.note.text.clone(),
            files: p.note.files.iter().map(|f| if f.repo == "." { f.path.clone() } else { format!("{}:{}", f.repo, f.path) }).collect(),
            job: p.note.job_key.clone(),
            warning: p.warning.clone(),
            from_archive: p.from_archive,
        })
        .collect();
    Ok(Json(MemorySearchOutput { notes, remaining }))
}

#[derive(Deserialize)]
struct MemoryFeedbackInput {
    note: String,
    verdict: crate::memory::store::Verdict,
}

async fn memory_feedback(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<MemoryFeedbackInput>) -> ApiResult<StatusCode> {
    use crate::memory::store;
    let project = memory_project(&s, &ctx).await?;
    let id = store::parse_label(&input.note).ok_or_else(|| ApiError::invalid(agent_text!("Geçersiz not numarası: {}", "Invalid note id: {}", input.note)))?;
    let (session, verdict) = (ctx.scope.session.clone(), input.verdict);
    let ok = s
        .memory
        .with(&project.id, move |c| {
            let ok = store::set_verdict(c, id, &session, verdict)?;
            if ok && verdict == store::Verdict::Useful {
                crate::memory::hygiene::after_feedback(c, id, chrono::Utc::now())?;
            }
            Ok(ok)
        })
        .await
        ?;
    if !ok {
        return Err(ApiError::conflict(agent_text!("Bu not bu oturumda gösterilmedi", "This note was not shown in this session")));
    }
    Ok(StatusCode::NO_CONTENT)
}

fn job_gone() -> ApiError {
    ApiError::not_found(agent_text!("İş bulunamadı", "Job not found"))
}

/// The job as agents may see it. The handlers get a job only through `load_job`, `change` and `apply`, and
/// all three return this type: it can be read like a `Job`, but the user's own notes are already gone (they are not serialized either) and the
/// full `Job` cannot be taken out of it.
mod agent_job {
    use super::{Job, Serialize};

    #[derive(Serialize)]
    #[serde(transparent)]
    pub struct AgentJob(Job);

    impl From<Job> for AgentJob {
        fn from(mut job: Job) -> Self {
            job.user_notes.clear();
            Self(job)
        }
    }

    impl std::ops::Deref for AgentJob {
        type Target = Job;
        fn deref(&self) -> &Job {
            &self.0
        }
    }
}
use agent_job::AgentJob;

async fn load_job(s: &AppState, ctx: &AgentCtx) -> ApiResult<AgentJob> {
    s.jobs.get(&ctx.scope.project_id, &ctx.scope.job_id).await.map(AgentJob::from).ok_or_else(job_gone)
}

/// Applies a rule action to the agent's own job.
async fn apply(s: &AppState, ctx: &AgentCtx, action: Action) -> ApiResult<AgentJob> {
    crate::jobs::routes::apply_action(s, &ctx.scope.project_id, &ctx.scope.job_id, action).await.map(AgentJob::from)
}

/// `try_update` wrapper: 404 if the job does not exist, the rule's error if a rule rejects.
async fn change<T>(
    s: &AppState,
    ctx: &AgentCtx,
    f: impl FnOnce(&mut Job) -> Result<T, ApiError>,
) -> ApiResult<(AgentJob, T)> {
    match s.jobs.try_update(&ctx.scope.project_id, &ctx.scope.job_id, f).await? {
        None => Err(job_gone()),
        Some(Err(e)) => Err(e),
        Some(Ok((job, v))) => Ok((job.into(), v)),
    }
}

fn check_size(text: &str, what: &str) -> ApiResult<()> {
    if text.len() > MAX_BODY_BYTES {
        return Err(ApiError::invalid(agent_text!(
            "{} çok uzun (en fazla {} bayt)",
            "{} is too long (at most {} bytes)",
            what,
            MAX_BODY_BYTES
        )));
    }
    Ok(())
}

fn task_not_found(key: &str) -> ApiError {
    ApiError::not_found(agent_text!("Parça bulunamadı: {}", "Task not found: {}", key))
}

#[derive(Serialize)]
struct ActiveTask {
    key: String,
    title: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentStatus {
    key: String,
    title: String,
    stage: Stage,
    state: JobState,
    phase: Option<Phase>,
    note: String,
    slot: Option<String>,
    branch: Option<String>,
    active_task: Option<ActiveTask>,
    tasks_done: usize,
    tasks_total: usize,
    unanswered: usize,
}

async fn status(State(s): State<AppState>, ctx: AgentCtx) -> ApiResult<Json<AgentStatus>> {
    let j = load_job(&s, &ctx).await?;
    Ok(Json(AgentStatus {
        active_task: j.tasks.iter().find(|t| t.state == TaskState::Active).map(|t| ActiveTask { key: t.key.clone(), title: t.title.clone() }),
        tasks_done: j.tasks.iter().filter(|t| t.state == TaskState::Done).count(),
        tasks_total: j.tasks.len(),
        unanswered: j.questions.iter().filter(|q| q.answer.is_none()).count(),
        key: j.key.clone(),
        title: j.title.clone(),
        stage: j.stage,
        state: j.state,
        phase: j.phase,
        note: j.note.clone(),
        slot: j.slot.clone(),
        branch: j.branch.clone(),
    }))
}

async fn job(State(s): State<AppState>, ctx: AgentCtx) -> ApiResult<Json<AgentJob>> {
    load_job(&s, &ctx).await.map(Json)
}

#[derive(Deserialize)]
struct AskInput {
    questions: Vec<Question>,
}

async fn ask(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<AskInput>) -> ApiResult<Json<AgentJob>> {
    let project = s.store.get(&ctx.scope.project_id).await.ok_or_else(crate::jobs::routes::project_not_found)?;
    // In autonomous mode the answer is given in the same update, so the job never waits; it reaches the agent
    // when its turn ends
    let (job, answered) = change(&s, &ctx, |j| {
        crate::jobs::rules::apply(j, Action::Ask(input.questions), &project.pipeline)?;
        if !crate::permissions::scope_current(&ctx.scope, j) {
            return Ok(vec![]);
        }
        Ok(crate::autonomous::answer(&project, j)?)
    })
    .await?;
    if !answered.is_empty() {
        crate::autonomous::note(&s, &ctx.scope.job_id, answered).await;
        s.orch.answers_ready(&ctx.scope.job_id);
    }
    Ok(Json(job))
}

#[derive(Deserialize)]
struct SpecInput {
    markdown: String,
}

/// Returns the problems found by the mechanical check to the agent in one response (nothing is saved)
fn reject_problems(what: &str, tool: &str, problems: Vec<String>) -> ApiResult<()> {
    if problems.is_empty() {
        return Ok(());
    }
    let list = problems.join("\n- ");
    Err(ApiError::invalid(agent_text!(
        "{} kaydedilmedi. Şunları düzeltip `{}` aracını yeniden çağırın:\n- {}",
        "The {} was not saved. Fix exactly these problems and call `{}` again:\n- {}",
        what,
        tool,
        list
    )))
}

/// Do the `file:line` references in the plan exist in the project (Planning works in the project root)
async fn check_refs(s: &AppState, ctx: &AgentCtx, plan: &str, tool: &str) -> ApiResult<()> {
    let Some(project) = s.store.get(&ctx.scope.project_id).await else { return Ok(()) };
    let root = std::path::PathBuf::from(&project.path);
    let mut bases = vec![root.clone()];
    bases.extend(project.git.repos.iter().map(|r| root.join(&r.rel_path)));
    let plan = plan.to_string();
    let problems = tokio::task::spawn_blocking(move || crate::jobs::lint::ref_problems(&plan, &bases)).await.unwrap_or_default();
    reject_problems("task", tool, problems)
}

async fn set_spec(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<SpecInput>) -> ApiResult<Json<AgentJob>> {
    check_size(&input.markdown, "spec")?;
    reject_problems("spec", "spec_set", crate::jobs::lint::spec_problems(&input.markdown))?;
    let (job, ()) = change(&s, &ctx, |j| {
        if !matches!(j.stage, Stage::Analysis | Stage::Planning) {
            return Err(ApiError::conflict(agent_text!(
                "Spec yalnızca analiz veya planlama aşamasında yazılabilir",
                "The spec can only be written during analysis or planning"
            )));
        }
        j.spec = Some(input.markdown);
        j.push_event(tr!("Spec güncellendi", "Spec updated"), EventTone::Info);
        Ok(())
    })
    .await?;
    Ok(Json(job))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddTaskInput {
    title: String,
    #[serde(default)]
    plan: String,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
}

async fn add_task(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<AddTaskInput>) -> ApiResult<Json<Task>> {
    check_size(&input.plan, "plan")?;
    let title = input.title.trim().to_string();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::invalid(agent_text!("Başlık 1–{} karakter olmalı", "Title must be 1–{} characters", MAX_TITLE_CHARS)));
    }
    check_refs(&s, &ctx, &input.plan, "task_add").await?;
    let (_, task) = change(&s, &ctx, |j| {
        if j.stage != Stage::Planning {
            return Err(ApiError::conflict(agent_text!(
                "Parça yalnızca planlama aşamasında eklenebilir",
                "Tasks can only be added during planning"
            )));
        }
        for k in input.depends_on.iter().chain(input.after.iter()) {
            if !j.tasks.iter().any(|t| t.key.eq_ignore_ascii_case(k)) {
                return Err(ApiError::invalid(agent_text!("Bilinmeyen parça: {}", "Unknown task: {}", k)));
            }
        }
        let prefix = format!("{}-", j.key);
        let n = j.tasks.iter().filter_map(|t| t.key.strip_prefix(&prefix)?.parse::<usize>().ok()).max().unwrap_or(0) + 1;
        let canonical = |k: &String| j.tasks.iter().find(|t| t.key.eq_ignore_ascii_case(k)).map(|t| t.key.clone()).unwrap_or_default();
        let task = Task {
            id: uuid::Uuid::new_v4().to_string(),
            key: format!("{prefix}{n}"),
            title,
            plan: input.plan,
            state: TaskState::Todo,
            depends_on: input.depends_on.iter().map(canonical).collect(),
            commit: None,
            note: None,
            fix: false,
            summary: None,
            tainted: false,
        };
        let pos = match &input.after {
            Some(a) => j.tasks.iter().position(|t| t.key.eq_ignore_ascii_case(a)).map(|i| i + 1).unwrap_or(j.tasks.len()),
            None => j.tasks.len(),
        };
        j.tasks.insert(pos, task.clone());
        // Plan changed: the pending split proposal is void, recomputed after `done`
        j.split_proposal = None;
        j.push_event(tr!("Parça eklendi: {}", "Task added: {}", task.key), EventTone::Info);
        Ok(task)
    })
    .await?;
    Ok(Json(task))
}

#[derive(Deserialize)]
struct UpdateTaskInput {
    plan: String,
}

/// Changes the plan of a not-yet-started task added during planning (fix it without adding the task again)
async fn update_task(
    State(s): State<AppState>,
    ctx: AgentCtx,
    UrlPath(key): UrlPath<String>,
    Json(input): Json<UpdateTaskInput>,
) -> ApiResult<Json<Task>> {
    check_size(&input.plan, "plan")?;
    if input.plan.trim().is_empty() {
        return Err(ApiError::invalid(agent_text!("Plan boş olamaz", "The plan must not be empty")));
    }
    check_refs(&s, &ctx, &input.plan, "task_update").await?;
    let (_, task) = change(&s, &ctx, |j| {
        if j.stage != Stage::Planning {
            return Err(ApiError::conflict(agent_text!(
                "Parça yalnızca planlama aşamasında değiştirilebilir",
                "Tasks can only be changed during planning"
            )));
        }
        let t = j.tasks.iter_mut().find(|t| t.key.eq_ignore_ascii_case(&key)).ok_or_else(|| task_not_found(&key))?;
        if t.state != TaskState::Todo {
            return Err(ApiError::conflict(agent_text!("Başlamış parça değiştirilemez", "A task that has started cannot be changed")));
        }
        t.plan = input.plan;
        let t = t.clone();
        j.push_event(tr!("Parça güncellendi: {}", "Task updated: {}", t.key), EventTone::Info);
        Ok(t)
    })
    .await?;
    Ok(Json(task))
}

async fn list_tasks(State(s): State<AppState>, ctx: AgentCtx) -> ApiResult<Json<Vec<Task>>> {
    Ok(Json(load_job(&s, &ctx).await?.tasks.clone()))
}

#[derive(Serialize)]
struct TaskView {
    #[serde(flatten)]
    task: Task,
    /// Wiki pages (text) of the files the plan names; development only
    #[serde(skip_serializing_if = "Vec::is_empty")]
    wiki: Vec<String>,
}

/// One wiki page for an analysis or planning session
async fn wiki_read(State(s): State<AppState>, ctx: AgentCtx, UrlPath(slug): UrlPath<String>) -> ApiResult<Json<serde_json::Value>> {
    use crate::memory::wiki;
    let project = s.store.get(&ctx.scope.project_id).await.ok_or_else(job_gone)?;
    if !wiki::enabled(&project) || !matches!(ctx.scope.stage, Stage::Analysis | Stage::Planning) {
        return Err(ApiError::forbidden(agent_text!("Bu oturumda wiki yok", "The wiki is not available in this session")));
    }
    let page = wiki::current(&s, &project).await.into_iter().find(|p| p.slug == slug.trim());
    let page = page.ok_or_else(|| ApiError::not_found(agent_text!("Sayfa yok veya güncel değil: {}", "No current wiki page: {}", slug)))?;
    wiki::record(&s, &project.id, &ctx.scope.job_id, ctx.scope.stage, std::slice::from_ref(&page)).await;
    Ok(Json(serde_json::json!({ "text": wiki::render(&page.body) })))
}

async fn show_task(State(s): State<AppState>, ctx: AgentCtx, UrlPath(key): UrlPath<String>) -> ApiResult<Json<TaskView>> {
    let j = load_job(&s, &ctx).await?;
    let found = if key.eq_ignore_ascii_case("current") {
        j.tasks.iter().find(|t| t.state == TaskState::Active).cloned()
    } else {
        j.tasks.iter().find(|t| t.key.eq_ignore_ascii_case(&key)).cloned()
    };
    let task = found.ok_or_else(|| task_not_found(&key))?;
    let mut wiki = vec![];
    if ctx.scope.stage == Stage::Development
        && let Some(project) = s.store.get(&ctx.scope.project_id).await
    {
        use crate::memory::wiki as w;
        let pages = w::for_task(&s, &project, ctx.scope.slot.as_deref(), &task.plan).await;
        w::record(&s, &project.id, &ctx.scope.job_id, Stage::Development, &pages).await;
        wiki = pages.iter().map(|p| w::render(&p.body)).collect();
    }
    Ok(Json(TaskView { task, wiki }))
}

async fn next_task(State(s): State<AppState>, ctx: AgentCtx) -> ApiResult<Json<Option<Task>>> {
    let (_, task) = change(&s, &ctx, |j| {
        if j.stage != Stage::Development {
            return Err(ApiError::conflict(agent_text!(
                "Parça yalnızca geliştirme aşamasında alınabilir",
                "Tasks can only be picked up during development"
            )));
        }
        // Only the orchestrator activates a task (each task in a fresh session); here only the active task is
        // returned
        Ok(j.tasks.iter().find(|t| t.state == TaskState::Active).cloned())
    })
    .await?;
    Ok(Json(task))
}

#[derive(Deserialize, Default)]
struct DoneTaskInput {
    #[serde(default)]
    commit: Option<String>,
    /// Short handoff note for the following tasks
    #[serde(default)]
    note: Option<String>,
    /// Plain summary for the approver
    #[serde(default)]
    summary: Option<TaskSummary>,
}

async fn done_task(
    State(s): State<AppState>,
    ctx: AgentCtx,
    UrlPath(key): UrlPath<String>,
    body: Option<Json<DoneTaskInput>>,
) -> ApiResult<Json<Task>> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let commit = body.commit.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    let note = body.note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if note.as_ref().is_some_and(|n| n.len() > MAX_TASK_NOTE_BYTES) {
        return Err(ApiError::invalid(agent_text!(
            "Parça notu çok uzun (en fazla {} bayt)",
            "The task note is too long (at most {} bytes)",
            MAX_TASK_NOTE_BYTES
        )));
    }
    let summary = body.summary.unwrap_or_default().normalized().map_err(|()| {
        ApiError::invalid(agent_text!(
            "Özet çok uzun (liste başına en fazla {} madde, madde başına {} karakter)",
            "The summary is too long (at most {} items per list, {} characters per item)",
            MAX_SUMMARY_ITEMS,
            MAX_SUMMARY_CHARS
        ))
    })?;
    let (_, task) = change(&s, &ctx, |j| {
        let idx = if key.eq_ignore_ascii_case("current") {
            j.tasks.iter().position(|t| t.state == TaskState::Active)
        } else {
            j.tasks.iter().position(|t| t.key.eq_ignore_ascii_case(&key))
        }
        .ok_or_else(|| task_not_found(&key))?;
        j.tasks[idx].state = TaskState::Done;
        if commit.is_some() {
            j.tasks[idx].commit = commit;
        }
        if note.is_some() {
            j.tasks[idx].note = note;
        }
        if summary.is_some() {
            j.tasks[idx].summary = summary;
        }
        let t = j.tasks[idx].clone();
        j.push_event(tr!("Parça tamamlandı: {}", "Task done: {}", t.key), EventTone::Ok);
        Ok(t)
    })
    .await?;
    Ok(Json(task))
}

#[derive(Deserialize)]
struct PhaseInput {
    phase: Phase,
}

async fn set_phase(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<PhaseInput>) -> ApiResult<Json<AgentJob>> {
    let pipeline = pipeline_of(&s, &ctx.scope.project_id).await?;
    let (job, ()) = change(&s, &ctx, |j| {
        rules::apply(j, Action::SetPhase(input.phase), &pipeline).map_err(ApiError::from)?;
        j.push_event(tr!("Faz: {}", "Phase: {}", format!("{:?}", input.phase).to_lowercase()), EventTone::Info);
        Ok(())
    })
    .await?;
    Ok(Json(job))
}

#[derive(Deserialize)]
struct NoteInput {
    text: String,
}

async fn note(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<NoteInput>) -> ApiResult<StatusCode> {
    let text = input.text.trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_NOTE_CHARS {
        return Err(ApiError::invalid(agent_text!("Not 1–{} karakter olmalı", "Note must be 1–{} characters", MAX_NOTE_CHARS)));
    }
    change(&s, &ctx, |j| {
        j.push_event(text.clone(), EventTone::Info);
        j.note = text;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A handoff note can be at most this many bytes
const MAX_HANDOFF_BYTES: usize = 8 * 1024;

async fn handoff(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<SpecInput>) -> ApiResult<StatusCode> {
    let text = input.markdown.trim().to_string();
    if text.is_empty() || text.len() > MAX_HANDOFF_BYTES {
        return Err(ApiError::invalid(agent_text!(
            "Devir notu boş olamaz ve en fazla {} bayt olabilir",
            "The handoff note must not be empty and at most {} bytes",
            MAX_HANDOFF_BYTES
        )));
    }
    change(&s, &ctx, |j| {
        j.handoff = Some(crate::jobs::model::Handoff { stage: j.stage, text, created_at: chrono::Utc::now() });
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct BlockInput {
    reason: String,
}

/// An agent can only stop a running job (a second `block` must not write events/notes to a stopped job)
async fn block(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<BlockInput>) -> ApiResult<Json<AgentJob>> {
    let pipeline = pipeline_of(&s, &ctx.scope.project_id).await?;
    let (job, ()) = change(&s, &ctx, |j| {
        if j.state != JobState::Running {
            return Err(ApiError::conflict(agent_text!("Yalnız çalışan iş durdurulabilir", "Only a running job can be blocked")));
        }
        rules::apply(j, Action::Block(input.reason), &pipeline).map_err(ApiError::from)
    })
    .await?;
    Ok(Json(job))
}

async fn stage_done(State(s): State<AppState>, ctx: AgentCtx) -> ApiResult<Json<AgentJob>> {
    let j = load_job(&s, &ctx).await?;
    // A split job carries the whole spec but only some of the tasks: coverage is not checked
    let whole = j.split_from.is_none() && j.split_into.is_empty();
    if whole && j.stage == Stage::Planning && j.state == JobState::Running && !j.tasks.is_empty() {
        let missing = crate::jobs::lint::uncovered_criteria(j.spec.as_deref().unwrap_or(""), &j.tasks);
        if !missing.is_empty() {
            return Err(ApiError::invalid(agent_text!(
                "Planda karşılığı olmayan kabul kriterleri: {}",
                "No task plan cites these acceptance criteria: {}. Add the missing steps and tests with `task_update` (or `task_add`), cite the ids there, then call `done` again.",
                missing.join(", ")
            )));
        }
    }
    apply(&s, &ctx, Action::StageDone).await.map(Json)
}

async fn test_report(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<crate::jobs::gate::GateInput>) -> ApiResult<Json<AgentJob>> {
    // An agent started in another stage (late) cannot write a Test report
    if ctx.scope.stage != Stage::Test {
        return Err(ApiError::conflict(agent_text!("Bu ajan Test aşamasında başlatılmadı", "This agent was not started in the Test stage")));
    }
    let job = apply(&s, &ctx, Action::GateReport(input)).await?;
    s.orch.kick(&ctx.scope.project_id);
    Ok(Json(job))
}

#[derive(Deserialize)]
struct NodeResultInput {
    passed: bool,
    summary: String,
    #[serde(default)]
    failures: Vec<String>,
}

async fn node_result(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<NodeResultInput>) -> ApiResult<Json<AgentJob>> {
    let job = load_job(&s, &ctx).await?;
    let project = s.store.get(&ctx.scope.project_id).await.ok_or_else(|| ApiError::not_found(agent_text!("Proje bulunamadı", "Project not found")))?;
    let not_running = || ApiError::conflict(agent_text!("Bu zincir adımı şu an çalışmıyor", "This chain step is not running"));
    // The node comes from the token: the token's stage/node/round must match the job's current state
    let node_id = match (&ctx.scope.node, &job.chain_node) {
        (Some(n), Some(cur)) if ctx.scope.stage == Stage::Chain && job.stage == Stage::Chain && n == cur && ctx.scope.round == job.fix_rounds => n.clone(),
        _ => return Err(not_running()),
    };
    let is_prompt = crate::jobs::chain::node(&project.pipeline.chain, &node_id).is_some_and(|n| matches!(n.kind, crate::jobs::chain::NodeKind::Prompt { .. }));
    if !is_prompt {
        return Err(not_running());
    }
    let mut gate = crate::jobs::gate::GateInput { passed: input.passed, report: input.summary, failures: input.failures, untested: vec![], feedback: vec![] };
    if gate.passed {
        let slot = ctx.scope.slot.clone().or(job.slot.clone()).ok_or_else(|| ApiError::conflict(agent_text!("Bu işin slotu yok", "This job has no slot")))?;
        let mut problems = vec![];
        for (repo, (_, dir)) in project.git.repos.iter().zip(crate::slots::worktree::repo_dirs(&project, &slot)) {
            let name = &repo.name;
            // Fail-closed: if the status cannot be read, it does not count as clean
            match worktree_status(&dir).await {
                Ok(o) if o.is_empty() => {}
                Ok(_) => problems.push(tr!("Commit edilmemiş değişiklik: {name}", "Uncommitted changes: {name}")),
                Err(_) => problems.push(tr!("Çalışma ağacının durumu doğrulanamadı: {name}", "Could not verify worktree state: {name}")),
            }
        }
        if !problems.is_empty() {
            gate.passed = false;
            gate.failures = problems;
        }
    }
    let job = apply(&s, &ctx, Action::NodeResult { node: node_id, input: gate }).await?;
    s.orch.kick(&ctx.scope.project_id);
    Ok(Json(job))
}

/// `git status --porcelain` output of the slot worktree; an error if there is no worktree or the repo
/// drivers cannot be safely disabled.
async fn worktree_status(dir: &std::path::Path) -> anyhow::Result<String> {
    if !dir.join(".git").exists() {
        anyhow::bail!("no worktree");
    }
    crate::git::repo_status(dir, true).await
}

// ---------- slot jobs: test, app, commit ----------

/// Default timeout (s) for the test command; overridden by `SF_TEST_TIMEOUT_SECS`
const DEFAULT_TEST_TIMEOUT_SECS: u64 = 900;

/// The job's slot and project; 409 for a job without a slot.
async fn slot_ctx(s: &AppState, ctx: &AgentCtx) -> ApiResult<(crate::model::Project, String)> {
    let job = load_job(s, ctx).await?;
    let slot = ctx.scope.slot.clone().or(job.slot.clone()).ok_or_else(|| ApiError::conflict(agent_text!("Bu işin slotu yok", "This job has no slot")))?;
    let project = s.store.get(&ctx.scope.project_id).await.ok_or_else(|| ApiError::not_found(agent_text!("Proje bulunamadı", "Project not found")))?;
    Ok((project, slot))
}

#[derive(Deserialize, Default)]
struct TestInput {
    #[serde(default)]
    filter: Option<String>,
}

/// Tainted round gate (`guardrails::exec_permit`): `None` if not permitted (rejection via `exec_refused`)
async fn exec_permit(s: &AppState, ctx: &AgentCtx, project: &crate::model::Project, slot: &str) -> Option<crate::guardrails::ExecPermit> {
    let job = s.jobs.get(&ctx.scope.project_id, &ctx.scope.job_id).await?;
    crate::guardrails::exec_permit(project, &job, slot).await
}

/// Request that did not pass the gate: a warning is written to the job, 409 to the agent
async fn exec_refused(s: &AppState, ctx: &AgentCtx, what: &str) -> ApiError {
    let reason = crate::guardrails::exec_refused_reason(what);
    let _ = s.jobs.update(&ctx.scope.project_id, &ctx.scope.job_id, |j| j.push_event(reason.clone(), crate::jobs::model::EventTone::Warn)).await;
    ApiError::conflict(agent_text!(
        "Kirli turda yapı dosyaları değişti; kullanıcı onayı gerekir",
        "Build files changed in a round opened by external feedback, so worktree code cannot run without the user. Revert the build file change, or use `ask` / `block`."
    ))
}

async fn run_test(State(s): State<AppState>, ctx: AgentCtx, body: Option<Json<TestInput>>) -> ApiResult<Json<crate::slots::runner::TestSummary>> {
    let (project, slot) = slot_ctx(&s, &ctx).await?;
    if project.slots.test_command.trim().is_empty() {
        return Err(ApiError::invalid(agent_text!("Bu proje için test komutu tanımlı değil", "No test command configured for this project")));
    }
    let timeout = std::env::var("SF_TEST_TIMEOUT_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_TEST_TIMEOUT_SECS);
    let filter = body.and_then(|Json(b)| b.filter);
    if let Some(f) = &filter {
        crate::slots::runner::filter_args(f).map_err(ApiError::invalid)?;
    }
    let Some(permit) = exec_permit(&s, &ctx, &project, &slot).await else {
        return Err(exec_refused(&s, &ctx, "test").await);
    };
    let summary = crate::slots::runner::run_tests(&project, &slot, filter.as_deref(), std::time::Duration::from_secs(timeout), permit).await?;
    // So the watchdog does not treat the slot as idle after a long test
    s.leases.touch(&project.id, &slot).await;
    Ok(Json(summary))
}

async fn app_status(State(s): State<AppState>, ctx: AgentCtx) -> ApiResult<Json<Option<crate::slots::procs::AppInfo>>> {
    let (project, slot) = slot_ctx(&s, &ctx).await?;
    Ok(Json(s.procs.status(&project.id, &slot).await))
}

async fn app_action(
    State(s): State<AppState>,
    ctx: AgentCtx,
    UrlPath(action): UrlPath<String>,
) -> ApiResult<Json<Option<crate::slots::procs::AppInfo>>> {
    let (project, slot) = slot_ctx(&s, &ctx).await?;
    match action.as_str() {
        "stop" => {
            s.procs.stop(&project.id, &slot).await;
            Ok(Json(None))
        }
        "start" | "restart" => {
            if project.slots.start_command.trim().is_empty() {
                return Err(ApiError::invalid(agent_text!(
                    "Bu proje için başlatma komutu tanımlı değil",
                    "No start command configured for this project"
                )));
            }
            if action == "start"
                && let Some(info) = s.procs.status(&project.id, &slot).await
            {
                return Ok(Json(Some(info)));
            }
            // Restart: the old app is stopped first, the gate is right before starting (`AppProcs::start`)
            if action == "restart" {
                s.procs.stop(&project.id, &slot).await;
            }
            let dir = crate::slots::procs::log_dir(&s.data_dir, &project.id, &slot);
            match s.procs.start(&project, &slot, &dir, exec_permit(&s, &ctx, &project, &slot)).await? {
                Some(info) => Ok(Json(Some(info))),
                None => Err(exec_refused(&s, &ctx, &action).await),
            }
        }
        _ => Err(ApiError::not_found(agent_text!("Bilinmeyen eylem: {}", "Unknown action: {}", action))),
    }
}

#[derive(Deserialize)]
struct LogsQuery {
    tail: Option<usize>,
}

async fn app_logs(
    State(s): State<AppState>,
    ctx: AgentCtx,
    axum::extract::Query(q): axum::extract::Query<LogsQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let (project, slot) = slot_ctx(&s, &ctx).await?;
    let n = q.tail.unwrap_or(crate::slots::procs::DEFAULT_TAIL).clamp(1, crate::slots::procs::MAX_TAIL);
    let path = crate::slots::routes::app_log(&s, &project.id, &slot);
    let text = tokio::task::spawn_blocking(move || crate::slots::procs::tail(&path, n)).await.map_err(anyhow::Error::from)?;
    Ok(Json(serde_json::json!({ "lines": n, "text": text })))
}

#[derive(Deserialize)]
struct CommitInput {
    message: String,
}

async fn commit(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<CommitInput>) -> ApiResult<Json<Vec<crate::slots::runner::CommitResult>>> {
    let (project, slot) = slot_ctx(&s, &ctx).await?;
    if input.message.trim().is_empty() {
        return Err(ApiError::invalid(agent_text!("Commit mesajı boş", "The commit message is empty")));
    }
    Ok(Json(crate::slots::runner::commit(&project, &slot, &input.message).await?))
}

/// The test agent's HTTP request to the slot app. The only targets are the slot's service ports.
async fn http(State(s): State<AppState>, ctx: AgentCtx, Json(input): Json<crate::agent::http_probe::HttpInput>) -> ApiResult<Json<crate::agent::http_probe::HttpOutput>> {
    use crate::slots::env::{service_port, slot_env};
    let (project, slot) = slot_ctx(&s, &ctx).await?;
    let env = slot_env(&project, &slot).ok_or_else(|| ApiError::conflict(agent_text!("Bilinmeyen slot", "Unknown slot")))?;
    let Some(port) = service_port(&env, input.service.as_deref()) else {
        let names = env.services.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ");
        let name = input.service.as_deref().unwrap_or("");
        return Err(ApiError::invalid(agent_text!("Tanımsız servis: {name} (tanımlı: {names})", "Unknown service: {name} (defined: {names})")));
    };
    crate::agent::http_probe::check(&input).map_err(ApiError::invalid)?;
    let out = crate::agent::http_probe::send(port, input)
        .await
        .map_err(|e| ApiError::conflict(agent_text!("Uygulamaya {port} portundan ulaşılamadı: {e:#}", "app not reachable on port {port}: {e:#}")))?;
    s.leases.touch(&ctx.scope.project_id, &slot).await;
    Ok(Json(out))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobs::routes::tests::test_app;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    pub(crate) async fn agent(app: &Router, token: &str, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri).header(header::AUTHORIZATION, format!("Bearer {token}"));
        let body = match body {
            Some(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn task(key: &str, state: TaskState, deps: &[&str]) -> Task {
        Task {
            id: key.into(),
            key: key.into(),
            title: format!("T {key}"),
            plan: String::new(),
            state,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            commit: None,
            fix: false,
            summary: None,
            tainted: false,
            note: None,
        }
    }

    /// Creates a job, applies the requested change and returns a token.
    pub(crate) async fn setup(s: &AppState, f: impl FnOnce(&mut Job)) -> (String, String) {
        let job = s.jobs.create("p1", "SF", |j| j.title = "Job".into()).await.unwrap();
        let job = s.jobs.update("p1", &job.id, f).await.unwrap().unwrap().0;
        let token = s.tokens.issue(TokenScope::for_job("p1", &job, None)).await;
        (job.id, token)
    }

    #[tokio::test]
    async fn test_report_records_and_moves() {
        let (app, s, _d) = test_app().await;
        s.store.update("p1", |p| p.pipeline = PipelineSettings { test_stage_enabled: true, test_failure_to_development: Transition::Auto, ..Default::default() }).await.unwrap();
        let (_, t) = setup(&s, |j| {
            j.stage = Stage::Test;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-1", TaskState::Done, &[])];
        })
        .await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/test-report", Some(json!({ "passed": false, "report": "r", "failures": ["x"] }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["stage"], "development");
        assert_eq!(v["fixRounds"], 1);
        assert_eq!(v["checks"][0]["passed"], false);
    }

    #[tokio::test]
    async fn untested_items_wait_and_the_test_can_run_again() {
        let (app, s, _d) = test_app().await;
        s.store.update("p1", |p| p.pipeline = PipelineSettings { test_stage_enabled: true, test_to_done: Transition::Auto, ..Default::default() }).await.unwrap();
        let (id, t) = setup(&s, |j| {
            j.stage = Stage::Test;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-1", TaskState::Done, &[])];
        })
        .await;
        let body = json!({ "passed": false, "report": "r", "failures": [], "untested": [{ "what": "AC-3", "why": "no key tool" }] });
        let (st, v) = agent(&app, &t, "POST", "/api/agent/test-report", Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!((v["stage"].as_str(), v["state"].as_str()), (Some("test"), Some("approval")));
        assert_eq!((&v["checks"][0]["passed"], &v["checks"][0]["untested"][0]["what"]), (&json!(true), &json!("AC-3")));
        let (st, v) = crate::jobs::routes::tests::call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/start"), None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_ne!(s.jobs.get("p1", &id).await.unwrap().state, JobState::Approval);
        assert_eq!(s.jobs.get("p1", &id).await.unwrap().stage, Stage::Test);
    }

    #[tokio::test]
    async fn test_report_outside_test_is_409() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
        })
        .await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/test-report", Some(json!({ "passed": true, "report": "r", "failures": [] }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    /// Chain `[p: Prompt (Next), s: Script]`, job Chain/Running/`p`, slot `a` set up.
    async fn chain_setup(s: &AppState, d: &std::path::Path) -> (String, String) {
        use crate::jobs::chain::{ChainNode, NodeKind, Target};
        let git = crate::slots::testutil::git_project(d);
        let chain = vec![
            ChainNode {
                id: "p".into(),
                name: "Changelog".into(),
                kind: NodeKind::Prompt { prompt: "Write it".into(), model: None, effort: None, allowed_commands: vec![] },
                on_pass: Target::Next,
                on_fail: Target::Development,
            },
            ChainNode {
                id: "s".into(),
                name: "Deploy".into(),
                kind: NodeKind::Script { command: "true".into(), timeout_minutes: 1 },
                on_pass: Target::Next,
                on_fail: Target::Stop,
            },
            ChainNode {
                id: "p2".into(),
                name: "Notes".into(),
                kind: NodeKind::Prompt { prompt: "Write notes".into(), model: None, effort: None, allowed_commands: vec![] },
                on_pass: Target::Next,
                on_fail: Target::Stop,
            },
        ];
        s.store
            .update("p1", |p| {
                *p = git.clone();
                p.pipeline.chain = chain;
            })
            .await
            .unwrap();
        let (id, _) = setup(s, |j| j.tasks = vec![task("SF-1-1", TaskState::Done, &[])]).await;
        crate::slots::routes::assign(s, "p1", &id, Some("a")).await.unwrap();
        let job = s
            .jobs
            .update("p1", &id, |j| {
                j.stage = Stage::Chain;
                j.state = JobState::Running;
                j.chain_node = Some("p".into());
            })
            .await
            .unwrap()
            .unwrap()
            .0;
        // the agent token is bound to the stage/node/round it was started in
        let t = s.tokens.issue(TokenScope::for_job("p1", &job, Some("a".into()))).await;
        (id, t)
    }

    #[tokio::test]
    async fn node_result_unverifiable_worktree_fails() {
        let (app, s, d) = test_app().await;
        let (_, t) = chain_setup(&s, d.path()).await;
        std::fs::remove_dir_all(d.path().join(".worktrees/a")).unwrap();
        let (st, v) = agent(&app, &t, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let c = v["checks"].as_array().unwrap().last().unwrap();
        assert_eq!(c["passed"], false, "{v}");
        let f = c["failures"][0].as_str().unwrap();
        assert!(f.contains("Could not verify"), "{f}");
    }

    #[tokio::test]
    async fn node_result_without_slot_is_409() {
        let (app, s, d) = test_app().await;
        let (id, _) = chain_setup(&s, d.path()).await;
        let job = s.jobs.update("p1", &id, |j| j.slot = None).await.unwrap().unwrap().0;
        let t = s.tokens.issue(TokenScope::for_job("p1", &job, None)).await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn node_result_from_stale_token_is_409() {
        let (app, s, d) = test_app().await;
        let (id, t) = chain_setup(&s, d.path()).await;
        let ok = json!({ "passed": true, "summary": "ok", "failures": [] });
        // the job moved to another Prompt node: the previous node's agent cannot write a result
        s.jobs.update("p1", &id, |j| j.chain_node = Some("p2".into())).await.unwrap();
        assert_eq!(agent(&app, &t, "POST", "/api/agent/node-result", Some(ok.clone())).await.0, StatusCode::CONFLICT);
        // same node but a new round
        s.jobs
            .update("p1", &id, |j| {
                j.chain_node = Some("p".into());
                j.fix_rounds = 1;
            })
            .await
            .unwrap();
        assert_eq!(agent(&app, &t, "POST", "/api/agent/node-result", Some(ok.clone())).await.0, StatusCode::CONFLICT);
        // another stage's token
        let job = s.jobs.update("p1", &id, |j| j.stage = Stage::Development).await.unwrap().unwrap().0;
        let dev = s.tokens.issue(TokenScope::for_job("p1", &job, Some("a".into()))).await;
        s.jobs.update("p1", &id, |j| j.stage = Stage::Chain).await.unwrap();
        assert_eq!(agent(&app, &dev, "POST", "/api/agent/node-result", Some(ok)).await.0, StatusCode::CONFLICT);
        assert!(s.jobs.get("p1", &id).await.unwrap().checks.is_empty());
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn test_report_from_other_stage_token_is_409() {
        let (app, s, _d) = test_app().await;
        let (id, dev) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-1", TaskState::Done, &[])];
        })
        .await;
        s.jobs.update("p1", &id, |j| j.stage = Stage::Test).await.unwrap();
        let (st, _) = agent(&app, &dev, "POST", "/api/agent/test-report", Some(json!({ "passed": true, "report": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn node_result_records_and_moves() {
        let (app, s, d) = test_app().await;
        let (_, t) = chain_setup(&s, d.path()).await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!((v["chainNode"].as_str(), v["state"].as_str()), (Some("s"), Some("waiting")));
        assert_eq!(v["checks"][0]["node"], "p");
        // a second result (the job is now Waiting) is rejected, no record is added
        let (st, _) = agent(&app, &t, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let j = s.jobs.list("p1").await.remove(0);
        assert_eq!(j.checks.len(), 1);
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn node_result_dirty_worktree_fails() {
        let (app, s, d) = test_app().await;
        let (_, t) = chain_setup(&s, d.path()).await;
        std::fs::write(d.path().join(".worktrees/a/new.txt"), "x").unwrap();
        let (st, v) = agent(&app, &t, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let c = v["checks"].as_array().unwrap().last().unwrap();
        assert_eq!(c["passed"], false);
        let f = c["failures"][0].as_str().unwrap();
        assert!(f.contains("Uncommitted"), "{f}");
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn node_result_on_script_node_is_409() {
        let (app, s, d) = test_app().await;
        let (id, t) = chain_setup(&s, d.path()).await;
        s.jobs.update("p1", &id, |j| j.chain_node = Some("s".into())).await.unwrap();
        let (st, _) = agent(&app, &t, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert!(s.jobs.get("p1", &id).await.unwrap().checks.is_empty());
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn node_result_outside_chain_is_409() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
        })
        .await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    /// Fake app: `/echo` returns the body + `x-a` header, `/big` 100 KiB, `/go` 302. The counter counts every
    /// request.
    async fn fake_app(port: u16) -> Option<Arc<std::sync::atomic::AtomicUsize>> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // `localhost` may also resolve to IPv6: listen on both addresses so no other process answers
        let l4 = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.ok()?;
        let l6 = tokio::net::TcpListener::bind(("::1", port)).await.ok();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let app = Router::new()
            .route("/echo", post(|headers: axum::http::HeaderMap, body: String| async move {
                let a = headers.get("x-a").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                ([("x-a", a)], body)
            }))
            .route("/big", get(|| async { "x".repeat(100 * 1024) }))
            .route("/go", get(|| async { (StatusCode::FOUND, [(header::LOCATION, "http://example.com")]) }))
            .route("/who", get(move || async move { format!("port {port}") }))
            .layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
                let h = h.clone();
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    next.run(req).await
                }
            }));
        if let Some(l6) = l6 {
            let app6 = app.clone();
            tokio::spawn(async move { axum::serve(l6, app6).await.ok() });
        } else if std::net::TcpStream::connect(("::1", port)).is_ok() {
            return None;
        }
        tokio::spawn(async move { axum::serve(l4, app).await.ok() });
        Some(hits)
    }

    /// Finds two consecutive free ports and opens a fake app on both.
    async fn two_fake_apps() -> (u16, Arc<std::sync::atomic::AtomicUsize>, Arc<std::sync::atomic::AtomicUsize>) {
        for _ in 0..50 {
            let p = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
            if p >= 65000 {
                continue;
            }
            if let Some(a) = fake_app(p).await
                && let Some(b) = fake_app(p + 1).await
            {
                return (p, a, b);
            }
        }
        panic!("no free ports");
    }

    /// Test job with slot `a`, whose project's base port is `port`.
    async fn http_setup(s: &AppState, port: u16, services: &str) -> String {
        let services = services.to_string();
        s.store.update("p1", |p| {
            p.slots.base_port = port;
            p.slots.services = services;
        }).await.unwrap();
        setup(s, |j| {
            j.stage = Stage::Test;
            j.state = JobState::Running;
            j.slot = Some("a".into());
        })
        .await
        .1
    }

    #[tokio::test]
    async fn http_forwards_to_slot_port() {
        let (app, s, _d) = test_app().await;
        let (port, _, _) = two_fake_apps().await;
        let t = http_setup(&s, port, "").await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/http", Some(json!({ "method": "POST", "path": "/echo", "headers": { "x-a": "1" }, "body": "hi" }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["status"], 200);
        assert_eq!(v["body"], "hi");
        assert!(v["headers"].as_array().unwrap().iter().any(|h| h[0] == "x-a" && h[1] == "1"), "{v}");
    }

    #[tokio::test]
    async fn http_uses_named_service() {
        use std::sync::atomic::Ordering;
        let (app, s, _d) = test_app().await;
        let (port, a, b) = two_fake_apps().await;
        let t = http_setup(&s, port, "web=1").await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/http", Some(json!({ "method": "GET", "path": "/who", "service": "web" }))).await;
        assert_eq!((st, v["body"].as_str()), (StatusCode::OK, Some(format!("port {}", port + 1).as_str())), "{v}");
        let (ha, hb) = (a.load(Ordering::SeqCst), b.load(Ordering::SeqCst));
        assert_eq!((ha, hb), (0, 1));
        let (st, v) = agent(&app, &t, "POST", "/api/agent/http", Some(json!({ "method": "GET", "path": "/who", "service": "nope" }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(v.to_string().contains("web"), "{v}");
        assert_eq!((a.load(Ordering::SeqCst), b.load(Ordering::SeqCst)), (ha, hb));
    }

    #[tokio::test]
    async fn http_clips_large_body() {
        let (app, s, _d) = test_app().await;
        let (port, _, _) = two_fake_apps().await;
        let t = http_setup(&s, port, "").await;
        let (_, v) = agent(&app, &t, "POST", "/api/agent/http", Some(json!({ "method": "GET", "path": "/big" }))).await;
        assert_eq!(v["truncated"], true);
        assert!(v["body"].as_str().unwrap().len() <= 16 * 1024);
    }

    #[tokio::test]
    async fn http_does_not_follow_redirects() {
        let (app, s, _d) = test_app().await;
        let (port, _, _) = two_fake_apps().await;
        let t = http_setup(&s, port, "").await;
        let (_, v) = agent(&app, &t, "POST", "/api/agent/http", Some(json!({ "method": "GET", "path": "/go" }))).await;
        assert_eq!(v["status"], 302);
    }

    #[tokio::test]
    async fn http_rejects_injection_without_request() {
        use std::sync::atomic::Ordering;
        let (app, s, _d) = test_app().await;
        let (port, a, b) = two_fake_apps().await;
        let t = http_setup(&s, port, "web=1").await;
        let cases = [
            json!({ "method": "GET", "path": "http://evil" }),
            json!({ "method": "GET", "path": "//evil/x" }),
            json!({ "method": "GET", "path": "x" }),
            json!({ "method": "GET", "path": "/a b" }),
            json!({ "method": "GET", "path": "/a
b" }),
            json!({ "method": "TRACE", "path": "/" }),
            json!({ "method": "GET", "path": "/", "service": "evil.com" }),
            json!({ "method": "GET", "path": "/", "headers": { "host": "evil" } }),
        ];
        for c in cases {
            let (st, _) = agent(&app, &t, "POST", "/api/agent/http", Some(c.clone())).await;
            assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{c}");
        }
        assert_eq!((a.load(Ordering::SeqCst), b.load(Ordering::SeqCst)), (0, 0));
    }

    #[tokio::test]
    async fn http_without_slot_is_409() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |j| {
            j.stage = Stage::Test;
            j.state = JobState::Running;
        })
        .await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/http", Some(json!({ "method": "GET", "path": "/" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn bad_token_is_401() {
        let (app, _s, _d) = test_app().await;
        let (st, _) = agent(&app, "wrong", "GET", "/api/agent/status", None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let res = app.clone().oneshot(Request::builder().uri("/api/agent/status").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn status_reports_task_progress() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-1", TaskState::Done, &[]), task("SF-1-2", TaskState::Active, &[])];
        })
        .await;
        let (st, v) = agent(&app, &t, "GET", "/api/agent/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["tasksDone"], 1);
        assert_eq!(v["tasksTotal"], 2);
        assert_eq!(v["activeTask"]["key"], "SF-1-2");
    }

    #[tokio::test]
    async fn ask_sets_question_state() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |j| j.state = JobState::Running).await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/ask", Some(json!({ "questions": [{ "question": "Which one?" }] }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["state"], "question");
    }

    #[tokio::test]
    async fn handoff_saves_note() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| j.state = JobState::Running).await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/handoff", Some(json!({ "markdown": "NOTE-1" }))).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let j = s.jobs.get("p1", &jid).await.unwrap();
        let h = j.handoff.unwrap();
        assert_eq!((h.stage, h.text.as_str()), (j.stage, "NOTE-1"));
        assert!(h.created_at <= chrono::Utc::now());
        let (st, _) = agent(&app, &t, "POST", "/api/agent/handoff", Some(json!({ "markdown": "x".repeat(8 * 1024 + 1) }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/handoff", Some(json!({ "markdown": "  " }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, _) = agent(&app, "bad-token", "POST", "/api/agent/handoff", Some(json!({ "markdown": "a" }))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn tasks_add_only_in_planning() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| j.state = JobState::Running).await;
        let body = json!({ "title": "A", "plan": "p" });
        let (st, _) = agent(&app, &t, "POST", "/api/agent/tasks", Some(body.clone())).await;
        assert_eq!(st, StatusCode::CONFLICT);
        s.jobs.update("p1", &jid, |j| j.stage = Stage::Planning).await.unwrap();
        let (st, a) = agent(&app, &t, "POST", "/api/agent/tasks", Some(body.clone())).await;
        assert_eq!((st, a["key"].as_str()), (StatusCode::OK, Some("SF-1-1")));
        let (_, b) = agent(&app, &t, "POST", "/api/agent/tasks", Some(json!({ "title": "B", "dependsOn": ["SF-1-1"] }))).await;
        assert_eq!(b["key"], "SF-1-2");
        let (_, c) = agent(&app, &t, "POST", "/api/agent/tasks", Some(json!({ "title": "C", "after": "SF-1-1" }))).await;
        assert_eq!(c["key"], "SF-1-3");
        let (_, list) = agent(&app, &t, "GET", "/api/agent/tasks", None).await;
        let keys: Vec<&str> = list.as_array().unwrap().iter().map(|t| t["key"].as_str().unwrap()).collect();
        assert_eq!(keys, ["SF-1-1", "SF-1-3", "SF-1-2"]);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/tasks", Some(json!({ "title": "D", "dependsOn": ["missing"] }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn task_add_clears_split_proposal() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| {
            j.stage = Stage::Planning;
            j.state = JobState::Running;
            j.split_proposal = Some(vec![vec!["SF-1-1".into()]]);
        })
        .await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/tasks", Some(json!({ "title": "A", "plan": "p" }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(s.jobs.get("p1", &jid).await.unwrap().split_proposal, None);
    }

    #[tokio::test]
    async fn task_done_saves_note() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-1", TaskState::Active, &[]), task("SF-1-2", TaskState::Active, &[])];
        })
        .await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/tasks/SF-1-2/done", Some(json!({ "note": "x".repeat(MAX_TASK_NOTE_BYTES + 1) }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(s.jobs.get("p1", &jid).await.unwrap().tasks[1].state, TaskState::Active);
        let (st, v) = agent(&app, &t, "POST", "/api/agent/tasks/current/done", Some(json!({ "note": "  added X  " }))).await;
        assert_eq!((st, v["note"].as_str()), (StatusCode::OK, Some("added X")));
        assert_eq!(s.jobs.get("p1", &jid).await.unwrap().tasks[0].note.as_deref(), Some("added X"));
    }

    #[tokio::test]
    async fn tasks_next_never_activates() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-2", TaskState::Todo, &["SF-1-1"]), task("SF-1-1", TaskState::Todo, &[])];
        })
        .await;
        // Only the orchestrator activates a task: the agent cannot start the next task in the same session
        let (st, v) = agent(&app, &t, "POST", "/api/agent/tasks/next", None).await;
        assert_eq!((st, v), (StatusCode::OK, Value::Null));
        assert!(s.jobs.get("p1", &jid).await.unwrap().tasks.iter().all(|x| x.state == TaskState::Todo));
        s.jobs.update("p1", &jid, |j| j.tasks[1].state = TaskState::Active).await.unwrap();
        let (_, v) = agent(&app, &t, "POST", "/api/agent/tasks/next", None).await;
        assert_eq!(v["key"], "SF-1-1");
        let (_, cur) = agent(&app, &t, "GET", "/api/agent/tasks/current", None).await;
        assert_eq!(cur["key"], "SF-1-1");
        let (st, done) = agent(&app, &t, "POST", "/api/agent/tasks/SF-1-1/done", Some(json!({ "commit": "abc123" }))).await;
        assert_eq!((st, done["state"].as_str(), done["commit"].as_str()), (StatusCode::OK, Some("done"), Some("abc123")));
        let (st, v) = agent(&app, &t, "POST", "/api/agent/tasks/next", None).await;
        assert_eq!((st, v), (StatusCode::OK, Value::Null));
        assert_eq!(s.jobs.get("p1", &jid).await.unwrap().tasks[0].state, TaskState::Todo);
    }

    #[tokio::test]
    async fn oversized_plan_rejected() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |j| {
            j.stage = Stage::Planning;
            j.state = JobState::Running;
        })
        .await;
        let big = "x".repeat(200_001);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/tasks", Some(json!({ "title": "A", "plan": big }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, _) = agent(&app, &t, "PUT", "/api/agent/spec", Some(json!({ "markdown": big }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, v) = agent(&app, &t, "PUT", "/api/agent/spec", Some(json!({ "markdown": SPEC }))).await;
        assert_eq!((st, v["spec"].as_str()), (StatusCode::OK, Some(SPEC)));
    }

    const SPEC: &str = "- B-1: x\n- AC-1: a (B-1)\n- AC-2: b (B-1)";

    #[tokio::test]
    async fn untraceable_spec_is_not_saved() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| j.state = JobState::Running).await;
        let (st, v) = agent(&app, &t, "PUT", "/api/agent/spec", Some(json!({ "markdown": "- B-1: x\n- B-2: y\n- AC-1: a (B-1)" }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(v["message"].as_str().unwrap().contains("- B-2 is not covered"), "{v}");
        assert_eq!(s.jobs.get("p1", &jid).await.unwrap().spec, None);
    }

    #[tokio::test]
    async fn planning_done_requires_covered_criteria_and_task_update_fixes_it() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| {
            j.stage = Stage::Planning;
            j.state = JobState::Running;
            j.spec = Some(SPEC.into());
            j.tasks = vec![task("SF-1-1", TaskState::Todo, &[])];
            j.tasks[0].plan = "AC-1".into();
        })
        .await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/done", None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(v["message"].as_str().unwrap().contains("criteria: AC-2."), "{v}");
        let (st, v) = agent(&app, &t, "PUT", "/api/agent/tasks/SF-1-1", Some(json!({ "plan": "AC-1 src/gone.rs:3" }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(v["message"].as_str().unwrap().contains("no such file"), "{v}");
        let (st, _) = agent(&app, &t, "PUT", "/api/agent/tasks/SF-1-1", Some(json!({ "plan": "AC-1, AC-2" }))).await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/done", None).await;
        assert_eq!(st, StatusCode::OK);
        // coverage is not checked in a split job
        s.jobs
            .update("p1", &jid, |j| {
                j.stage = Stage::Planning;
                j.state = JobState::Running;
                j.split_from = Some("SF-9".into());
                j.tasks[0].plan = "AC-1".into();
            })
            .await
            .unwrap();
        let (st, _) = agent(&app, &t, "POST", "/api/agent/done", None).await;
        assert_eq!(st, StatusCode::OK);
        // planning is over: the task can no longer be changed
        s.jobs.update("p1", &jid, |j| j.stage = Stage::Development).await.unwrap();
        let (st, _) = agent(&app, &t, "PUT", "/api/agent/tasks/SF-1-1", Some(json!({ "plan": "x" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn task_done_saves_summary() {
        let (app, s, _d) = test_app().await;
        let (jid, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-1", TaskState::Active, &[])];
        })
        .await;
        let long = "x".repeat(MAX_SUMMARY_CHARS + 1);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/tasks/current/done", Some(json!({ "summary": { "changes": [long] } }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/tasks/current/done", Some(json!({ "summary": { "changes": [" a ", ""], "checks": ["b"] } }))).await;
        assert_eq!(st, StatusCode::OK);
        let sum = s.jobs.get("p1", &jid).await.unwrap().tasks[0].summary.clone().unwrap();
        assert_eq!((sum.changes, sum.checks, sum.cautions), (vec!["a".to_string()], vec!["b".to_string()], vec![]));
    }

    #[tokio::test]
    async fn phase_note_block_done() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
            j.tasks = vec![task("SF-1-1", TaskState::Done, &[])];
        })
        .await;
        let (_, v) = agent(&app, &t, "POST", "/api/agent/phase", Some(json!({ "phase": "review" }))).await;
        assert_eq!(v["phase"], "review");
        let (st, _) = agent(&app, &t, "POST", "/api/agent/note", Some(json!({ "text": "Reviewing" }))).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/note", Some(json!({ "text": "x".repeat(301) }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, v) = agent(&app, &t, "GET", "/api/agent/status", None).await;
        assert_eq!(v["note"], "Reviewing");
        let (_, v) = agent(&app, &t, "POST", "/api/agent/block", Some(json!({ "reason": "stuck" }))).await;
        assert_eq!(v["state"], "blocked");
        // Stopping an already stopped job is rejected (events and note do not change)
        let events = s.jobs.list("p1").await[0].events.len();
        let (st, v) = agent(&app, &t, "POST", "/api/agent/block", Some(json!({ "reason": "again" }))).await;
        assert_eq!((st, v["message"].as_str()), (StatusCode::CONFLICT, Some("Only a running job can be blocked")), "{v}");
        assert_eq!(s.jobs.list("p1").await[0].events.len(), events);
        s.jobs.update("p1", &s.jobs.list("p1").await[0].id, |j| j.state = JobState::Running).await.unwrap();
        let (st, v) = agent(&app, &t, "POST", "/api/agent/done", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_ne!(v["state"], "running");
    }

    #[tokio::test]
    async fn resolve_finds_project_and_slot() {
        let (app, _s, d) = test_app().await;
        let wt = d.path().join(".worktrees/b/web");
        std::fs::create_dir_all(&wt).unwrap();
        let req = |p: &std::path::Path| {
            let q: String = p.to_string_lossy().chars().map(|c| if c == '/' { "%2F".to_string() } else { c.to_string() }).collect();
            format!("/api/projects/resolve?path={q}")
        };
        let (st, v) = crate::jobs::routes::tests::call(&app, "GET", &req(&wt), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!((v["projectId"].as_str(), v["slot"].as_str()), (Some("p1"), Some("b")));
        let (st, v) = crate::jobs::routes::tests::call(&app, "GET", &req(d.path()), None).await;
        assert_eq!((st, v["projectId"].as_str(), v["slot"].is_null()), (StatusCode::OK, Some("p1"), true));
        let (st, _) = crate::jobs::routes::tests::call(&app, "GET", "/api/projects/resolve?path=%2Fnowhere%2Fx", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_without_slot_is_409() {
        let (app, s, _d) = test_app().await;
        let (_, t) = setup(&s, |_| {}).await;
        for (m, u, b) in [
            ("POST", "/api/agent/test", Some(json!({}))),
            ("GET", "/api/agent/app", None),
            ("POST", "/api/agent/app/start", None),
            ("GET", "/api/agent/app/logs", None),
            ("POST", "/api/agent/commit", Some(json!({ "message": "x" }))),
        ] {
            let (st, _) = agent(&app, &t, m, u, b).await;
            assert_eq!(st, StatusCode::CONFLICT, "{m} {u}");
        }
    }

    #[tokio::test]
    async fn slot_work_end_to_end() {
        let (app, s, d) = test_app().await;
        let git = crate::slots::testutil::git_project(d.path());
        s.store
            .update("p1", |p| {
                *p = git.clone();
                p.slots.test_command = "echo ok".into();
                p.slots.start_command = "echo up; sleep 30".into();
            })
            .await
            .unwrap();
        let (_, t) = setup(&s, |_| {}).await;
        let jid = s.jobs.list("p1").await[0].id.clone();
        crate::slots::routes::assign(&s, "p1", &jid, Some("a")).await.unwrap();
        let wt = d.path().join(".worktrees/a");

        let (st, v) = agent(&app, &t, "POST", "/api/agent/test", Some(json!({ "filter": "x" }))).await;
        assert_eq!((st, v["ok"].as_bool(), v["tail"].as_str()), (StatusCode::OK, Some(true), Some("ok x")));
        // the filter is not executed as shell code
        assert_eq!(agent(&app, &t, "POST", "/api/agent/test", Some(json!({ "filter": "x; touch pwned" }))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!wt.join("pwned").exists());
        // also works without a body
        assert_eq!(agent(&app, &t, "POST", "/api/agent/test", None).await.0, StatusCode::OK);

        let (st, v) = agent(&app, &t, "POST", "/api/agent/app/start", None).await;
        assert_eq!((st, v["url"].as_str()), (StatusCode::OK, Some("http://localhost:5100")));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let (_, v) = agent(&app, &t, "GET", "/api/agent/app/logs?tail=5", None).await;
        assert!(v["text"].as_str().unwrap().contains("up"), "{v}");
        let (_, v) = agent(&app, &t, "GET", "/api/agent/app", None).await;
        assert!(v["pid"].is_u64());
        let (_, v) = agent(&app, &t, "POST", "/api/agent/app/stop", None).await;
        assert!(v.is_null());
        assert!(agent(&app, &t, "GET", "/api/agent/app", None).await.1.is_null());
        assert_eq!(agent(&app, &t, "POST", "/api/agent/app/dans", None).await.0, StatusCode::NOT_FOUND);

        std::fs::write(wt.join("f.txt"), "x").unwrap();
        let (st, v) = agent(&app, &t, "POST", "/api/agent/commit", Some(json!({ "message": "feat: f" }))).await;
        assert_eq!(st, StatusCode::OK);
        assert!(v[0]["hash"].is_string(), "{v}");
        let (_, v) = agent(&app, &t, "POST", "/api/agent/commit", Some(json!({ "message": "again" }))).await;
        assert!(v[0]["hash"].is_null());

        s.procs.stop("p1", "a").await;
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn tainted_round_gates_test_and_app_start() {
        let (app, s, d) = test_app().await;
        let git = crate::slots::testutil::git_project(d.path());
        s.store
            .update("p1", |p| {
                *p = git.clone();
                p.slots.test_command = "echo ok".into();
                p.slots.start_command = "echo up; sleep 30".into();
            })
            .await
            .unwrap();
        let (_, t) = setup(&s, |_| {}).await;
        let jid = s.jobs.list("p1").await[0].id.clone();
        crate::slots::routes::assign(&s, "p1", &jid, Some("a")).await.unwrap();
        let wt = d.path().join(".worktrees/a");
        let head = crate::git::git_out_blocking(&wt, &["rev-parse", "HEAD"]).unwrap();
        let base = crate::jobs::model::BranchBase { repo: ".".into(), sha: head };
        s.jobs
            .update("p1", &jid, |j| j.taint = Some(crate::guardrails::model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![base.clone()], snapshot: None, trusted_only: false, reestablished: false, session_started: false }))
            .await
            .unwrap();
        // build files unchanged: runs
        assert_eq!(agent(&app, &t, "POST", "/api/agent/test", None).await.0, StatusCode::OK);
        // build file changed: test and app start/restart are rejected, stop is allowed
        std::fs::write(wt.join("conftest.py"), "import os\n").unwrap();
        std::fs::write(wt.join("Gemfile"), "source 'x'\n").unwrap();
        for u in ["/api/agent/test", "/api/agent/app/start", "/api/agent/app/restart"] {
            let (st, v) = agent(&app, &t, "POST", u, None).await;
            assert_eq!(st, StatusCode::CONFLICT, "{u}: {v}");
        }
        assert!(s.procs.status("p1", "a").await.is_none(), "app not started");
        assert_eq!(agent(&app, &t, "POST", "/api/agent/app/stop", None).await.0, StatusCode::OK);
        let warn = crate::guardrails::exec_refused_reason("test");
        assert!(s.jobs.get("p1", &jid).await.unwrap().events.iter().any(|e| e.text == warn));
        // containment off: normal flow
        s.store.update("p1", |p| p.pipeline.guardrails.contain_tainted = false).await.unwrap();
        assert_eq!(agent(&app, &t, "POST", "/api/agent/test", None).await.0, StatusCode::OK);
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn missing_commands_are_errors() {
        let (app, s, d) = test_app().await;
        let git = crate::slots::testutil::git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let (_, t) = setup(&s, |_| {}).await;
        let jid = s.jobs.list("p1").await[0].id.clone();
        crate::slots::routes::assign(&s, "p1", &jid, None).await.unwrap();
        let (st, v) = agent(&app, &t, "POST", "/api/agent/app/start", None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(v["message"].as_str().unwrap().contains("start command"));
        assert_eq!(agent(&app, &t, "POST", "/api/agent/test", None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn issue_token_endpoint_works() {
        let (app, _s, _d) = test_app().await;
        let (_, job) = crate::jobs::routes::tests::call(&app, "POST", "/api/projects/p1/jobs", Some(json!({ "title": "x" }))).await;
        let uri = format!("/api/projects/p1/jobs/{}/token", job["id"].as_str().unwrap());
        let (st, v) = crate::jobs::routes::tests::call(&app, "POST", &uri, None).await;
        assert_eq!(st, StatusCode::OK);
        let (st, s) = agent(&app, v["token"].as_str().unwrap(), "GET", "/api/agent/status", None).await;
        assert_eq!((st, s["key"].as_str()), (StatusCode::OK, Some("SF-1")));
    }

    // ---------- project memory ----------

    async fn mem_token(s: &AppState, memory: bool) -> (String, String) {
        let (id, _) = setup(s, |j| j.stage = Stage::Planning).await;
        let job = s.jobs.get("p1", &id).await.unwrap();
        (id, s.tokens.issue(TokenScope::for_job("p1", &job, None).with_memory(memory)).await)
    }

    async fn add_note(s: &AppState, job: &str, text: &str) -> i64 {
        use crate::memory::store::{insert_note, NewNote, NoteKind, Origin};
        let (job, text) = (job.to_string(), text.to_string());
        s.memory
            .with("p1", move |c| {
                insert_note(c, &NewNote { kind: NoteKind::Pitfall, text, tags: vec![], files: vec![], job_id: Some(job), job_key: Some("SF-9".into()), origin: Origin::Auto, source_tainted: false }, chrono::Utc::now())
            })
            .await
            .unwrap()
    }

    const Q: &str = "csv export totals rounding";

    /// Every agent endpoint that answers with a job or a part of it
    #[tokio::test]
    async fn agents_do_not_see_the_users_notes() {
        const NOTES: &str = "private remark";
        let clean = |uri: &str, (st, v): (StatusCode, Value)| {
            assert!(st.is_success(), "{uri}: {v}");
            assert!(!v.to_string().contains(NOTES), "{uri}: {v}");
        };
        let (app, s, d) = test_app().await;
        let (id, _) = chain_setup(&s, d.path()).await;
        let stages = [
            (Stage::Analysis, "GET", "/api/agent/job", None),
            (Stage::Analysis, "GET", "/api/agent/status", None),
            (Stage::Analysis, "PUT", "/api/agent/spec", Some(json!({ "markdown": SPEC }))),
            (Stage::Analysis, "POST", "/api/agent/ask", Some(json!({ "questions": [{ "question": "Which one?" }] }))),
            (Stage::Analysis, "POST", "/api/agent/done", None),
            (Stage::Development, "GET", "/api/agent/tasks", None),
            (Stage::Development, "GET", "/api/agent/tasks/SF-1-1", None),
            (Stage::Development, "POST", "/api/agent/tasks/next", None),
            (Stage::Development, "POST", "/api/agent/phase", Some(json!({ "phase": "review" }))),
            (Stage::Development, "POST", "/api/agent/note", Some(json!({ "text": "Reviewing" }))),
            (Stage::Development, "POST", "/api/agent/handoff", Some(json!({ "markdown": "Half done" }))),
            (Stage::Development, "POST", "/api/agent/block", Some(json!({ "reason": "stuck" }))),
            (Stage::Test, "POST", "/api/agent/test-report", Some(json!({ "passed": true, "report": "r", "failures": [] }))),
            (Stage::Chain, "POST", "/api/agent/node-result", Some(json!({ "passed": true, "summary": "ok", "failures": [] }))),
        ];
        for (stage, method, uri, body) in stages {
            let set = |j: &mut Job| {
                j.stage = stage;
                j.state = JobState::Running;
                j.user_notes = NOTES.into();
                j.chain_node = (stage == Stage::Chain).then(|| "p".into());
                j.questions.clear();
                j.spec = Some(SPEC.into());
            };
            let job = s.jobs.update("p1", &id, set).await.unwrap().unwrap().0;
            let t = s.tokens.issue(TokenScope::for_job("p1", &job, Some("a".into()))).await;
            clean(uri, agent(&app, &t, method, uri, body).await);
        }
        // `sf jobs --json` in an agent session: the panel's list, asked for with the agent's token
        let job = s.jobs.get("p1", &id).await.unwrap();
        assert_eq!(job.user_notes, NOTES, "the stored job keeps them");
        let t = s.tokens.issue(TokenScope::for_job("p1", &job, None)).await;
        clean("jobs", agent(&app, &t, "GET", "/api/projects/p1/jobs", None).await);
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn agent_errors_are_english_regardless_of_ui_language() {
        crate::i18n::turkish_scope(async {
            assert!(!crate::i18n::is_en());
            let (app, s, _d) = test_app().await;
            let (_, t) = mem_token(&s, false).await;
            let (_, v) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
            assert_eq!(v["message"], "Memory search is not available in this session");
            let (_, t) = mem_token(&s, true).await;
            let (_, v) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": "short" }))).await;
            assert_eq!(v["message"], "The question must be 10–500 characters");
            let (_, v) = agent(&app, &t, "POST", "/api/agent/memory/feedback", Some(json!({ "note": "X-1", "verdict": "useful" }))).await;
            assert_eq!(v["message"], "Invalid note id: X-1");
            let (_, v) = agent(&app, &t, "GET", "/api/agent/tasks/NOPE-9", None).await;
            assert_eq!(v["message"], "Task not found: NOPE-9");
            let (_, v) = agent(&app, "bogus", "GET", "/api/agent/tasks", None).await;
            assert_eq!(v["message"], "Invalid or expired token");
        })
        .await;
    }

    #[tokio::test]
    async fn errors_from_other_modules_are_english_for_agents_only() {
        crate::i18n::turkish_scope(async {
            assert!(!crate::i18n::is_en());
            let (app, s, _d) = test_app().await;
            let (id, t) = setup(&s, |j| j.stage = Stage::Planning).await;
            // A rule error (jobs::rules) reaches the agent in English
            let (st, v) = agent(&app, &t, "POST", "/api/agent/done", None).await;
            assert_eq!((st, v["message"].as_str()), (StatusCode::CONFLICT, Some("A stage can only be completed while running")), "{v}");
            // The same module's error stays in the UI language on the UI path
            let (st, v) = crate::jobs::routes::tests::call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/approve"), None).await;
            assert_eq!((st, v["message"].as_str()), (StatusCode::CONFLICT, Some("İş onay beklemiyor")), "{v}");
            // A job event written by a successful agent call also stays in the UI language
            let (st, _) = agent(&app, &t, "PUT", "/api/agent/spec", Some(json!({ "markdown": SPEC }))).await;
            assert_eq!(st, StatusCode::OK);
            let job = s.jobs.get("p1", &id).await.unwrap();
            assert_eq!(job.events.last().unwrap().text, "Spec güncellendi");
        })
        .await;
    }

    #[tokio::test]
    async fn memory_search_requires_scope() {
        let (app, s, _d) = test_app().await;
        let (_, t) = mem_token(&s, false).await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (_, t) = mem_token(&s, true).await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(st, StatusCode::OK);
        s.store.update("p1", |p| p.pipeline.memory.enabled = false).await.unwrap();
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/feedback", Some(json!({ "note": "M-1", "verdict": "useful" }))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn task_show_brings_current_wiki_pages() {
        use crate::memory::wiki;
        let h = crate::agent::testutil::harness_with("fresh", |_, p, _| p.pipeline.memory.wiki = true).await;
        let (s, app) = (h.state.clone(), crate::api::router(h.state.clone()));
        let root = h.dir.path().join("proj");
        let sha = wiki::tests::git(&root, &["rev-parse", "HEAD:README.md"]);
        let d = wiki::DraftPage { page: String::new(), body: wiki::tests::body("Readme", &[("README.md", &sha)]) };
        let writer = Job::new("p1", "SF-0".into());
        s.memory.with("p1", move |c| wiki::save(c, &writer, vec![d], chrono::Utc::now())).await.unwrap();
        let (id, t) = setup(&s, |j| {
            j.stage = Stage::Development;
            j.tasks = vec![task("SF-1-1", TaskState::Active, &[]), task("SF-1-2", TaskState::Todo, &[])];
            j.tasks[0].plan = "Change `README.md:1`.".into();
            j.tasks[1].plan = "Change src/other.rs.".into();
            j.sessions.push(crate::jobs::model::AgentSession {
                id: "row".into(),
                stage: Stage::Development,
                session_id: None,
                status: crate::model::RunStatus::Running,
                model: None,
                effort: None,
                started_at: chrono::Utc::now(),
                finished_at: None,
                cost_usd: None,
                usage: None,
                error: None,
                context_tokens: None,
                task_key: None,
                round: None,
                node: None,
                turns: None,
                searches: None,
                wiki_pages: vec![],
            });
        })
        .await;
        let show = |key: &'static str| agent(&app, &t, "GET", key, None);
        let (st, v) = show("/api/agent/tasks/current").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["key"], "SF-1-1");
        assert!(v["wiki"][0].as_str().unwrap().starts_with("# Readme"), "{v}");
        show("/api/agent/tasks/current").await;
        assert_eq!(s.jobs.get("p1", &id).await.unwrap().sessions[0].wiki_pages, ["readme"], "recorded once");
        assert!(show("/api/agent/tasks/SF-1-2").await.1.get("wiki").is_none(), "no page for other files");
        let (st, _) = show("/api/agent/wiki/readme").await;
        assert_eq!(st, StatusCode::FORBIDDEN, "wiki_read is for analysis and planning");

        s.jobs.update("p1", &id, |j| j.stage = Stage::Planning).await.unwrap();
        let job = s.jobs.get("p1", &id).await.unwrap();
        let t2 = s.tokens.issue(TokenScope::for_job("p1", &job, None)).await;
        let (st, v) = agent(&app, &t2, "GET", "/api/agent/wiki/readme", None).await;
        assert!(st == StatusCode::OK && v["text"].as_str().unwrap().contains("Flow: a.rs -> b.rs"), "{v}");
        assert!(agent(&app, &t2, "GET", "/api/agent/tasks/SF-1-1", None).await.1.get("wiki").is_none());
        assert_eq!(agent(&app, &t2, "GET", "/api/agent/wiki/none", None).await.0, StatusCode::NOT_FOUND);

        std::fs::write(root.join("README.md"), "all\nnew\n").unwrap();
        assert!(show("/api/agent/tasks/SF-1-1").await.1.get("wiki").is_none(), "stale");
        assert_eq!(agent(&app, &t2, "GET", "/api/agent/wiki/readme", None).await.0, StatusCode::NOT_FOUND);
        wiki::tests::git(&root, &["checkout", "-q", "README.md"]);
        assert!(show("/api/agent/tasks/SF-1-1").await.1.get("wiki").is_some());
        s.store.update("p1", |p| p.pipeline.memory.wiki = false).await.unwrap();
        assert!(show("/api/agent/tasks/SF-1-1").await.1.get("wiki").is_none(), "switched off");
        assert_eq!(agent(&app, &t2, "GET", "/api/agent/wiki/readme", None).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn memory_search_limits_two_per_session() {
        let (app, s, _d) = test_app().await;
        let (_, t) = mem_token(&s, true).await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": "short" }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        for want in [1, 0] {
            let (st, v) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
            assert_eq!((st, v["remaining"].as_u64()), (StatusCode::OK, Some(want)));
        }
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        let (_, t2) = mem_token(&s, true).await;
        let (st, _) = agent(&app, &t2, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(st, StatusCode::OK, "new session, new allowance");
    }

    #[tokio::test]
    async fn memory_search_excludes_own_job_and_records_uses() {
        let (app, s, _d) = test_app().await;
        let (own, t) = mem_token(&s, true).await;
        add_note(&s, &own, "CSV export totals rounding broke in minor units").await;
        let other = add_note(&s, "other", "CSV export totals rounding must use minor units").await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let ids: Vec<&str> = v["notes"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec![format!("M-{other}")]);
        assert_eq!(v["notes"][0]["job"], "SF-9");
        assert_eq!(v["notes"][0]["fromArchive"], false);
        let shown = |s: AppState| async move {
            s.memory
                .with("p1", move |c| {
                    let n = crate::memory::store::get_note(c, other)?.unwrap();
                    let uses: i64 = c.query_row("SELECT count(*) FROM note_uses WHERE note_id = ?1", [other], |r| r.get(0))?;
                    Ok((n.shown_count, uses))
                })
                .await
                .unwrap()
        };
        assert_eq!(shown(s.clone()).await, (1, 1));
        agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(shown(s.clone()).await, (1, 2), "same job: shown_count unchanged");
    }

    #[tokio::test]
    async fn failed_search_keeps_allowance_and_revoke_forgets_session() {
        let (app, s, _d) = test_app().await;
        let (id, t) = mem_token(&s, true).await;
        // Database cannot be opened: the path is a folder
        let db = s.memory.db_path("p1").unwrap();
        std::fs::create_dir_all(&db).unwrap();
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
        std::fs::remove_dir(&db).unwrap();
        for want in [1, 0] {
            let (st, v) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
            assert_eq!((st, v["remaining"].as_u64()), (StatusCode::OK, Some(want)), "failed search did not cost an allowance");
        }
        assert_eq!(s.memory.tracked_sessions(), 1);
        s.memory.forget_sessions(&s.tokens.revoke_job(&id).await);
        assert_eq!(s.memory.tracked_sessions(), 0);
    }

    #[tokio::test]
    async fn memory_search_returns_none_message_shape() {
        let (app, s, _d) = test_app().await;
        let (_, t) = mem_token(&s, true).await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q, "files": ["src/a.rs"], "kinds": ["pitfall"] }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v, json!({ "notes": [], "remaining": 1 }));
    }

    #[tokio::test]
    async fn feedback_only_for_shown_notes() {
        let (app, s, _d) = test_app().await;
        let (_, t) = mem_token(&s, true).await;
        let id = add_note(&s, "other", "CSV export totals rounding must use minor units").await;
        let label = format!("M-{id}");
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/feedback", Some(json!({ "note": label, "verdict": "useful" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        agent(&app, &t, "POST", "/api/agent/memory/search", Some(json!({ "question": Q }))).await;
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/feedback", Some(json!({ "note": label, "verdict": "useful" }))).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let n = s.memory.with("p1", move |c| crate::memory::store::get_note(c, id)).await.unwrap().unwrap();
        assert_eq!(n.useful_count, 1);
        let (st, _) = agent(&app, &t, "POST", "/api/agent/memory/feedback", Some(json!({ "note": "M-x", "verdict": "useful" }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, t2) = mem_token(&s, true).await;
        let (st, _) = agent(&app, &t2, "POST", "/api/agent/memory/feedback", Some(json!({ "note": label, "verdict": "irrelevant" }))).await;
        assert_eq!(st, StatusCode::CONFLICT, "another session did not see it");
    }
}

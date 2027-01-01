//! Job endpoints used by the panel: `/api/projects/{id}/jobs/...`

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::human::{HumanOnly, HumanReader};
use crate::jobs::model::*;
use crate::jobs::rules::{self, Action};

const MAX_TITLE: usize = 200;
const MAX_REQUIREMENT: usize = 20_000;
const MAX_CRITERIA: usize = 50;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/jobs", get(list).post(create))
        .route("/api/projects/{id}/jobs/{jobId}", get(get_job).patch(update).delete(remove))
        .route("/api/projects/{id}/jobs/{jobId}/answer", post(answer))
        .route("/api/projects/{id}/jobs/{jobId}/message", post(message))
        .route("/api/projects/{id}/jobs/{jobId}/diff", get(crate::jobs::diff::get_diff))
        .route("/api/projects/{id}/jobs/{jobId}/notes", post(crate::jobs::diff::send_notes))
        .route("/api/projects/{id}/jobs/{jobId}/user-notes", get(get_user_notes).put(put_user_notes))
        .route("/api/projects/{id}/jobs/{jobId}/approve", post(approve))
        .route("/api/projects/{id}/jobs/{jobId}/move", post(move_stage))
        .route("/api/projects/{id}/jobs/{jobId}/split", post(split))
        .route("/api/projects/{id}/jobs/{jobId}/unblock", post(unblock))
        .route("/api/projects/{id}/jobs/{jobId}/rework", post(rework))
        .route("/api/projects/{id}/jobs/{jobId}/start", post(start))
        .route("/api/projects/{id}/jobs/{jobId}/stop", post(stop))
        .route("/api/projects/{id}/jobs/{jobId}/transcript", get(transcript))
        .route("/api/projects/{id}/jobs/{jobId}/approvals", get(crate::approvals::list))
        .route("/api/projects/{id}/jobs/{jobId}/token", post(issue_token))
        .route("/api/projects/{id}/jobs/{jobId}/external", axum::routing::put(link_external).delete(unlink_external))
        .route("/api/projects/resolve", get(resolve_project))
}

pub(crate) fn project_not_found() -> ApiError {
    ApiError::not_found(err_tr!("Proje bulunamadı", "Project not found"))
}

pub(crate) fn job_not_found() -> ApiError {
    ApiError::not_found(err_tr!("İş bulunamadı", "Job not found"))
}

/// 404 if the project does not exist; otherwise returns the pipeline settings.
pub(crate) async fn pipeline_of(s: &AppState, project_id: &str) -> ApiResult<PipelineSettings> {
    s.store.get(project_id).await.map(|p| p.pipeline).ok_or_else(project_not_found)
}

/// Applies the rule, saves and publishes. Later plans (orchestrator, `sf` CLI) use this too.
pub async fn apply_action(s: &AppState, project_id: &str, job_id: &str, action: Action) -> ApiResult<Job> {
    apply_action_if(s, project_id, job_id, action, |_| true).await
}

/// `apply_action`, refused if `same` no longer holds for the job (checked in the same update).
pub async fn apply_action_if(s: &AppState, project_id: &str, job_id: &str, action: Action, same: impl FnOnce(&Job) -> bool) -> ApiResult<Job> {
    let pipeline = pipeline_of(s, project_id).await?;
    let run = |job: &mut Job| {
        if !same(job) {
            return Err(rules::RuleError::Conflict(err_tr!("İş bu arada değişti", "The job has changed in the meantime")));
        }
        rules::apply(job, action, &pipeline)
    };
    match s.jobs.try_update(project_id, job_id, run).await? {
        None => Err(job_not_found()),
        Some(Err(e)) => Err(e.into()),
        Some(Ok((job, ()))) => {
            // A tainted round starts and ends through rule actions: the lease's mark is synced with the job
            crate::guardrails::sync_lease_taint(s, project_id, &job).await;
            Ok(job)
        }
    }
}

fn check_title(title: &str) -> ApiResult<String> {
    let t = title.trim();
    if t.is_empty() || t.chars().count() > MAX_TITLE {
        return Err(ApiError::invalid(tr!("Başlık 1–{} karakter olmalı", "Title must be 1–{} characters", MAX_TITLE)));
    }
    Ok(t.to_string())
}

fn check_requirement(r: Requirement) -> ApiResult<Requirement> {
    if r.text.chars().count() > MAX_REQUIREMENT {
        return Err(ApiError::invalid(tr!("İster metni en fazla {} karakter olabilir", "The requirement text can be at most {} characters", MAX_REQUIREMENT)));
    }
    if r.criteria.len() > MAX_CRITERIA {
        return Err(ApiError::invalid(tr!("En fazla {} kabul kriteri girilebilir", "At most {} acceptance criteria are allowed", MAX_CRITERIA)));
    }
    Ok(r)
}

/// Trims labels and drops empty and repeated ones.
fn check_labels(labels: Vec<String>) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for l in labels {
        let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
        if l.chars().count() > MAX_LABEL_CHARS {
            return Err(ApiError::invalid(tr!("Etiket en fazla {} karakter olabilir", "A label can be at most {} characters", MAX_LABEL_CHARS)));
        }
        if !l.is_empty() && !out.iter().any(|o| o.to_lowercase() == l.to_lowercase()) {
            out.push(l);
        }
    }
    if out.len() > MAX_LABELS {
        return Err(ApiError::invalid(tr!("En fazla {} etiket girilebilir", "At most {} labels are allowed", MAX_LABELS)));
    }
    Ok(out)
}

fn check_notes(notes: String) -> ApiResult<String> {
    if notes.chars().count() > MAX_REQUIREMENT {
        return Err(ApiError::invalid(tr!("Notlar en fazla {} karakter olabilir", "The notes can be at most {} characters", MAX_REQUIREMENT)));
    }
    Ok(notes)
}

async fn list(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Job>>> {
    pipeline_of(&s, &id).await?;
    Ok(Json(s.jobs.list(&id).await))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateJobInput {
    title: String,
    kind: Option<JobKind>,
    priority: Option<Priority>,
    #[serde(default)]
    requirement: Requirement,
    #[serde(default)]
    labels: Vec<String>,
    /// Missing: the project's default
    run_analysis: Option<bool>,
    run_planning: Option<bool>,
    /// Put the job in the Backlog instead of starting it
    #[serde(default)]
    backlog: bool,
}

async fn create(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<CreateJobInput>) -> ApiResult<Json<Job>> {
    let pipeline = pipeline_of(&s, &id).await?;
    let title = check_title(&input.title)?;
    let requirement = check_requirement(input.requirement)?;
    let labels = check_labels(input.labels)?;
    let run_analysis = input.run_analysis.unwrap_or(pipeline.run_analysis);
    let run_planning = input.run_planning.unwrap_or(pipeline.run_planning);
    // With an analysis the request may be thin, the agent asks; without one it is the spec
    let skip_analysis = !input.backlog && !run_analysis;
    if skip_analysis {
        rules::check_request(&requirement)?;
    }
    let job = s
        .jobs
        .create(&id, &pipeline.key_prefix, |j| {
            j.title = title;
            j.kind = input.kind.unwrap_or_default();
            j.priority = input.priority.unwrap_or_default();
            j.requirement = requirement;
            j.labels = labels;
            j.run_analysis = run_analysis;
            j.run_planning = run_planning;
            j.push_event(tr!("İş oluşturuldu", "Job created"), EventTone::Info);
            if input.backlog {
                j.stage = Stage::Backlog;
            } else if skip_analysis {
                rules::begin(j, &pipeline).expect("the request was checked above");
            }
        })
        .await?;
    s.orch.kick(&id);
    Ok(Json(job))
}

/// The user's own notes. Jobs are serialized without them; only the UI may read and write them here.
#[derive(Serialize, Deserialize)]
struct UserNotes {
    text: String,
}

async fn get_user_notes(_human: HumanReader, State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<UserNotes>> {
    pipeline_of(&s, &id).await?;
    s.jobs.get(&id, &job_id).await.map(|j| Json(UserNotes { text: j.user_notes })).ok_or_else(job_not_found)
}

async fn put_user_notes(_human: HumanOnly, State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>, Json(input): Json<UserNotes>) -> ApiResult<StatusCode> {
    pipeline_of(&s, &id).await?;
    let text = check_notes(input.text)?;
    s.jobs.update(&id, &job_id, |j| j.user_notes = text).await?.map(|_| StatusCode::NO_CONTENT).ok_or_else(job_not_found)
}

async fn get_job(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Job>> {
    pipeline_of(&s, &id).await?;
    s.jobs.get(&id, &job_id).await.map(Json).ok_or_else(job_not_found)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateJobInput {
    title: Option<String>,
    kind: Option<JobKind>,
    priority: Option<Priority>,
    requirement: Option<Requirement>,
    labels: Option<Vec<String>>,
    run_analysis: Option<bool>,
    run_planning: Option<bool>,
}

async fn update(
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Json(input): Json<UpdateJobInput>,
) -> ApiResult<Json<Job>> {
    let pipeline = pipeline_of(&s, &id).await?;
    let title = input.title.as_deref().map(check_title).transpose()?;
    let requirement = input.requirement.map(check_requirement).transpose()?;
    let labels = input.labels.map(check_labels).transpose()?;
    let res = s
        .jobs
        .try_update(&id, &job_id, |j| {
            if requirement.is_some() && !matches!(j.stage, Stage::Backlog | Stage::Analysis) {
                return Err(ApiError::conflict(tr!(
                    "İster yalnızca Backlog'da ya da analiz aşamasında değiştirilebilir",
                    "The requirement can only be changed in the Backlog or during analysis"
                )));
            }
            if let Some(t) = title {
                j.title = t;
            }
            if let Some(k) = input.kind {
                j.kind = k;
            }
            if let Some(p) = input.priority {
                j.priority = p;
            }
            if let Some(r) = requirement {
                j.requirement = r;
            }
            if let Some(l) = labels {
                j.labels = l;
            }
            // Last: it may move the job on, with the title and request saved above
            if input.run_analysis.is_some() || input.run_planning.is_some() {
                let busy = s.orch.busy(&j.id);
                rules::apply(j, Action::Choose { analysis: input.run_analysis, planning: input.run_planning, busy }, &pipeline)?;
            }
            Ok(())
        })
        .await?;
    match res {
        None => Err(job_not_found()),
        Some(Err(e)) => Err(e),
        Some(Ok((job, ()))) => Ok(Json(job)),
    }
}

async fn remove(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<StatusCode> {
    pipeline_of(&s, &id).await?;
    let running = || ApiError::conflict(tr!("Çalışan iş silinemez", "A running job cannot be deleted"));
    // First the job is marked "deleting" in a single update (while not running): from then on rule actions,
    // slot assignment and agent/node start are refused (nothing can start between the check and the delete)
    let job = match s
        .jobs
        .try_update(&id, &job_id, |j| {
            if matches!(j.state, JobState::Running | JobState::Question) || s.orch.busy(&j.id) {
                return Err(running());
            }
            j.deleting = true;
            Ok(())
        })
        .await?
    {
        None => return Err(job_not_found()),
        Some(Err(e)) => return Err(e),
        Some(Ok((j, ()))) => j,
    };
    let unmark = || async {
        let _ = s.jobs.update(&id, &job_id, |j| j.deleting = false).await;
    };
    // The slot the job holds is released before the job record is deleted (cleanup goes through the tainted
    // round gate with the job record; the lease must not be left without an owner)
    if let Some(slot) = job.slot.as_deref()
        && s.leases.get(&id, slot).await.is_some_and(|l| l.job_id == job_id)
        && let Err(e) = crate::slots::teardown::release_for_delete(&s, &id, slot).await
    {
        unmark().await;
        return Err(e);
    }
    if let Some((slot, reason)) = s.leases.for_job(&id, &job_id).await.and_then(|l| Some((l.slot_id, l.held?))) {
        unmark().await;
        return Err(ApiError::conflict(tr!("Slot {slot} tutuluyor: {reason}. Önce slotu bırakın.", "Slot {slot} is kept: {reason}. Release the slot first.")));
    }
    // Again after the release: if the job became active meanwhile (running, agent/node, new lease), it is
    // not deleted
    let now = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    if matches!(now.state, JobState::Running | JobState::Question) || s.orch.busy(&job_id) || s.leases.for_job(&id, &job_id).await.is_some() {
        unmark().await;
        return Err(running());
    }
    if !s.jobs.delete(&id, &job_id).await? {
        return Err(job_not_found());
    }
    s.orch.kick(&id);
    s.transcripts.remove(&job_id).await;
    crate::approvals::remove(&s.data_dir, &job_id).await;
    crate::agent::browser::remove_artifacts(&s.data_dir, &id, &job_id).await;
    // Remove from the distill queue (its notes stay); if there is no database it is not opened
    if s.memory.db_path(&id).map(|p| p.exists()).unwrap_or(false) {
        let jid = job_id.clone();
        if let Err(e) = s.memory.with(&id, move |c| crate::memory::store::dequeue(c, &jid)).await {
            tracing::warn!("could not remove from the memory queue: {e:#}");
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AnswerItem {
    id: String,
    answer: Vec<String>,
}

#[derive(Deserialize)]
struct AnswerInput {
    answers: Vec<AnswerItem>,
}

async fn answer(
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Json(input): Json<AnswerInput>,
) -> ApiResult<Json<Job>> {
    let list = input.answers.into_iter().map(|a| (a.id, a.answer)).collect();
    let job = apply_action(&s, &id, &job_id, Action::Answer(list)).await?;
    // The answer is sent to the live agent or the session is resumed (in the background, so the response is
    // not held up)
    let orch = s.orch.clone();
    tokio::spawn(async move { orch.deliver_answers(&id, &job_id).await });
    Ok(Json(job))
}

#[derive(Deserialize)]
struct MessageInput {
    text: String,
}

/// Free form message from the chat: sent to the running agent; on a stopped or approval-pending job the
/// session is resumed.
async fn message(
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Json(input): Json<MessageInput>,
) -> ApiResult<Json<Job>> {
    pipeline_of(&s, &id).await?;
    let text = input.text.trim().to_string();
    if text.is_empty() || text.chars().count() > 8000 {
        return Err(ApiError::invalid(tr!("Mesaj boş ya da çok uzun", "The message is empty or too long")));
    }
    Ok(Json(s.orch.send_message(&id, &job_id, text).await?))
}

async fn approve(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Job>> {
    let job = apply_action(&s, &id, &job_id, Action::Approve).await?;
    s.orch.kick(&id);
    Ok(Json(job))
}

#[derive(Deserialize)]
struct SplitInput {
    split: bool,
}

/// Decision on a split proposal: `split:true` moves the other groups into new jobs (they join the
/// development queue), `split:false` carries on as one job. Returns: the source job, then the new jobs.
async fn split(
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Json(input): Json<SplitInput>,
) -> ApiResult<Json<Vec<Job>>> {
    let pipeline = pipeline_of(&s, &id).await?;
    // The proposal is taken in a single update (a second request arriving at the same time sees 409); the
    // tasks stay in the source. Only after the new jobs are created are the moved tasks removed from the
    // source: a write error loses no task, at worst the task also stays in the source.
    let res = s
        .jobs
        .try_update(&id, &job_id, |j| {
            let Some(groups) = j.split_proposal.take().filter(|_| j.state == JobState::Approval) else {
                return Err(ApiError::conflict(tr!("İş bölme kararı beklemiyor", "The job is not awaiting a split decision")));
            };
            if input.split {
                Ok(groups)
            } else {
                rules::apply(j, Action::Approve, &pipeline)?;
                Ok(Vec::new())
            }
        })
        .await?;
    let (source, groups) = match res {
        None => return Err(job_not_found()),
        Some(Err(e)) => return Err(e),
        Some(Ok(v)) => v,
    };
    if !input.split {
        s.orch.kick(&id);
        return Ok(Json(vec![source]));
    }
    let mut created = Vec::new();
    let mut moved: Vec<String> = Vec::new();
    let mut failure = None;
    for group in groups.iter().skip(1) {
        let tasks: Vec<Task> = source.tasks.iter().filter(|t| group.contains(&t.key)).cloned().collect();
        if tasks.is_empty() {
            continue;
        }
        let first_title = tasks[0].title.clone();
        let title: String = format!("{} — {first_title}", source.title).chars().take(MAX_TITLE).collect();
        let res = s
            .jobs
            .create(&id, &pipeline.key_prefix, |j| {
                let rename: Vec<(String, String)> =
                    tasks.iter().enumerate().map(|(i, t)| (t.key.clone(), format!("{}-{}", j.key, i + 1))).collect();
                let map = |k: &String| rename.iter().find(|(old, _)| old.eq_ignore_ascii_case(k)).map(|(_, new)| new.clone());
                j.title = title;
                j.kind = source.kind;
                j.priority = source.priority;
                j.labels = source.labels.clone();
                j.requirement = source.requirement.clone();
                j.spec = source.spec.clone();
                j.stage = Stage::Development;
                j.state = JobState::Waiting;
                j.split_from = Some(source.key.clone());
                j.imported = source.is_imported();
                j.unverified_text = Some(crate::guardrails::holds_unverified_text(&source));
                j.tasks = tasks
                    .iter()
                    .map(|t| Task {
                        key: map(&t.key).unwrap_or_else(|| t.key.clone()),
                        depends_on: t.depends_on.iter().filter_map(map).collect(),
                        state: TaskState::Todo,
                        commit: None,
                        ..t.clone()
                    })
                    .collect();
                j.push_event(tr!("{} işinden bölündü", "Split from {}", source.key), EventTone::Info);
            })
            .await;
        match res {
            Ok(job) => {
                moved.extend(tasks.into_iter().map(|t| t.key));
                created.push(job);
            }
            Err(e) => {
                tracing::warn!(job = %source.key, "could not create split job: {e:#}");
                failure = Some(e);
                break;
            }
        }
    }
    let keys: Vec<String> = created.iter().map(|j| j.key.clone()).collect();
    let list = keys.join(", ");
    let failed = failure.is_some();
    let res = s
        .jobs
        .try_update(&id, &job_id, |j| {
            // `audited_tasks` is a prefix length (`tasks[..audited_tasks]` was checked): it goes down by the number
            // of tasks that leave the prefix, so that later (unchecked) tasks do not count as checked
            let cut = j.audited_tasks.min(j.tasks.len());
            let removed_audited = j.tasks[..cut].iter().filter(|t| moved.contains(&t.key)).count();
            j.audited_tasks = cut - removed_audited;
            j.tasks.retain(|t| !moved.contains(&t.key));
            if !keys.is_empty() {
                j.split_into.extend(keys);
                j.push_event(tr!("Bağımsız gruplar ayrı işlere bölündü: {list}", "Independent groups split into: {list}"), EventTone::Info);
            }
            if failed {
                j.push_event(
                    tr!("Bazı gruplar ayrı işe alınamadı; parçaları bu işte kaldı", "Some groups could not be split off; their tasks stay in this job"),
                    EventTone::Warn,
                );
            }
            rules::apply(j, Action::Approve, &pipeline).map_err(ApiError::from)
        })
        .await;
    s.orch.kick(&id);
    if let Some(e) = failure {
        return Err(e.into());
    }
    let source = match res? {
        None => return Err(job_not_found()),
        Some(Err(e)) => return Err(e),
        Some(Ok((j, ()))) => j,
    };
    let mut out = vec![source];
    out.extend(created);
    Ok(Json(out))
}

#[derive(Deserialize)]
struct MoveInput {
    stage: Stage,
}

async fn move_stage(
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Json(input): Json<MoveInput>,
) -> ApiResult<Json<Job>> {
    // A running agent/node task must not carry on in the old stage: it has to be stopped first (same rule
    // as delete)
    pipeline_of(&s, &id).await?;
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    if matches!(job.state, JobState::Running | JobState::Question) || s.orch.busy(&job_id) {
        return Err(ApiError::conflict(tr!("Çalışan iş taşınamaz; önce durdurun", "A running job cannot be moved; stop it first")));
    }
    let job = apply_action(&s, &id, &job_id, Action::Move(input.stage)).await?;
    s.orch.kick(&id);
    Ok(Json(job))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkExternalInput {
    integration_id: String,
    scope: String,
    item_id: String,
    key: String,
}

/// Links the job to an external record: the record is verified by reading it from the provider.
async fn link_external(
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Json(b): Json<LinkExternalInput>,
) -> ApiResult<Json<Job>> {
    let project = s.store.get(&id).await.ok_or_else(project_not_found)?;
    s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    let provider = project
        .integrations
        .iter()
        .find(|i| i.id == b.integration_id)
        .map(|i| i.provider)
        .ok_or_else(|| ApiError::not_found(tr!("Entegrasyon bulunamadı", "Integration not found")))?;
    let (i, conn) = crate::integrations::conn_for(&s.secrets, &project, &b.integration_id).await.map_err(|e| e.into_api(provider))?;
    let item = conn.issue(b.scope.trim(), b.item_id.trim(), b.key.trim()).await.map_err(|e| e.into_api(provider))?;
    let ext = ExternalRef {
        integration_id: i.id.clone(),
        provider: i.provider,
        scope: b.scope.trim().to_string(),
        item_id: item.id.clone(),
        key: item.key.clone(),
        title: item.title.clone(),
        url: item.url.clone(),
    };
    let (key, title) = (item.key, item.title);
    let (job, _) = s
        .jobs
        .update(&id, &job_id, |j| {
            j.external = Some(ext);
            j.imported = true;
            j.push_event(tr!("Dış kayda bağlandı: {key} {title}", "Linked to external item: {key} {title}"), EventTone::Info);
        })
        .await?
        .ok_or_else(job_not_found)?;
    Ok(Json(job))
}

async fn unlink_external(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Job>> {
    pipeline_of(&s, &id).await?;
    let (job, _) = s
        .jobs
        .update(&id, &job_id, |j| {
            if j.external.take().is_some() {
                j.imported = true;
                j.push_event(tr!("Dış kayıt bağlantısı kaldırıldı", "External item unlinked"), EventTone::Info);
            }
        })
        .await?
        .ok_or_else(job_not_found)?;
    Ok(Json(job))
}

async fn unblock(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Job>> {
    let job = apply_action(&s, &id, &job_id, Action::Unblock).await?;
    s.orch.kick(&id);
    Ok(Json(job))
}

/// Starts the fix round after a failed test (the job goes back to development).
async fn rework(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Job>> {
    let job = apply_action(&s, &id, &job_id, Action::Rework).await?;
    s.orch.kick(&id);
    Ok(Json(job))
}

/// Queues a waiting job right away; a Backlog card moves to its first stage; a stopped/failed job is first set back to waiting.
async fn start(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Job>> {
    pipeline_of(&s, &id).await?;
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    let job = match job.state {
        _ if job.stage == Stage::Backlog => apply_action(&s, &id, &job_id, Action::LeaveBacklog).await?,
        JobState::Blocked | JobState::Failed => apply_action(&s, &id, &job_id, Action::Unblock).await?,
        JobState::Waiting => job,
        // Test again after a report with untested items
        JobState::Approval if crate::jobs::gate::only_untested(&job).is_some() => apply_action(&s, &id, &job_id, Action::Retest).await?,
        _ => return Err(ApiError::conflict(tr!("İş bekleyen veya durmuş değil", "The job is neither waiting nor blocked"))),
    };
    s.orch.kick(&id);
    Ok(Json(job))
}

/// Kills the running agent and stops the job.
async fn stop(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Job>> {
    pipeline_of(&s, &id).await?;
    let job = apply_action(&s, &id, &job_id, Action::Block(tr!("Kullanıcı durdurdu", "Stopped by user"))).await?;
    s.orch.stop(&job_id).await;
    Ok(Json(job))
}

#[derive(Deserialize)]
struct TranscriptQuery {
    limit: Option<usize>,
}

async fn transcript(
    State(s): State<AppState>,
    UrlPath((id, job_id)): UrlPath<(String, String)>,
    Query(q): Query<TranscriptQuery>,
) -> ApiResult<Json<Vec<crate::agent::transcript::TranscriptItem>>> {
    pipeline_of(&s, &id).await?;
    s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    Ok(Json(s.transcripts.read(&job_id, q.limit.unwrap_or(200)).await))
}

/// For manual testing and use before the orchestrator: issues an agent token scoped to the job.
async fn issue_token(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<serde_json::Value>> {
    pipeline_of(&s, &id).await?;
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    if job.stage == Stage::Backlog {
        return Err(ApiError::conflict(tr!("İş Backlog'da; önce başlatın", "The job is in the Backlog; start it first")));
    }
    let token = s
        .tokens
        .issue(crate::agent_api::TokenScope::for_job(&id, &job, job.slot.clone()))
        .await;
    Ok(Json(serde_json::json!({ "token": token })))
}

#[derive(Deserialize)]
struct ResolveQuery {
    path: String,
}

fn under(path: &[std::path::PathBuf], base: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    path.iter().find_map(|p| base.iter().find_map(|b| p.strip_prefix(b).ok().map(|r| r.to_path_buf())))
}

/// Finds which project (and which slot, if any) the given path belongs to.
async fn resolve_project(State(s): State<AppState>, Query(q): Query<ResolveQuery>) -> ApiResult<Json<serde_json::Value>> {
    let raw = std::path::PathBuf::from(q.path.trim());
    let given = vec![crate::api::normalize(&q.path), raw];
    // The longest project path wins (nested projects)
    let mut best: Option<(usize, String, Option<String>)> = None;
    for p in s.store.list().await {
        let root = p.slots.root(&p);
        let slot = under(&given, &[crate::api::normalize(&root.to_string_lossy()), root]).and_then(|rel| {
            let first = rel.components().next()?.as_os_str().to_string_lossy().into_owned();
            p.slots.slots.iter().any(|d| d.id == first).then_some(first)
        });
        let pp = std::path::PathBuf::from(&p.path);
        let in_project = under(&given, &[crate::api::normalize(&p.path), pp]).is_some();
        if !in_project && slot.is_none() {
            continue;
        }
        let len = p.path.len();
        if best.as_ref().is_none_or(|(l, _, _)| len > *l) {
            best = Some((len, p.id.clone(), slot));
        }
    }
    match best {
        Some((_, project_id, slot)) => Ok(Json(serde_json::json!({ "projectId": project_id, "slot": slot }))),
        None => Err(project_not_found()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    pub(crate) async fn test_app() -> (Router, AppState, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        let store = crate::store::Store::load(d.path()).await.unwrap();
        let state = AppState {
            store,
            settings: crate::i18n::SettingsStore::load(d.path()).await.unwrap(),
            secrets: crate::integrations::secrets::Secrets::load(d.path()).await.unwrap(),
            analysis: crate::analysis::AnalysisConfig::from_env(),
            models: crate::models::Models::load(d.path(), "/nonexistent/claude"),
            resources: crate::resources::Monitor::new(),
            jobs: crate::jobs::JobStore::load(d.path()).await.unwrap(),
            tokens: Default::default(),
            leases: crate::slots::lease::Leases::load(d.path()).await.unwrap(),
            transcripts: crate::agent::transcript::Transcripts::new(d.path()),
            orch: crate::orchestrator::Orchestrator::new("http://127.0.0.1:0"),
            procs: Default::default(),
            memory: crate::memory::testutil::mem(d.path()),
            guard: crate::guardrails::GuardConfig { claude_bin: "/nonexistent/claude".into(), ..crate::guardrails::GuardConfig::from_env() },
            data_dir: d.path().to_path_buf(),
            update: crate::update::Updater::new(None),
            usage: crate::usage::UsageStore::load(d.path()),
        };
        let project = crate::model::Project {
            id: "p1".into(),
            name: "Test".into(),
            path: d.path().to_string_lossy().into_owned(),
            created_at: chrono::Utc::now(),
            git: crate::model::ProjectGit { linked: false, source: None, repos: vec![], scanned_at: None },
            analysis: Default::default(),
            runs: vec![],
            integrations: vec![],
            slots: Default::default(),
            agents: crate::workspace::default_agents(),
            slots_customized: false,
            repo_links: vec![],
            pipeline: Default::default(),
            models_migrated: false,
        };
        state.store.insert(project).await.unwrap();
        (crate::api::router(state.clone()), state, d)
    }

    #[tokio::test]
    async fn delete_job_dequeues() {
        let (app, state, _d) = test_app().await;
        let job = state.jobs.create("p1", "SF", |_| {}).await.unwrap();
        let id = job.id.clone();
        state.memory.with("p1", move |c| crate::memory::store::enqueue(c, &id, "SF-1", crate::memory::store::QueueSource::Done, chrono::Utc::now(), chrono::Utc::now())).await.unwrap();
        let (st, _) = call(&app, "DELETE", &format!("/api/projects/p1/jobs/{}", job.id), None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let id = job.id.clone();
        assert!(state.memory.with("p1", move |c| crate::memory::store::queue_get(c, &id)).await.unwrap().is_none());
    }

    pub(crate) async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        // Like a UI request: the browser sends `Origin` on state changing requests
        let mut req = Request::builder().method(method).uri(uri).header(header::ORIGIN, crate::human::tests::UI_ORIGIN);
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

    fn new_job(title: &str) -> Value {
        json!({ "title": title, "requirement": { "text": "x", "criteria": [], "repos": [] } })
    }

    /// SF-1 with planning done: tasks 1, 2(dep 1), 3, 4(dep 3) → two groups, split proposal pending.
    async fn split_ready(s: &AppState) -> String {
        let t = |k: &str, deps: &[&str]| Task {
            id: format!("id-{k}"),
            key: k.into(),
            title: format!("T {k}"),
            plan: format!("plan {k}"),
            state: TaskState::Todo,
            depends_on: deps.iter().map(|d| d.to_string()).collect(),
            commit: None,
            note: None,
            fix: false,
            summary: None,
            tainted: false,
        };
        let job = s
            .jobs
            .create("p1", "SF", |j| {
                j.title = "Big job".into();
                j.kind = JobKind::Bug;
                j.priority = Priority::High;
                j.requirement.text = "request".into();
                j.spec = Some("spec".into());
                j.stage = Stage::Planning;
                j.state = JobState::Running;
                j.cost_usd = Some(1.5);
                j.tasks = vec![t("SF-1-1", &[]), t("SF-1-2", &["SF-1-1"]), t("SF-1-3", &[]), t("SF-1-4", &["SF-1-3"])];
            })
            .await
            .unwrap();
        apply_action(s, "p1", &job.id, Action::StageDone).await.unwrap();
        job.id
    }

    fn keys(v: &Value) -> Vec<String> {
        v["tasks"].as_array().unwrap().iter().map(|t| t["key"].as_str().unwrap().to_string()).collect()
    }

    #[tokio::test]
    async fn split_creates_jobs_in_development_queue() {
        let (app, s, _d) = test_app().await;
        let id = split_ready(&s).await;
        let (st, v) = call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/split"), Some(json!({ "split": true }))).await;
        assert_eq!(st, StatusCode::OK);
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 2);
        let (src, new) = (&list[0], &list[1]);
        assert_eq!((src["key"].as_str(), src["stage"].as_str(), src["state"].as_str()), (Some("SF-1"), Some("development"), Some("waiting")));
        assert_eq!(keys(src), ["SF-1-1", "SF-1-2"]);
        assert_eq!(src["splitInto"], json!(["SF-2"]));
        assert!(src["splitProposal"].is_null());
        assert_eq!((new["key"].as_str(), new["stage"].as_str(), new["state"].as_str()), (Some("SF-2"), Some("development"), Some("waiting")));
        assert_eq!(keys(new), ["SF-2-1", "SF-2-2"]);
        assert_eq!(new["tasks"][1]["dependsOn"], json!(["SF-2-1"]));
        assert_eq!(new["tasks"][0]["plan"], "plan SF-1-3");
        assert!(new["tasks"].as_array().unwrap().iter().all(|t| t["state"] == "todo"));
        assert_eq!(new["splitFrom"], "SF-1");
        for k in ["spec", "requirement", "kind", "priority"] {
            assert_eq!(new[k], src[k], "{k}");
        }
        assert_eq!(new["sessions"], json!([]));
        assert!(new["costUsd"].is_null());
        assert_eq!(src["costUsd"], 1.5);
        // saved
        assert_eq!(s.jobs.list("p1").await.len(), 2);
    }

    #[tokio::test]
    async fn split_write_failure_loses_no_task() {
        let (app, s, d) = test_app().await;
        let id = split_ready(&s).await;
        // The record file cannot be written: there is a folder where the temporary file goes
        std::fs::create_dir(d.path().join("jobs").join("p1.json.tmp")).unwrap();
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/split"), Some(json!({ "split": true }))).await;
        assert!(!st.is_success());
        let mut plans: Vec<String> = s.jobs.list("p1").await.iter().flat_map(|j| j.tasks.iter().map(|t| t.plan.clone())).collect();
        plans.sort();
        plans.dedup();
        assert_eq!(plans, ["plan SF-1-1", "plan SF-1-2", "plan SF-1-3", "plan SF-1-4"]);
    }

    #[tokio::test]
    async fn split_false_continues_as_one_job() {
        let (app, s, _d) = test_app().await;
        let id = split_ready(&s).await;
        let (st, v) = call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/split"), Some(json!({ "split": false }))).await;
        assert_eq!(st, StatusCode::OK);
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["stage"], "development");
        assert_eq!(keys(&list[0]).len(), 4);
        assert!(list[0]["splitProposal"].is_null());
        assert_eq!(s.jobs.list("p1").await.len(), 1);
    }

    #[tokio::test]
    async fn split_without_proposal_is_409() {
        let (app, s, _d) = test_app().await;
        let id = split_ready(&s).await;
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/split"), Some(json!({ "split": true }))).await;
        assert_eq!(st, StatusCode::OK);
        // second time: the proposal is gone
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/split"), Some(json!({ "split": true }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(s.jobs.list("p1").await.len(), 2);
    }

    #[tokio::test]
    async fn create_and_list_jobs() {
        let (app, _s, _d) = test_app().await;
        let (st, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("Trial"))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(job["key"], "SF-1");
        assert_eq!(job["stage"], "analysis");
        assert_eq!(job["state"], "waiting");
        let (st, list) = call(&app, "GET", "/api/projects/p1/jobs", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(list.as_array().unwrap().len(), 1);
        let (st, one) = call(&app, "GET", &format!("/api/projects/p1/jobs/{}", job["id"].as_str().unwrap()), None).await;
        assert_eq!((st, one["title"].as_str()), (StatusCode::OK, Some("Trial")));
    }

    #[tokio::test]
    async fn unknown_project_is_404() {
        let (app, _s, _d) = test_app().await;
        let (st, _) = call(&app, "GET", "/api/projects/missing/jobs", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _) = call(&app, "POST", "/api/projects/missing/jobs", Some(new_job("x"))).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _) = call(&app, "GET", "/api/projects/p1/jobs/missing", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn oversized_input_is_422() {
        let (app, _s, _d) = test_app().await;
        let (st, _) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job(&"a".repeat(201)))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, _) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("  "))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let big = json!({ "title": "t", "requirement": { "text": "x".repeat(20_001), "criteria": [], "repos": [] } });
        let (st, _) = call(&app, "POST", "/api/projects/p1/jobs", Some(big)).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, _) = call(&app, "GET", "/api/projects/p1/jobs", None).await;
        assert_eq!(st, StatusCode::OK);
    }

    async fn failed_test_job(s: &AppState, with_check: bool) -> String {
        let job = s.jobs.create("p1", "SF", |j| j.title = "t".into()).await.unwrap();
        s.jobs
            .update("p1", &job.id, |j| {
                j.stage = Stage::Test;
                j.state = JobState::Blocked;
                j.tasks = vec![Task { id: "a".into(), key: "SF-1-1".into(), title: "a".into(), plan: String::new(), state: TaskState::Done, depends_on: vec![], commit: None, note: None, summary: None, fix: false, tainted: false }];
                if with_check {
                    crate::jobs::gate::record(j, crate::jobs::gate::GateInput { passed: false, report: "r".into(), failures: vec!["x".into()], untested: vec![], feedback: vec![] });
                }
            })
            .await
            .unwrap();
        job.id
    }

    #[tokio::test]
    async fn rework_route_returns_to_development() {
        let (app, s, _d) = test_app().await;
        let id = failed_test_job(&s, true).await;
        let (st, v) = call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/rework"), None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["stage"], "development");
        assert_eq!(v["tasks"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn rework_without_failed_check_is_409() {
        let (app, s, _d) = test_app().await;
        let id = failed_test_job(&s, false).await;
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{id}/rework"), None).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn approve_when_not_in_approval_is_409() {
        let (app, _s, _d) = test_app().await;
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("a"))).await;
        let uri = format!("/api/projects/p1/jobs/{}/approve", job["id"].as_str().unwrap());
        let (st, _) = call(&app, "POST", &uri, None).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn answer_flow() {
        let (app, s, _d) = test_app().await;
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("a"))).await;
        let jid = job["id"].as_str().unwrap().to_string();
        s.jobs
            .update("p1", &jid, |j| {
                j.state = JobState::Question;
                j.questions.push(Question {
                    id: "q1".into(),
                    topic: "t".into(),
                    question: "?".into(),
                    why: String::new(),
                    options: vec![],
                    multi: false, auto: false,
                    answer: None,
                    stage: None,
                });
            })
            .await
            .unwrap();
        let uri = format!("/api/projects/p1/jobs/{jid}/answer");
        let (st, _) = call(&app, "POST", &uri, Some(json!({ "answers": [{ "id": "nope", "answer": ["a"] }] }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, out) = call(&app, "POST", &uri, Some(json!({ "answers": [{ "id": "q1", "answer": ["a"] }] }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(out["state"], "running");
        assert_eq!(out["questions"][0]["answer"][0], "a");
    }

    #[tokio::test]
    async fn deleting_job_cannot_start_or_get_a_slot() {
        let (app, s, d) = test_app().await;
        let git = crate::slots::testutil::git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| {
            j.title = "x".into();
            j.stage = Stage::Development;
            j.state = JobState::Waiting;
        }).await.unwrap();
        // while deleting: rule action (start) and slot assignment are refused
        s.jobs.update("p1", &job.id, |j| j.deleting = true).await.unwrap();
        assert!(apply_action(&s, "p1", &job.id, Action::Start).await.is_err(), "no Start while deleting");
        assert!(crate::slots::routes::assign(&s, "p1", &job.id, None).await.is_err(), "no slot while deleting");
        assert!(s.leases.for_job("p1", &job.id).await.is_none());
        // running job: 409 and no mark is left behind
        s.jobs.update("p1", &job.id, |j| {
            j.deleting = false;
            j.state = JobState::Running;
        }).await.unwrap();
        let (st, _) = call(&app, "DELETE", &format!("/api/projects/p1/jobs/{}", job.id), None).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert!(!s.jobs.get("p1", &job.id).await.unwrap().deleting);
        // check again at the end of delete: 409 if the job has a lease after the release (the job became active
        // again)
        s.jobs.update("p1", &job.id, |j| j.state = JobState::Waiting).await.unwrap();
        s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap(); // j.slot empty: the release step is skipped
        let (st, _) = call(&app, "DELETE", &format!("/api/projects/p1/jobs/{}", job.id), None).await;
        assert_eq!(st, StatusCode::CONFLICT, "an active lease after release blocks the delete");
        let j = s.jobs.get("p1", &job.id).await.unwrap();
        assert!(!j.deleting, "flag cleared on conflict");
    }

    #[tokio::test]
    async fn patch_and_delete_rules() {
        let (app, s, _d) = test_app().await;
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("a"))).await;
        let jid = job["id"].as_str().unwrap().to_string();
        let uri = format!("/api/projects/p1/jobs/{jid}");
        let (st, out) = call(&app, "PATCH", &uri, Some(json!({ "title": " new ", "priority": "high" }))).await;
        assert_eq!((st, out["title"].as_str(), out["priority"].as_str()), (StatusCode::OK, Some("new"), Some("high")));
        s.jobs.update("p1", &jid, |j| j.stage = Stage::Planning).await.unwrap();
        let (st, _) = call(&app, "PATCH", &uri, Some(json!({ "requirement": { "text": "y" } }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        s.jobs.update("p1", &jid, |j| j.state = JobState::Running).await.unwrap();
        let (st, _) = call(&app, "DELETE", &uri, None).await;
        assert_eq!(st, StatusCode::CONFLICT);
        s.jobs.update("p1", &jid, |j| j.state = JobState::Blocked).await.unwrap();
        let art = crate::agent::browser::artifacts_dir(&s.data_dir, "p1", &jid);
        std::fs::create_dir_all(&art).unwrap();
        let (st, _) = call(&app, "DELETE", &uri, None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        assert!(!art.exists(), "test artifacts are deleted with the job");
        let (st, _) = call(&app, "GET", &uri, None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn pipeline_update_validates() {
        let (app, _s, _d) = test_app().await;
        let bad = json!({ "pipeline": { "questionWaitMinutes": 241 } });
        let (st, _) = call(&app, "PATCH", "/api/projects/p1", Some(bad)).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        // 0: waiting with no time limit is accepted
        let forever = json!({ "pipeline": { "questionWaitMinutes": 0 } });
        let (st, p) = call(&app, "PATCH", "/api/projects/p1", Some(forever)).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(p["pipeline"]["questionWaitMinutes"], 0);
        let good = json!({ "pipeline": { "analysisToPlanning": "auto", "keyPrefix": "ab" } });
        let (st, p) = call(&app, "PATCH", "/api/projects/p1", Some(good)).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(p["pipeline"]["keyPrefix"], "AB");
        assert_eq!(p["pipeline"]["analysisToPlanning"], "auto");
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("a"))).await;
        assert_eq!(job["key"], "AB-1");
    }

    /// Adds a `provider` integration (address `url`) and its token to the project; returns its id.
    pub(crate) async fn add_integration(s: &AppState, provider: crate::integrations::Provider, url: &str, account: Option<&str>) -> String {
        let iid = uuid::Uuid::new_v4().to_string();
        let i = crate::integrations::Integration {
            id: iid.clone(),
            provider,
            name: "x".into(),
            url: url.trim_end_matches('/').to_string(),
            account: account.map(str::to_string),
            scopes: vec![],
            token_hint: None,
            insecure: false,
            status: Default::default(),
            created_at: chrono::Utc::now(),
        };
        s.store.update("p1", |p| p.integrations.push(i)).await.unwrap();
        s.secrets.set(&iid, "tok-secret-123").await.unwrap();
        iid
    }

    async fn gh_fake() -> crate::integrations::testserver::Fake {
        use axum::routing::get;
        crate::integrations::testserver::serve(
            Router::new()
                .route("/api/v3/repos/o/r/issues/12", get(|| async { Json(json!({"id": 99, "number": 12, "title": "Login broken", "state": "open", "html_url": "http://x/12"})) }))
                .route("/api/v3/repos/o/r/issues/13", get(|| async { Json(json!({"id": 98, "number": 13, "title": "PR", "state": "open", "pull_request": {}})) })),
        )
        .await
    }

    #[tokio::test]
    async fn link_external_issue() {
        let (app, s, _d) = test_app().await;
        let f = gh_fake().await;
        let iid = add_integration(&s, crate::integrations::Provider::Github, f.url.as_str(), None).await;
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("a"))).await;
        let jid = job["id"].as_str().unwrap();
        let (st, j) = call(&app, "PUT", &format!("/api/projects/p1/jobs/{jid}/external"), Some(json!({"integrationId": iid, "scope": "o/r", "itemId": "99", "key": "#12"}))).await;
        assert_eq!(st, 200, "{j}");
        assert_eq!(j["external"]["key"], "#12");
        assert_eq!(j["external"]["title"], "Login broken");
        assert!(!j.to_string().contains("tok-secret-123"));
        assert!(f.hits()[0].authorized);
    }

    #[tokio::test]
    async fn link_pr_or_bitbucket_is_422() {
        let (app, s, _d) = test_app().await;
        let f = gh_fake().await;
        let iid = add_integration(&s, crate::integrations::Provider::Github, f.url.as_str(), None).await;
        let bb = add_integration(&s, crate::integrations::Provider::Bitbucket, "https://bitbucket.org", None).await;
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("a"))).await;
        let jid = job["id"].as_str().unwrap();
        let (st, _) = call(&app, "PUT", &format!("/api/projects/p1/jobs/{jid}/external"), Some(json!({"integrationId": iid, "scope": "o/r", "itemId": "98", "key": "#13"}))).await;
        assert_eq!(st, 422);
        let (st, _) = call(&app, "PUT", &format!("/api/projects/p1/jobs/{jid}/external"), Some(json!({"integrationId": bb, "scope": "w/r", "itemId": "1", "key": "#1"}))).await;
        assert_eq!(st, 422);
        assert!(s.jobs.get("p1", jid).await.unwrap().external.is_none());
    }

    #[tokio::test]
    async fn unlink_external() {
        let (app, s, _d) = test_app().await;
        let f = gh_fake().await;
        let iid = add_integration(&s, crate::integrations::Provider::Github, f.url.as_str(), None).await;
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(new_job("a"))).await;
        let jid = job["id"].as_str().unwrap();
        call(&app, "PUT", &format!("/api/projects/p1/jobs/{jid}/external"), Some(json!({"integrationId": iid, "scope": "o/r", "itemId": "99", "key": "#12"}))).await;
        let (st, j) = call(&app, "DELETE", &format!("/api/projects/p1/jobs/{jid}/external"), None).await;
        assert_eq!(st, 200);
        assert!(j["external"].is_null());
    }

    #[tokio::test]
    async fn backlog_card_from_note_to_start() {
        let (app, s, _d) = test_app().await;
        let uri = "/api/projects/p1/jobs";
        let (st, j) = call(&app, "POST", uri, Some(json!({ "title": "Idea", "backlog": true }))).await;
        assert_eq!((st, j["stage"].as_str(), j["state"].as_str()), (StatusCode::OK, Some("backlog"), Some("waiting")));
        assert_eq!((&j["runAnalysis"], &j["runPlanning"]), (&json!(true), &json!(true)));
        let id = j["id"].as_str().unwrap().to_string();
        let one = format!("{uri}/{id}");
        // a clear error, and the card stays
        let (st, v) = call(&app, "POST", &format!("{one}/start"), None).await;
        assert_eq!((st, v["message"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("Write the requirement before starting the job")));
        for (path, body) in [("stop", None), ("token", None), ("unblock", None), ("approve", None)] {
            let (st, _) = call(&app, "POST", &format!("{one}/{path}"), body).await;
            assert_eq!(st, StatusCode::CONFLICT, "{path}");
        }
        let edit = json!({
            "title": "CSV export", "kind": "bug", "priority": "high", "labels": [" ui ", "UI", "", "big  job"],
            "requirement": { "text": "Export orders", "criteria": ["UTF-8"] }, "runAnalysis": false, "runPlanning": false
        });
        let (st, j) = call(&app, "PATCH", &one, Some(edit)).await;
        assert_eq!((st, j["stage"].as_str()), (StatusCode::OK, Some("backlog")));
        assert_eq!((&j["labels"], j["kind"].as_str(), j["priority"].as_str()), (&json!(["ui", "big job"]), Some("bug"), Some("high")));
        let (st, j) = call(&app, "POST", &format!("{one}/start"), None).await;
        assert_eq!((st, j["stage"].as_str(), j["tasks"].as_array().unwrap().len()), (StatusCode::OK, Some("development"), 1));
        // nothing ran yet: it can go back, but not once it has a slot
        let to_backlog = json!({ "stage": "backlog" });
        let (st, j) = call(&app, "POST", &format!("{one}/move"), Some(to_backlog.clone())).await;
        assert_eq!((st, j["stage"].as_str()), (StatusCode::OK, Some("backlog")));
        call(&app, "POST", &format!("{one}/start"), None).await;
        s.jobs.update("p1", &id, |j| j.slot = Some("a".into())).await.unwrap();
        let (st, _) = call(&app, "POST", &format!("{one}/move"), Some(to_backlog)).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn create_uses_the_project_defaults_and_starts_now() {
        let (app, s, _d) = test_app().await;
        let uri = "/api/projects/p1/jobs";
        s.store.update("p1", |p| p.pipeline.run_analysis = false).await.unwrap();
        let (_, j) = call(&app, "POST", uri, Some(new_job("a"))).await;
        assert_eq!((j["stage"].as_str(), j["spec"].as_str()), (Some("planning"), Some("x")));
        let mut b = new_job("b");
        b["runAnalysis"] = json!(true);
        let (_, j) = call(&app, "POST", uri, Some(b)).await;
        assert_eq!((j["stage"].as_str(), &j["spec"]), (Some("analysis"), &Value::Null));
        let mut b = new_job("c");
        b["runPlanning"] = json!(false);
        let (_, j) = call(&app, "POST", uri, Some(b)).await;
        assert_eq!((j["stage"].as_str(), j["tasks"][0]["key"].as_str(), j["tasks"][0]["plan"].as_str()), (Some("development"), Some("SF-3-1"), Some("x")));
        // without an analysis the request is the spec: it cannot be empty
        let (st, _) = call(&app, "POST", uri, Some(json!({ "title": "d" }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(s.jobs.list("p1").await.len(), 3);
    }

    #[tokio::test]
    async fn labels_are_limited() {
        let (app, _s, _d) = test_app().await;
        let many: Vec<String> = (0..=MAX_LABELS).map(|i| format!("l{i}")).collect();
        for extra in [json!({ "labels": many }), json!({ "labels": ["x".repeat(MAX_LABEL_CHARS + 1)] })] {
            let mut b = new_job("a");
            b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let (st, _) = call(&app, "POST", "/api/projects/p1/jobs", Some(b)).await;
            assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        }
    }

    #[tokio::test]
    async fn only_their_own_endpoint_carries_the_users_notes() {
        const NOTES: &str = "private remark";
        let (app, s, d) = test_app().await;
        let job = s.jobs.create("p1", "SF", |j| j.stage = Stage::Backlog).await.unwrap();
        let one = format!("/api/projects/p1/jobs/{}", job.id);
        let uri = format!("{one}/user-notes");
        let events = app.clone().oneshot(Request::builder().uri("/api/events").body(Body::empty()).unwrap()).await.unwrap();
        let (st, _) = call(&app, "PUT", &uri, Some(json!({ "text": NOTES }))).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        assert_eq!(call(&app, "GET", &uri, None).await, (StatusCode::OK, json!({ "text": NOTES })));

        // every other answer with the job, and an edit of other fields keeps the notes
        let edit = Some(json!({ "title": "renamed", "labels": ["ui"], "requirement": { "text": "Export orders" } }));
        let answers = [
            call(&app, "PATCH", &one, edit).await,
            call(&app, "GET", &one, None).await,
            call(&app, "GET", "/api/projects/p1/jobs", None).await,
            call(&app, "POST", &format!("{one}/start"), None).await,
            call(&app, "POST", &format!("{one}/move"), Some(json!({ "stage": "backlog" }))).await,
        ];
        for (st, v) in answers {
            assert!(st.is_success(), "{v}");
            assert!(v.to_string().contains("renamed") && !v.to_string().contains(NOTES), "{v}");
        }
        let mut body = events.into_body();
        let mut seen = String::new();
        while !seen.contains("renamed") {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame()).await.expect("a job event").unwrap().unwrap();
            seen.push_str(&String::from_utf8_lossy(frame.data_ref().unwrap()));
        }
        assert!(seen.contains("event: job") && !seen.contains(NOTES), "{seen}");

        // the client of the `sf` binary, without a token (`sf jobs`) and with one
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let server = tokio::spawn(axum::serve(l, app.clone()).into_future());
        let token = s.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, None)).await;
        let path = uri.clone();
        tokio::task::spawn_blocking(move || {
            use crate::human::sf_client::{CliError, Client};
            for token in [None, Some(token)] {
                let c = Client::new(&base, token);
                let jobs = c.get("/api/projects/p1/jobs").unwrap().to_string();
                assert!(jobs.contains("renamed") && !jobs.contains(NOTES), "{jobs}");
                assert!(matches!(c.get(&path), Err(CliError::Api { status: 403, .. })));
                assert!(matches!(c.put(&path, &json!({ "text": "" })), Err(CliError::Api { status: 403, .. })));
            }
        })
        .await
        .unwrap();
        server.abort();

        // an agent token is refused even with the UI's origin
        for method in ["GET", "PUT"] {
            let req = Request::builder().method(method).uri(&uri).header(header::ORIGIN, crate::human::tests::UI_ORIGIN).header(header::AUTHORIZATION, "Bearer t");
            let req = req.header(header::CONTENT_TYPE, "application/json").body(Body::from(r#"{"text":""}"#)).unwrap();
            assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN, "{method}");
        }
        let (st, _) = call(&app, "PUT", &uri, Some(json!({ "text": "x".repeat(MAX_REQUIREMENT + 1) }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        // after a restart
        let again = crate::jobs::JobStore::load(d.path()).await.unwrap();
        assert_eq!(again.get("p1", &job.id).await.unwrap().user_notes, NOTES);
    }

    #[tokio::test]
    async fn backlog_job_gets_no_slot() {
        let (_app, s, d) = test_app().await;
        let git = crate::slots::testutil::git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.stage = Stage::Backlog).await.unwrap();
        assert!(crate::slots::routes::assign(&s, "p1", &job.id, None).await.is_err());
        assert!(s.leases.for_job("p1", &job.id).await.is_none());
    }
}

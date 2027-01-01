//! Project memory endpoints of the panel: `/api/projects/{id}/memory/...` and the job's memory tab.
//! State changing endpoints go through the local origin (Origin) layer applied to the whole router.

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::hygiene::{self, ProposalAction};
use super::search::{self, Scored};
use super::store::{self, NewNote, Note, NoteFile, NoteKind, NotePatch, NoteStatus, Origin, QueueItem, QueueSource, QueueState, Term};
use super::wiki;
use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::jobs::model::Stage;
use crate::jobs::routes::{job_not_found, project_not_found};
use crate::model::Project;

const MAX_LIST: usize = 500;
const MAX_WITHDRAWN: usize = 200;
const MAX_SEARCH: usize = 40;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/memory/search", get(search_notes))
        .route("/api/projects/{id}/memory/notes", get(list).post(create))
        .route("/api/projects/{id}/memory/notes/{nid}", patch(update).delete(remove))
        .route("/api/projects/{id}/memory/notes/{nid}/restore", post(restore))
        .route("/api/projects/{id}/memory/queue", get(queue))
        .route("/api/projects/{id}/memory/queue/{jobId}/retry", post(retry))
        .route("/api/projects/{id}/memory/backfill", post(backfill))
        .route("/api/projects/{id}/memory/glossary", get(glossary).post(add_term))
        .route("/api/projects/{id}/memory/glossary/{tid}", patch(edit_term).delete(remove_term))
        .route("/api/projects/{id}/memory/proposals", get(proposals))
        .route("/api/projects/{id}/memory/proposals/{nid}", post(decide))
        .route("/api/projects/{id}/memory/rules/{nid}/undo", post(undo_rule))
        .route("/api/projects/{id}/memory/health", get(health))
        .route("/api/projects/{id}/memory/wiki", get(wiki_pages))
        .route("/api/projects/{id}/memory/wiki/{pid}", axum::routing::delete(delete_page))
        .route("/api/projects/{id}/memory/wiki/{pid}/undo", post(undo_page))
        .route("/api/projects/{id}/jobs/{jobId}/memory", get(job_memory))
        .route("/api/projects/{id}/jobs/{jobId}/memory/redistill", post(redistill))
}

async fn project(s: &AppState, id: &str) -> ApiResult<Project> {
    s.store.get(id).await.ok_or_else(project_not_found)
}

/// Database operation; the closure can return domain errors as `ApiError`
async fn db<T: Send + 'static>(s: &AppState, id: &str, f: impl FnOnce(&mut Connection) -> anyhow::Result<ApiResult<T>> + Send + 'static) -> ApiResult<T> {
    s.memory.with(id, f).await?
}

fn note_not_found() -> ApiError {
    ApiError::not_found(tr!("Not bulunamadı", "Note not found"))
}

fn csv<T>(s: &Option<String>, parse: impl Fn(&str) -> Option<T>) -> ApiResult<Vec<T>> {
    let Some(s) = s.as_deref() else { return Ok(vec![]) };
    s.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| parse(v).ok_or_else(|| ApiError::invalid(tr!("Geçersiz değer: {v}", "Invalid value: {v}"))))
        .collect()
}

// ---------- search ----------

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
    files: Option<String>,
    kinds: Option<String>,
    status: Option<String>,
}

/// Panel search: raw ranking (no reranking, narrowing or Haiku), no usage record is written
async fn search_notes(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Query(q): Query<SearchQuery>) -> ApiResult<Json<Vec<Scored>>> {
    let p = project(&s, &id).await?;
    let kinds = csv(&q.kinds, NoteKind::parse)?;
    let mut statuses = csv(&q.status, NoteStatus::parse)?;
    if statuses.is_empty() {
        statuses = vec![NoteStatus::Active, NoteStatus::Suspect];
    }
    let files: Vec<NoteFile> = q.files.as_deref().unwrap_or("").split(',').map(str::trim).filter(|f| !f.is_empty()).take(50).map(|f| search::split_path(&p, f)).collect();
    let text = q.q.unwrap_or_default().trim().chars().take(500).collect::<String>();
    let vector = s.memory.query_vector(&id, &text).await;
    db(&s, &id, move |c| {
        if text.is_empty() && files.is_empty() {
            let notes = store::list_notes(c, &statuses, &kinds, MAX_SEARCH)?;
            return Ok(Ok(notes.into_iter().map(|note| Scored { warning: (note.status == NoteStatus::Suspect).then(|| search::SUSPECT_WARNING.to_string()), note, score: 0.0, lexical: 0.0, parts: vec![], from_archive: false }).collect()));
        }
        let glossary = store::list_terms(c)?;
        let query = search::Query { text, files, kinds, exclude_job: None, statuses, vector };
        let mut ranked = search::rank(c, &query, &glossary, Utc::now())?;
        ranked.truncate(MAX_SEARCH);
        Ok(Ok(ranked))
    })
    .await
    .map(Json)
}

// ---------- wiki ----------

#[derive(Serialize)]
struct PageView {
    #[serde(flatten)]
    page: wiki::Page,
    /// Its files changed too much (or are gone) in the project folder: not given to agents
    stale: bool,
}

async fn wiki_view(s: &AppState, p: &Project) -> ApiResult<Json<Vec<PageView>>> {
    let pages = db(s, &p.id, |c| Ok(Ok(wiki::list(c)?))).await?;
    let old = wiki::stale(&wiki::Dirs::new(p, None), &pages).await;
    Ok(Json(pages.into_iter().map(|page| PageView { stale: old.contains(&page.id), page }).collect()))
}

async fn wiki_pages(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<PageView>>> {
    let p = project(&s, &id).await?;
    wiki_view(&s, &p).await
}

fn page_not_found() -> ApiError {
    ApiError::not_found(tr!("Sayfa bulunamadı", "Page not found"))
}

async fn delete_page(State(s): State<AppState>, UrlPath((id, pid)): UrlPath<(String, i64)>) -> ApiResult<StatusCode> {
    project(&s, &id).await?;
    db(&s, &id, move |c| Ok(wiki::delete(c, pid)?.then_some(StatusCode::NO_CONTENT).ok_or_else(page_not_found))).await
}

/// Takes back the last update of a page; 409 if there is no earlier text
async fn undo_page(State(s): State<AppState>, UrlPath((id, pid)): UrlPath<(String, i64)>) -> ApiResult<Json<Vec<PageView>>> {
    let p = project(&s, &id).await?;
    db(&s, &id, move |c| Ok(wiki::undo(c, pid)?.then_some(()).ok_or_else(|| ApiError::conflict(tr!("Geri alınacak güncelleme yok", "There is no update to undo"))))).await?;
    wiki_view(&s, &p).await
}

// ---------- notes ----------

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    kind: Option<String>,
    job: Option<String>,
    limit: Option<usize>,
}

async fn list(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Query(q): Query<ListQuery>) -> ApiResult<Json<Vec<Note>>> {
    project(&s, &id).await?;
    let statuses = csv(&q.status, NoteStatus::parse)?;
    let kinds = csv(&q.kind, NoteKind::parse)?;
    let limit = q.limit.unwrap_or(200).clamp(1, MAX_LIST);
    let job = q.job.filter(|j| !j.trim().is_empty());
    db(&s, &id, move |c| {
        let notes = match job {
            Some(j) => store::notes_of_job(c, &j)?
                .into_iter()
                .filter(|n| statuses.is_empty() || statuses.contains(&n.status))
                .filter(|n| kinds.is_empty() || kinds.contains(&n.kind))
                .take(limit)
                .collect(),
            None => store::list_notes(c, &statuses, &kinds, limit)?,
        };
        Ok(Ok(notes))
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewNoteInput {
    kind: NoteKind,
    text: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    files: Vec<NoteFile>,
    job_id: Option<String>,
}

async fn create(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<NewNoteInput>) -> ApiResult<(StatusCode, Json<Note>)> {
    project(&s, &id).await?;
    store::validate_note(input.kind, &input.text, &input.tags, &input.files).map_err(ApiError::invalid)?;
    let job_key = match input.job_id.as_deref().filter(|j| !j.is_empty()) {
        Some(j) => Some(s.jobs.get(&id, j).await.ok_or_else(job_not_found)?.key),
        None => None,
    };
    let n = NewNote {
        kind: input.kind,
        text: input.text,
        tags: input.tags,
        files: input.files,
        job_id: input.job_id.filter(|j| !j.is_empty()),
        job_key,
        origin: Origin::Manual,
        source_tainted: false,
    };
    let note = db(&s, &id, move |c| {
        let nid = store::insert_note(c, &n, Utc::now())?;
        Ok(store::get_note(c, nid)?.ok_or_else(note_not_found))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(note)))
}

fn is_rule(c: &Connection, nid: i64) -> anyhow::Result<bool> {
    Ok(proposal_state(c, nid)?.as_deref() == Some("accepted"))
}

async fn update(State(s): State<AppState>, UrlPath((id, nid)): UrlPath<(String, i64)>, Json(patch): Json<NotePatch>) -> ApiResult<Json<Note>> {
    let p = project(&s, &id).await?;
    db(&s, &id, move |c| {
        let Some(old) = store::get_note(c, nid)? else { return Ok(Err(note_not_found())) };
        if let Err(e) = store::validate_note(
            patch.kind.unwrap_or(old.kind),
            patch.text.as_deref().unwrap_or(&old.text),
            patch.tags.as_deref().unwrap_or(&old.tags),
            patch.files.as_deref().unwrap_or(&old.files),
        ) {
            return Ok(Err(ApiError::invalid(e)));
        }
        // The line in the rule file is the old text: the rule is undone before editing (the note becomes
        // active)
        if is_rule(c, nid)? {
            hygiene::undo_rule(c, &p, nid, Utc::now())?;
        }
        Ok(store::update_note(c, nid, &patch, Utc::now())?.ok_or_else(note_not_found))
    })
    .await
    .map(Json)
}

async fn remove(State(s): State<AppState>, UrlPath((id, nid)): UrlPath<(String, i64)>) -> ApiResult<StatusCode> {
    let p = project(&s, &id).await?;
    db(&s, &id, move |c| {
        // The accepted rule's line is also removed from the rule file (otherwise every session keeps reading
        // it)
        if is_rule(c, nid)? {
            hygiene::undo_rule(c, &p, nid, Utc::now())?;
        }
        Ok(if store::delete_note(c, nid)? { Ok(StatusCode::NO_CONTENT) } else { Err(note_not_found()) })
    })
    .await
}

async fn restore(State(s): State<AppState>, UrlPath((id, nid)): UrlPath<(String, i64)>) -> ApiResult<Json<Note>> {
    let p = project(&s, &id).await?;
    db(&s, &id, move |c| {
        let Some(n) = store::get_note(c, nid)? else { return Ok(Err(note_not_found())) };
        // If a note turned into a rule is reverted, the rule is undone too (so the line is not left doubled)
        if is_rule(c, nid)? {
            hygiene::undo_rule(c, &p, nid, Utc::now())?;
            return Ok(store::get_note(c, nid)?.ok_or_else(note_not_found));
        }
        if n.status == NoteStatus::Active {
            return Ok(Err(ApiError::conflict(tr!("Not zaten etkin", "The note is already active"))));
        }
        store::set_status(c, nid, NoteStatus::Active, None, Utc::now())?;
        Ok(store::get_note(c, nid)?.ok_or_else(note_not_found))
    })
    .await
    .map(Json)
}

// ---------- queue ----------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QueueRow {
    #[serde(flatten)]
    item: QueueItem,
    title: Option<String>,
}

#[derive(Serialize)]
struct Backfill {
    on: bool,
    remaining: usize,
}

#[derive(Serialize)]
struct QueueView {
    items: Vec<QueueRow>,
    backfill: Backfill,
    distilling: bool,
}

async fn queue_view(s: &AppState, id: &str) -> ApiResult<QueueView> {
    let (items, on) = db(s, id, |c| Ok(Ok((store::queue_list(c)?, store::backfill_get(c)?)))).await?;
    let jobs = s.jobs.list(id).await;
    let remaining = items.iter().filter(|i| i.source == QueueSource::Backfill && i.state == QueueState::Queued).count();
    let items = items
        .into_iter()
        .map(|item| {
            let title = jobs.iter().find(|j| j.id == item.job_id).map(|j| j.title.clone());
            QueueRow { item, title }
        })
        .collect();
    Ok(QueueView { items, backfill: Backfill { on, remaining }, distilling: s.memory.distilling() })
}

async fn queue(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<QueueView>> {
    project(&s, &id).await?;
    queue_view(&s, &id).await.map(Json)
}

fn queue_not_found() -> ApiError {
    ApiError::not_found(tr!("Kuyrukta böyle bir iş yok", "This job is not in the queue"))
}

async fn retry(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<QueueItem>> {
    project(&s, &id).await?;
    db(&s, &id, move |c| {
        let Some(item) = store::queue_get(c, &job_id)? else { return Ok(Err(queue_not_found())) };
        if matches!(item.state, QueueState::Running | QueueState::Queued) {
            return Ok(Err(ApiError::conflict(tr!("İş zaten kuyrukta ya da damıtılıyor", "The job is already queued or being distilled"))));
        }
        store::queue_retry(c, &job_id, Utc::now())?;
        Ok(store::queue_get(c, &job_id)?.ok_or_else(queue_not_found))
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum BackfillAction {
    Start,
    Pause,
}

#[derive(Deserialize)]
struct BackfillInput {
    action: BackfillAction,
}

async fn backfill(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<BackfillInput>) -> ApiResult<Json<QueueView>> {
    let p = project(&s, &id).await?;
    let on = matches!(input.action, BackfillAction::Start);
    if on && !p.pipeline.memory.enabled {
        return Err(ApiError::conflict(tr!("Bu projede hafıza kapalı", "Memory is off for this project")));
    }
    super::scheduler::backfill(&s, &p, on).await?;
    if on {
        s.orch.kick(&id);
    }
    queue_view(&s, &id).await.map(Json)
}

// ---------- glossary ----------

#[derive(Deserialize)]
struct TermInput {
    term: String,
    english: String,
    #[serde(default)]
    note: String,
}

impl TermInput {
    fn validate(&self) -> ApiResult<()> {
        let n = |s: &str| s.trim().chars().count();
        if !(1..=60).contains(&n(&self.term)) || !(1..=80).contains(&n(&self.english)) || n(&self.note) > 200 {
            return Err(ApiError::invalid(tr!(
                "Terim 1–60, İngilizce karşılık 1–80, açıklama en çok 200 karakter olmalı",
                "Term must be 1–60, English 1–80 and note at most 200 characters"
            )));
        }
        Ok(())
    }
}

fn term_exists() -> ApiError {
    ApiError::conflict(tr!("Bu terim sözlükte zaten var", "This term is already in the glossary"))
}

fn term_not_found() -> ApiError {
    ApiError::not_found(tr!("Terim bulunamadı", "Term not found"))
}

async fn glossary(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Term>>> {
    project(&s, &id).await?;
    db(&s, &id, |c| Ok(Ok(store::list_terms(c)?))).await.map(Json)
}

async fn add_term(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(t): Json<TermInput>) -> ApiResult<(StatusCode, Json<Term>)> {
    project(&s, &id).await?;
    t.validate()?;
    let term = db(&s, &id, move |c| {
        let Some(tid) = store::insert_term(c, &t.term, &t.english, &t.note, Origin::Manual)? else { return Ok(Err(term_exists())) };
        Ok(store::get_term(c, tid)?.ok_or_else(term_not_found))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(term)))
}

async fn edit_term(State(s): State<AppState>, UrlPath((id, tid)): UrlPath<(String, i64)>, Json(t): Json<TermInput>) -> ApiResult<Json<Term>> {
    project(&s, &id).await?;
    t.validate()?;
    db(&s, &id, move |c| {
        let others = store::list_terms(c)?;
        let key = store::term_key(&t.term);
        if others.iter().any(|o| o.id != tid && store::term_key(&o.term) == key) {
            return Ok(Err(term_exists()));
        }
        Ok(store::update_term(c, tid, &t.term, &t.english, &t.note)?.ok_or_else(term_not_found))
    })
    .await
    .map(Json)
}

async fn remove_term(State(s): State<AppState>, UrlPath((id, tid)): UrlPath<(String, i64)>) -> ApiResult<StatusCode> {
    project(&s, &id).await?;
    db(&s, &id, move |c| Ok(if store::delete_term(c, tid)? { Ok(StatusCode::NO_CONTENT) } else { Err(term_not_found()) })).await
}

// ---------- rule suggestions ----------

#[derive(Serialize)]
struct Proposal {
    note: Note,
    at: DateTime<Utc>,
}

#[derive(Serialize)]
struct Proposals {
    open: Vec<Proposal>,
    accepted: Vec<Proposal>,
}

async fn proposals(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Proposals>> {
    project(&s, &id).await?;
    db(&s, &id, |c| {
        let map = |v: Vec<(Note, DateTime<Utc>)>| v.into_iter().map(|(note, at)| Proposal { note, at }).collect();
        Ok(Ok(Proposals { open: map(hygiene::open_proposals(c)?), accepted: map(hygiene::accepted_rules(c)?) }))
    })
    .await
    .map(Json)
}

fn proposal_state(c: &Connection, nid: i64) -> anyhow::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(c.query_row("SELECT state FROM rule_proposals WHERE note_id = ?1", [nid], |r| r.get(0)).optional()?)
}

#[derive(Deserialize)]
struct DecideInput {
    action: ProposalAction,
}

async fn decide(State(s): State<AppState>, UrlPath((id, nid)): UrlPath<(String, i64)>, Json(input): Json<DecideInput>) -> ApiResult<StatusCode> {
    let p = project(&s, &id).await?;
    db(&s, &id, move |c| {
        if proposal_state(c, nid)?.as_deref() != Some("open") {
            return Ok(Err(ApiError::conflict(tr!("Bu not için açık bir kural önerisi yok", "There is no open rule proposal for this note"))));
        }
        hygiene::decide(c, &p, nid, input.action, Utc::now())?;
        Ok(Ok(StatusCode::NO_CONTENT))
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UndoResult {
    rule_removed: bool,
}

async fn undo_rule(State(s): State<AppState>, UrlPath((id, nid)): UrlPath<(String, i64)>) -> ApiResult<Json<UndoResult>> {
    let p = project(&s, &id).await?;
    db(&s, &id, move |c| {
        if proposal_state(c, nid)?.as_deref() != Some("accepted") {
            return Ok(Err(ApiError::conflict(tr!("Bu not kabul edilmiş bir kural değil", "This note is not an accepted rule"))));
        }
        Ok(Ok(UndoResult { rule_removed: hygiene::undo_rule(c, &p, nid, Utc::now())? }))
    })
    .await
    .map(Json)
}

// ---------- health ----------

#[derive(Serialize)]
struct Health {
    counts: store::StatusCounts,
    withdrawn: Vec<Note>,
    metrics: store::Metrics,
}

async fn health(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Health>> {
    project(&s, &id).await?;
    db(&s, &id, |c| Ok(Ok(Health { counts: store::status_counts(c)?, withdrawn: store::withdrawn(c, MAX_WITHDRAWN)?, metrics: store::metrics(c, Utc::now())? })))
        .await
        .map(Json)
}

// ---------- job memory ----------

#[derive(Serialize)]
struct JobMemory {
    notes: Vec<Note>,
    used: Vec<store::NoteUse>,
    queue: Option<QueueItem>,
}

async fn job_memory(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<JobMemory>> {
    project(&s, &id).await?;
    s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    db(&s, &id, move |c| Ok(Ok(JobMemory { notes: store::notes_of_job(c, &job_id)?, used: store::uses_of_job(c, &job_id)?, queue: store::queue_get(c, &job_id)? })))
        .await
        .map(Json)
}

async fn redistill(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<QueueItem>> {
    let p = project(&s, &id).await?;
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    if !p.pipeline.memory.enabled {
        return Err(ApiError::conflict(tr!("Bu projede hafıza kapalı", "Memory is off for this project")));
    }
    if job.stage != Stage::Done {
        return Err(ApiError::conflict(tr!("Yalnız biten işler damıtılır", "Only finished jobs are distilled")));
    }
    if job.by_hand {
        return Err(ApiError::conflict(tr!("Elle bitirilen işten damıtılacak bir şey yok", "There is nothing to distill from a job done by hand")));
    }
    let (key, done_at) = (job.key.clone(), job.done_at.unwrap_or(job.updated_at));
    let item = db(&s, &id, move |c| {
        let now = Utc::now();
        match store::queue_get(c, &job_id)? {
            Some(i) if i.state == QueueState::Running => return Ok(Err(ApiError::conflict(tr!("İş şu an damıtılıyor", "The job is being distilled right now")))),
            Some(i) if i.state == QueueState::Queued => {}
            Some(_) => {
                store::queue_retry(c, &job_id, now)?;
            }
            None => {
                store::enqueue(c, &job_id, &key, QueueSource::Done, done_at, now)?;
            }
        }
        Ok(store::queue_get(c, &job_id)?.ok_or_else(queue_not_found))
    })
    .await?;
    s.orch.kick(&id);
    Ok(Json(item))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::routes::tests::{call, test_app};
    use serde_json::{json, Value};

    async fn add_note(s: &AppState, text: &str, job: Option<&str>) -> i64 {
        let n = store::tests::note(NoteKind::Pitfall, text, &["src/pay.rs"], job, Origin::Auto);
        s.memory.with("p1", move |c| store::insert_note(c, &n, Utc::now())).await.unwrap()
    }

    #[tokio::test]
    async fn notes_crud_and_validation() {
        let (app, _s, _d) = test_app().await;
        let (st, v) = call(&app, "POST", "/api/projects/p1/memory/notes", Some(json!({ "kind": "pitfall", "text": "Refunds must keep the tax line.", "tags": ["refund"] }))).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        assert_eq!((v["label"].as_str(), v["origin"].as_str()), (Some("M-1"), Some("manual")));
        let (st, _) = call(&app, "POST", "/api/projects/p1/memory/notes", Some(json!({ "kind": "pitfall", "text": "x".repeat(401) }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, _) = call(&app, "POST", "/api/projects/p1/memory/notes", Some(json!({ "kind": "pitfall", "text": "Valid text.", "jobId": "nope" }))).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, v) = call(&app, "PATCH", "/api/projects/p1/memory/notes/1", Some(json!({ "text": "Refunds keep the tax line." }))).await;
        assert_eq!((st, v["text"].as_str()), (StatusCode::OK, Some("Refunds keep the tax line.")));
        let (st, _) = call(&app, "PATCH", "/api/projects/p1/memory/notes/1", Some(json!({ "text": "y".repeat(401) }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/notes?status=active", None).await;
        assert_eq!(v.as_array().unwrap().len(), 1);
        let (st, _) = call(&app, "DELETE", "/api/projects/p1/memory/notes/1", None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (st, _) = call(&app, "DELETE", "/api/projects/p1/memory/notes/1", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _) = call(&app, "GET", "/api/projects/nope/memory/notes", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn search_returns_scores_without_recording() {
        let (app, s, _d) = test_app().await;
        add_note(&s, "Partial refund must keep the tax line.", Some("j1")).await;
        let (st, v) = call(&app, "GET", "/api/projects/p1/memory/search?q=refund%20tax&files=src/pay.rs", None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert!(!v[0]["parts"].as_array().unwrap().is_empty());
        assert!(v[0]["score"].as_f64().unwrap() > 0.0);
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/search", None).await;
        assert_eq!((v.as_array().unwrap().len(), v[0]["score"].as_f64()), (1, Some(0.0)));
        let uses: i64 = s.memory.with("p1", |c| Ok(c.query_row("SELECT count(*) FROM note_uses", [], |r| r.get(0))?)).await.unwrap();
        assert_eq!(uses, 0);
        let (st, _) = call(&app, "GET", "/api/projects/p1/memory/search?kinds=bogus", None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn wiki_list_undo_delete() {
        let (app, s, _d) = test_app().await;
        let url = "/api/projects/p1/memory/wiki";
        assert_eq!(call(&app, "GET", url, None).await.1, json!([]));
        for (job, title) in [("SF-1", "First"), ("SF-2", "Second")] {
            let j = crate::jobs::model::Job::new("p1", job.to_string());
            let d = wiki::DraftPage { page: if job == "SF-1" { "" } else { "first" }.into(), body: wiki::tests::body(title, &[("gone.rs", "x")]) };
            s.memory.with("p1", move |c| wiki::save(c, &j, vec![d], Utc::now())).await.unwrap();
        }
        let (_, v) = call(&app, "GET", url, None).await;
        assert_eq!((v[0]["title"].as_str(), v[0]["jobKey"].as_str(), v[0]["stale"].as_bool(), v[0]["canUndo"].as_bool()), (Some("Second"), Some("SF-2"), Some(true), Some(true)), "{v}");
        let (st, v) = call(&app, "POST", &format!("{url}/1/undo"), None).await;
        assert_eq!((st, v[0]["title"].as_str(), v[0]["canUndo"].as_bool()), (StatusCode::OK, Some("First"), Some(false)));
        assert_eq!(call(&app, "POST", &format!("{url}/1/undo"), None).await.0, StatusCode::CONFLICT);
        assert_eq!(call(&app, "DELETE", &format!("{url}/1"), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(call(&app, "DELETE", &format!("{url}/1"), None).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn restore_withdrawn_note() {
        let (app, s, _d) = test_app().await;
        let id = add_note(&s, "Old note.", None).await;
        s.memory.with("p1", move |c| store::set_status(c, id, NoteStatus::Retired, None, Utc::now())).await.unwrap();
        let (st, v) = call(&app, "POST", &format!("/api/projects/p1/memory/notes/{id}/restore"), None).await;
        assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("active")));
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/memory/notes/{id}/restore"), None).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn queue_retry_and_backfill() {
        let (app, s, _d) = test_app().await;
        let now = Utc::now();
        let done = s
            .jobs
            .create("p1", "SF", |j| {
                j.title = "Finished".into();
                j.stage = Stage::Done;
                j.done_at = Some(now);
            })
            .await
            .unwrap();
        s.memory
            .with("p1", move |c| {
                store::enqueue(c, "jf", "SF-9", QueueSource::Done, now, now)?;
                store::enqueue(c, "jr", "SF-8", QueueSource::Done, now, now)?;
                store::queue_start(c, "jf", now)?;
                store::queue_finish(c, "jf", now, &store::Finish { state: QueueState::Failed, error: Some("boom".into()), kind: Some(store::ErrorKind::Agent), cost: None, attempts: 3 }, now)?;
                store::queue_start(c, "jr", now)?;
                Ok(())
            })
            .await
            .unwrap();
        let (st, v) = call(&app, "POST", "/api/projects/p1/memory/queue/jf/retry", None).await;
        assert_eq!((st, v["state"].as_str()), (StatusCode::OK, Some("queued")), "{v}");
        let (st, _) = call(&app, "POST", "/api/projects/p1/memory/queue/jr/retry", None).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, _) = call(&app, "POST", "/api/projects/p1/memory/queue/zz/retry", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, v) = call(&app, "POST", "/api/projects/p1/memory/backfill", Some(json!({ "action": "start" }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["backfill"], json!({ "on": true, "remaining": 1 }));
        let row = v["items"].as_array().unwrap().iter().find(|i| i["jobId"] == done.id.as_str()).unwrap().clone();
        assert_eq!((row["title"].as_str(), row["source"].as_str()), (Some("Finished"), Some("backfill")));
        let (_, v) = call(&app, "POST", "/api/projects/p1/memory/backfill", Some(json!({ "action": "pause" }))).await;
        assert_eq!(v["backfill"]["on"], false);
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/queue", None).await;
        assert_eq!((v["items"].as_array().unwrap().len(), v["distilling"].as_bool()), (3, Some(false)));
    }

    #[tokio::test]
    async fn glossary_crud_conflict() {
        let (app, _s, _d) = test_app().await;
        let (st, v) = call(&app, "POST", "/api/projects/p1/memory/glossary", Some(json!({ "term": "iade", "english": "refund" }))).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let tid = v["id"].as_i64().unwrap();
        let (st, _) = call(&app, "POST", "/api/projects/p1/memory/glossary", Some(json!({ "term": "İADE", "english": "refund" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, _) = call(&app, "POST", "/api/projects/p1/memory/glossary", Some(json!({ "term": "", "english": "x" }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, v2) = call(&app, "POST", "/api/projects/p1/memory/glossary", Some(json!({ "term": "kuruş", "english": "minor unit" }))).await;
        let (st, _) = call(&app, "PATCH", &format!("/api/projects/p1/memory/glossary/{}", v2["id"]), Some(json!({ "term": "Iade", "english": "x" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, v) = call(&app, "PATCH", &format!("/api/projects/p1/memory/glossary/{tid}"), Some(json!({ "term": "iade", "english": "return", "note": "orders" }))).await;
        assert_eq!((st, v["english"].as_str(), v["origin"].as_str()), (StatusCode::OK, Some("return"), Some("manual")));
        let (st, _) = call(&app, "DELETE", &format!("/api/projects/p1/memory/glossary/{tid}"), None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/glossary", None).await;
        assert_eq!(v.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn proposals_decide_and_undo() {
        let (app, s, d) = test_app().await;
        let id = add_note(&s, "Always keep totals in minor units.", Some("j1")).await;
        s.memory.with("p1", move |c| Ok(c.execute("INSERT INTO rule_proposals (note_id, state, at) VALUES (?1, 'open', ?2)", rusqlite::params![id, store::ts(Utc::now())])?)).await.unwrap();
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/proposals", None).await;
        assert_eq!(v["open"].as_array().unwrap().len(), 1);
        let uri = format!("/api/projects/p1/memory/proposals/{id}");
        let (st, _) = call(&app, "POST", &uri, Some(json!({ "action": "accept" }))).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        assert!(d.path().join(hygiene::RULES_FILE).exists());
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/proposals", None).await;
        assert_eq!((v["open"].as_array().unwrap().len(), v["accepted"].as_array().unwrap().len()), (0, 1));
        let (st, _) = call(&app, "POST", &uri, Some(json!({ "action": "accept" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let undo = format!("/api/projects/p1/memory/rules/{id}/undo");
        let (st, v) = call(&app, "POST", &undo, None).await;
        assert_eq!((st, v), (StatusCode::OK, json!({ "ruleRemoved": true })));
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/proposals", None).await;
        assert!(v["accepted"].as_array().unwrap().is_empty());
        let st = s.memory.with("p1", move |c| Ok(store::get_note(c, id)?.unwrap().status)).await.unwrap();
        assert_eq!(st, NoteStatus::Active);
        let (st, _) = call(&app, "POST", &undo, None).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn accepted_rule_note_changes_keep_rules_file_in_sync() {
        let (app, s, d) = test_app().await;
        let rules = d.path().join(hygiene::RULES_FILE);
        let mut ids = vec![];
        for text in ["Rule one.", "Rule two."] {
            let id = add_note(&s, text, Some("j1")).await;
            s.memory.with("p1", move |c| Ok(c.execute("INSERT INTO rule_proposals (note_id, state, at) VALUES (?1, 'open', ?2)", rusqlite::params![id, store::ts(Utc::now())])?)).await.unwrap();
            let (st, _) = call(&app, "POST", &format!("/api/projects/p1/memory/proposals/{id}"), Some(json!({ "action": "accept" }))).await;
            assert_eq!(st, StatusCode::NO_CONTENT);
            ids.push(id);
        }
        let id3 = add_note(&s, "Rule three.", Some("j1")).await;
        s.memory.with("p1", move |c| Ok(c.execute("INSERT INTO rule_proposals (note_id, state, at) VALUES (?1, 'open', ?2)", rusqlite::params![id3, store::ts(Utc::now())])?)).await.unwrap();
        call(&app, "POST", &format!("/api/projects/p1/memory/proposals/{id3}"), Some(json!({ "action": "accept" }))).await;
        let (st, _) = call(&app, "PATCH", &format!("/api/projects/p1/memory/notes/{}", ids[0]), Some(json!({ "text": "x".repeat(401) }))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(std::fs::read_to_string(&rules).unwrap().contains("Rule one."), "invalid edit leaves the rule");
        let (st, v) = call(&app, "PATCH", &format!("/api/projects/p1/memory/notes/{}", ids[0]), Some(json!({ "text": "Changed." }))).await;
        assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("active")), "editing an accepted rule undoes it first");
        let file = std::fs::read_to_string(&rules).unwrap();
        assert!(!file.contains("Rule one.") && file.contains("Rule two."), "{file}");
        let (st, _) = call(&app, "DELETE", &format!("/api/projects/p1/memory/notes/{}", ids[1]), None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let file = std::fs::read_to_string(&rules).unwrap();
        assert!(!file.contains("Rule two.") && file.contains("Rule three."), "{file}");
        let (st, v) = call(&app, "POST", &format!("/api/projects/p1/memory/notes/{id3}/restore"), None).await;
        assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("active")));
        assert!(!rules.exists(), "restoring an accepted rule undoes it");
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/proposals", None).await;
        assert!(v["accepted"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn health_counts_and_metrics() {
        let (app, s, _d) = test_app().await;
        let (_, v) = call(&app, "GET", "/api/projects/p1/memory/health", None).await;
        assert_eq!(v["metrics"]["usefulRate"], Value::Null);
        let a = add_note(&s, "A note.", None).await;
        let b = add_note(&s, "B note.", None).await;
        s.memory
            .with("p1", move |c| {
                for (i, v) in [store::Verdict::Useful, store::Verdict::Useful, store::Verdict::Irrelevant].into_iter().enumerate() {
                    let session = format!("s{i}");
                    let job = format!("j{i}");
                    store::record_uses(c, &[a], &store::Use { job_id: &job, session: &session, stage: "planning", query: "q", from_archive: false }, Utc::now())?;
                    store::set_verdict(c, a, &session, v)?;
                }
                store::set_status(c, b, NoteStatus::Suspect, None, Utc::now())?;
                Ok(())
            })
            .await
            .unwrap();
        let (st, v) = call(&app, "GET", "/api/projects/p1/memory/health", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["counts"], json!({ "active": 1, "retired": 0, "superseded": 0, "suspect": 1 }));
        assert_eq!(v["withdrawn"].as_array().unwrap().len(), 1);
        assert_eq!((v["metrics"]["total"].as_u64(), v["metrics"]["shown30"].as_u64()), (Some(2), Some(3)));
        assert!((v["metrics"]["usefulRate"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn job_memory_and_redistill() {
        let (app, s, _d) = test_app().await;
        let job = s.jobs.create("p1", "SF", |j| j.stage = Stage::Development).await.unwrap();
        let base = format!("/api/projects/p1/jobs/{}/memory", job.id);
        let (st, _) = call(&app, "POST", &format!("{base}/redistill"), None).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let done_at = Utc::now() - chrono::Duration::hours(1);
        s.jobs
            .update("p1", &job.id, |j| {
                j.stage = Stage::Done;
                j.done_at = Some(done_at);
            })
            .await
            .unwrap();
        let (st, v) = call(&app, "POST", &format!("{base}/redistill"), None).await;
        assert_eq!((st, v["state"].as_str(), v["attempts"].as_u64()), (StatusCode::OK, Some("queued"), Some(0)), "{v}");
        assert_eq!(v["jobDoneAt"].as_str().map(|t| DateTime::parse_from_rfc3339(t).unwrap().timestamp()), Some(done_at.timestamp()));
        // agent search: another job's note was shown in this job
        let other = add_note(&s, "Other job note.", Some("other")).await;
        let jid = job.id.clone();
        s.memory
            .with("p1", move |c| store::record_uses(c, &[other], &store::Use { job_id: &jid, session: "s", stage: "planning", query: "refund", from_archive: false }, Utc::now()))
            .await
            .unwrap();
        let (st, v) = call(&app, "GET", &base, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(v["used"].as_array().unwrap().len(), 1);
        assert_eq!((v["used"][0]["stage"].as_str(), v["used"][0]["verdict"].clone()), (Some("planning"), Value::Null));
        assert_eq!(v["queue"]["state"], "queued");
        s.store.update("p1", |p| p.pipeline.memory.enabled = false).await.unwrap();
        let (st, _) = call(&app, "POST", &format!("{base}/redistill"), None).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn cross_origin_post_is_rejected() {
        use axum::body::Body;
        use axum::http::{header, Request};
        use tower::ServiceExt;
        let (app, _s, _d) = test_app().await;
        let app = app.layer(axum::middleware::from_fn_with_state(std::sync::Arc::new(crate::allowed_origins(7171)), crate::local_only));
        let send = |origin: &'static str| {
            let app = app.clone();
            async move {
                let r = Request::builder()
                    .method("POST")
                    .uri("/api/projects/p1/memory/notes")
                    .header(header::HOST, "127.0.0.1:7171")
                    .header(header::ORIGIN, origin)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "kind": "pitfall", "text": "Valid text." }).to_string()))
                    .unwrap();
                app.oneshot(r).await.unwrap().status()
            }
        };
        assert_eq!(send("http://evil").await, StatusCode::FORBIDDEN);
        assert_eq!(send("http://localhost:7171").await, StatusCode::CREATED);
    }
}

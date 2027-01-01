//! Endpoints for seeding memory from an existing project: `/api/projects/{id}/memory/seed/...`

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::seed::{self, Item, Package, Proposal, RunView};
use super::seed_sources::{self as sources, DocFile};
use super::store::NotePatch;
use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::jobs::routes::project_not_found;
use crate::model::Project;

const MIN_LIMIT: u32 = 10;
const MAX_PRS: u32 = 200;
const MAX_COMMITS: u32 = 500;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/memory/seed", get(view).post(start))
        .route("/api/projects/{id}/memory/seed/pause", post(pause))
        .route("/api/projects/{id}/memory/seed/resume", post(resume))
        .route("/api/projects/{id}/memory/seed/dismiss", post(dismiss))
        .route("/api/projects/{id}/memory/seed/packages/{pid}/retry", post(retry))
        .route("/api/projects/{id}/memory/seed/proposals", get(proposals))
        .route("/api/projects/{id}/memory/seed/proposals/bulk", post(bulk))
        .route("/api/projects/{id}/memory/seed/proposals/{nid}", patch(edit).post(decide))
}

async fn project(s: &AppState, id: &str) -> ApiResult<Project> {
    s.store.get(id).await.ok_or_else(project_not_found)
}

async fn db<T: Send + 'static>(s: &AppState, id: &str, f: impl FnOnce(&mut Connection) -> anyhow::Result<ApiResult<T>> + Send + 'static) -> ApiResult<T> {
    s.memory.with(id, f).await?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Estimate {
    docs: usize,
    doc_packages: usize,
    git: usize,
    git_packages: usize,
    /// The provider's error if the PR list could not be read
    git_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SeedView {
    enabled: bool,
    dismissed: bool,
    /// Is the git source PRs (otherwise commit messages)
    uses_prs: bool,
    pending: u32,
    run: Option<RunView>,
    packages: Vec<Package>,
    #[serde(skip_serializing_if = "Option::is_none")]
    estimate: Option<Estimate>,
}

async fn seed_view(s: &AppState, p: &Project) -> ApiResult<SeedView> {
    let (enabled, uses_prs) = (p.pipeline.memory.enabled, sources::uses_prs(p));
    db(s, &p.id, move |c| {
        let run = seed::last_run(c)?;
        let packages = run.as_ref().map(|r| seed::packages(c, r.id)).transpose()?.unwrap_or_default();
        Ok(Ok(SeedView { enabled, uses_prs, dismissed: seed::dismissed(c)?, pending: seed::pending(c)?, run, packages, estimate: None }))
    })
    .await
}

fn valid_limit(p: &Project, limit: Option<u32>) -> ApiResult<u32> {
    let (default, max) = if sources::uses_prs(p) { (50, MAX_PRS) } else { (200, MAX_COMMITS) };
    let n = limit.unwrap_or(default);
    if !(MIN_LIMIT..=max).contains(&n) {
        return Err(ApiError::invalid(tr!("Sınır {MIN_LIMIT}–{max} arasında olmalı", "The limit must be between {MIN_LIMIT} and {max}")));
    }
    Ok(n)
}

/// Documents not processed before
async fn new_docs(s: &AppState, p: &Project) -> ApiResult<Vec<DocFile>> {
    let mut all = vec![];
    for r in &p.git.repos {
        all.extend(sources::docs(r).await);
    }
    db(s, &p.id, move |c| {
        let fresh = seed::unseen(c, all.iter().map(|d| d.item.clone()).collect())?;
        all.retain(|d| fresh.contains(&d.item));
        Ok(Ok(all))
    })
    .await
}

/// PRs/commits not processed before; the inner `Err` is a provider error
async fn new_git(s: &AppState, p: &Project, limit: u32) -> ApiResult<Result<Vec<Item>, String>> {
    match sources::git_items(s, p, limit as usize).await {
        Ok(items) => db(s, &p.id, move |c| Ok(Ok(seed::unseen(c, items)?))).await.map(Ok),
        Err(e) => Ok(Err(e)),
    }
}

#[derive(Deserialize)]
struct ViewQuery {
    #[serde(default)]
    estimate: bool,
    limit: Option<u32>,
}

async fn view(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Query(q): Query<ViewQuery>) -> ApiResult<Json<SeedView>> {
    let p = project(&s, &id).await?;
    let mut v = seed_view(&s, &p).await?;
    if q.estimate {
        let limit = valid_limit(&p, q.limit)?;
        let (docs, git) = tokio::join!(new_docs(&s, &p), new_git(&s, &p, limit));
        let (docs, git) = (docs?, git?);
        let (git, git_error) = match git {
            Ok(g) => (g, None),
            Err(e) => (vec![], Some(e)),
        };
        v.estimate = Some(Estimate { docs: docs.len(), git: git.len(), doc_packages: sources::pack_docs(docs).len(), git_packages: sources::pack_git(git).len(), git_error });
    }
    Ok(Json(v))
}

#[derive(Deserialize)]
struct StartInput {
    docs: bool,
    git: bool,
    limit: Option<u32>,
}

fn already_open() -> ApiError {
    ApiError::conflict(tr!("Projeden doldurma zaten sürüyor", "Filling from the project is already in progress"))
}

fn memory_off() -> ApiError {
    ApiError::conflict(tr!("Bu projede hafıza kapalı", "Memory is off for this project"))
}

async fn start(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<StartInput>) -> ApiResult<Json<SeedView>> {
    let p = project(&s, &id).await?;
    if !p.pipeline.memory.enabled {
        return Err(memory_off());
    }
    if !input.docs && !input.git {
        return Err(ApiError::invalid(tr!("En az bir kaynak seçin", "Choose at least one source")));
    }
    let limit = valid_limit(&p, input.limit)?;
    // Avoids a pointless trip to the provider; the real guarantee is in `create_run`
    if seed_view(&s, &p).await?.run.is_some_and(|r| r.state != "done") {
        return Err(already_open());
    }
    let mut packages = if input.docs { sources::pack_docs(new_docs(&s, &p).await?) } else { vec![] };
    if input.git {
        let items = new_git(&s, &p, limit).await?.map_err(|e| ApiError::conflict(tr!("Git geçmişi okunamadı: {e}", "Could not read the git history: {e}")))?;
        packages.extend(sources::pack_git(items));
    }
    if packages.is_empty() {
        return Err(ApiError::conflict(tr!("Yeni ya da değişmiş kaynak yok", "There are no new or changed sources")));
    }
    db(&s, &id, move |c| Ok(seed::create_run(c, input.docs, input.git, limit, &packages, Utc::now())?.ok_or_else(already_open))).await?;
    s.orch.wake_memory();
    seed_view(&s, &p).await.map(Json)
}

async fn set_paused(s: &AppState, id: &str, on: bool) -> ApiResult<Json<SeedView>> {
    let p = project(s, id).await?;
    db(s, id, move |c| {
        Ok(if seed::set_paused(c, on)? { Ok(()) } else { Err(ApiError::conflict(tr!("Süren bir doldurma yok", "Nothing is being filled"))) })
    })
    .await?;
    if !on {
        s.orch.wake_memory();
    }
    seed_view(s, &p).await.map(Json)
}

async fn pause(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<SeedView>> {
    set_paused(&s, &id, true).await
}

async fn resume(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<SeedView>> {
    set_paused(&s, &id, false).await
}

async fn dismiss(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<StatusCode> {
    project(&s, &id).await?;
    db(&s, &id, |c| Ok(Ok(seed::dismiss(c)?))).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn retry(State(s): State<AppState>, UrlPath((id, pid)): UrlPath<(String, i64)>) -> ApiResult<Json<SeedView>> {
    let p = project(&s, &id).await?;
    if !p.pipeline.memory.enabled {
        return Err(memory_off());
    }
    db(&s, &id, move |c| {
        Ok(if seed::retry(c, pid)? { Ok(()) } else { Err(ApiError::conflict(tr!("Bu paket yeniden denenemez", "This package cannot be retried"))) })
    })
    .await?;
    s.orch.wake_memory();
    seed_view(&s, &p).await.map(Json)
}

// ---------- proposals ----------

fn proposal_not_found() -> ApiError {
    ApiError::not_found(tr!("Öneri bulunamadı", "Proposal not found"))
}

async fn proposals(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Proposal>>> {
    project(&s, &id).await?;
    db(&s, &id, |c| Ok(Ok(seed::proposals(c)?))).await.map(Json)
}

async fn edit(State(s): State<AppState>, UrlPath((id, nid)): UrlPath<(String, i64)>, Json(patch): Json<NotePatch>) -> ApiResult<Json<Proposal>> {
    project(&s, &id).await?;
    db(&s, &id, move |c| {
        Ok(match seed::edit(c, nid, &patch) {
            Ok(p) => p.ok_or_else(proposal_not_found),
            Err(e) => Err(ApiError::invalid(format!("{e:#}"))),
        })
    })
    .await
    .map(Json)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Approve,
    Discard,
}

fn apply(c: &mut Connection, id: i64, a: Action) -> anyhow::Result<bool> {
    match a {
        Action::Approve => Ok(seed::approve(c, id, Utc::now())?.is_some()),
        Action::Discard => seed::discard(c, id),
    }
}

#[derive(Deserialize)]
struct DecideInput {
    action: Action,
}

async fn decide(State(s): State<AppState>, UrlPath((id, nid)): UrlPath<(String, i64)>, Json(input): Json<DecideInput>) -> ApiResult<StatusCode> {
    project(&s, &id).await?;
    db(&s, &id, move |c| Ok(if apply(c, nid, input.action)? { Ok(StatusCode::NO_CONTENT) } else { Err(proposal_not_found()) })).await
}

#[derive(Deserialize)]
struct BulkInput {
    action: Action,
    /// Proposals the user saw on screen; ones that arrived later are left alone
    ids: Vec<i64>,
}

#[derive(Serialize)]
struct BulkResult {
    applied: usize,
}

async fn bulk(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<BulkInput>) -> ApiResult<Json<BulkResult>> {
    project(&s, &id).await?;
    db(&s, &id, move |c| {
        let mut applied = 0;
        for i in input.ids {
            applied += usize::from(apply(c, i, input.action)?);
        }
        Ok(Ok(BulkResult { applied }))
    })
    .await
    .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::routes::tests::test_app;
    use serde_json::{json, Value};

    async fn call(a: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        crate::jobs::routes::tests::call(a, method, uri, (!body.is_null()).then_some(body)).await
    }

    async fn app(enabled: bool) -> (Router, AppState, tempfile::TempDir, tempfile::TempDir) {
        let (app, s, d) = test_app().await;
        let repo = tempfile::tempdir().unwrap();
        let mut p = crate::slots::testutil::git_project(repo.path());
        p.id = "seeded".into();
        p.pipeline.memory.enabled = enabled;
        s.store.insert(p).await.unwrap();
        (app, s, d, repo)
    }

    const URL: &str = "/api/projects/seeded/memory/seed";

    #[tokio::test]
    async fn start_needs_memory_and_sources() {
        let (a, _s, _d, _r) = app(false).await;
        assert_eq!(call(&a, "POST", URL, json!({"docs": true, "git": false})).await.0, 409, "memory off");
        let (a, _s, _d, _r) = app(true).await;
        assert_eq!(call(&a, "POST", URL, json!({"docs": false, "git": false})).await.0, 422);
        assert_eq!(call(&a, "POST", URL, json!({"docs": false, "git": true})).await.0, 409, "only commit is uninformative");
        let (st, v) = call(&a, "GET", &format!("{URL}?estimate=true"), json!(null)).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(v["estimate"], json!({"docs": 1, "docPackages": 1, "git": 0, "gitPackages": 0, "gitError": null}));
        assert_eq!(v["run"], json!(null));
        let (st, v) = call(&a, "POST", URL, json!({"docs": true, "git": true})).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!((v["run"]["total"].as_u64(), v["run"]["limit"].as_u64()), (Some(1), Some(200)));
        assert_eq!(call(&a, "POST", URL, json!({"docs": true, "git": false})).await.0, 409, "already open");
        assert_eq!(call(&a, "POST", &format!("{URL}/pause"), json!({})).await.1["run"]["state"], "paused");
        assert_eq!(call(&a, "POST", &format!("{URL}/resume"), json!({})).await.1["run"]["state"], "running");
        assert_eq!(call(&a, "POST", &format!("{URL}/dismiss"), json!({})).await.0, 204);
        assert_eq!(call(&a, "GET", URL, json!(null)).await.1["dismissed"], true);
    }

    #[tokio::test]
    async fn limit_is_validated() {
        let (a, _s, _d, _r) = app(true).await;
        for (n, ok) in [(9, false), (10, true), (500, true), (501, false)] {
            assert_eq!(call(&a, "GET", &format!("{URL}?estimate=true&limit={n}"), json!(null)).await.0 == 200, ok, "{n}");
        }
    }

    async fn seeded(s: &AppState, texts: &'static [&'static str]) -> Vec<i64> {
        s.memory
            .with("seeded", |c| {
                let item = Item::Doc { repo: ".".into(), path: "README.md".into(), blob: "1".into() };
                seed::create_run(c, true, false, 50, &[vec![item.clone()]], Utc::now())?;
                let id = seed::next(c)?.unwrap().id;
                let p = seed::start(c, id, Utc::now())?.unwrap();
                let new: Vec<_> = texts.iter().map(|t| seed::tests::prop(t, &item)).collect();
                seed::add_proposals(c, &p, &new, &[], Utc::now())
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn proposal_flow_over_http() {
        let (a, s, _d, _r) = app(true).await;
        let ids = seeded(&s, &["First", "Second"]).await;
        let one = format!("{URL}/proposals/{}", ids[0]);
        let (st, v) = call(&a, "PATCH", &one, json!({"text": "Edited"})).await;
        assert_eq!((st.as_u16(), v["text"].as_str()), (200, Some("Edited")));
        assert_eq!(call(&a, "PATCH", &one, json!({"text": ""})).await.0, 422);
        assert_eq!(call(&a, "PATCH", &one, json!({"kind": "summary"})).await.0, 422);
        assert_eq!(call(&a, "POST", &one, json!({"action": "approve"})).await.0, 204);
        assert_eq!(call(&a, "POST", &one, json!({"action": "approve"})).await.0, 404);
        assert_eq!(call(&a, "POST", &format!("{URL}/proposals/{}", ids[1]), json!({"action": "discard"})).await.0, 204);
        let (_, notes) = call(&a, "GET", "/api/projects/seeded/memory/notes", json!(null)).await;
        assert_eq!(notes.as_array().unwrap().len(), 1);
        assert_eq!((notes[0]["origin"].as_str(), notes[0]["text"].as_str()), (Some("seed"), Some("Edited")));
        assert_eq!(call(&a, "GET", &format!("{URL}/proposals"), json!(null)).await.1, json!([]));
    }

    #[tokio::test]
    async fn bulk_only_touches_given_ids() {
        let (a, s, _d, _r) = app(true).await;
        let ids = seeded(&s, &["A", "B", "C"]).await;
        let (st, v) = call(&a, "POST", &format!("{URL}/proposals/bulk"), json!({"action": "approve", "ids": [ids[0], ids[1], 999]})).await;
        assert_eq!((st.as_u16(), v["applied"].as_u64()), (200, Some(2)));
        let left = call(&a, "GET", &format!("{URL}/proposals"), json!(null)).await.1;
        assert_eq!(left.as_array().unwrap().len(), 1);
        assert_eq!(left[0]["text"], "C");
    }
}

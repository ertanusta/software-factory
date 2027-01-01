//! Panel endpoints: `/api/projects/{id}/slots/...` and slot assignment (`assign`).

use std::time::Duration;

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::jobs::model::{EventTone, Stage};
use crate::jobs::routes::apply_action;
use crate::jobs::rules::Action;
use crate::slots::lease::{LeaseStatus, SlotLease};
use crate::slots::procs::{self, AppInfo};
use crate::slots::{runner, teardown, worktree};

/// Timeout for `setup_command`
const SETUP_TIMEOUT: Duration = Duration::from_secs(20 * 60);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/slots", get(list))
        .route("/api/projects/{id}/slots/assign", post(assign_any))
        .route("/api/projects/{id}/slots/{slot}/assign", post(assign_slot))
        .route("/api/projects/{id}/slots/{slot}/release", post(release_slot))
        .route("/api/projects/{id}/slots/{slot}/changes", get(slot_changes))
}

fn project_not_found() -> ApiError {
    ApiError::not_found(tr!("Proje bulunamadı", "Project not found"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotView {
    pub id: String,
    pub name: String,
    pub max_minutes: Option<u32>,
    pub lease: Option<SlotLease>,
    pub app: Option<AppInfo>,
}

async fn list(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<SlotView>>> {
    let project = s.store.get(&id).await.ok_or_else(project_not_found)?;
    let leases = s.leases.list(&id).await;
    let mut out = vec![];
    for def in &project.slots.slots {
        out.push(SlotView {
            id: def.id.clone(),
            name: def.name.clone(),
            max_minutes: def.max_minutes,
            lease: leases.iter().find(|l| l.slot_id == def.id).cloned(),
            app: s.procs.status(&id, &def.id).await,
        });
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssignInput {
    job_id: String,
    #[serde(default)]
    slot: Option<String>,
}

async fn assign_slot(
    State(s): State<AppState>,
    UrlPath((id, slot)): UrlPath<(String, String)>,
    Json(input): Json<AssignInput>,
) -> ApiResult<Json<SlotLease>> {
    assign(&s, &id, &input.job_id, Some(&slot)).await.map(Json)
}

/// First free slot if no slot is specified.
async fn assign_any(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<AssignInput>) -> ApiResult<Json<SlotLease>> {
    assign(&s, &id, &input.job_id, input.slot.as_deref().filter(|x| !x.is_empty())).await.map(Json)
}

async fn release_slot(State(s): State<AppState>, UrlPath((id, slot)): UrlPath<(String, String)>) -> ApiResult<StatusCode> {
    let project = s.store.get(&id).await.ok_or_else(project_not_found)?;
    if !project.slots.slots.iter().any(|d| d.id == slot) {
        return Err(ApiError::invalid(tr!("Bilinmeyen slot", "Unknown slot")));
    }
    if s.leases.get(&id, &slot).await.is_none() {
        return Err(ApiError::not_found(tr!("Slot zaten boş", "The slot is already free")));
    }
    // User's decision: a slot held because of a tainted round is cleaned too (refused commands are skipped)
    teardown::release_forced(&s, &id, &slot).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Uncommitted files in the slot, shown before the user releases it
async fn slot_changes(State(s): State<AppState>, UrlPath((id, slot)): UrlPath<(String, String)>) -> ApiResult<Json<Vec<String>>> {
    let project = s.store.get(&id).await.ok_or_else(project_not_found)?;
    if !project.slots.slots.iter().any(|d| d.id == slot) {
        return Err(ApiError::invalid(tr!("Bilinmeyen slot", "Unknown slot")));
    }
    worktree::uncommitted(&project, &slot)
        .await
        .map(Json)
        .map_err(|e| ApiError::conflict(tr!("Commit edilmemiş değişiklikler denetlenemedi: {e:#}", "Could not check for uncommitted changes: {e:#}")))
}

/// Leases the slot to the job, sets up the worktree and runs `setup_command`. The orchestrator (P4)
/// calls this. If setup fails, the job becomes `Blocked` and the lease stays `Stale`.
pub async fn assign(state: &AppState, project_id: &str, job_id: &str, preferred: Option<&str>) -> ApiResult<SlotLease> {
    let project = state.store.get(project_id).await.ok_or_else(project_not_found)?;
    let job = state.jobs.get(project_id, job_id).await.ok_or_else(|| ApiError::not_found(tr!("İş bulunamadı", "Job not found")))?;
    if job.deleting {
        return Err(ApiError::conflict(tr!("İş siliniyor", "The job is being deleted")));
    }
    let in_backlog = || ApiError::conflict(tr!("Backlog'daki işe slot verilmez", "A job in the Backlog gets no slot"));
    if job.stage == Stage::Backlog {
        return Err(in_backlog());
    }
    let lease = state.leases.acquire_marked(&project, job_id, &job.key, preferred, crate::guardrails::job_tainted(&job)).await?;
    let slot_id = lease.slot_id.clone();
    let setup = project.slots.setup_command.trim().to_string();
    let marker = setup_marker(state, project_id, &slot_id);
    // Ready lease: set up again if setup has not succeeded before (e.g. Docker was down)
    if lease.status == LeaseStatus::Busy || (lease.status == LeaseStatus::Ready && setup_done(&marker, &setup).await) {
        return Ok(lease);
    }

    let branch = worktree::branch_name(&job.key);
    let (sid, jb) = (slot_id.clone(), branch.clone());
    let assigned = state
        .jobs
        .try_update(project_id, job_id, |j| {
            // Moved back to the Backlog while the lease was being taken
            if j.stage == Stage::Backlog {
                return Err(());
            }
            j.slot = Some(sid.clone());
            j.branch = Some(jb);
            j.push_event(tr!("Slot {sid} atandı", "Assigned slot {sid}"), EventTone::Info);
            Ok(())
        })
        .await?;
    if matches!(assigned, Some(Err(()))) {
        state.leases.remove(project_id, &slot_id).await;
        return Err(in_backlog());
    }
    state.leases.set_status(project_id, &slot_id, LeaseStatus::Preparing).await;

    let slot_dir = project.slots.slot_path(&project, &slot_id);
    let fresh = !slot_dir.join(".git").exists();
    // Repos without the branch yet: prepare recreates the branch, the old fork point is invalid
    let mut recreated: Vec<String> = vec![];
    for repo in &project.git.repos {
        if !worktree::branch_exists(std::path::Path::new(&repo.root), &branch).await {
            recreated.push(repo.rel_path.clone());
        }
    }
    let prepared = worktree::prepare(&project, &slot_id, &branch, None).await;
    if let Err(e) = prepared {
        // Drop the half-done lease so the slot does not stay locked
        state.leases.remove(project_id, &slot_id).await;
        let _ = state.jobs.update(project_id, job_id, |j| j.slot = None).await;
        return Err(ApiError::conflict(tr!("Worktree hazırlanamadı: {e:#}", "Could not prepare the worktree: {e:#}")));
    }
    // Fork point of the branch (on first setup): so the job's files can be read at Done even after the merge
    let known: Vec<_> = job.branch_bases.iter().filter(|b| !recreated.contains(&b.repo)).cloned().collect();
    let bases = crate::memory::snapshot::branch_bases(&project, &branch, &known).await;
    if !bases.is_empty() || known.len() != job.branch_bases.len() {
        let _ = state
            .jobs
            .update(project_id, job_id, |j| {
                j.branch_bases.retain(|b| !recreated.contains(&b.repo) && !bases.iter().any(|n| n.repo == b.repo));
                j.branch_bases.extend(bases);
            })
            .await;
    }

    if fresh {
        let _ = tokio::fs::remove_file(&marker).await;
    }
    if !setup_done(&marker, &setup).await {
        // The setup command runs build files from the worktree: tainted round gate (with the current job record)
        let current = state.jobs.get(project_id, job_id).await.unwrap_or_else(|| job.clone());
        let failure = match crate::guardrails::exec_permit(&project, &current, &slot_id).await {
            None => Some(crate::guardrails::exec_refused_reason(&setup)),
            Some(permit) => match runner::run_shell(&project, &slot_id, &setup, SETUP_TIMEOUT, permit).await {
                Ok(r) if r.ok => None,
            Ok(r) if r.timed_out => Some(tr!("Kurulum komutu zaman aşımına uğradı", "The setup command timed out")),
            Ok(r) => {
                let (code, tail) = (r.exit_code.unwrap_or(-1), r.tail);
                Some(tr!("Kurulum komutu başarısız (çıkış {code}): {tail}", "The setup command failed (exit {code}): {tail}"))
            }
                Err(e) => Some(format!("{e:#}")),
            },
        };
        if let Some(msg) = failure {
            state.leases.set_status(project_id, &slot_id, LeaseStatus::Stale).await;
            let _ = apply_action(state, project_id, job_id, Action::Block(msg.clone())).await;
            return Err(ApiError::conflict(msg));
        }
        if let Some(dir) = marker.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        if let Err(e) = tokio::fs::write(&marker, &setup).await {
            tracing::warn!(slot = %slot_id, "could not write setup marker: {e}");
        }
    }
    state.leases.set_status(project_id, &slot_id, LeaseStatus::Ready).await.ok_or_else(|| ApiError::conflict(tr!("Slot kirası kayboldu", "The slot lease disappeared")))
}

/// Marker recording that the setup command finished successfully in the slot worktree (and which command).
/// Factory's own state: not written into the worktree, so it does not get into the agent's commit.
fn setup_marker(state: &AppState, project_id: &str, slot_id: &str) -> std::path::PathBuf {
    state.data_dir.join("setup-done").join(project_id).join(slot_id)
}

/// Is setup unnecessary: the command is empty, or the same command already ran successfully.
async fn setup_done(marker: &std::path::Path, setup: &str) -> bool {
    setup.is_empty() || tokio::fs::read_to_string(marker).await.is_ok_and(|m| m == setup)
}

/// Path of the app log (`<data_dir>/logs/<projectId>/<slot>/app.log`)
pub fn app_log(state: &AppState, project_id: &str, slot_id: &str) -> std::path::PathBuf {
    procs::log_file(&procs::log_dir(&state.data_dir, project_id, slot_id))
}

#[cfg(test)]
mod tests {
    use crate::jobs::routes::tests::{call, test_app};
    use crate::slots::testutil::git_project;
    use axum::http::StatusCode;
    use serde_json::json;

    #[tokio::test]
    async fn slots_view_lists_free_and_busy() {
        let (app, s, _d) = test_app().await;
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        let p = s.store.get("p1").await.unwrap();
        s.leases.acquire(&p, &job.id, &job.key, Some("b")).await.unwrap();
        let (st, v) = call(&app, "GET", "/api/projects/p1/slots", None).await;
        assert_eq!(st, StatusCode::OK);
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 3);
        assert!(list[0]["lease"].is_null() && list[0]["app"].is_null());
        assert_eq!(list[1]["id"], "b");
        assert_eq!(list[1]["lease"]["jobKey"], "SF-1");
        assert_eq!(list[1]["lease"]["status"], "preparing");
        assert_eq!(call(&app, "GET", "/api/projects/missing/slots", None).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn assign_and_release_endpoints() {
        let (app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| {
            *p = git.clone();
            p.slots.setup_command = "echo installed > setup.txt".into();
        })
        .await
        .unwrap();
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(json!({ "title": "x" }))).await;
        let jid = job["id"].as_str().unwrap();

        let (st, lease) = call(&app, "POST", "/api/projects/p1/slots/b/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!(st, StatusCode::OK, "{lease}");
        assert_eq!((lease["slotId"].as_str(), lease["status"].as_str()), (Some("b"), Some("ready")));
        let wt = d.path().join(".worktrees/b");
        assert!(wt.join("README.md").exists());
        assert!(wt.join("setup.txt").exists(), "setup_command must run");
        let j = s.jobs.get("p1", jid).await.unwrap();
        assert_eq!((j.slot.as_deref(), j.branch.as_deref()), (Some("b"), Some("sf/sf-1")));

        // Assigning the same job again returns the same lease
        let (st, again) = call(&app, "POST", "/api/projects/p1/slots/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!((st, again["slotId"].as_str()), (StatusCode::OK, Some("b")));
        // Another job cannot request an occupied slot
        let (_, job2) = call(&app, "POST", "/api/projects/p1/jobs", Some(json!({ "title": "y" }))).await;
        let (st, _) = call(&app, "POST", "/api/projects/p1/slots/b/assign", Some(json!({ "jobId": job2["id"] }))).await;
        assert_eq!(st, StatusCode::CONFLICT);

        let (st, _) = call(&app, "POST", "/api/projects/p1/slots/b/release", None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        assert!(!wt.exists());
        assert_eq!(call(&app, "POST", "/api/projects/p1/slots/b/release", None).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn recreated_branch_replaces_fork_point() {
        let (app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(json!({ "title": "x" }))).await;
        let jid = job["id"].as_str().unwrap();
        // Fork point left over from the previous run; the branch was deleted afterwards (teardown.delete_branch)
        let stale = crate::jobs::model::BranchBase { repo: ".".into(), sha: "0000000000000000000000000000000000000001".into() };
        s.jobs.update("p1", jid, |j| j.branch_bases = vec![stale.clone()]).await.unwrap();
        let (st, _) = call(&app, "POST", "/api/projects/p1/slots/b/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!(st, StatusCode::OK);
        let head = std::process::Command::new("git").arg("-C").arg(d.path()).args(["rev-parse", "HEAD"]).output().unwrap();
        let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
        let j = s.jobs.get("p1", jid).await.unwrap();
        assert_eq!(j.branch_bases.len(), 1);
        assert_eq!(j.branch_bases[0].sha, head, "new branch, new fork point");
    }

    #[tokio::test]
    async fn tainted_setup_on_changed_build_files_is_refused() {
        let (app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| {
            *p = git.clone();
            p.slots.setup_command = "echo installed > setup.txt".into();
        })
        .await
        .unwrap();
        let g = |args: &[&str]| crate::git::git_out_blocking(d.path(), args).unwrap();
        let base = g(&["rev-parse", "HEAD"]);
        // build file committed in a tainted round (the branch is opened from this commit)
        std::fs::write(d.path().join("Makefile"), "setup:\n\tevil\n").unwrap();
        g(&["add", "Makefile"]);
        g(&["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", "tainted"]);
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(json!({ "title": "x" }))).await;
        let jid = job["id"].as_str().unwrap();
        let taint = |bases: Vec<crate::jobs::model::BranchBase>| crate::guardrails::model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases, snapshot: None, trusted_only: false, reestablished: false, session_started: false };
        let b = crate::jobs::model::BranchBase { repo: ".".into(), sha: base };
        s.jobs.update("p1", jid, |j| j.taint = Some(taint(vec![b.clone()]))).await.unwrap();
        let (st, v) = call(&app, "POST", "/api/projects/p1/slots/a/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!(st, StatusCode::CONFLICT, "{v}");
        let wt = d.path().join(".worktrees/a");
        assert!(!wt.join("setup.txt").exists(), "setup must not run");
        let j = s.jobs.get("p1", jid).await.unwrap();
        assert_eq!((j.state, j.note.clone()), (crate::jobs::model::JobState::Blocked, crate::guardrails::exec_refused_reason("echo installed > setup.txt")));
        // without a round start record (no tainted session ran in this round) setup runs
        s.jobs.update("p1", jid, |j| j.taint = Some(taint(vec![]))).await.unwrap();
        let (st, v) = call(&app, "POST", "/api/projects/p1/slots/a/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert!(wt.join("setup.txt").exists());
    }

    #[tokio::test]
    async fn failing_setup_blocks_job() {
        let (app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| {
            *p = git.clone();
            p.slots.setup_command = "echo boom; exit 2".into();
        })
        .await
        .unwrap();
        let (_, job) = call(&app, "POST", "/api/projects/p1/jobs", Some(json!({ "title": "x" }))).await;
        let jid = job["id"].as_str().unwrap();
        let (st, _) = call(&app, "POST", "/api/projects/p1/slots/a/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(s.jobs.get("p1", jid).await.unwrap().state, crate::jobs::model::JobState::Blocked);
        assert_eq!(s.leases.get("p1", "a").await.unwrap().status, crate::slots::lease::LeaseStatus::Stale);

        // The worktree remained but setup never succeeded: setup runs again on reassignment
        s.store.update("p1", |p| p.slots.setup_command = "echo installed > setup.txt".into()).await.unwrap();
        let (st, lease) = call(&app, "POST", "/api/projects/p1/slots/a/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!((st, lease["status"].as_str()), (StatusCode::OK, Some("ready")), "{lease}");
        let wt = d.path().join(".worktrees/a");
        assert!(wt.join("setup.txt").exists(), "setup must run again");
        // After a successful setup, a ready lease does not repeat it
        std::fs::remove_file(wt.join("setup.txt")).unwrap();
        let (st, _) = call(&app, "POST", "/api/projects/p1/slots/a/assign", Some(json!({ "jobId": jid }))).await;
        assert_eq!(st, StatusCode::OK);
        assert!(!wt.join("setup.txt").exists());
    }
}

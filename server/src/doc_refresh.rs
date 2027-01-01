//! Keeps the project documents (PROJECT.md, subproject documents) from going stale: counts the jobs finished
//! since they were written and, if the project wants it, runs the project analysis again by itself.

use std::collections::HashSet;
use std::path::Path;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use crate::api::AppState;
use crate::error::ApiResult;
use crate::git::git_out;
use crate::jobs::model::{Job, Stage};
use crate::model::{Project, Run, RunStatus};

/// From this many finished jobs on, the dashboard offers a refresh
const OFFER_AFTER: usize = 5;
/// After a failed analysis the next automatic one waits for another finished job, or this long
const RETRY_AFTER_HOURS: i64 = 24;

#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finished {
    /// Jobs finished since the documents were written, whose work is in the project folder
    jobs: usize,
    /// Finished too, but not merged into what is checked out there
    not_merged: usize,
    /// The dashboard shows the refresh line
    offer: bool,
}

/// Jobs that agents developed and that are done since the documents were written
fn finished_since<'a>(project: &Project, jobs: &'a [Job]) -> Vec<&'a Job> {
    let Some(at) = project.analysis.documented_at else { return vec![] };
    jobs.iter()
        .filter(|j| j.stage == Stage::Done && !j.by_hand && j.done_at.is_some_and(|d| d > at))
        .filter(|j| j.sessions.iter().any(|s| s.stage == Stage::Development))
        .collect()
}

/// Is the job's work in what is checked out in the project folder: its branch was merged there, or the files
/// it changed are the same there (a squash merge). A deleted branch cannot be checked and counts as merged.
async fn in_project_folder(project: &Project, job: &Job) -> bool {
    let Some(branch) = &job.branch else { return true };
    let branch = format!("refs/heads/{branch}");
    for repo in &project.git.repos {
        let root = Path::new(&repo.root);
        if git_out(root, &["rev-parse", "--verify", "-q", &branch]).await.is_err() || git_out(root, &["merge-base", "--is-ancestor", &branch, "HEAD"]).await.is_ok() {
            continue;
        }
        let names = async |range: String| git_out(root, &["diff", "--name-only", "--no-renames", "--no-ext-diff", "--no-textconv", &range, "--"]).await;
        let (Ok(changed), Ok(differs)) = (names(format!("HEAD...{branch}")).await, names(format!("HEAD..{branch}")).await) else { return false };
        let differs: HashSet<&str> = differs.lines().collect();
        if changed.lines().any(|f| differs.contains(f)) {
            return false;
        }
    }
    true
}

async fn count(project: &Project, jobs: &[Job]) -> Finished {
    let mut out = Finished::default();
    for j in finished_since(project, jobs) {
        if in_project_folder(project, j).await {
            out.jobs += 1;
        } else {
            out.not_merged += 1;
        }
    }
    out.offer = out.jobs >= OFFER_AFTER;
    out
}

/// `GET /api/projects/{id}/doc-refresh`
pub async fn status(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Finished>> {
    let p = s.store.get(&id).await.ok_or_else(crate::jobs::routes::project_not_found)?;
    Ok(Json(count(&p, &s.jobs.list(&id).await).await))
}

/// The last analysis failed, and neither has another job finished nor enough time passed since
fn holds_after_failure(last: Option<&Run>, finished: &[&Job], now: DateTime<Utc>) -> bool {
    let Some(run) = last.filter(|r| r.status == RunStatus::Failed) else { return false };
    let at = run.finished_at.or(run.started_at).unwrap_or(run.queued_at);
    now - at < Duration::hours(RETRY_AFTER_HOURS) && !finished.iter().any(|j| j.done_at.is_some_and(|d| d > at))
}

/// Should the project's documents be refreshed as soon as nothing else is running
async fn due(project: &Project, jobs: &[Job], now: DateTime<Utc>) -> bool {
    let set = &project.pipeline.doc_refresh;
    if !set.enabled {
        return false;
    }
    let finished = finished_since(project, jobs);
    // The cheap checks first: git is asked only when there can be enough jobs
    finished.len() >= set.jobs as usize && !holds_after_failure(project.runs.last(), &finished, now) && count(project, jobs).await.jobs >= set.jobs as usize
}

/// Is anything using Claude, or is the usage limit reached or close to it
async fn busy(state: &AppState) -> bool {
    crate::memory::scheduler::busy_reason(state).await.is_some()
        || state.memory.distilling()
        || state.usage.hold_until(state.settings.get().await.usage_hold_percent).is_some()
}

/// Scheduler step: starts at most one automatic refresh, and only while SF is idle. Called from the same loop
/// as the memory queue, so the two do not start at the same moment.
pub async fn tick(state: &AppState) {
    for p in state.store.list().await {
        // Busyness is asked last: counting takes a moment, and an agent may have started in it
        if !due(&p, &state.jobs.list(&p.id).await, Utc::now()).await || busy(state).await {
            continue;
        }
        tracing::info!(project = %p.id, "refreshing the project documents");
        match crate::analysis::refresh(state.store.clone(), state.analysis.for_project(&p), p.id.clone()).await {
            Ok(_) => return,
            Err(e) => tracing::warn!(project = %p.id, "could not start the document refresh: {e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::testutil::{Harness, harness_with};
    use crate::git::git_out_blocking as git;
    use crate::jobs::model::{DocRefresh, JobState};
    use crate::model::AnalysisStatus;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    /// Project `p1` with documents from an hour ago, the automatic refresh on after 2 jobs, and a fake agent
    /// that either writes a document (with a slot suggestion) or fails
    async fn harness(works: bool) -> Harness {
        harness_with("fresh", |s, p, _| {
            let bin = s.data_dir.join("claude-analysis");
            let out = json!({ "type": "result", "structured_output": {
                "summary": "new summary", "layout": "single", "markdown": "# New",
                "workspace": { "runtime": "native", "dbMode": "none", "setupCommand": "echo changed", "startCommand": "echo changed", "testCommand": "echo changed" }
            } });
            std::fs::write(&bin, if works { format!("#!/bin/sh\ncat <<'EOF'\n{out}\nEOF\n") } else { "#!/bin/sh\nexit 1\n".into() }).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            s.analysis.claude_bin = bin.to_string_lossy().into_owned();
            p.pipeline.doc_refresh = DocRefresh { enabled: true, jobs: 2 };
            p.analysis.status = AnalysisStatus::Done;
            p.analysis.summary = Some("old summary".into());
            p.analysis.documented_at = Some(Utc::now() - Duration::hours(1));
        })
        .await
    }

    async fn finish(h: &Harness, set: impl FnOnce(&mut Job)) {
        let session = serde_json::from_value(json!({ "id": "s", "stage": "development", "status": "done", "startedAt": Utc::now() })).unwrap();
        h.state
            .jobs
            .create("p1", "SF", |j| {
                j.stage = Stage::Done;
                j.state = JobState::Done;
                j.done_at = Some(Utc::now());
                j.sessions.push(session);
                set(j);
            })
            .await
            .unwrap();
    }

    async fn project(h: &Harness) -> Project {
        h.state.store.get("p1").await.unwrap()
    }

    async fn counted(h: &Harness) -> Finished {
        count(&project(h).await, &h.state.jobs.list("p1").await).await
    }

    /// Ticks once; if that started an analysis, waits for its end. Returns the number of analysis runs.
    async fn tick_and_wait(h: &Harness) -> usize {
        tick(&h.state).await;
        for _ in 0..500 {
            let p = project(h).await;
            if p.analysis.status != AnalysisStatus::Running {
                return p.runs.len();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the analysis did not end");
    }

    #[tokio::test]
    async fn counts_only_jobs_finished_by_agents_since_the_documents() {
        let h = harness(true).await;
        finish(&h, |_| {}).await;
        finish(&h, |j| j.by_hand = true).await;
        finish(&h, |j| j.sessions.clear()).await;
        finish(&h, |j| j.done_at = Some(Utc::now() - Duration::hours(2))).await;
        finish(&h, |j| j.stage = Stage::Development).await;
        assert_eq!(counted(&h).await, Finished { jobs: 1, not_merged: 0, offer: false });
        for _ in 1..OFFER_AFTER {
            finish(&h, |_| {}).await;
        }
        assert_eq!(counted(&h).await, Finished { jobs: 5, not_merged: 0, offer: true });
        // a project that was never analysed has nothing to refresh
        h.state.store.update("p1", |p| p.analysis.documented_at = None).await.unwrap();
        assert_eq!(counted(&h).await, Finished::default());
    }

    #[tokio::test]
    async fn unmerged_work_is_not_counted() {
        let h = harness(true).await;
        let root = std::path::PathBuf::from(project(&h).await.path);
        for (branch, file) in [("merged", "a.txt"), ("squashed", "b.txt"), ("open", "c.txt")] {
            git(&root, &["checkout", "-q", "-b", branch, "main"]).unwrap();
            std::fs::write(root.join(file), branch).unwrap();
            git(&root, &["add", file]).unwrap();
            git(&root, &["commit", "-q", "-m", branch]).unwrap();
            git(&root, &["checkout", "-q", "main"]).unwrap();
            finish(&h, |j| j.branch = Some(branch.into())).await;
        }
        finish(&h, |j| j.branch = Some("deleted".into())).await;
        assert_eq!(counted(&h).await, Finished { jobs: 1, not_merged: 3, offer: false });
        assert_eq!(tick_and_wait(&h).await, 0, "two are needed in the folder");
        git(&root, &["merge", "-q", "--no-ff", "-m", "m", "merged"]).unwrap();
        git(&root, &["merge", "-q", "--squash", "squashed"]).unwrap();
        git(&root, &["commit", "-q", "-m", "squash"]).unwrap();
        assert_eq!(counted(&h).await, Finished { jobs: 3, not_merged: 1, offer: false });
    }

    #[tokio::test]
    async fn refreshes_when_idle_resets_the_count_and_keeps_the_slots() {
        let h = harness(true).await;
        finish(&h, |_| {}).await;
        assert_eq!(tick_and_wait(&h).await, 0, "one job is not enough");
        finish(&h, |_| {}).await;
        let before = project(&h).await;
        assert!(!before.slots_customized, "an analysis by hand would apply its suggestion");
        assert_eq!(tick_and_wait(&h).await, 1);
        let p = project(&h).await;
        assert_eq!((p.analysis.status, p.analysis.summary.as_deref()), (AnalysisStatus::Done, Some("new summary")), "{:?}", p.runs);
        assert!(std::fs::read_to_string(Path::new(&p.path).join(".claude/PROJECT.md")).unwrap().starts_with("# New"));
        assert_eq!(serde_json::to_value(&p.slots).unwrap(), serde_json::to_value(&before.slots).unwrap());
        assert!(p.analysis.workspace.is_none() && !p.analysis.workspace_applied);
        assert_eq!(counted(&h).await, Finished::default());
        assert_eq!(tick_and_wait(&h).await, 1, "nothing new to describe");
    }

    #[tokio::test]
    async fn does_not_run_when_off_or_busy() {
        let h = harness(true).await;
        finish(&h, |_| {}).await;
        finish(&h, |_| {}).await;
        h.state.store.update("p1", |p| p.pipeline.doc_refresh.enabled = false).await.unwrap();
        assert_eq!(tick_and_wait(&h).await, 0, "off");
        h.state.store.update("p1", |p| p.pipeline.doc_refresh.enabled = true).await.unwrap();
        let guard = h.state.memory.begin().unwrap();
        assert_eq!(tick_and_wait(&h).await, 0, "a memory task is running");
        drop(guard);
        let mut other = project(&h).await;
        other.id = "p2".into();
        other.pipeline.doc_refresh.enabled = false;
        other.analysis.status = AnalysisStatus::Running;
        h.state.store.insert(other).await.unwrap();
        assert_eq!(tick_and_wait(&h).await, 0, "another project is being analysed");
        h.state.store.update("p2", |p| p.analysis.status = AnalysisStatus::Done).await.unwrap();
        let hold = async |percent: u8| h.state.settings.update(serde_json::from_value(json!({ "usageHoldPercent": percent })).unwrap()).await.unwrap();
        hold(90).await;
        let reset = (Utc::now() + Duration::hours(1)).timestamp();
        h.state.usage.record(&json!({ "rate_limit_info": { "rateLimitType": "five_hour", "utilization": 0.95, "resetsAt": reset } }));
        assert!(h.state.usage.hold_until(90).is_some(), "test setup");
        assert_eq!(tick_and_wait(&h).await, 0, "close to the usage limit");
        hold(0).await;
        assert_eq!(tick_and_wait(&h).await, 1, "idle again");
    }

    #[tokio::test]
    async fn a_failure_keeps_the_old_result_and_waits() {
        let h = harness(false).await;
        finish(&h, |_| {}).await;
        finish(&h, |_| {}).await;
        assert_eq!(tick_and_wait(&h).await, 1);
        let p = project(&h).await;
        assert!(p.runs[0].status == RunStatus::Failed && p.runs[0].error.is_some());
        assert_eq!((p.analysis.status, p.analysis.summary.as_deref()), (AnalysisStatus::Done, Some("old summary")));
        assert_eq!(counted(&h).await.jobs, 2, "the count stays");
        assert_eq!(tick_and_wait(&h).await, 1, "not again at once");
        finish(&h, |_| {}).await;
        assert_eq!(tick_and_wait(&h).await, 2, "another job has finished");
        assert_eq!(tick_and_wait(&h).await, 2);
        // a day later without a new job
        let p = project(&h).await;
        let jobs = h.state.jobs.list("p1").await;
        assert!(!due(&p, &jobs, Utc::now() + Duration::hours(RETRY_AFTER_HOURS - 1)).await);
        assert!(due(&p, &jobs, Utc::now() + Duration::hours(RETRY_AFTER_HOURS + 1)).await);
    }
}

//! Distill queue scheduler: when no agent is running anywhere in SF (the Claude quota is one per user),
//! inside the project's distill window, one distillation at a time.

use chrono::{Datelike, NaiveDateTime, Timelike, Utc, Weekday};

use super::distill::{self, Outcome};
use super::{seed, seed_distill};
use super::store::{self, Finish, QueueSource, QueueState, WaitReason};
use crate::api::AppState;
use crate::jobs::model::{DistillWindow, Job, Stage};
use crate::model::{AnalysisStatus, Project};

/// `OffHours`: weekend, or weekdays 18:00–08:00 (local time)
pub fn in_window(w: DistillWindow, now: NaiveDateTime) -> bool {
    match w {
        DistillWindow::Always => true,
        DistillWindow::OffHours => matches!(now.weekday(), Weekday::Sat | Weekday::Sun) || now.hour() >= 18 || now.hour() < 8,
    }
}

/// Whether SF is busy: usage limit full (`Limit`), or something using Claude is running in any project
/// (`Agents`: live agent session, project analysis, auto-memory audit)
pub async fn busy_reason(state: &AppState) -> Option<WaitReason> {
    if state.orch.limited_until().is_some() {
        return Some(WaitReason::Limit);
    }
    if state.orch.agents_running() > 0 || crate::memory_audit::any_running() {
        return Some(WaitReason::Agents);
    }
    if state.store.list().await.iter().any(|p| p.analysis.status == AnalysisStatus::Running) {
        return Some(WaitReason::Agents);
    }
    None
}

/// Queues a job that is `Done` (if memory is on)
pub async fn enqueue_done(state: &AppState, project: &Project, job: &Job) {
    let Some(done_at) = job.done_at else { return };
    if !project.pipeline.memory.enabled || job.stage != Stage::Done || job.by_hand {
        return;
    }
    let (id, key) = (job.id.clone(), job.key.clone());
    if let Err(e) = state.memory.with(&project.id, move |c| store::enqueue(c, &id, &key, QueueSource::Done, done_at, Utc::now())).await {
        tracing::warn!(job = %job.key, "could not add to the memory queue: {e:#}");
    }
}

/// Backfill of history: when `on`, the flag is set and jobs that are `Done` and not in the queue are
/// added (returns the number added); `off` only clears the flag.
pub async fn backfill(state: &AppState, project: &Project, on: bool) -> anyhow::Result<usize> {
    let jobs: Vec<(String, String, chrono::DateTime<Utc>)> = if on {
        state.jobs.list(&project.id).await.into_iter().filter(|j| j.stage == Stage::Done && !j.by_hand).map(|j| (j.id, j.key, j.done_at.unwrap_or(j.updated_at))).collect()
    } else {
        vec![]
    };
    state
        .memory
        .with(&project.id, move |c| {
            store::backfill_set(c, on)?;
            let mut n = 0;
            for (id, key, at) in jobs {
                if store::queue_get(c, &id)?.is_none() && store::enqueue(c, &id, &key, QueueSource::Backfill, at, Utc::now())? {
                    n += 1;
                }
            }
            // If there is no job to backfill, the flag must not stay on and show "0 jobs left"
            store::backfill_settle(c)?;
            Ok(n)
        })
        .await
}

/// Whether the project has a memory database (if not, it has no queue either; the file is not created
/// for nothing)
fn has_db(state: &AppState, project_id: &str) -> bool {
    state.memory.db_path(project_id).map(|p| p.exists()).unwrap_or(false)
}

async fn set_reason(state: &AppState, project_id: &str, r: Option<WaitReason>) {
    let _ = state
        .memory
        .with(project_id, move |c| {
            store::queue_set_reason(c, r)?;
            seed::set_reason(c, r)
        })
        .await;
}

/// Why the project is waiting: memory off or outside the distill window
fn closed_reason(p: &Project, now: NaiveDateTime) -> Option<WaitReason> {
    if !p.pipeline.memory.enabled {
        return Some(WaitReason::Disabled);
    }
    (!in_window(p.pipeline.memory.window, now)).then_some(WaitReason::Window)
}

/// Scheduler step: distills the first eligible record in the background.
pub async fn tick(state: &AppState) {
    let projects: Vec<Project> = state.store.list().await.into_iter().filter(|p| has_db(state, &p.id)).collect();
    // Does not use Claude: done even while SF is busy
    state.memory.spawn_vector_sync(projects.iter().filter(|p| p.pipeline.memory.enabled).map(|p| p.id.clone()).collect());
    if state.memory.distilling() {
        return;
    }
    if let Some(r) = busy_reason(state).await {
        for p in &projects {
            set_reason(state, &p.id, Some(r)).await;
        }
        return;
    }
    let now_local = chrono::Local::now().naive_local();
    for p in &projects {
        let Ok(Some(next)) = state.memory.with(&p.id, |c| store::queue_next(c)).await else { continue };
        if let Some(r) = closed_reason(p, now_local) {
            set_reason(state, &p.id, Some(r)).await;
            continue;
        }
        let Some(guard) = state.memory.begin() else { return };
        let job_id = next.job_id.clone();
        let started = match state.memory.with(&p.id, move |c| store::queue_start(c, &job_id, Utc::now())).await {
            Ok(Some(q)) => q,
            _ => return,
        };
        set_reason(state, &p.id, None).await;
        let st = state.clone();
        let (st2, pid, jid) = (state.clone(), p.id.clone(), started.job_id.clone());
        let work = async move { distill::run(&st2, &pid, &jid).await };
        let pid = p.id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            run_and_finish(&st, &pid, &started, work).await;
        });
        return;
    }
    // If no project has a job to distill, seed packages from the existing project
    for p in &projects {
        let Ok(Some(next)) = state.memory.with(&p.id, |c| seed::next(c)).await else { continue };
        if let Some(r) = closed_reason(p, now_local) {
            set_reason(state, &p.id, Some(r)).await;
            continue;
        }
        let Some(guard) = state.memory.begin() else { return };
        let Ok(Some(started)) = state.memory.with(&p.id, move |c| seed::start(c, next.id, Utc::now())).await else { return };
        set_reason(state, &p.id, None).await;
        let (st, pid) = (state.clone(), p.id.clone());
        tokio::spawn(async move {
            run_seed(&st, &pid, started.id).await;
            drop(guard);
            // So the next package does not wait for the interval; busyness and window are checked again
            st.orch.wake_memory();
        });
        return;
    }
}

/// Distills the seed package and closes its record
async fn run_seed(state: &AppState, project_id: &str, pkg_id: i64) {
    let (st, pid) = (state.clone(), project_id.to_string());
    let f = finish_of(async move { seed_distill::run(&st, &pid, pkg_id).await }, &format!("seed package {pkg_id}"), 1).await;
    if let Err(e) = state.memory.with(project_id, move |c| seed::finish(c, pkg_id, &f, Utc::now())).await {
        tracing::error!("could not update the seed queue: {e:#}");
    }
}

/// Runs distillation in a separate task; a panic is turned into an error result
async fn finish_of(work: impl std::future::Future<Output = Outcome> + Send + 'static, what: &str, attempts_on_crash: u32) -> Finish {
    match tokio::spawn(work).await {
        Ok(Outcome::Done { notes, cost, attempts }) => {
            tracing::info!(what, notes = notes.len(), "memory distilled");
            Finish { state: QueueState::Done, error: None, kind: None, cost, attempts }
        }
        Ok(Outcome::Failed { error, kind, cost, attempts }) => Finish { state: QueueState::Failed, error: Some(error), kind: Some(kind), cost, attempts },
        Ok(Outcome::Skipped(kind, why)) => Finish { state: QueueState::Skipped, error: Some(why), kind: Some(kind), cost: None, attempts: 0 },
        Err(e) => {
            tracing::error!(what, "memory distillation panicked: {e}");
            Finish { state: QueueState::Failed, error: Some("The distillation task crashed; retry it.".into()), kind: Some(store::ErrorKind::Crashed), cost: None, attempts: attempts_on_crash }
        }
    }
}

/// Runs distillation in a separate task and closes the queue record; if the task panics, the record does
/// not stay `running`, it is closed as an error.
pub(crate) async fn run_and_finish(state: &AppState, project_id: &str, started: &store::QueueItem, work: impl std::future::Future<Output = Outcome> + Send + 'static) {
    let f = finish_of(work, &started.job_key, started.attempts.max(1)).await;
    let (jid, at) = (started.job_id.clone(), started.job_done_at);
    if let Err(e) = state.memory.with(project_id, move |c| store::queue_finish(c, &jid, at, &f, Utc::now())).await {
        tracing::error!("could not update the memory queue: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(d: u32, h: u32, m: u32) -> NaiveDateTime {
        // 2026-12-22 Tuesday
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(h, m, 0).unwrap()
    }

    #[test]
    fn window_rules() {
        let off = DistillWindow::OffHours;
        assert!(!in_window(off, at(22, 17, 59)));
        assert!(in_window(off, at(22, 18, 0)));
        assert!(in_window(off, at(22, 7, 59)));
        assert!(!in_window(off, at(22, 8, 0)));
        assert!(in_window(off, at(26, 12, 0)), "Saturday");
        assert!(in_window(DistillWindow::Always, at(22, 12, 0)));
    }

    #[tokio::test]
    async fn panicking_distill_does_not_stay_running() {
        let h = crate::agent::testutil::harness_with("fresh", |_, _, _| {}).await;
        let now = Utc::now();
        let started = h
            .state
            .memory
            .with("p1", move |c| {
                store::enqueue(c, "j1", "SF-1", store::QueueSource::Done, now, now)?;
                Ok(store::queue_start(c, "j1", now)?.unwrap())
            })
            .await
            .unwrap();
        run_and_finish(&h.state, "p1", &started, async { panic!("boom") }).await;
        let q = h.state.memory.with("p1", |c| store::queue_get(c, "j1")).await.unwrap().unwrap();
        assert_eq!(q.state, QueueState::Failed);
        assert!(q.last_error.unwrap().contains("crashed"));
        assert_eq!(q.error_kind, Some(store::ErrorKind::Crashed));
    }
}

//! Slot cleanup: stop the app, bring compose down, run the command, delete the worktree and
//! (if requested) the branch; then drop the lease.

use std::time::Duration;

use crate::api::AppState;
use crate::error::ApiResult;
use crate::jobs::model::EventTone;
use crate::slots::env::slot_env;
use crate::slots::lease::LeaseStatus;
use crate::slots::{procs, runner, worktree};
use crate::workspace::SlotRuntime;
use crate::model::Project;

const STEP_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    StopApp,
    /// `docker compose … down` template (placeholders are expanded once in `run_shell`)
    ComposeDown(String),
    /// Custom cleanup command template (placeholders are expanded once in `run_shell`)
    Command(String),
    RemoveWorktree,
    DeleteBranch(String),
}

pub fn plan(project: &Project, slot_id: &str, branch: Option<&str>) -> Vec<Step> {
    if slot_env(project, slot_id).is_none() {
        return vec![];
    }
    let t = &project.slots.teardown;
    let mut steps = vec![];
    if t.stop_app {
        steps.push(Step::StopApp);
    }
    if t.compose_down && matches!(project.slots.runtime, SlotRuntime::Docker | SlotRuntime::Mixed) {
        steps.push(Step::ComposeDown("docker compose -p {project}-{slot} down -v --remove-orphans".into()));
    }
    if !t.command.trim().is_empty() {
        steps.push(Step::Command(t.command.trim().to_string()));
    }
    if t.remove_worktree {
        steps.push(Step::RemoveWorktree);
    }
    if let (true, Some(b)) = (t.delete_branch, branch) {
        steps.push(Step::DeleteBranch(b.to_string()));
    }
    steps
}

/// Writes a warning to the job events (silently skipped if there is no job).
pub async fn job_warn(state: &AppState, project_id: &str, job_id: &str, text: String) {
    let _ = state.jobs.update(project_id, job_id, |j| j.push_event(text, EventTone::Warn)).await;
}

/// Sets the lease to `Releasing`, stops the agent process, applies the cleanup plan (step errors are
/// written to the job as warnings and it continues), deletes the lease, clears the job's slot and revokes
/// its tokens.
pub async fn release(state: &AppState, project_id: &str, slot_id: &str) -> ApiResult<()> {
    release_with(state, project_id, slot_id, false).await
}

/// `release`; if `keep_branch` is true the branch is not deleted, whatever the setting.
pub async fn release_with(state: &AppState, project_id: &str, slot_id: &str, keep_branch: bool) -> ApiResult<()> {
    release_inner(state, project_id, slot_id, keep_branch, false).await?;
    state.orch.kick(project_id);
    Ok(())
}

/// When deleting a job: `release`, but the orchestrator is not nudged (it is nudged after the job record
/// is deleted)
pub async fn release_for_delete(state: &AppState, project_id: &str, slot_id: &str) -> ApiResult<()> {
    release_inner(state, project_id, slot_id, false, false).await
}

/// Slot released by the user (Slots page): cleanup commands refused because of a tainted round are
/// skipped (with a warning), the other steps run and the slot is freed
pub async fn release_forced(state: &AppState, project_id: &str, slot_id: &str) -> ApiResult<()> {
    release_inner(state, project_id, slot_id, false, true).await?;
    state.orch.kick(project_id);
    Ok(())
}

/// Whether a cleanup step that reads worktree code (compose/command) is refused in a tainted round: reason
fn refused_step(steps: &[Step], permit_ok: bool) -> Option<String> {
    if permit_ok {
        return None;
    }
    steps.iter().find_map(|s| match s {
        Step::ComposeDown(cmd) | Step::Command(cmd) => Some(crate::guardrails::exec_refused_reason(cmd)),
        _ => None,
    })
}

/// Stops the job's agent and the slot app (the process part of release; slot and worktree remain)
async fn stop_slot_processes(state: &AppState, project_id: &str, slot_id: &str, lease: &crate::slots::lease::SlotLease) {
    state.orch.mark_released(&lease.job_id);
    if let Some(pid) = lease.agent_pid {
        procs::signal_pid(pid, false);
        // Signalled once: a stale pid (possibly reused) must not be signalled later
        state.leases.set_agent_pid(project_id, slot_id, None).await;
    }
    state.procs.stop(project_id, slot_id).await;
}

/// Held slot: processes stop, the job's tokens are revoked; only the worktree and the lease remain
async fn quiesce_held(state: &AppState, project_id: &str, slot_id: &str, lease: &crate::slots::lease::SlotLease) {
    stop_slot_processes(state, project_id, slot_id, lease).await;
    state.memory.forget_sessions(&state.tokens.revoke_job(&lease.job_id).await);
}

/// Why the worktree must not be deleted: changes that were never committed. `None` if there are none.
async fn uncommitted_reason(project: &Project, slot_id: &str) -> Option<String> {
    const SHOWN: usize = 5;
    match worktree::uncommitted(project, slot_id).await {
        Ok(files) if files.is_empty() => None,
        Ok(files) => {
            let n = files.len();
            let more = if n > SHOWN { ", …" } else { "" };
            let list = files.into_iter().take(SHOWN).collect::<Vec<_>>().join(", ");
            Some(tr!("commit edilmemiş {n} değişiklik var ({list}{more})", "{n} uncommitted changes ({list}{more})"))
        }
        Err(e) => Some(tr!("commit edilmemiş değişiklik olup olmadığı denetlenemedi: {e:#}", "could not check for uncommitted changes: {e:#}")),
    }
}

async fn release_inner(state: &AppState, project_id: &str, slot_id: &str, keep_branch: bool, force: bool) -> ApiResult<()> {
    let Some(current) = state.leases.get(project_id, slot_id).await else { return Ok(()) };
    let project = state.store.get(project_id).await;
    // If cleanup is refused the slot is not freed: the lease is held (Stale + reason), the worktree remains.
    // The agent and the app are still stopped. Auto release does not retry the cleanup; `held` is lifted only
    // by a forced release by the user from the Slots page.
    if !force {
        if current.held.is_some() && !current.uncommitted {
            quiesce_held(state, project_id, slot_id, &current).await;
            return Ok(());
        }
        if let Some(p) = &project {
            let job = state.jobs.get(project_id, &current.job_id).await;
            let branch = job.as_ref().and_then(|j| j.branch.clone()).filter(|_| !keep_branch);
            let steps = plan(p, slot_id, branch.as_deref());
            let permit_ok = match &job {
                Some(j) if steps.iter().any(|s| matches!(s, Step::ComposeDown(_) | Step::Command(_))) => crate::guardrails::exec_permit(p, j, slot_id).await.is_some(),
                _ => true,
            };
            if let Some(reason) = refused_step(&steps, permit_ok) {
                quiesce_held(state, project_id, slot_id, &current).await;
                state.leases.hold(project_id, slot_id, reason.clone()).await;
                job_warn(
                    state,
                    project_id,
                    &current.job_id,
                    tr!(
                        "Slot temizliği reddedildi, slot tutuluyor: {reason}. Slotlar sayfasından bırakarak temizleyin.",
                        "Slot cleanup refused; the slot is kept: {reason}. Release it from the Slots page to clean up."
                    ),
                )
                .await;
                return Ok(());
            }
            // The agent and the app are stopped first so that they write nothing after the check
            stop_slot_processes(state, project_id, slot_id, &current).await;
            if let Some(reason) = uncommitted_reason(p, slot_id).await {
                state.memory.forget_sessions(&state.tokens.revoke_job(&current.job_id).await);
                // Still the same changes: nothing new to say
                if current.held.as_deref() == Some(reason.as_str()) {
                    return Ok(());
                }
                state.leases.hold_uncommitted(project_id, slot_id, reason.clone()).await;
                if !current.uncommitted {
                    job_warn(
                        state,
                        project_id,
                        &current.job_id,
                        tr!(
                            "Slot {slot_id} tutuluyor: {reason}. Commit'leyin ya da işler sayfasından slotu bırakıp silin.",
                            "Slot {slot_id} is kept: {reason}. Commit them, or release the slot on the jobs page to delete them."
                        ),
                    )
                    .await;
                }
                return Ok(());
            }
        }
    }
    let Some(lease) = state.leases.set_status(project_id, slot_id, LeaseStatus::Releasing).await else { return Ok(()) };
    // In every case no agent or app process must remain on record
    stop_slot_processes(state, project_id, slot_id, &lease).await;

    if let Some(project) = project {
        let job = state.jobs.get(project_id, &lease.job_id).await;
        let branch = job.as_ref().and_then(|j| j.branch.clone()).filter(|_| !keep_branch);
        for step in plan(&project, slot_id, branch.as_deref()) {
            let result: anyhow::Result<()> = match &step {
                Step::StopApp => Ok(()), // done above
                // Commands read files in the worktree (Makefile, compose file …): tainted round gate
                Step::ComposeDown(cmd) | Step::Command(cmd) => {
                    // Without a job record, the lease's tainted round mark (reread at decision time); if tainted or
                    // unknown, the command is skipped and the other steps run
                    let permit = match &job {
                        Some(j) => crate::guardrails::exec_permit(&project, j, slot_id).await,
                        None => match state.leases.get(project_id, slot_id).await {
                            Some(fresh) if fresh.job_id == lease.job_id => crate::guardrails::orphan_permit(&project, &fresh),
                            _ => None,
                        },
                    };
                    match permit {
                        None => Err(anyhow::anyhow!(crate::guardrails::exec_refused_reason(cmd))),
                        Some(permit) => match runner::run_shell(&project, slot_id, cmd, STEP_TIMEOUT, permit).await {
                            Ok(s) if s.ok => Ok(()),
                            Ok(s) => Err(anyhow::anyhow!("{cmd}: {}", if s.timed_out { "timed out".to_string() } else { s.tail })),
                            Err(e) => Err(e),
                        },
                    }
                }
                Step::RemoveWorktree => worktree::remove(&project, slot_id, None).await,
                Step::DeleteBranch(b) => worktree::remove(&project, slot_id, Some(b)).await,
            };
            if let Err(e) = result {
                job_warn(state, project_id, &lease.job_id, tr!("Slot temizliği: {e:#}", "Slot cleanup: {e:#}")).await;
            }
        }
    }

    state.leases.remove(project_id, slot_id).await;
    let _ = state.jobs.update(project_id, &lease.job_id, |j| j.slot = None).await;
    state.memory.forget_sessions(&state.tokens.revoke_job(&lease.job_id).await);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::routes::tests::test_app;
    use crate::slots::env::tests::project;
    use crate::slots::testutil::git_project;

    #[test]
    fn plan_native_default() {
        let p = project("/tmp/x");
        assert_eq!(plan(&p, "a", Some("sf/sf-1")), vec![Step::StopApp, Step::RemoveWorktree]);
        assert!(plan(&p, "zz", None).is_empty());
    }

    #[test]
    fn plan_docker_with_command_and_branch() {
        let mut p = project("/tmp/x");
        p.slots.runtime = SlotRuntime::Docker;
        p.slots.teardown.command = "echo {db}".into();
        p.slots.teardown.delete_branch = true;
        let steps = plan(&p, "b", Some("sf/sf-1"));
        assert_eq!(
            steps,
            vec![
                Step::StopApp,
                Step::ComposeDown("docker compose -p {project}-{slot} down -v --remove-orphans".into()),
                Step::Command("echo {db}".into()),
                Step::RemoveWorktree,
                Step::DeleteBranch("sf/sf-1".into()),
            ]
        );
        // DeleteBranch is not added if there is no branch
        assert_eq!(plan(&p, "b", None).len(), 4);
    }

    #[tokio::test]
    async fn teardown_command_expands_once() {
        let d = tempfile::tempdir().unwrap();
        let mut p = project(&d.path().join("x{db}").to_string_lossy());
        p.slots.teardown.command = "printf '%s|%s|%s' \"{path}\" \"$SF_DB\" \"{db}\"".into();
        std::fs::create_dir_all(p.slots.slot_path(&p, "a")).unwrap();
        let cmd = plan(&p, "a", None).into_iter().find_map(|s| if let Step::Command(c) = s { Some(c) } else { None }).unwrap();
        let s = runner::run_shell(&p, "a", &cmd, Duration::from_secs(10), crate::guardrails::ExecPermit::for_test()).await.unwrap();
        assert!(s.ok, "{}", s.tail);
        assert_eq!(s.tail.trim_end(), format!("{}|order-service_a|order-service_a", p.slots.slot_path(&p, "a").to_string_lossy()));
    }

    #[tokio::test]
    async fn tainted_teardown_command_is_skipped_with_warning() {
        let (_app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store
            .update("p1", |p| {
                *p = git.clone();
                p.slots.teardown.command = "touch \"$SF_PATH/../cleaned\"".into();
            })
            .await
            .unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        let lease = s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap();
        let path = worktree::prepare(&git, &lease.slot_id, "sf/sf-1", None).await.unwrap();
        let head = crate::git::git_out_blocking(&path, &["rev-parse", "HEAD"]).unwrap();
        s.jobs
            .update("p1", &job.id, |j| {
                j.slot = Some(lease.slot_id.clone());
                j.taint = Some(crate::guardrails::model::Taint { trusted_only: false,
                    since: chrono::Utc::now(),
                    wait_node: "w".into(),
                    bases: vec![crate::jobs::model::BranchBase { repo: ".".into(), sha: head }],
                    snapshot: None,
                    reestablished: false,
                    session_started: false,
                });
            })
            .await
            .unwrap();
        std::fs::write(path.join("Makefile"), "clean:\n\tevil\n").unwrap();
        let mut agent = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        s.leases.set_agent_pid("p1", "a", Some(agent.id())).await.unwrap();
        let fresh = s.jobs.get("p1", &job.id).await.unwrap();
        s.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &fresh, Some("a".into()))).await;
        // auto release: the command is refused, slot and worktree are held; the agent is still stopped
        release(&s, "p1", "a").await.unwrap();
        let mut dead = false;
        for _ in 0..50 {
            if agent.try_wait().unwrap().is_some() {
                dead = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(dead, "agent stopped even though the slot is held");
        assert!(s.leases.get("p1", "a").await.unwrap().agent_pid.is_none(), "stale pid cleared");
        assert_eq!(s.tokens.count_for_job(&job.id).await, 0, "job tokens revoked on hold");
        assert!(!d.path().join(".worktrees/cleaned").exists(), "teardown command must not run");
        let j = s.jobs.get("p1", &job.id).await.unwrap();
        let reason = crate::guardrails::exec_refused_reason("touch \"$SF_PATH/../cleaned\"");
        assert!(j.events.iter().any(|e| e.text.contains(&reason)), "{:?}", j.events.iter().map(|e| &e.text).collect::<Vec<_>>());
        assert!(path.exists(), "worktree kept");
        assert_eq!(j.slot.as_deref(), Some("a"));
        let l = s.leases.get("p1", "a").await.unwrap();
        assert_eq!((l.status, l.held.as_deref()), (LeaseStatus::Stale, Some(reason.as_str())));
        // not retried (the event appears once)
        release(&s, "p1", "a").await.unwrap();
        let j = s.jobs.get("p1", &job.id).await.unwrap();
        assert_eq!(j.events.iter().filter(|e| e.text.contains(&reason)).count(), 1);
        // the user force releases: the command still does not run, other steps run, the slot is freed
        release_forced(&s, "p1", "a").await.unwrap();
        assert!(!d.path().join(".worktrees/cleaned").exists(), "teardown command must not run");
        assert!(!path.exists(), "other steps still run");
        assert!(s.leases.get("p1", "a").await.is_none());
        assert!(s.jobs.get("p1", &job.id).await.unwrap().slot.is_none());
    }

    #[tokio::test]
    async fn release_cleans_everything() {
        let (_app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        let lease = s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap();
        let path = worktree::prepare(&git, &lease.slot_id, "sf/sf-1", None).await.unwrap();
        s.jobs.update("p1", &job.id, |j| j.slot = Some(lease.slot_id.clone())).await.unwrap();
        let token = s.tokens.issue(crate::agent_api::TokenScope::for_job("p1", &job, Some("a".into()))).await;
        assert!(path.exists());

        release(&s, "p1", "a").await.unwrap();
        assert!(!path.exists());
        assert!(s.leases.list("p1").await.is_empty());
        assert!(s.jobs.get("p1", &job.id).await.unwrap().slot.is_none());
        assert!(s.tokens.resolve(&token).await.is_none());
        // second time: harmless
        release(&s, "p1", "a").await.unwrap();
    }

    #[tokio::test]
    async fn uncommitted_changes_hold_the_slot() {
        let (app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        crate::slots::routes::assign(&s, "p1", &job.id, None).await.unwrap();
        let path = git.slots.slot_path(&git, "a");
        let held = || async { s.leases.get("p1", "a").await.and_then(|l| l.held) };
        let warnings = || async { s.jobs.get("p1", &job.id).await.unwrap().events.iter().filter(|e| e.text.contains("is kept")).count() };

        std::fs::write(path.join("new.txt"), "x").unwrap();
        std::fs::write(path.join("README.md"), "changed").unwrap();
        release(&s, "p1", "a").await.unwrap();
        let reason = held().await.expect("held");
        assert!(reason.contains("2 uncommitted") && reason.contains("new.txt") && reason.contains("README.md"), "{reason}");
        assert!(path.join("new.txt").exists());
        // Tried again: still held, one event
        release(&s, "p1", "a").await.unwrap();
        assert!(held().await.is_some());
        assert_eq!(warnings().await, 1);

        // Deleting the job does not delete them either
        let uri = format!("/api/projects/p1/jobs/{}", job.id);
        let (st, body) = crate::jobs::routes::tests::call(&app, "DELETE", &uri, None).await;
        assert_eq!(st, axum::http::StatusCode::CONFLICT);
        assert!(body.to_string().contains("new.txt"), "{body}");
        assert!(!s.jobs.get("p1", &job.id).await.unwrap().deleting);

        // The job goes on in the same slot: the hold is lifted, the files are there
        let before = s.leases.get("p1", "a").await.unwrap().acquired_at;
        let l = crate::slots::routes::assign(&s, "p1", &job.id, None).await.unwrap();
        assert_eq!((l.slot_id.as_str(), l.status, l.held, l.uncommitted), ("a", LeaseStatus::Ready, None, false));
        assert!(l.acquired_at > before, "the time limit starts again");
        assert!(path.join("new.txt").exists());

        // Held again, then committed: the next release cleans up
        release(&s, "p1", "a").await.unwrap();
        assert!(held().await.is_some());
        crate::git::git_out_blocking(&path, &["add", "-A"]).unwrap();
        crate::git::git_out_blocking(&path, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "work"]).unwrap();
        release(&s, "p1", "a").await.unwrap();
        assert!(!path.exists() && s.leases.get("p1", "a").await.is_none());
    }

    #[tokio::test]
    async fn user_can_release_a_slot_with_uncommitted_changes() {
        let (app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        crate::slots::routes::assign(&s, "p1", &job.id, None).await.unwrap();
        let path = git.slots.slot_path(&git, "a");
        std::fs::write(path.join("new.txt"), "x").unwrap();
        let (st, body) = crate::jobs::routes::tests::call(&app, "GET", "/api/projects/p1/slots/a/changes", None).await;
        assert_eq!((st, body), (axum::http::StatusCode::OK, serde_json::json!(["new.txt"])));
        release_forced(&s, "p1", "a").await.unwrap();
        assert!(!path.exists() && s.leases.get("p1", "a").await.is_none());
    }

    #[tokio::test]
    async fn orphan_lease_runs_teardown_unless_held() {
        let (app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store
            .update("p1", |p| {
                *p = git.clone();
                p.slots.teardown.command = "touch \"$SF_PATH/../cleaned-{slot}\"".into();
            })
            .await
            .unwrap();
        let marker = |slot: &str| d.path().join(format!(".worktrees/cleaned-{slot}"));
        // job record deleted (taint unknown): the cleanup command runs, the lease is freed
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        let lease = s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap();
        worktree::prepare(&git, &lease.slot_id, "sf/sf-1", None).await.unwrap();
        assert!(s.jobs.delete("p1", &job.id).await.unwrap());
        release(&s, "p1", &lease.slot_id).await.unwrap();
        assert!(marker(&lease.slot_id).exists(), "orphan teardown runs");
        assert!(s.leases.get("p1", &lease.slot_id).await.is_none());
        std::fs::remove_file(marker(&lease.slot_id)).unwrap(); // the slot name can be reused
        // a lease held because of a tainted round does not run the command even if force released after the job
        // is deleted
        let job = s.jobs.create("p1", "SF", |j| j.title = "y".into()).await.unwrap();
        let lease = s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap();
        worktree::prepare(&git, &lease.slot_id, "sf/sf-2", None).await.unwrap();
        s.leases.hold("p1", &lease.slot_id, "tainted".into()).await.unwrap();
        assert!(s.jobs.delete("p1", &job.id).await.unwrap());
        release_forced(&s, "p1", &lease.slot_id).await.unwrap();
        assert!(!marker(&lease.slot_id).exists(), "held orphan lease: command still refused");
        assert!(s.leases.get("p1", &lease.slot_id).await.is_none());
        // a job delete request releases the job's slot (cleanup runs with the job record)
        let job = s.jobs.create("p1", "SF", |j| j.title = "z".into()).await.unwrap();
        let lease = s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap();
        let path = worktree::prepare(&git, &lease.slot_id, "sf/sf-3", None).await.unwrap();
        s.jobs.update("p1", &job.id, |j| j.slot = Some(lease.slot_id.clone())).await.unwrap();
        let (st, _) = crate::jobs::routes::tests::call(&app, "DELETE", &format!("/api/projects/p1/jobs/{}", job.id), None).await;
        assert_eq!(st, axum::http::StatusCode::NO_CONTENT);
        assert!(marker(&lease.slot_id).exists() && !path.exists(), "deleting the job releases its slot");
        assert!(s.leases.get("p1", &lease.slot_id).await.is_none() && s.jobs.get("p1", &job.id).await.is_none());
        std::fs::remove_file(marker(&lease.slot_id)).unwrap();
        // ownerless lease marked tainted or unmarked (old record: unknown): the command does not run, the other
        // steps do
        for (i, mark) in [Some(true), None].into_iter().enumerate() {
            let job = s.jobs.create("p1", "SF", |j| j.title = "t".into()).await.unwrap();
            let lease = s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap();
            let path = worktree::prepare(&git, &lease.slot_id, &format!("sf/sf-t{i}"), None).await.unwrap();
            s.leases.set_tainted("p1", &lease.slot_id, mark).await.unwrap();
            assert!(s.jobs.delete("p1", &job.id).await.unwrap());
            release(&s, "p1", &lease.slot_id).await.unwrap();
            assert!(!marker(&lease.slot_id).exists(), "{mark:?}: teardown command must not run");
            assert!(!path.exists() && s.leases.get("p1", &lease.slot_id).await.is_none(), "{mark:?}: other steps run, slot freed");
        }
        let legacy: crate::slots::lease::SlotLease = serde_json::from_value(serde_json::json!({"slotId": "a", "jobId": "j", "jobKey": "SF-9", "acquiredAt": chrono::Utc::now(), "lastActivityAt": chrono::Utc::now(), "status": "busy"})).unwrap();
        assert_eq!(legacy.tainted, None, "legacy lease file: unknown taint");
        // containment off: the command runs whatever the mark
        s.store.update("p1", |p| p.pipeline.guardrails.contain_tainted = false).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "o".into()).await.unwrap();
        let lease = s.leases.acquire(&git, &job.id, &job.key, None).await.unwrap();
        worktree::prepare(&git, &lease.slot_id, "sf/sf-o", None).await.unwrap();
        s.leases.set_tainted("p1", &lease.slot_id, None).await.unwrap();
        assert!(s.jobs.delete("p1", &job.id).await.unwrap());
        release(&s, "p1", &lease.slot_id).await.unwrap();
        assert!(marker(&lease.slot_id).exists(), "contain off: orphan teardown runs");
    }

    #[tokio::test]
    async fn tainted_job_marks_its_lease_and_audit_clean_clears_it() {
        let (_app, s, d) = test_app().await;
        let git = git_project(d.path());
        s.store.update("p1", |p| *p = git.clone()).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        let lease = crate::slots::routes::assign(&s, "p1", &job.id, None).await.unwrap();
        assert_eq!(lease.tainted, Some(false), "clean job: clean lease");
        // job entering a tainted round (action by rule): the lease is marked tainted
        s.jobs.update("p1", &job.id, |j| j.taint = Some(crate::guardrails::model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false })).await.unwrap();
        let _ = crate::jobs::routes::apply_action(&s, "p1", &job.id, crate::jobs::rules::Action::Block("x".into())).await;
        assert_eq!(s.leases.get("p1", &lease.slot_id).await.unwrap().tainted, Some(true));
        // the round ends clean: the mark is lifted
        let j = s.jobs.update("p1", &job.id, |j| crate::guardrails::end_tainted_round(j, true)).await.unwrap().unwrap().0;
        crate::guardrails::sync_lease_taint(&s, "p1", &j).await;
        assert_eq!(s.leases.get("p1", &lease.slot_id).await.unwrap().tainted, Some(false));
        // a new lease given to a tainted job is tainted from the start
        let job2 = s.jobs.create("p1", "SF", |j| j.title = "y".into()).await.unwrap();
        s.jobs.update("p1", &job2.id, |j| j.taint = Some(crate::guardrails::model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: true, session_started: false })).await.unwrap();
        let l2 = crate::slots::routes::assign(&s, "p1", &job2.id, None).await.unwrap();
        assert_eq!(l2.tainted, Some(true));
    }
}

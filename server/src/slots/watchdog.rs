//! Watchdog: tracks activity and duration. An idle slot becomes `Stale` and the job gets a warning;
//! when the maximum time runs out, the job is stopped and the slot is freed.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::api::AppState;
use crate::jobs::routes::apply_action;
use crate::jobs::rules::Action;
use crate::slots::lease::{LeaseStatus, SlotLease};
use crate::slots::teardown;

const INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    Stale,
    Expired,
}

pub fn judge(lease: &SlotLease, idle_minutes: u32, max_minutes: Option<u32>, now: DateTime<Utc>) -> Verdict {
    let minutes = |from: DateTime<Utc>| (now - from).num_seconds() as f64 / 60.0;
    if max_minutes.is_some_and(|max| minutes(lease.acquired_at) >= max as f64) {
        return Verdict::Expired;
    }
    if minutes(lease.last_activity_at) >= idle_minutes as f64 {
        return Verdict::Stale;
    }
    Verdict::Ok
}

/// Evaluates the leases of all projects once.
pub async fn tick(state: &AppState, now: DateTime<Utc>) {
    for project in state.store.list().await {
        for lease in state.leases.list(&project.id).await {
            if matches!(lease.status, LeaseStatus::Preparing | LeaseStatus::Releasing) {
                continue;
            }
            // The agent is waiting for the usage limit to reset: idle time/duration does not count
            if state.orch.limit_paused(&lease.job_id) {
                state.leases.touch(&project.id, &lease.slot_id).await;
                continue;
            }
            let max = project.slots.slots.iter().find(|s| s.id == lease.slot_id).and_then(|s| s.max_minutes);
            let idle = project.slots.idle_minutes;
            match judge(&lease, idle, max, now) {
                Verdict::Ok => {}
                Verdict::Stale => {
                    if lease.status != LeaseStatus::Stale {
                        state.leases.set_status(&project.id, &lease.slot_id, LeaseStatus::Stale).await;
                        teardown::job_warn(state, &project.id, &lease.job_id, tr!("Slot {idle} dakikadır hareketsiz", "Slot idle for {idle} minutes")).await;
                    }
                }
                Verdict::Expired => {
                    let max = max.unwrap_or_default();
                    let reason = tr!("Slot süresi ({max} dk) doldu", "Slot time limit ({max} min) reached");
                    // If the job has already ended, Block is rejected; the slot is still freed. On a slot held because its
                    // cleanup was refused (`held`), release only stops the agent/app; if the job is already stopped, the
                    // event is not repeated every tick.
                    let stopped = state.jobs.get(&project.id, &lease.job_id).await.is_none_or(|j| {
                        matches!(j.state, crate::jobs::model::JobState::Blocked | crate::jobs::model::JobState::Done | crate::jobs::model::JobState::Failed)
                    });
                    if !(lease.held.is_some() && stopped) {
                        let _ = apply_action(state, &project.id, &lease.job_id, Action::Block(reason)).await;
                    }
                    if let Err(e) = teardown::release(state, &project.id, &lease.slot_id).await {
                        tracing::error!("could not free the expired slot: {}", e.message);
                    }
                }
            }
        }
    }
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            tick(&state, Utc::now()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::JobState;
    use crate::jobs::routes::tests::test_app;
    use chrono::Duration as D;

    fn lease(acquired_min_ago: i64, active_min_ago: i64, now: DateTime<Utc>) -> SlotLease {
        SlotLease {
            slot_id: "a".into(),
            job_id: "j".into(),
            job_key: "SF-1".into(),
            acquired_at: now - D::minutes(acquired_min_ago),
            last_activity_at: now - D::minutes(active_min_ago),
            status: LeaseStatus::Busy,
            agent_pid: None,
            held: None,
            uncommitted: false,
            tainted: Some(false),
        }
    }

    #[test]
    fn judge_ok() {
        let now = Utc::now();
        assert_eq!(judge(&lease(100, 14, now), 15, Some(120), now), Verdict::Ok);
    }

    #[test]
    fn judge_stale_after_idle() {
        let now = Utc::now();
        assert_eq!(judge(&lease(100, 15, now), 15, Some(120), now), Verdict::Stale);
    }

    #[test]
    fn judge_expired_wins_over_stale() {
        let now = Utc::now();
        assert_eq!(judge(&lease(130, 60, now), 15, Some(120), now), Verdict::Expired);
    }

    #[test]
    fn judge_no_max_never_expires() {
        let now = Utc::now();
        assert_eq!(judge(&lease(100_000, 1, now), 15, None, now), Verdict::Ok);
    }

    #[tokio::test]
    async fn tick_marks_stale_then_expires() {
        let (_app, s, _d) = test_app().await;
        s.store.update("p1", |p| p.slots.slots[0].max_minutes = Some(60)).await.unwrap();
        let p = s.store.get("p1").await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        s.jobs.update("p1", &job.id, |j| j.state = JobState::Running).await.unwrap();
        s.leases.acquire(&p, &job.id, &job.key, None).await.unwrap();
        s.leases.set_status("p1", "a", LeaseStatus::Busy).await.unwrap();

        tick(&s, Utc::now() + D::minutes(20)).await;
        assert_eq!(s.leases.get("p1", "a").await.unwrap().status, LeaseStatus::Stale);
        let events = s.jobs.get("p1", &job.id).await.unwrap().events;
        assert_eq!(events.iter().filter(|e| e.text.contains("20") || e.text.contains("15")).count(), 1);
        tick(&s, Utc::now() + D::minutes(21)).await;
        assert_eq!(s.jobs.get("p1", &job.id).await.unwrap().events.len(), events.len(), "no second warning");

        tick(&s, Utc::now() + D::minutes(61)).await;
        assert!(s.leases.list("p1").await.is_empty());
        assert_eq!(s.jobs.get("p1", &job.id).await.unwrap().state, JobState::Blocked);
    }

    #[tokio::test]
    async fn held_lease_still_expires_kills_agent_and_blocks_once() {
        let (_app, s, _d) = test_app().await;
        s.store.update("p1", |p| p.slots.slots[0].max_minutes = Some(60)).await.unwrap();
        let p = s.store.get("p1").await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        s.jobs.update("p1", &job.id, |j| j.state = JobState::Running).await.unwrap();
        s.leases.acquire(&p, &job.id, &job.key, None).await.unwrap();
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        s.leases.set_agent_pid("p1", "a", Some(child.id())).await.unwrap();
        s.leases.hold("p1", "a", "cleanup refused".into()).await.unwrap();
        tick(&s, Utc::now() + D::minutes(61)).await;
        let j = s.jobs.get("p1", &job.id).await.unwrap();
        assert_eq!(j.state, JobState::Blocked);
        let l = s.leases.get("p1", "a").await.unwrap();
        assert!(l.held.is_some(), "held slot is kept");
        // the agent process was terminated
        let mut dead = false;
        for _ in 0..50 {
            if child.try_wait().unwrap().is_some() {
                dead = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(dead, "agent process killed");
        let n = j.events.len();
        tick(&s, Utc::now() + D::minutes(62)).await;
        assert_eq!(s.jobs.get("p1", &job.id).await.unwrap().events.len(), n, "no repeated block event");
    }
}

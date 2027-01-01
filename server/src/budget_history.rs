//! Context budget history: M1 totals are recorded at job start, at audit start and when a proposal is
//! applied; reported side by side with the cost of finished jobs.
//! `<data_dir>/budget-history/<project-id>.json` per project, at most 500 entries.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::context_budget::{self, ContextBudget};
use crate::jobs::model::{Job, Stage};

const MAX_ENTRIES: usize = 500;
const MAX_EVAL_JOBS: usize = 50;
/// The `job-start` record is taken after the agent starts; this much delay from the session start is
/// accepted
const START_SLACK_SECS: i64 = 120;

static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Reason {
    JobStart { job_key: String },
    AuditStart,
    ProposalApplied { proposal_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub at: DateTime<Utc>,
    pub reason: Reason,
    pub always: u64,
    pub listing: u64,
    pub on_demand: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EvalJob {
    pub key: String,
    pub title: String,
    pub finished_at: DateTime<Utc>,
    pub cost_usd: f64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub sessions: usize,
    pub budget_at_start: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalReport {
    pub history: Vec<Entry>,
    pub jobs: Vec<EvalJob>,
}

fn path(data_dir: &Path, project_id: &str) -> PathBuf {
    data_dir.join("budget-history").join(format!("{project_id}.json"))
}

pub fn load(data_dir: &Path, project_id: &str) -> Vec<Entry> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    read(data_dir, project_id)
}

fn read(data_dir: &Path, project_id: &str) -> Vec<Entry> {
    std::fs::read(path(data_dir, project_id)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn record(data_dir: &Path, project_id: &str, reason: Reason, budget: &ContextBudget) -> anyhow::Result<()> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = read(data_dir, project_id);
    entries.push(Entry { at: Utc::now(), reason, always: budget.totals.always, listing: budget.totals.listing, on_demand: budget.totals.on_demand });
    if entries.len() > MAX_ENTRIES {
        let n = entries.len() - MAX_ENTRIES;
        entries.drain(..n);
    }
    let p = path(data_dir, project_id);
    std::fs::create_dir_all(p.parent().expect("parent"))?;
    let tmp = p.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&entries)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

/// Measures and records the budget (in the background). An error is only logged, does not stop the flow.
pub fn record_in_background(data_dir: PathBuf, project_id: String, root: PathBuf, reason: Reason) {
    tokio::task::spawn_blocking(move || {
        let budget = context_budget::measure(&root, &context_budget::claude_home());
        if let Err(e) = record(&data_dir, &project_id, reason, &budget) {
            tracing::warn!("could not save budget history: {e:#}");
        }
    });
}

/// Lists finished jobs with their totals and starting budget (newest first, at most 50)
pub fn eval(jobs: &[Job], history: &[Entry]) -> Vec<EvalJob> {
    let mut out: Vec<EvalJob> = jobs
        .iter()
        // Split jobs carry only development cost; not counted, so they do not skew the per-job average
        .filter(|j| j.stage == Stage::Done && !j.by_hand && j.split_from.is_none())
        .map(|j| {
            let mut e = EvalJob {
                key: j.key.clone(),
                title: j.title.clone(),
                finished_at: j.sessions.iter().filter_map(|s| s.finished_at).max().unwrap_or(j.updated_at),
                cost_usd: 0.0,
                input: 0,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                sessions: j.sessions.len(),
                budget_at_start: None,
            };
            for s in &j.sessions {
                e.cost_usd += s.cost_usd.unwrap_or(0.0);
                if let Some(u) = s.usage {
                    e.input += u.input;
                    e.output += u.output;
                    e.cache_read += u.cache_read;
                    e.cache_write += u.cache_write;
                }
            }
            if let Some(first) = j.sessions.iter().map(|s| s.started_at).min() {
                let limit = first + Duration::seconds(START_SLACK_SECS);
                e.budget_at_start = history
                    .iter()
                    .filter(|h| h.at <= limit && matches!(&h.reason, Reason::JobStart { job_key } if *job_key == j.key))
                    .max_by_key(|h| h.at)
                    .map(|h| h.always);
            }
            e
        })
        .collect();
    out.sort_by_key(|j| std::cmp::Reverse(j.finished_at));
    out.truncate(MAX_EVAL_JOBS);
    out
}

pub fn report(data_dir: &Path, project_id: &str, jobs: &[Job]) -> EvalReport {
    let history = load(data_dir, project_id);
    let jobs = eval(jobs, &history);
    EvalReport { history, jobs }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::{AgentSession, JobState};
    use crate::model::{RunStatus, TokenUsage};

    fn budget(always: u64) -> ContextBudget {
        ContextBudget {
            memory_dir: String::new(),
            memory_dir_exists: false,
            items: vec![],
            totals: context_budget::Totals { always, listing: 1, on_demand: 2 },
            warnings: vec![],
        }
    }

    fn session(start: DateTime<Utc>, end: DateTime<Utc>, cost: f64, u: u64) -> AgentSession {
        AgentSession {
            id: uuid::Uuid::new_v4().to_string(),
            stage: Stage::Analysis,
            session_id: None,
            status: RunStatus::Done,
            model: None,
            effort: None,
            started_at: start,
            finished_at: Some(end),
            cost_usd: Some(cost),
            usage: Some(TokenUsage { input: u, output: u * 2, cache_read: u * 3, cache_write: u * 4 }),
            error: None,
            context_tokens: None,
            task_key: None,
            round: None,
            node: None,
            turns: None,
            searches: None,
            wiki_pages: vec![],
        }
    }

    fn done_job(key: &str, sessions: Vec<AgentSession>) -> Job {
        let mut j = Job::new("p", key.to_string());
        j.title = key.to_string();
        j.stage = Stage::Done;
        j.state = JobState::Done;
        j.sessions = sessions;
        j
    }

    fn entry(at: DateTime<Utc>, key: &str, always: u64) -> Entry {
        Entry { at, reason: Reason::JobStart { job_key: key.into() }, always, listing: 0, on_demand: 0 }
    }

    #[test]
    fn record_appends_and_caps() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..505u64 {
            record(t.path(), "p", Reason::AuditStart, &budget(i)).unwrap();
        }
        let h = load(t.path(), "p");
        assert_eq!(h.len(), 500);
        assert_eq!(h.first().unwrap().always, 5);
        assert_eq!(h.last().unwrap().always, 504);
        assert!(h.windows(2).all(|w| w[0].at <= w[1].at));
    }

    #[test]
    fn eval_joins_jobs_with_budget_at_start() {
        let t0 = Utc::now() - Duration::hours(10);
        let h = |n| t0 + Duration::hours(n);
        let jobs = vec![
            done_job("SF-1", vec![session(h(1), h(2), 0.5, 10)]),
            done_job("SF-2", vec![session(h(5), h(6), 0.5, 10), session(h(7), h(8), 0.5, 10)]),
            done_job("SF-3", vec![session(h(8), h(9), 0.5, 10)]),
        ];
        let history = vec![
            entry(h(0), "SF-1", 100),
            entry(h(0) + Duration::minutes(30), "SF-1", 110),
            entry(h(1) + Duration::seconds(3), "SF-1", 120), // record taken right after the session started
            entry(h(3), "SF-1", 999),                       // after the first session: not counted
            entry(h(2), "SF-2", 200),
            entry(h(7) + Duration::seconds(1), "SF-2", 777), // record of the second session: not counted
            entry(h(4), "OTHER", 5),
        ];
        let e = eval(&jobs, &history);
        assert_eq!(e.iter().map(|j| j.key.as_str()).collect::<Vec<_>>(), ["SF-3", "SF-2", "SF-1"]);
        assert_eq!(e[2].budget_at_start, Some(120));
        assert_eq!(e[1].budget_at_start, Some(200));
        assert_eq!(e[0].budget_at_start, None);
    }

    #[test]
    fn eval_skips_unfinished_jobs() {
        let mut j = done_job("SF-1", vec![]);
        j.stage = Stage::Development;
        assert!(eval(&[j], &[]).is_empty());
    }

    #[test]
    fn eval_skips_split_jobs() {
        let t = Utc::now();
        let mut split = done_job("SF-2", vec![session(t, t + Duration::minutes(1), 0.1, 1)]);
        split.split_from = Some("SF-1".into());
        let e = eval(&[done_job("SF-1", vec![session(t, t + Duration::minutes(1), 1.0, 1)]), split], &[]);
        assert_eq!(e.iter().map(|j| j.key.as_str()).collect::<Vec<_>>(), ["SF-1"]);
    }

    #[test]
    fn job_totals_sum_sessions() {
        let t = Utc::now();
        let j = done_job("SF-1", vec![session(t, t + Duration::minutes(1), 0.25, 1), session(t, t + Duration::minutes(2), 0.5, 2)]);
        let e = &eval(&[j], &[])[0];
        assert_eq!(e.sessions, 2);
        assert!((e.cost_usd - 0.75).abs() < 1e-9);
        assert_eq!((e.input, e.output, e.cache_read, e.cache_write), (3, 6, 9, 12));
        assert_eq!(e.finished_at, t + Duration::minutes(2));
    }
}

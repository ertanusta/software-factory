//! Persistent store of jobs: `<data_dir>/jobs/<projectId>.json` per project.
//! Every change is written atomically and published on the `events` channel.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use tokio::sync::{broadcast, RwLock};

use crate::jobs::model::{EventTone, Job, JobState};
use crate::model::RunStatus;

#[derive(Clone)]
pub struct JobStore {
    inner: Arc<RwLock<HashMap<String, Vec<Job>>>>,
    dir: PathBuf,
    pub events: broadcast::Sender<Job>,
}

/// Number part of the key: `"SF-12"` + `"SF"` → 12
fn key_number(key: &str, prefix: &str) -> Option<u64> {
    key.strip_prefix(prefix)?.strip_prefix('-')?.parse().ok()
}

impl JobStore {
    pub async fn load(data_dir: &Path) -> anyhow::Result<Self> {
        let dir = data_dir.join("jobs");
        tokio::fs::create_dir_all(&dir).await?;
        let stopped = tr!("Sunucu yeniden başlatıldığı için durdu.", "Stopped because the server restarted.");
        let mut map: HashMap<String, Vec<Job>> = HashMap::new();
        let mut rd = tokio::fs::read_dir(&dir).await?;
        while let Some(entry) = rd.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(project_id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
            let parsed = match tokio::fs::read(&path).await {
                Ok(bytes) => serde_json::from_slice::<Vec<Job>>(&bytes).map_err(anyhow::Error::from),
                Err(e) => Err(e.into()),
            };
            let mut jobs = match parsed {
                Ok(j) => j,
                Err(e) => {
                    // Corrupt file: set it aside, carry on with an empty list
                    let quarantine = PathBuf::from(format!("{}.corrupt-{}", path.display(), Utc::now().timestamp()));
                    tracing::error!(file = %path.display(), "could not read job file ({e:#}); setting it aside as {}", quarantine.display());
                    if let Err(re) = tokio::fs::rename(&path, &quarantine).await {
                        tracing::error!("could not move corrupt job file: {re}");
                    }
                    vec![]
                }
            };
            for j in &mut jobs {
                // Pending permission requests are invalid after a restart
                j.permissions.clear();
                if matches!(j.state, JobState::Running | JobState::Question) {
                    j.interrupted = Some(j.state);
                    j.state = JobState::Blocked;
                    j.note = stopped.clone();
                    j.push_event(stopped.clone(), EventTone::Warn);
                }
                for s in &mut j.sessions {
                    if s.status == RunStatus::Running {
                        s.status = RunStatus::Failed;
                        s.finished_at = Some(Utc::now());
                        s.error = Some(stopped.clone());
                    }
                }
            }
            map.insert(project_id, jobs);
        }
        let (events, _) = broadcast::channel(512);
        Ok(Self { inner: Arc::new(RwLock::new(map)), dir, events })
    }

    pub async fn list(&self, project_id: &str) -> Vec<Job> {
        self.inner.read().await.get(project_id).cloned().unwrap_or_default()
    }

    pub async fn get(&self, project_id: &str, job_id: &str) -> Option<Job> {
        self.inner.read().await.get(project_id)?.iter().find(|j| j.id == job_id).cloned()
    }

    #[allow(dead_code)] // the sf CLI (later plan) will use it
    pub async fn find_by_key(&self, project_id: &str, key: &str) -> Option<Job> {
        self.inner.read().await.get(project_id)?.iter().find(|j| j.key.eq_ignore_ascii_case(key)).cloned()
    }

    /// Creates a new job. The key (`PREFIX-n`) is assigned inside a single write lock.
    pub async fn create(&self, project_id: &str, prefix: &str, f: impl FnOnce(&mut Job)) -> anyhow::Result<Job> {
        let mut g = self.inner.write().await;
        let jobs = g.entry(project_id.to_string()).or_default();
        let next = jobs.iter().filter_map(|j| key_number(&j.key, prefix)).max().unwrap_or(0) + 1;
        let mut job = Job::new(project_id, format!("{prefix}-{next}"));
        f(&mut job);
        jobs.push(job.clone());
        self.persist(project_id, jobs).await?;
        let _ = self.events.send(job.clone());
        Ok(job)
    }

    /// Updates the job in place, saves and publishes. `Ok(None)` if it does not exist.
    #[allow(dead_code)] // the orchestrator (later plan) will use it
    pub async fn update<T>(&self, project_id: &str, job_id: &str, f: impl FnOnce(&mut Job) -> T) -> anyhow::Result<Option<(Job, T)>> {
        let mut g = self.inner.write().await;
        let Some(jobs) = g.get_mut(project_id) else { return Ok(None) };
        let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else { return Ok(None) };
        let out = f(job);
        job.updated_at = Utc::now();
        let snapshot = job.clone();
        self.persist(project_id, jobs).await?;
        let _ = self.events.send(snapshot.clone());
        Ok(Some((snapshot, out)))
    }

    /// Like `update`, but if `f` returns an error nothing is saved/published.
    /// Outer `Ok(None)` = no such job; inner `Err` = `f` refused.
    pub async fn try_update<T, E>(
        &self,
        project_id: &str,
        job_id: &str,
        f: impl FnOnce(&mut Job) -> Result<T, E>,
    ) -> anyhow::Result<Option<Result<(Job, T), E>>> {
        let mut g = self.inner.write().await;
        let Some(jobs) = g.get_mut(project_id) else { return Ok(None) };
        let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else { return Ok(None) };
        let mut candidate = job.clone();
        let out = match f(&mut candidate) {
            Ok(v) => v,
            Err(e) => return Ok(Some(Err(e))),
        };
        candidate.updated_at = Utc::now();
        *job = candidate.clone();
        self.persist(project_id, jobs).await?;
        let _ = self.events.send(candidate.clone());
        Ok(Some(Ok((candidate, out))))
    }

    pub async fn delete(&self, project_id: &str, job_id: &str) -> anyhow::Result<bool> {
        let mut g = self.inner.write().await;
        let Some(jobs) = g.get_mut(project_id) else { return Ok(false) };
        let before = jobs.len();
        jobs.retain(|j| j.id != job_id);
        if jobs.len() == before {
            return Ok(false);
        }
        self.persist(project_id, jobs).await?;
        Ok(true)
    }

    /// Deletes all of the project's jobs and their file (to be used when the project is deleted).
    #[allow(dead_code)]
    pub async fn delete_project(&self, project_id: &str) {
        self.inner.write().await.remove(project_id);
        let _ = tokio::fs::remove_file(self.file(project_id)).await;
    }

    fn file(&self, project_id: &str) -> PathBuf {
        self.dir.join(format!("{project_id}.json"))
    }

    async fn persist(&self, project_id: &str, jobs: &[Job]) -> anyhow::Result<()> {
        let file = self.file(project_id);
        let tmp = file.with_extension("json.tmp");
        tokio::fs::write(&tmp, serde_json::to_vec_pretty(&jobs.iter().map(StoredJob::new).collect::<Vec<_>>())?).await?;
        tokio::fs::rename(&tmp, &file).await?;
        Ok(())
    }
}

/// A job as its file holds it: with the user's notes, which `Job` leaves out when it is serialized
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredJob<'a> {
    #[serde(flatten)]
    job: &'a Job,
    user_notes: &'a str,
}

impl<'a> StoredJob<'a> {
    fn new(job: &'a Job) -> Self {
        Self { job, user_notes: &job.user_notes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RunStatus;

    #[tokio::test]
    async fn wait_survives_store_reload() {
        use crate::jobs::model::{JobState, Stage, WaitStatus};
        let d = tempfile::tempdir().unwrap();
        let s = JobStore::load(d.path()).await.unwrap();
        let since = chrono::Utc::now() - chrono::Duration::hours(3);
        let j = s
            .create("p1", "SF", |j| {
                j.stage = Stage::Chain;
                j.state = JobState::Waiting;
                j.chain_node = Some("w".into());
                j.wait = Some(WaitStatus { node: "w".into(), round: 0, since, checked_at: None, value: Some("open".into()), fingerprint: None, error: None, errors: 0, consumed: None, entry: 0, left: false });
            })
            .await
            .unwrap();
        drop(s);
        let s = JobStore::load(d.path()).await.unwrap();
        let j = s.get("p1", &j.id).await.unwrap();
        assert_eq!(j.state, JobState::Waiting);
        assert_eq!(j.wait.unwrap().since, since);
    }

    #[tokio::test]
    async fn create_assigns_incrementing_keys() {
        let d = tempfile::tempdir().unwrap();
        let s = JobStore::load(d.path()).await.unwrap();
        let a = s.create("p1", "SF", |j| j.title = "a".into()).await.unwrap();
        let b = s.create("p1", "SF", |_| {}).await.unwrap();
        assert_eq!((a.key.as_str(), b.key.as_str()), ("SF-1", "SF-2"));
        assert_eq!(a.title, "a");
        assert_eq!(s.find_by_key("p1", "sf-2").await.unwrap().id, b.id);
    }

    #[tokio::test]
    async fn keys_are_unique_under_concurrency() {
        let d = tempfile::tempdir().unwrap();
        let s = JobStore::load(d.path()).await.unwrap();
        let handles: Vec<_> = (0..20)
            .map(|_| {
                let s = s.clone();
                tokio::spawn(async move { s.create("p1", "SF", |_| {}).await.unwrap().key })
            })
            .collect();
        let mut keys = std::collections::HashSet::new();
        for h in handles {
            keys.insert(h.await.unwrap());
        }
        assert_eq!(keys.len(), 20);
    }

    #[tokio::test]
    async fn persists_and_reloads() {
        let d = tempfile::tempdir().unwrap();
        let s = JobStore::load(d.path()).await.unwrap();
        let set = |j: &mut Job| {
            j.title = "persistent".into();
            j.user_notes = "private remark".into();
        };
        let a = s.create("p1", "SF", set).await.unwrap();
        assert!(!serde_json::to_string(&a).unwrap().contains("private remark"), "only the file has the notes");
        // a later change of something else writes them again
        s.update("p1", &a.id, |j| j.labels = vec!["ui".into()]).await.unwrap();
        let s2 = JobStore::load(d.path()).await.unwrap();
        let got = s2.get("p1", &a.id).await.unwrap();
        assert_eq!((got.title.as_str(), got.user_notes.as_str(), got.labels.len()), ("persistent", "private remark", 1));
        assert_eq!(got.key, "SF-1");
    }

    #[tokio::test]
    async fn running_jobs_become_blocked_on_load() {
        let d = tempfile::tempdir().unwrap();
        let s = JobStore::load(d.path()).await.unwrap();
        let a = s.create("p1", "SF", |_| {}).await.unwrap();
        s.update("p1", &a.id, |j| {
            j.state = JobState::Running;
            j.sessions.push(crate::jobs::model::AgentSession {
                id: "s".into(),
                stage: j.stage,
                session_id: None,
                status: RunStatus::Running,
                model: None,
                effort: None,
                started_at: Utc::now(),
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
        .await
        .unwrap();
        let s2 = JobStore::load(d.path()).await.unwrap();
        let got = s2.get("p1", &a.id).await.unwrap();
        assert_eq!(got.state, JobState::Blocked);
        assert!(!got.note.is_empty());
        assert_eq!(got.sessions[0].status, RunStatus::Failed);
        assert_eq!(got.interrupted, Some(JobState::Running));
        assert!(!serde_json::to_string(&got).unwrap().contains("interrupted"), "not saved: a second restart must not see it");
    }

    #[tokio::test]
    async fn corrupt_file_is_quarantined() {
        let d = tempfile::tempdir().unwrap();
        let jobs = d.path().join("jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::write(jobs.join("p1.json"), "{").unwrap();
        let s = JobStore::load(d.path()).await.unwrap();
        assert!(s.list("p1").await.is_empty());
        let names: Vec<String> = std::fs::read_dir(&jobs).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().any(|n| n.starts_with("p1.json.corrupt-")), "{names:?}");
        assert!(!names.iter().any(|n| n == "p1.json"));
    }

    #[tokio::test]
    async fn update_broadcasts() {
        let d = tempfile::tempdir().unwrap();
        let s = JobStore::load(d.path()).await.unwrap();
        let a = s.create("p1", "SF", |_| {}).await.unwrap();
        let mut rx = s.events.subscribe();
        let (job, out) = s.update("p1", &a.id, |j| {
            j.title = "new".into();
            7
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(out, 7);
        assert_eq!(rx.recv().await.unwrap().title, "new");
        assert_eq!(job.title, "new");
        assert!(s.update("p1", "missing", |_| ()).await.unwrap().is_none());
        assert!(s.delete("p1", &a.id).await.unwrap());
        assert!(!s.delete("p1", &a.id).await.unwrap());
    }
}

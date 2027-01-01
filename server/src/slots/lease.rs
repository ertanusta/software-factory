//! Slot lease table: which job holds which slot. Persisted in `<data_dir>/slots/<projectId>.json`;
//! all changes are made under one lock (atomic leasing).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::error::ApiError;
use crate::model::Project;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LeaseStatus {
    Preparing,
    Ready,
    Busy,
    Stale,
    Releasing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotLease {
    pub slot_id: String,
    pub job_id: String,
    pub job_key: String,
    pub acquired_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    pub status: LeaseStatus,
    #[serde(default)]
    pub agent_pid: Option<u32>,
    /// Slot held because cleanup was refused (reason): auto release is skipped, the worktree is kept;
    /// it is cleaned when the user releases it (forced) from the Slots page
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// Held because of uncommitted changes: checked again on the next release, and lifted when the job
    /// continues in the slot
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncommitted: bool,
    /// The job's tainted round state (cleanup reads it if the job record is deleted): `Some(false)` clean,
    /// `Some(true)` tainted; `None` (old record without a mark) is unknown and counts as tainted
    #[serde(default)]
    pub tainted: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LeaseError {
    NoFreeSlot,
    /// Key of the job holding the requested one
    Busy(String),
    UnknownSlot,
}

impl From<LeaseError> for ApiError {
    fn from(e: LeaseError) -> Self {
        match e {
            LeaseError::NoFreeSlot => ApiError::conflict(tr!("Boş slot yok", "No free slot")),
            LeaseError::Busy(key) => ApiError::conflict(tr!("Slot dolu ({key} kullanıyor)", "Slot busy (in use by {key})")),
            LeaseError::UnknownSlot => ApiError::invalid(tr!("Bilinmeyen slot", "Unknown slot")),
        }
    }
}

#[derive(Clone)]
pub struct Leases {
    inner: Arc<Mutex<HashMap<String, Vec<SlotLease>>>>,
    dir: PathBuf,
}

impl Leases {
    /// After a server restart the processes are dead: all leases become `Stale`, the agent pid is cleared.
    pub async fn load(data_dir: &Path) -> anyhow::Result<Self> {
        let dir = data_dir.join("slots");
        tokio::fs::create_dir_all(&dir).await?;
        let mut map: HashMap<String, Vec<SlotLease>> = HashMap::new();
        let mut rd = tokio::fs::read_dir(&dir).await?;
        while let Some(entry) = rd.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(project_id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
            let parsed = match tokio::fs::read(&path).await {
                Ok(b) => serde_json::from_slice::<Vec<SlotLease>>(&b).map_err(anyhow::Error::from),
                Err(e) => Err(e.into()),
            };
            match parsed {
                Ok(mut leases) => {
                    for l in &mut leases {
                        l.status = LeaseStatus::Stale;
                        l.agent_pid = None;
                    }
                    map.insert(project_id, leases);
                }
                Err(e) => {
                    let quarantine = PathBuf::from(format!("{}.corrupt-{}", path.display(), Utc::now().timestamp()));
                    tracing::error!(file = %path.display(), "could not read lease file ({e:#}); setting it aside as {}", quarantine.display());
                    let _ = tokio::fs::rename(&path, &quarantine).await;
                }
            }
        }
        Ok(Self { inner: Arc::new(Mutex::new(map)), dir })
    }

    async fn persist(&self, project_id: &str, leases: &[SlotLease]) {
        let file = self.dir.join(format!("{project_id}.json"));
        let tmp = file.with_extension("json.tmp");
        let res = async {
            tokio::fs::write(&tmp, serde_json::to_vec_pretty(leases)?).await?;
            tokio::fs::rename(&tmp, &file).await?;
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = res {
            tracing::error!("could not save slot lease: {e:#}");
        }
    }

    /// Within one lock: returns the slot if the job is already in one; `Busy` if `preferred` is taken;
    /// otherwise the first free slot in the slot list.
    #[cfg(test)]
    pub async fn acquire(&self, project: &Project, job_id: &str, job_key: &str, preferred: Option<&str>) -> Result<SlotLease, LeaseError> {
        self.acquire_marked(project, job_id, job_key, preferred, false).await
    }

    /// `acquire`; the lease is marked with the job's tainted round state (`tainted`). If the job's existing
    /// lease is clean and the job is tainted, it is marked tainted (the mark is never downgraded to clean here).
    pub async fn acquire_marked(&self, project: &Project, job_id: &str, job_key: &str, preferred: Option<&str>, tainted: bool) -> Result<SlotLease, LeaseError> {
        let mut g = self.inner.lock().await;
        let leases = g.entry(project.id.clone()).or_default();
        if let Some(l) = leases.iter_mut().find(|l| l.job_id == job_id) {
            let mark = tainted && l.tainted != Some(true);
            if mark || l.uncommitted {
                if mark {
                    l.tainted = Some(true);
                }
                if l.uncommitted {
                    // The job goes on with the changes it left: same slot, time limit from the start
                    l.held = None;
                    l.uncommitted = false;
                    l.acquired_at = Utc::now();
                    l.last_activity_at = l.acquired_at;
                }
                let out = l.clone();
                self.persist(&project.id, leases).await;
                return Ok(out);
            }
            return Ok(l.clone());
        }
        let slot_id = match preferred {
            Some(p) => {
                if !project.slots.slots.iter().any(|s| s.id == p) {
                    return Err(LeaseError::UnknownSlot);
                }
                if let Some(l) = leases.iter().find(|l| l.slot_id == p) {
                    return Err(LeaseError::Busy(l.job_key.clone()));
                }
                p.to_string()
            }
            None => project
                .slots
                .slots
                .iter()
                .find(|s| !leases.iter().any(|l| l.slot_id == s.id))
                .map(|s| s.id.clone())
                .ok_or(LeaseError::NoFreeSlot)?,
        };
        let now = Utc::now();
        let lease = SlotLease {
            slot_id,
            job_id: job_id.to_string(),
            job_key: job_key.to_string(),
            acquired_at: now,
            last_activity_at: now,
            status: LeaseStatus::Preparing,
            agent_pid: None,
            held: None,
            uncommitted: false,
            tainted: Some(tainted),
        };
        leases.push(lease.clone());
        self.persist(&project.id, leases).await;
        Ok(lease)
    }

    pub async fn list(&self, project_id: &str) -> Vec<SlotLease> {
        self.inner.lock().await.get(project_id).cloned().unwrap_or_default()
    }

    /// The job's lease
    pub async fn for_job(&self, project_id: &str, job_id: &str) -> Option<SlotLease> {
        self.inner.lock().await.get(project_id)?.iter().find(|l| l.job_id == job_id).cloned()
    }

    pub async fn get(&self, project_id: &str, slot_id: &str) -> Option<SlotLease> {
        self.inner.lock().await.get(project_id)?.iter().find(|l| l.slot_id == slot_id).cloned()
    }

    /// Modifies and saves the lease; `None` if there is no lease.
    async fn modify(&self, project_id: &str, slot_id: &str, f: impl FnOnce(&mut SlotLease)) -> Option<SlotLease> {
        let mut g = self.inner.lock().await;
        let leases = g.get_mut(project_id)?;
        let l = leases.iter_mut().find(|l| l.slot_id == slot_id)?;
        f(l);
        let out = l.clone();
        self.persist(project_id, leases).await;
        Some(out)
    }

    pub async fn set_status(&self, project_id: &str, slot_id: &str, status: LeaseStatus) -> Option<SlotLease> {
        self.modify(project_id, slot_id, |l| l.status = status).await
    }

    /// Holds the slot without cleaning it: `Stale` + reason
    pub async fn hold(&self, project_id: &str, slot_id: &str, reason: String) -> Option<SlotLease> {
        self.modify(project_id, slot_id, |l| {
            l.status = LeaseStatus::Stale;
            l.held = Some(reason);
        })
        .await
    }

    /// Holds the slot because its worktree has uncommitted changes
    pub async fn hold_uncommitted(&self, project_id: &str, slot_id: &str, reason: String) -> Option<SlotLease> {
        self.modify(project_id, slot_id, |l| {
            l.status = LeaseStatus::Stale;
            l.held = Some(reason);
            l.uncommitted = true;
        })
        .await
    }

    /// Writes the lease's tainted round mark
    #[cfg(test)]
    pub async fn set_tainted(&self, project_id: &str, slot_id: &str, tainted: Option<bool>) -> Option<SlotLease> {
        self.modify(project_id, slot_id, |l| l.tainted = tainted).await
    }

    /// Writes the tainted round mark of the job's lease (if any); not saved if unchanged
    pub async fn mark_job(&self, project_id: &str, job_id: &str, tainted: bool) {
        let mut g = self.inner.lock().await;
        let Some(leases) = g.get_mut(project_id) else { return };
        let Some(l) = leases.iter_mut().find(|l| l.job_id == job_id) else { return };
        if l.tainted != Some(tainted) {
            l.tainted = Some(tainted);
            self.persist(project_id, leases).await;
        }
    }

    pub async fn set_agent_pid(&self, project_id: &str, slot_id: &str, pid: Option<u32>) -> Option<SlotLease> {
        self.modify(project_id, slot_id, |l| l.agent_pid = pid).await
    }

    /// Updates the activity time; a `Stale` lease becomes `Busy` again.
    pub async fn touch(&self, project_id: &str, slot_id: &str) {
        self.modify(project_id, slot_id, |l| {
            l.last_activity_at = Utc::now();
            if l.status == LeaseStatus::Stale {
                l.status = LeaseStatus::Busy;
            }
        })
        .await;
    }

    pub async fn remove(&self, project_id: &str, slot_id: &str) -> Option<SlotLease> {
        let mut g = self.inner.lock().await;
        let leases = g.get_mut(project_id)?;
        let i = leases.iter().position(|l| l.slot_id == slot_id)?;
        let out = leases.remove(i);
        self.persist(project_id, leases).await;
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::env::tests::project;

    fn one_slot() -> Project {
        let mut p = project("/tmp/x");
        p.slots.slots.truncate(1);
        p
    }

    #[tokio::test]
    async fn concurrent_acquire_one_wins() {
        let d = tempfile::tempdir().unwrap();
        let leases = Leases::load(d.path()).await.unwrap();
        let p = one_slot();
        let (a, b) = tokio::join!(leases.acquire(&p, "j1", "SF-1", None), leases.acquire(&p, "j2", "SF-2", None));
        let oks = [&a, &b].iter().filter(|r| r.is_ok()).count();
        assert_eq!(oks, 1);
        assert!(matches!(a.as_ref().err().or(b.as_ref().err()), Some(LeaseError::NoFreeSlot)));
    }

    #[tokio::test]
    async fn same_job_gets_same_slot() {
        let d = tempfile::tempdir().unwrap();
        let leases = Leases::load(d.path()).await.unwrap();
        let p = project("/tmp/x");
        let a = leases.acquire(&p, "j1", "SF-1", None).await.unwrap();
        let b = leases.acquire(&p, "j1", "SF-1", Some("c")).await.unwrap();
        assert_eq!((a.slot_id.as_str(), b.slot_id.as_str()), ("a", "a"));
        let c = leases.acquire(&p, "j2", "SF-2", None).await.unwrap();
        assert_eq!(c.slot_id, "b");
    }

    #[tokio::test]
    async fn preferred_busy() {
        let d = tempfile::tempdir().unwrap();
        let leases = Leases::load(d.path()).await.unwrap();
        let p = project("/tmp/x");
        leases.acquire(&p, "j1", "SF-1", Some("b")).await.unwrap();
        assert_eq!(leases.acquire(&p, "j2", "SF-2", Some("b")).await.unwrap_err(), LeaseError::Busy("SF-1".into()));
        assert_eq!(leases.acquire(&p, "j2", "SF-2", Some("zz")).await.unwrap_err(), LeaseError::UnknownSlot);
        let api: ApiError = LeaseError::Busy("SF-1".into()).into();
        assert_eq!(api.status, axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn load_marks_stale() {
        let d = tempfile::tempdir().unwrap();
        let p = project("/tmp/x");
        {
            let leases = Leases::load(d.path()).await.unwrap();
            leases.acquire(&p, "j1", "SF-1", None).await.unwrap();
            leases.set_status("p1", "a", LeaseStatus::Busy).await.unwrap();
            leases.set_agent_pid("p1", "a", Some(42)).await.unwrap();
        }
        let leases = Leases::load(d.path()).await.unwrap();
        let l = leases.for_job("p1", "j1").await.unwrap();
        assert_eq!((l.status, l.agent_pid), (LeaseStatus::Stale, None));
        leases.touch("p1", "a").await;
        assert_eq!(leases.get("p1", "a").await.unwrap().status, LeaseStatus::Busy);
        assert!(leases.remove("p1", "a").await.is_some());
        assert!(leases.list("p1").await.is_empty());
    }
}

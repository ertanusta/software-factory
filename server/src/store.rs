//! Persistent store of projects. A single JSON file for now; can move to SQLite when the data grows.
//! Every change is written atomically and published over SSE.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use tokio::sync::{broadcast, RwLock};

use crate::model::{AnalysisStatus, Project, Run, RunKind, RunStatus};

#[derive(Clone)]
pub struct Store {
    inner: Arc<RwLock<Vec<Project>>>,
    file: PathBuf,
    pub events: broadcast::Sender<Project>,
}

impl Store {
    pub async fn load(data_dir: &std::path::Path) -> anyhow::Result<Self> {
        tokio::fs::create_dir_all(data_dir).await?;
        let file = data_dir.join("projects.json");
        let mut projects: Vec<Project> = match tokio::fs::read(&file).await {
            Ok(bytes) => serde_json::from_slice(&bytes).context("could not read projects.json")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e.into()),
        };
        // Analyses left half done when the server shut down
        let interrupted = tr!("Sunucu yeniden başlatıldığı için yarıda kaldı.", "Interrupted because the server restarted.");
        let mut migrated = false;
        for p in &mut projects {
            // Old model ids (Opus/Sonnet 5.5 → 5.6) are updated; managed files are rewritten at startup
            migrated |= crate::workspace::migrate_models(p);
            // The banned program rule may have changed: the warning list is recomputed on every load
            p.slots.refresh_blocked();
            // Documents from before this was recorded
            if p.analysis.documented_at.is_none() && p.analysis.doc_path.is_some() {
                let done = p.runs.iter().rev().find(|r| r.status == RunStatus::Done).and_then(|r| r.started_at);
                p.analysis.documented_at = done.or(p.analysis.started_at);
            }
            if let Some(previous) = p.analysis.previous.take() {
                // An automatic refresh: its run below keeps the error
                p.analysis = *previous;
            } else if p.analysis.status == AnalysisStatus::Running {
                p.analysis.status = AnalysisStatus::Failed;
                p.analysis.error = Some(interrupted.clone());
            }
            for r in &mut p.runs {
                if matches!(r.status, RunStatus::Running | RunStatus::Queued) {
                    r.status = RunStatus::Failed;
                    r.error = Some(interrupted.clone());
                }
            }
            // Create a single record for analyses from before process history was added
            if p.runs.is_empty()
                && let Some(started) = p.analysis.started_at {
                    p.runs.push(Run {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: RunKind::Analysis,
                        title: "Project analysis".into(),
                        status: if p.analysis.status == AnalysisStatus::Done { RunStatus::Done } else { RunStatus::Failed },
                        model: p.analysis.model.clone(),
                        effort: p.analysis.effort.clone(),
                        queued_at: started,
                        started_at: Some(started),
                        finished_at: p.analysis.finished_at,
                        duration_ms: p.analysis.duration_ms,
                        cost_usd: p.analysis.cost_usd,
                        usage: None,
                        error: p.analysis.error.clone(),
                    });
                }
        }
        let (events, _) = broadcast::channel(256);
        let store = Self { inner: Arc::new(RwLock::new(projects)), file, events };
        if migrated {
            let projects = store.inner.read().await.clone();
            store.persist(&projects).await?;
        }
        Ok(store)
    }

    pub async fn list(&self) -> Vec<Project> {
        self.inner.read().await.clone()
    }

    pub async fn get(&self, id: &str) -> Option<Project> {
        self.inner.read().await.iter().find(|p| p.id == id).cloned()
    }

    pub async fn find_by_path(&self, path: &str) -> Option<Project> {
        self.inner.read().await.iter().find(|p| p.path == path).cloned()
    }

    pub async fn insert(&self, p: Project) -> anyhow::Result<Project> {
        let mut g = self.inner.write().await;
        g.push(p.clone());
        self.persist(&g).await?;
        let _ = self.events.send(p.clone());
        Ok(p)
    }

    /// Updates the project in place, saves and publishes.
    pub async fn update<F: FnOnce(&mut Project)>(&self, id: &str, f: F) -> anyhow::Result<Option<Project>> {
        let mut g = self.inner.write().await;
        let Some(p) = g.iter_mut().find(|p| p.id == id) else { return Ok(None) };
        f(p);
        let out = p.clone();
        self.persist(&g).await?;
        let _ = self.events.send(out.clone());
        Ok(Some(out))
    }

    async fn persist(&self, projects: &[Project]) -> anyhow::Result<()> {
        let tmp = self.file.with_extension("json.tmp");
        tokio::fs::write(&tmp, serde_json::to_vec_pretty(projects)?).await?;
        tokio::fs::rename(&tmp, &self.file).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{agent_for, Step};

    #[tokio::test]
    async fn load_migrates_old_model_ids_and_persists() {
        let d = tempfile::tempdir().unwrap();
        let mut p = crate::slots::env::tests::project(&d.path().to_string_lossy());
        p.agents.iter_mut().find(|m| m.step == Step::Review).unwrap().model = "claude-opus-5-5".into();
        p.agents.iter_mut().find(|m| m.step == Step::Test).unwrap().model = "claude-sonnet-5-5".into();
        // old record without a task test setting
        p.agents.retain(|m| m.step != Step::TaskTest);
        std::fs::write(d.path().join("projects.json"), serde_json::to_vec(&vec![p]).unwrap()).unwrap();
        let store = Store::load(d.path()).await.unwrap();
        let p = store.get("p1").await.unwrap();
        assert_eq!(agent_for(&p, Step::Review).model, "claude-opus-5-6");
        assert_eq!(agent_for(&p, Step::Test).model, "claude-sonnet-5-6");
        assert!(p.agents.iter().any(|m| m.step == Step::TaskTest && m.model == "claude-sonnet-5-6"));
        let saved = std::fs::read_to_string(d.path().join("projects.json")).unwrap();
        assert!(!saved.contains("claude-opus-5-5") && !saved.contains("claude-sonnet-5-5"));
        // the startup managed::sync writes the new model
        crate::agent::managed::sync(&p).unwrap();
        let reviewer = std::fs::read_to_string(d.path().join(".claude/agents/sf-reviewer.md")).unwrap();
        assert!(reviewer.contains("model: claude-opus-5-6\n"));
    }
}

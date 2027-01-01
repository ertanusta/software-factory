//! Project job memory: short notes distilled from finished jobs, the search funnel and maintenance.
//! Each project's memory is the SQLite file `<SF_DATA_DIR>/memory/<project-id>.db`; no memory data is
//! written into the project's folder (or git history).
//!
//! This module is completely separate from the Claude Code auto-memory audit (`memory_audit`,
//! `memory_lint`, `memory_guard`).

pub mod claude;
pub mod distill;
pub mod hygiene;
pub mod local_models;
pub mod package;
pub mod routes;
pub mod scheduler;
pub mod search;
pub mod secrets;
pub mod seed;
pub mod seed_distill;
pub mod seed_routes;
pub mod seed_sources;
pub mod snapshot;
pub mod store;
pub mod vectors;
pub mod wiki;

#[cfg(test)]
mod eval;
#[cfg(test)]
pub mod testutil;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context};
use rusqlite::Connection;

#[derive(Clone, Debug)]
pub struct MemoryConfig {
    pub claude_bin: String,
    pub distill_model: String,
    pub select_model: String,
    pub distill_timeout: Duration,
    pub select_timeout: Duration,
}

impl MemoryConfig {
    pub fn from_env() -> Self {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        Self {
            claude_bin: env("SF_CLAUDE_BIN", "claude"),
            distill_model: env("SF_MEMORY_DISTILL_MODEL", "claude-sonnet-5-6"),
            select_model: env("SF_MEMORY_SELECT_MODEL", "claude-haiku-5-5"),
            distill_timeout: Duration::from_secs(600),
            select_timeout: Duration::from_secs(45),
        }
    }
}

type Conn = Arc<Mutex<Connection>>;

struct Inner {
    dir: PathBuf,
    cfg: MemoryConfig,
    conns: Mutex<HashMap<String, Conn>>,
    /// Only one distillation at a time across all of SF
    distilling: AtomicBool,
    /// Number of searches per agent session
    searches: Mutex<HashMap<String, u8>>,
    /// Local semantic search and reranking models (may not be installed)
    local: local_models::LocalModels,
    /// Model time in a search (`MODEL_BUDGET`; shortened in tests)
    budget: std::time::Duration,
    /// Background vector backfill is running
    syncing: AtomicBool,
}

/// Maximum searches per agent session
pub const SESSION_SEARCHES: u8 = 2;

/// Maximum notes embedded in one call
const VECTOR_BATCH: usize = 32;

/// Total time given to the local models in one search; when it runs out, search carries on with the
/// results so far.
/// (A request past the limit finishes in the background: the started server is ready at the next search.)
const MODEL_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// "Distillation running" mark; cleared when dropped (including on panic)
pub struct DistillGuard(Memory);

impl Drop for DistillGuard {
    fn drop(&mut self) {
        self.0 .0.distilling.store(false, Ordering::SeqCst);
    }
}

/// Access to the memory databases of all projects. One connection per project, opened on first use.
#[derive(Clone)]
pub struct Memory(Arc<Inner>);

/// The project id is validated before it goes into a file name
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl Memory {
    pub fn new(data_dir: &Path, cfg: MemoryConfig) -> Self {
        Self::with_local(data_dir, cfg, local_models::LocalModels::new(data_dir.join("local-models")))
    }

    pub fn with_local(data_dir: &Path, cfg: MemoryConfig, local: local_models::LocalModels) -> Self {
        Self(Arc::new(Inner { dir: data_dir.join("memory"), cfg, conns: Mutex::new(HashMap::new()), distilling: AtomicBool::new(false), searches: Mutex::new(HashMap::new()), local, budget: MODEL_BUDGET, syncing: AtomicBool::new(false) }))
    }

    #[cfg(test)]
    fn with_budget(mut self, budget: std::time::Duration) -> Self {
        Arc::get_mut(&mut self.0).unwrap().budget = budget;
        self
    }

    pub fn local(&self) -> &local_models::LocalModels {
        &self.0.local
    }

    pub fn distilling(&self) -> bool {
        self.0.distilling.load(Ordering::SeqCst)
    }

    /// Starts a distillation; `None` if another one is running
    pub fn begin(&self) -> Option<DistillGuard> {
        self.0.distilling.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).ok().map(|_| DistillGuard(self.clone()))
    }

    /// Uses one of the session's searches; returns how many are left (`None` if none was left)
    pub fn take_search(&self, session: &str) -> Option<u8> {
        let mut m = self.0.searches.lock().unwrap_or_else(|e| e.into_inner());
        let used = m.entry(session.to_string()).or_insert(0);
        if *used >= SESSION_SEARCHES {
            return None;
        }
        *used += 1;
        Some(SESSION_SEARCHES - *used)
    }

    /// Gives back the search used by a failed search
    pub fn refund_search(&self, session: &str) {
        let mut m = self.0.searches.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(used) = m.get_mut(session) {
            *used = used.saturating_sub(1);
        }
    }

    /// Drops the search counters of closed sessions (so the map does not grow for the server's lifetime)
    pub fn forget_sessions(&self, sessions: &[String]) {
        if sessions.is_empty() {
            return;
        }
        let mut m = self.0.searches.lock().unwrap_or_else(|e| e.into_inner());
        for s in sessions {
            m.remove(s);
        }
    }

    #[cfg(test)]
    pub fn tracked_sessions(&self) -> usize {
        self.0.searches.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn config(&self) -> &MemoryConfig {
        &self.0.cfg
    }

    /// Working directory of Claude calls: an empty folder owned by SF (no project's settings are loaded)
    pub fn work_dir(&self) -> PathBuf {
        self.0.dir.join("work")
    }

    pub fn db_path(&self, project_id: &str) -> anyhow::Result<PathBuf> {
        if !valid_id(project_id) {
            bail!("invalid project id for memory database: {project_id:?}");
        }
        Ok(self.0.dir.join(format!("{project_id}.db")))
    }

    fn conn(&self, project_id: &str) -> anyhow::Result<Conn> {
        let path = self.db_path(project_id)?;
        let mut map = self.0.conns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = map.get(project_id) {
            return Ok(c.clone());
        }
        let mut c = crate::db::open(&path)?;
        crate::db::migrate(&mut c, store::SCHEMA).context("memory schema")?;
        store::reset_running(&c)?;
        let c = Arc::new(Mutex::new(c));
        map.insert(project_id.to_string(), c.clone());
        Ok(c)
    }

    /// Runs a blocking task with the project's memory connection (`spawn_blocking`).
    pub async fn with<T: Send + 'static>(
        &self,
        project_id: &str,
        f: impl FnOnce(&mut Connection) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let me = self.clone();
        let id = project_id.to_string();
        tokio::task::spawn_blocking(move || {
            let c = me.conn(&id)?;
            let mut g = c.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut g)
        })
        .await?
    }

    /// Fills in at most `max` notes that lack a vector; returns the number written (0 with no model).
    pub async fn sync_vectors(&self, project_id: &str, max: usize) -> anyhow::Result<usize> {
        if !self.0.local.ready() {
            return Ok(0);
        }
        let notes = self.with(project_id, move |c| vectors::pending(c, max)).await?;
        if notes.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = notes.iter().map(|n| n.1.clone()).collect();
        let Some(vecs) = self.0.local.embed(local_models::Input::Passage, &texts).await else { return Ok(0) };
        let items: Vec<_> = notes.into_iter().zip(vecs).map(|((id, text), v)| (id, text, v)).collect();
        self.with(project_id, move |c| vectors::save(c, &items)).await
    }

    /// Fills in the missing vectors of all projects in the background (one run at a time)
    pub fn spawn_vector_sync(&self, projects: Vec<String>) {
        if !self.0.local.ready() || self.0.syncing.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            for id in projects {
                while matches!(me.sync_vectors(&id, VECTOR_BATCH).await, Ok(n) if n > 0) {}
            }
            me.0.syncing.store(false, Ordering::SeqCst);
        });
    }

    /// Vector of the query; the project's missing vectors (one batch) are filled in first. `None` with no
    /// model.
    pub async fn query_vector(&self, project_id: &str, text: &str) -> Option<Vec<f32>> {
        tokio::time::timeout(self.0.budget, self.query_vector_inner(project_id, text)).await.ok().flatten()
    }

    async fn query_vector_inner(&self, project_id: &str, text: &str) -> Option<Vec<f32>> {
        if text.trim().is_empty() || !self.0.local.ready() {
            return None;
        }
        if let Err(e) = self.sync_vectors(project_id, VECTOR_BATCH).await {
            tracing::warn!("could not write memory vectors: {e:#}");
        }
        self.0.local.embed(local_models::Input::Query, &[text.to_string()]).await?.pop()
    }

    /// Short list (before the Haiku screening) and the project's glossary. With local models, semantic
    /// search and reranking run too; a model error falls back to the model-free ranking, no error is raised.
    pub async fn find(&self, project_id: &str, mut q: search::Query) -> anyhow::Result<(Vec<store::Term>, Vec<search::Scored>)> {
        let until = tokio::time::Instant::now() + self.0.budget;
        q.vector = self.query_vector(project_id, &q.text).await;
        let text = q.text.clone();
        let (glossary, pool) = self
            .with(project_id, move |c| {
                let glossary = store::list_terms(c)?;
                let pool = search::pool(c, &q, &glossary, chrono::Utc::now())?;
                Ok((glossary, pool))
            })
            .await?;
        let scores = if pool.live.len() > 1 && !text.trim().is_empty() {
            let docs: Vec<String> = pool.live.iter().take(search::w::RERANK_POOL).map(|s| s.note.text.clone()).collect();
            tokio::time::timeout_at(until, self.0.local.rerank(&text, &docs)).await.ok().flatten()
        } else {
            None
        };
        Ok((glossary, search::assemble(pool, scores)))
    }

    /// Closes the connection (tests: to try reopening)
    #[cfg(test)]
    pub fn close(&self, project_id: &str) {
        self.0.conns.lock().unwrap().remove(project_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_path_rejects_bad_ids() {
        let dir = tempfile::tempdir().unwrap();
        let m = testutil::mem(dir.path());
        assert!(m.db_path("../x").is_err());
        assert!(m.db_path("").is_err());
        assert!(m.db_path("a/b").is_err());
        assert_eq!(m.db_path("p-1_x").unwrap(), dir.path().join("memory/p-1_x.db"));
    }

    use crate::integrations::testserver::serve;
    use axum::{routing::post, Json, Router};
    use serde_json::{json, Value};

    async fn seed_notes(m: &Memory, texts: &'static [&'static str]) {
        m.with("p1", move |c| {
            for (i, t) in texts.iter().enumerate() {
                let job = format!("j{i}");
                store::insert_note(c, &store::tests::note(store::NoteKind::Pitfall, t, &[], Some(&job), store::Origin::Auto), chrono::Utc::now())?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    fn ids(v: &[search::Scored]) -> Vec<i64> {
        v.iter().map(|s| s.note.id).collect()
    }

    /// texts meaning "money" on one axis, the others far away
    fn fake_models() -> Router {
        Router::new()
            .route(
                "/v1/embeddings",
                post(|Json(b): Json<Value>| async move {
                    let rows: Vec<Value> = b["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            let t = t.as_str().unwrap();
                            let near = ["refund", "invoice", "para"].iter().any(|w| t.contains(w));
                            json!({"index": i, "embedding": vectors::tests::unit(if near { 0 } else { 5 }, 1.0)})
                        })
                        .collect();
                    Json(json!({ "data": rows }))
                }),
            )
            .route(
                "/v1/rerank",
                post(|Json(b): Json<Value>| async move {
                    let rows: Vec<Value> = b["documents"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .enumerate()
                        .map(|(i, t)| json!({"index": i, "relevance_score": if t.as_str().unwrap().contains("refund") { 1.0 } else { -5.0 }}))
                        .collect();
                    Json(json!({ "results": rows }))
                }),
            )
    }

    const NOTES: &[&str] = &["Partial refund keeps tax", "An invoice is immutable", "Dark mode palette"];

    #[tokio::test]
    async fn find_uses_both_models() {
        let d = tempfile::tempdir().unwrap();
        let f = serve(fake_models()).await;
        let m = Memory::with_local(d.path(), testutil::cfg("/nonexistent"), local_models::LocalModels::fixed(d.path(), f.url.as_str()));
        seed_notes(&m, NOTES).await;
        let q = search::Query { text: "para geri verme".into(), ..Default::default() };
        let (_, r) = m.find("p1", q.clone()).await.unwrap();
        assert_eq!(ids(&r), vec![1, 2], "newer note first by score, refund first after reranking");
        assert_eq!(m.sync_vectors("p1", 10).await.unwrap(), 0, "vectors were stored by the search");
        m.find("p1", q).await.unwrap();
        let passages = f.hits().iter().filter(|h| h.body["input"][0].as_str().is_some_and(|t| t.starts_with("passage: "))).count();
        assert_eq!(passages, 1, "stored vectors are reused");
    }

    /// A model that does not answer does not push the search past the agent's wait limit
    #[tokio::test]
    async fn find_gives_up_on_a_hanging_model() {
        let d = tempfile::tempdir().unwrap();
        async fn hang() {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await
        }
        let f = serve(Router::new().route("/v1/embeddings", post(hang)).route("/v1/rerank", post(hang))).await;
        let m = Memory::with_local(d.path(), testutil::cfg("/nonexistent"), local_models::LocalModels::fixed(d.path(), f.url.as_str())).with_budget(std::time::Duration::from_secs(1));
        seed_notes(&m, NOTES).await;
        let q = search::Query { text: "refund invoice".into(), ..Default::default() };
        let (_, r) = tokio::time::timeout(std::time::Duration::from_secs(8), m.find("p1", q)).await.expect("no overall limit").unwrap();
        assert_eq!(ids(&r), vec![2, 1]);
    }

    #[tokio::test]
    async fn find_falls_back_when_models_fail() {
        let d = tempfile::tempdir().unwrap();
        let q = search::Query { text: "refund invoice".into(), ..Default::default() };
        // not installed
        let m = testutil::mem(d.path());
        seed_notes(&m, NOTES).await;
        let plain = ids(&m.find("p1", q.clone()).await.unwrap().1);
        assert_eq!(plain, vec![2, 1]);
        // installed but dead server; then a server that returns errors
        let dead = Memory::with_local(d.path(), testutil::cfg("/nonexistent"), local_models::LocalModels::fixed(d.path(), "http://127.0.0.1:1"));
        assert_eq!(ids(&dead.find("p1", q.clone()).await.unwrap().1), plain);
        let f = serve(Router::new()).await;
        let bad = Memory::with_local(d.path(), testutil::cfg("/nonexistent"), local_models::LocalModels::fixed(d.path(), f.url.as_str()));
        assert_eq!(ids(&bad.find("p1", q).await.unwrap().1), plain);
    }

    #[tokio::test]
    async fn with_opens_once_and_migrates() {
        let dir = tempfile::tempdir().unwrap();
        let m = testutil::mem(dir.path());
        m.with("p1", |c| {
            c.execute_batch("CREATE TEMP TABLE marker (x)")?;
            Ok(())
        })
        .await
        .unwrap();
        let (has_marker, has_notes) = m
            .with("p1", |c| {
                let t: i64 = c.query_row("SELECT count(*) FROM temp.sqlite_master WHERE name='marker'", [], |r| r.get(0))?;
                let n: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE name='notes'", [], |r| r.get(0))?;
                Ok((t, n))
            })
            .await
            .unwrap();
        assert_eq!(has_marker, 1, "same connection");
        assert_eq!(has_notes, 1, "migrated");
        assert!(dir.path().join("memory/p1.db").exists());
    }
}

//! Selectable Claude models: the list is not kept by hand, the Claude Code CLI is asked. No prompt is
//! sent to the CLI; only the `initialize` control request is made and `models` in the reply is read.
//! The last successful list is kept in `<data_dir>/models.json`; if the CLI does not reply, that (or the
//! fallback list) is used.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, Mutex, RwLock};

use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::workspace::{valid_model_name, EFFORTS};

const INTERVAL: Duration = Duration::from_secs(60 * 60);
const RETRY: Duration = Duration::from_secs(10 * 60);
/// Refreshed in the background if older than this when the UI asks for the list
const STALE: Duration = Duration::from_secs(10 * 60);
const TIMEOUT: Duration = Duration::from_secs(30);
/// The process lives this much longer after the reply, so the CLI can refresh its own model cache in
/// the background
const LINGER: Duration = Duration::from_secs(5);
/// A new model shows as "new" for this many days
const NEW_DAYS: i64 = 7;

const INIT: &str = "{\"type\":\"control_request\",\"request_id\":\"sf-models\",\"request\":{\"subtype\":\"initialize\"}}\n";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    /// Previous version not in Claude Code's main list
    pub legacy: bool,
    /// Supported effort levels; empty: the model does not support effort
    pub efforts: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    models: Vec<ModelInfo>,
    fetched_at: Option<DateTime<Utc>>,
    /// Every model seen; `None`: was in the first list (not counted as new). Ones dropped from the list
    /// stay too.
    seen: BTreeMap<String, Option<DateTime<Utc>>>,
}

impl Saved {
    fn apply(&mut self, models: Vec<ModelInfo>, now: DateTime<Utc>) {
        let first = self.seen.is_empty();
        for m in &models {
            self.seen.entry(m.id.clone()).or_insert((!first).then_some(now));
        }
        self.models = models;
        self.fetched_at = Some(now);
    }

    fn view(&self, now: DateTime<Utc>) -> Catalog {
        let models = if self.models.is_empty() { fallback() } else { self.models.clone() };
        let is_new = |m: &ModelInfo| {
            !m.legacy && self.seen.get(&m.id).copied().flatten().is_some_and(|t| now - t < chrono::Duration::days(NEW_DAYS))
        };
        Catalog {
            models: models.into_iter().map(|m| ModelView { is_new: is_new(&m), info: m }).collect(),
            fetched_at: self.fetched_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelView {
    #[serde(flatten)]
    pub info: ModelInfo,
    pub is_new: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub models: Vec<ModelView>,
    /// `None`: the list was never obtained from the CLI, the fallback list is shown
    pub fetched_at: Option<DateTime<Utc>>,
}

/// Shown if no list was ever obtained from the CLI
fn fallback() -> Vec<ModelInfo> {
    [("claude-opus-5-6", "Opus 5.6"), ("claude-fable-5-2", "Fable 5.2"), ("claude-sonnet-5-6", "Sonnet 5.6"), ("claude-haiku-5-5", "Haiku 5.5")]
        .map(|(id, label)| ModelInfo { id: id.into(), label: label.into(), legacy: false, efforts: EFFORTS.map(String::from).to_vec() })
        .to_vec()
}

/// `models` in the `initialize` reply → list. Aliases (`opus`) are turned into real ids; the "default"
/// row is added (name taken from its description) only if the model it points to is not in the list
/// separately.
fn parse(models: &[Value]) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = vec![];
    let is_default = |m: &&Value| m["value"] == "default";
    for m in models.iter().filter(|m| !is_default(m)).chain(models.iter().filter(is_default)) {
        let Some(id) = m["resolvedModel"].as_str().or_else(|| m["value"].as_str().filter(|v| *v != "default")) else { continue };
        if !valid_model_name(id) || out.iter().any(|x| x.id == id) {
            continue;
        }
        let name = if is_default(&m) { m["description"].as_str().and_then(|d| d.split(" · ").next()) } else { m["displayName"].as_str() };
        let label = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(id).to_string();
        let efforts = m["supportedEffortLevels"].as_array().into_iter().flatten();
        let efforts = efforts.filter_map(Value::as_str).filter(|e| EFFORTS.contains(e)).map(String::from).collect();
        let info = ModelInfo { id: id.into(), label, legacy: m["overflow"] == true, efforts };
        if is_default(&m) { out.insert(0, info) } else { out.push(info) }
    }
    out
}

/// Asks the CLI for the model list. User settings are loaded (so the list matches what agents see),
/// hooks and MCP servers do not run.
async fn fetch(bin: &str, cwd: &Path) -> anyhow::Result<Vec<ModelInfo>> {
    tokio::fs::create_dir_all(cwd).await?;
    let mut child = Command::new(bin)
        .current_dir(cwd)
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .args(["--no-session-persistence", "--strict-mcp-config", "--setting-sources", "user"])
        .args(["--settings", r#"{"disableAllHooks":true}"#])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("spawn {bin}"))?;
    let mut stdin = child.stdin.take().context("stdin")?;
    let mut lines = BufReader::new(child.stdout.take().context("stdout")?).lines();
    let read = async {
        stdin.write_all(INIT.as_bytes()).await?;
        stdin.flush().await?;
        while let Some(line) = lines.next_line().await? {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if v["type"] != "control_response" {
                continue;
            }
            let models = parse(v["response"]["response"]["models"].as_array().map(Vec::as_slice).unwrap_or_default());
            if models.is_empty() {
                bail!("no models in the initialize response");
            }
            return Ok(models);
        }
        bail!("claude exited without an initialize response")
    };
    let models = tokio::time::timeout(TIMEOUT, read).await.context("timed out")??;
    tokio::spawn(async move {
        // stdin must stay open, otherwise the CLI exits right away
        let _keep = (stdin, lines);
        let _ = tokio::time::timeout(LINGER, child.wait()).await;
        let _ = child.kill().await;
    });
    Ok(models)
}

#[derive(Clone)]
pub struct Models {
    bin: String,
    file: PathBuf,
    cwd: PathBuf,
    saved: Arc<RwLock<Saved>>,
    /// Time of the last attempt; the lock also ensures one query at a time
    last_try: Arc<Mutex<Option<Instant>>>,
    /// Published when the list changes
    pub events: broadcast::Sender<Catalog>,
}

impl Models {
    pub fn load(data_dir: &Path, bin: &str) -> Self {
        let file = data_dir.join("models.json");
        let saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self {
            bin: bin.into(),
            cwd: data_dir.join("models-cwd"),
            file,
            saved: Arc::new(RwLock::new(saved)),
            last_try: Default::default(),
            events: broadcast::channel(16).0,
        }
    }

    pub async fn catalog(&self) -> Catalog {
        self.saved.read().await.view(Utc::now())
    }

    /// Asks the CLI if `min_age` has passed since the last attempt. On error the current list is kept.
    pub async fn refresh(&self, min_age: Duration) -> anyhow::Result<()> {
        let mut last = self.last_try.lock().await;
        if last.is_some_and(|t| t.elapsed() < min_age) {
            return Ok(());
        }
        let res = fetch(&self.bin, &self.cwd).await;
        *last = Some(Instant::now());
        let models = res?;
        let mut saved = self.saved.write().await;
        let changed = saved.models != models;
        saved.apply(models, Utc::now());
        let tmp = self.file.with_extension("json.tmp");
        tokio::fs::write(&tmp, serde_json::to_vec_pretty(&*saved)?).await?;
        tokio::fs::rename(&tmp, &self.file).await?;
        if changed {
            tracing::info!(count = saved.models.len(), "model list updated");
            let _ = self.events.send(saved.view(Utc::now()));
        }
        Ok(())
    }

    /// Refreshes at startup and hourly
    pub fn spawn(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let wait = match me.refresh(Duration::ZERO).await {
                    Ok(()) => INTERVAL,
                    Err(e) => {
                        tracing::warn!("could not get the model list from Claude Code: {e:#}");
                        RETRY
                    }
                };
                tokio::time::sleep(wait).await;
            }
        });
    }
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/models", get(list)).route("/api/models/refresh", post(refresh))
}

/// Returns the current list right away; if stale, refreshes in the background (the result arrives with
/// the `models` event)
async fn list(State(s): State<AppState>) -> Json<Catalog> {
    let m = s.models.clone();
    tokio::spawn(async move {
        if let Err(e) = m.refresh(STALE).await {
            tracing::warn!("could not get the model list from Claude Code: {e:#}");
        }
    });
    Json(s.models.catalog().await)
}

async fn refresh(State(s): State<AppState>) -> ApiResult<Json<Catalog>> {
    if let Err(e) = s.models.refresh(Duration::ZERO).await {
        tracing::warn!("could not get the model list from Claude Code: {e:#}");
        return Err(ApiError::invalid(tr!("Model listesi Claude Code'dan alınamadı.", "Could not get the model list from Claude Code.")));
    }
    Ok(Json(s.models.catalog().await))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn sample() -> Value {
        json!([
            { "value": "default", "resolvedModel": "claude-opus-5-6", "displayName": "Default (recommended)", "description": "Opus 5.6 · For complex work", "supportedEffortLevels": ["low"] },
            { "value": "opus", "resolvedModel": "claude-opus-5-6", "displayName": "Opus 5.6", "supportedEffortLevels": ["low", "max", "turbo"] },
            { "value": "claude-haiku-4-5", "displayName": "Haiku 4.5", "overflow": true },
            { "value": "bad id; rm", "displayName": "Bad" },
        ])
    }

    fn fake(dir: &Path, models: &Value) -> String {
        let reply = json!({ "type": "control_response", "response": { "subtype": "success", "response": { "models": models } } });
        std::fs::write(dir.join("reply"), format!("{reply}\n")).unwrap();
        let bin = dir.join("claude.sh");
        if !bin.exists() {
            // no reply before the request line arrives
            std::fs::write(&bin, format!("#!/bin/sh\nread -r l\ncase \"$l\" in *initialize*) cat '{}/reply';; esac\n", dir.display())).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        bin.to_string_lossy().into_owned()
    }

    #[test]
    fn parse_resolves_aliases_and_filters() {
        let v = parse(sample().as_array().unwrap());
        assert_eq!(v.len(), 2, "{v:?}");
        assert_eq!((v[0].id.as_str(), v[0].label.as_str(), v[0].legacy), ("claude-opus-5-6", "Opus 5.6", false));
        assert_eq!(v[0].efforts, ["low", "max"]);
        assert_eq!((v[1].id.as_str(), v[1].legacy, v[1].efforts.len()), ("claude-haiku-4-5", true, 0));
        // a model named only in the "default" row is not lost
        let only = parse(&sample().as_array().unwrap()[..1]);
        assert_eq!((only[0].id.as_str(), only[0].label.as_str()), ("claude-opus-5-6", "Opus 5.6"));
    }

    #[tokio::test]
    async fn new_model_is_detected_published_and_persisted() {
        let d = tempfile::tempdir().unwrap();
        let mut list = sample();
        let bin = fake(d.path(), &list);
        let m = Models::load(d.path(), &bin);
        assert!(m.catalog().await.fetched_at.is_none());
        assert_eq!(m.catalog().await.models.len(), fallback().len());
        m.refresh(Duration::ZERO).await.unwrap();
        assert!(m.catalog().await.models.iter().all(|x| !x.is_new), "the first list is not new");

        let mut ev = m.events.subscribe();
        list.as_array_mut().unwrap().push(json!({ "value": "opus-next", "resolvedModel": "claude-opus-6", "displayName": "Opus 6" }));
        fake(d.path(), &list);
        m.refresh(Duration::from_secs(600)).await.unwrap();
        assert_eq!(m.catalog().await.models.len(), 2, "just tried, not asked again");
        m.refresh(Duration::ZERO).await.unwrap();
        let new: Vec<_> = ev.try_recv().unwrap().models.into_iter().filter(|x| x.is_new).map(|x| x.info.id).collect();
        assert_eq!(new, ["claude-opus-6"]);
        // no change, no event
        m.refresh(Duration::ZERO).await.unwrap();
        assert!(ev.try_recv().is_err());
        // on restart the saved list stays if the CLI is broken
        let m = Models::load(d.path(), "/nonexistent/claude");
        assert!(m.refresh(Duration::ZERO).await.is_err());
        assert!(m.catalog().await.models.iter().any(|x| x.is_new && x.info.id == "claude-opus-6"));
    }

    #[test]
    fn new_mark_expires() {
        let mut s = Saved::default();
        let now = Utc::now();
        let mut v = fallback();
        s.apply(v.split_off(1), now);
        s.apply(fallback(), now);
        assert!(s.view(now).models[0].is_new);
        assert!(!s.view(now + chrono::Duration::days(NEW_DAYS)).models[0].is_new);
    }
}

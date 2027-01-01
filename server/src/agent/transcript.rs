//! Per-job event log for the panel's chat view:
//! `<data_dir>/transcripts/<jobId>.jsonl` (at most `MAX_LINES` lines; trimmed from the start beyond that).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};

/// Maximum number of items that can be read for a job
pub const MAX_LINES: usize = 500;
/// The file is trimmed when it reaches this many lines (to avoid rewriting on every append)
const TRIM_AT: usize = MAX_LINES + 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TranscriptItem {
    User {
        text: String,
        at: DateTime<Utc>,
        /// Message Factory sent to the agent (task, answer list, nudge); not written by the user
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        system: bool,
    },
    Assistant {
        text: String,
        at: DateTime<Utc>,
    },
    Tool {
        tool: String,
        target: String,
        /// `ok` | `error`
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        /// Short diff preview for Edit/Write (`-`/`+` lines)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
    },
    Subagent {
        name: String,
        task: String,
        /// `running` | `done`
        status: String,
    },
}

#[derive(Clone)]
pub struct Transcripts {
    dir: PathBuf,
    /// Line count per job (counted from the file on first use) and write lock
    counts: Arc<Mutex<HashMap<String, usize>>>,
    pub events: broadcast::Sender<(String, TranscriptItem)>,
}

impl Transcripts {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let (events, _) = broadcast::channel(512);
        Self { dir: data_dir.join("transcripts"), counts: Default::default(), events }
    }

    fn file(&self, job_id: &str) -> PathBuf {
        self.dir.join(format!("{job_id}.jsonl"))
    }

    pub async fn append(&self, job_id: &str, item: TranscriptItem) {
        let mut counts = self.counts.lock().await;
        let res: anyhow::Result<()> = async {
            tokio::fs::create_dir_all(&self.dir).await?;
            let file = self.file(job_id);
            let n = match counts.get(job_id) {
                Some(n) => *n,
                None => tokio::fs::read_to_string(&file).await.map(|s| s.lines().count()).unwrap_or(0),
            };
            let mut line = serde_json::to_string(&item)?;
            line.push('\n');
            use tokio::io::AsyncWriteExt;
            let mut f = tokio::fs::OpenOptions::new().create(true).append(true).open(&file).await?;
            f.write_all(line.as_bytes()).await?;
            let mut n = n + 1;
            if n >= TRIM_AT {
                let text = tokio::fs::read_to_string(&file).await?;
                let lines: Vec<&str> = text.lines().collect();
                let keep = &lines[lines.len().saturating_sub(MAX_LINES)..];
                let tmp = file.with_extension("jsonl.tmp");
                tokio::fs::write(&tmp, format!("{}\n", keep.join("\n"))).await?;
                tokio::fs::rename(&tmp, &file).await?;
                n = keep.len();
            }
            counts.insert(job_id.to_string(), n);
            Ok(())
        }
        .await;
        if let Err(e) = res {
            tracing::warn!(job = %job_id, "could not write transcript: {e:#}");
        }
        let _ = self.events.send((job_id.to_string(), item));
    }

    /// Last `limit` items (at most `MAX_LINES`), oldest to newest.
    pub async fn read(&self, job_id: &str, limit: usize) -> Vec<TranscriptItem> {
        let _guard = self.counts.lock().await;
        let Ok(text) = tokio::fs::read_to_string(self.file(job_id)).await else { return vec![] };
        let items: Vec<TranscriptItem> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let take = limit.min(MAX_LINES);
        items[items.len().saturating_sub(take)..].to_vec()
    }

    /// Also deletes the log when the job is deleted.
    pub async fn remove(&self, job_id: &str) {
        let mut counts = self.counts.lock().await;
        counts.remove(job_id);
        let _ = tokio::fs::remove_file(self.file(job_id)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transcript_is_capped() {
        let d = tempfile::tempdir().unwrap();
        let t = Transcripts::new(d.path());
        for i in 0..600 {
            t.append("j1", TranscriptItem::Assistant { text: format!("m{i}"), at: Utc::now() }).await;
        }
        let items = t.read("j1", 1000).await;
        assert_eq!(items.len(), 500);
        assert!(matches!(items.last(), Some(TranscriptItem::Assistant { text, .. }) if text == "m599"));
        assert_eq!(t.read("j1", 3).await.len(), 3);
        assert!(t.read("missing", 10).await.is_empty());
    }

    #[tokio::test]
    async fn serializes_with_kind_tag() {
        let v = serde_json::to_value(TranscriptItem::Tool { tool: "Read".into(), target: "a.rs".into(), status: "ok".into(), output: None, preview: None }).unwrap();
        assert_eq!(v["kind"], "tool");
        assert!(v.get("output").is_none());
    }
}

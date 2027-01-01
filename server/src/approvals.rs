//! Full list of what autonomous mode allowed, one file per job. The job itself keeps only the latest few as
//! events, and the chat drops old lines.

use std::io::Write;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::AppState;
use crate::error::ApiResult;
use crate::jobs::model::Stage;

#[derive(Debug, Serialize, Deserialize)]
pub struct Approval {
    at: DateTime<Utc>,
    stage: Stage,
    /// The command or the edit, never cut
    command: String,
}

fn file(data_dir: &Path, job_id: &str) -> PathBuf {
    data_dir.join("approvals").join(format!("{job_id}.jsonl"))
}

/// Not async: runs inside the update of the job, so that the two records cannot differ.
pub fn add(data_dir: &Path, job_id: &str, stage: Stage, command: &str) -> anyhow::Result<()> {
    let file = file(data_dir, job_id);
    std::fs::create_dir_all(data_dir.join("approvals"))?;
    let line = serde_json::to_string(&Approval { at: Utc::now(), stage, command: command.into() })?;
    std::fs::OpenOptions::new().create(true).append(true).open(&file)?.write_all(format!("{line}\n").as_bytes())?;
    Ok(())
}

/// Oldest to newest
async fn read(data_dir: &Path, job_id: &str) -> Vec<Approval> {
    let text = tokio::fs::read_to_string(file(data_dir, job_id)).await.unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

pub async fn remove(data_dir: &Path, job_id: &str) {
    let _ = tokio::fs::remove_file(file(data_dir, job_id)).await;
}

/// `GET /api/projects/{id}/jobs/{jobId}/approvals`
pub async fn list(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<Vec<Approval>>> {
    s.jobs.get(&id, &job_id).await.ok_or_else(crate::jobs::routes::job_not_found)?;
    Ok(Json(read(&s.data_dir, &job_id).await))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::{EventTone, Job, MAX_AUTO_EVENTS, MAX_EVENTS};

    #[tokio::test]
    async fn approvals_do_not_push_out_the_history() {
        let d = tempfile::tempdir().unwrap();
        let mut j = Job::new("p1", "SF-1".into());
        j.push_event("Moved to Development", EventTone::Info);
        j.push_event("No browser", EventTone::Warn);
        for i in 0..230 {
            add(d.path(), &j.id, Stage::Development, &format!("npm test {i}")).unwrap();
            j.push_approval(format!("Allowed npm test {i}"));
        }
        j.push_event("Task done", EventTone::Ok);
        let texts = |auto| j.events.iter().filter(|e| e.auto == auto).map(|e| e.text.as_str()).collect::<Vec<_>>();
        assert_eq!(texts(false), ["Moved to Development", "No browser", "Task done"]);
        assert_eq!((texts(true).len(), texts(true)[0], j.auto_approvals), (MAX_AUTO_EVENTS, "Allowed npm test 200", 230));
        // every one of them can still be read
        let all = read(d.path(), &j.id).await;
        assert!(all.len() == 230 && all[0].command == "npm test 0" && all[229].command == "npm test 229");
        // and the other events do not push out the approvals
        (0..MAX_EVENTS + 5).for_each(|i| j.push_event(format!("e{i}"), EventTone::Info));
        assert_eq!(j.events.len(), MAX_EVENTS + MAX_AUTO_EVENTS);
        remove(d.path(), &j.id).await;
        assert!(read(d.path(), &j.id).await.is_empty());
    }
}

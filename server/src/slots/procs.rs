//! Slot app processes: `start_command` runs in its own process group, output goes to
//! `<data_dir>/logs/<projectId>/<slot>/app.log` (not into the worktree).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::model::Project;
use crate::slots::env::{command_env, slot_env};

/// Maximum lines returned from the log file
pub const MAX_TAIL: usize = 400;
pub const DEFAULT_TAIL: usize = 40;
/// At most this many bytes are read from the end of the log
const TAIL_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    pub port: u32,
    pub url: String,
}

struct Running {
    child: Child,
    info: AppInfo,
}

#[derive(Clone, Default)]
pub struct AppProcs {
    inner: Arc<Mutex<HashMap<(String, String), Running>>>,
}

pub fn log_dir(data_dir: &Path, project_id: &str, slot_id: &str) -> PathBuf {
    data_dir.join("logs").join(project_id).join(slot_id)
}

pub fn log_file(dir: &Path) -> PathBuf {
    dir.join("app.log")
}

/// Sends a signal to the process group (group leader `pid`).
#[cfg(unix)]
pub fn signal_group(pid: u32, kill: bool) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;
    let sig = if kill { Signal::SIGKILL } else { Signal::SIGTERM };
    let _ = killpg(Pid::from_raw(pid as i32), sig);
}

#[cfg(not(unix))]
pub fn signal_group(_pid: u32, _kill: bool) {}

/// Signal for a single process (not a group); for ones outside a group, such as the agent process.
#[cfg(unix)]
pub fn signal_pid(pid: u32, kill: bool) {
    use nix::sys::signal::{Signal, kill as send};
    use nix::unistd::Pid;
    let _ = send(Pid::from_raw(pid as i32), if kill { Signal::SIGKILL } else { Signal::SIGTERM });
}

#[cfg(not(unix))]
pub fn signal_pid(_pid: u32, _kill: bool) {}

/// SIGTERM, then SIGKILL if it does not exit within 5 s; the child is reaped.
async fn terminate(mut child: Child) {
    let Some(pid) = child.id() else { return };
    signal_group(pid, false);
    if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
        signal_group(pid, true);
        let _ = child.wait().await;
    } else {
        // Leader exited; if children remain in the group, end them too
        signal_group(pid, true);
    }
}

impl AppProcs {
    /// `permit`: tainted round gate (`guardrails::exec_permit`); awaited after the old app is stopped and the
    /// log folder is prepared, right before the process starts (no other `await` in between). If it returns
    /// `None`, the app is not started and `Ok(None)` is returned. The (filesystem) race between the gate and
    /// the start is left to the planned operating system sandbox.
    pub async fn start(
        &self,
        project: &Project,
        slot_id: &str,
        log_dir: &Path,
        permit: impl std::future::Future<Output = Option<crate::guardrails::ExecPermit>>,
    ) -> anyhow::Result<Option<AppInfo>> {
        let cmd = project.slots.start_command.trim();
        if cmd.is_empty() {
            anyhow::bail!(err_tr!("Bu proje için başlatma komutu tanımlı değil", "No start command configured for this project"));
        }
        let env = slot_env(project, slot_id).ok_or_else(|| anyhow::anyhow!(err_tr!("Bilinmeyen slot", "Unknown slot")))?;
        let cwd = project.slots.slot_path(project, slot_id);
        if !cwd.is_dir() {
            anyhow::bail!(err_tr!("Slot klasörü yok: {}", "Slot folder does not exist: {}", cwd.display()));
        }
        self.stop(&project.id, slot_id).await;

        tokio::fs::create_dir_all(log_dir).await?;
        let Some(_permit) = permit.await else { return Ok(None) };
        let log = std::fs::File::create(log_file(log_dir))?;
        let mut command = Command::new("sh");
        command
            .env_remove("SF_DATA_DIR")
            .env_remove("SF_TOKEN")
            .env_remove("SF_URL")
            .arg("-c")
            .arg(crate::slots::env::expand_command(cmd, &env))
            .current_dir(&cwd)
            .envs(command_env(project, &env))
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        #[cfg(unix)]
        command.process_group(0);
        let child = command.spawn()?;
        let info = AppInfo {
            pid: child.id().unwrap_or(0),
            started_at: Utc::now(),
            port: env.port,
            url: format!("http://localhost:{}", env.port),
        };
        self.inner.lock().await.insert((project.id.clone(), slot_id.to_string()), Running { child, info: info.clone() });
        Ok(Some(info))
    }

    /// Stops the app if one is running and returns `true`.
    pub async fn stop(&self, project_id: &str, slot_id: &str) -> bool {
        let running = self.inner.lock().await.remove(&(project_id.to_string(), slot_id.to_string()));
        match running {
            Some(r) => {
                terminate(r.child).await;
                true
            }
            None => false,
        }
    }

    /// Before the server restarts itself
    pub async fn stop_all(&self) {
        let all: Vec<Running> = self.inner.lock().await.drain().map(|(_, r)| r).collect();
        futures_util::future::join_all(all.into_iter().map(|r| terminate(r.child))).await;
    }

    /// If the process exited on its own, removes the record and returns `None`.
    pub async fn status(&self, project_id: &str, slot_id: &str) -> Option<AppInfo> {
        let mut g = self.inner.lock().await;
        let key = (project_id.to_string(), slot_id.to_string());
        let r = g.get_mut(&key)?;
        if matches!(r.child.try_wait(), Ok(Some(_)) | Err(_)) {
            g.remove(&key);
            return None;
        }
        Some(r.info.clone())
    }
}

/// Last `n` lines of the file (at most `MAX_TAIL`). Empty if the file does not exist.
pub fn tail(log: &Path, n: usize) -> String {
    let n = n.clamp(1, MAX_TAIL);
    let Ok(mut f) = std::fs::File::open(log) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_BYTES);
    if std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.take(TAIL_BYTES).read_to_end(&mut buf);
    tail_lines(&String::from_utf8_lossy(&buf), n)
}

pub fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::env::tests::project;

    async fn ok() -> Option<crate::guardrails::ExecPermit> {
        Some(crate::guardrails::ExecPermit::for_test())
    }

    #[tokio::test]
    async fn refused_permit_stops_old_app_and_starts_nothing() {
        let d = tempfile::tempdir().unwrap();
        let mut p = project(&d.path().to_string_lossy());
        p.slots.start_command = "sleep 30".into();
        std::fs::create_dir_all(p.slots.slot_path(&p, "a")).unwrap();
        let procs = AppProcs::default();
        let logs = log_dir(d.path(), "p1", "a");
        procs.start(&p, "a", &logs, ok()).await.unwrap().unwrap();
        assert!(procs.start(&p, "a", &logs, async { None }).await.unwrap().is_none());
        assert!(procs.status("p1", "a").await.is_none(), "old app stopped, nothing new started");
    }

    #[tokio::test]
    async fn empty_start_command_is_error() {
        let d = tempfile::tempdir().unwrap();
        let p = project(&d.path().to_string_lossy());
        let err = AppProcs::default().start(&p, "a", d.path(), ok()).await.unwrap_err();
        let m = err.to_string();
        assert!(m.contains("start command"), "{m}");
    }

    #[tokio::test]
    async fn start_stop_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let mut p = project(&d.path().to_string_lossy());
        p.slots.start_command = "echo hello; sleep 30".into();
        std::fs::create_dir_all(p.slots.slot_path(&p, "a")).unwrap();
        let procs = AppProcs::default();
        let logs = log_dir(d.path(), "p1", "a");
        let info = procs.start(&p, "a", &logs, ok()).await.unwrap().unwrap();
        assert_eq!(info.url, "http://localhost:5100");
        assert!(procs.status("p1", "a").await.is_some());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(tail(&log_file(&logs), 10).contains("hello"));
        assert!(procs.stop("p1", "a").await);
        assert!(procs.status("p1", "a").await.is_none());
        assert!(!procs.stop("p1", "a").await);
    }

    #[tokio::test]
    async fn start_command_expands_ports() {
        let d = tempfile::tempdir().unwrap();
        let mut p = project(&d.path().to_string_lossy());
        p.slots.services = "web=1".into();
        p.slots.start_command = "echo {port:web} > out.txt; sleep 30".into();
        let wt = p.slots.slot_path(&p, "b");
        std::fs::create_dir_all(&wt).unwrap();
        let procs = AppProcs::default();
        procs.start(&p, "b", &log_dir(d.path(), "p1", "b"), ok()).await.unwrap().unwrap();
        let mut out = String::new();
        for _ in 0..50 {
            out = std::fs::read_to_string(wt.join("out.txt")).unwrap_or_default();
            if !out.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        procs.stop("p1", "b").await;
        assert_eq!(out.trim(), "5111");
    }

    #[tokio::test]
    async fn start_command_handles_odd_paths() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("my proj's");
        let mut p = project(&root.to_string_lossy());
        p.slots.start_command = "printf '%s|%s' \"$SF_PATH\" \"{path}\" > out.txt; sleep 30".into();
        let wt = p.slots.slot_path(&p, "a");
        std::fs::create_dir_all(&wt).unwrap();
        let procs = AppProcs::default();
        procs.start(&p, "a", &log_dir(d.path(), "p1", "a"), ok()).await.unwrap().unwrap();
        let mut out = String::new();
        for _ in 0..50 {
            out = std::fs::read_to_string(wt.join("out.txt")).unwrap_or_default();
            if !out.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        procs.stop("p1", "a").await;
        assert_eq!(out, format!("{0}|{0}", wt.to_string_lossy()));
    }

    #[tokio::test]
    async fn exited_app_is_not_running() {
        let d = tempfile::tempdir().unwrap();
        let mut p = project(&d.path().to_string_lossy());
        p.slots.start_command = "true".into();
        std::fs::create_dir_all(p.slots.slot_path(&p, "a")).unwrap();
        let procs = AppProcs::default();
        procs.start(&p, "a", &log_dir(d.path(), "p1", "a"), ok()).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(procs.status("p1", "a").await.is_none());
    }

    #[test]
    fn tail_is_capped() {
        let text: String = (1..=1000).map(|i| format!("{i}\n")).collect();
        let t = tail_lines(&text, 3);
        assert_eq!(t, "998\n999\n1000");
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("l.log");
        std::fs::write(&f, &text).unwrap();
        assert_eq!(tail(&f, 10_000).lines().count(), MAX_TAIL);
        assert_eq!(tail(&d.path().join("missing"), 5), "");
    }
}

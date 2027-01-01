//! Agents left behind by a server that was killed. Such a process works on until its turn ends, in the same
//! folder as the agent that would continue the job. Each agent's pid is kept in `<data_dir>/agents/` while it
//! runs; at start the ones still alive are ended.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::slots::procs::signal_pid;

fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("agents")
}

fn file(data_dir: &Path, pid: u32) -> PathBuf {
    dir(data_dir).join(format!("{pid}.pid"))
}

pub async fn remember(data_dir: &Path, pid: u32) {
    let res = async {
        tokio::fs::create_dir_all(dir(data_dir)).await?;
        tokio::fs::write(file(data_dir, pid), b"").await
    };
    if let Err(e) = res.await {
        tracing::warn!("could not record the agent process: {e}");
    }
}

pub async fn forget(data_dir: &Path, pid: u32) {
    let _ = tokio::fs::remove_file(file(data_dir, pid)).await;
}

/// Is the process an agent of this server? The pid may belong to another program by now: agents have the data
/// folder in their arguments (`--disallowedTools`).
async fn is_agent(data_dir: &Path, pid: u32) -> bool {
    let out = tokio::process::Command::new("ps").args(["-ww", "-o", "command=", "-p", &pid.to_string()]).output().await;
    let Ok(out) = out else { return false };
    let cmd = String::from_utf8_lossy(&out.stdout);
    cmd.contains("--input-format stream-json") && cmd.contains(&*data_dir.to_string_lossy())
}

/// Ends the agents of the previous server run. Before any job starts.
pub async fn reap(data_dir: &Path) {
    let Ok(mut rd) = tokio::fs::read_dir(dir(data_dir)).await else { return };
    let mut pids = vec![];
    while let Ok(Some(e)) = rd.next_entry().await {
        if let Some(pid) = e.path().file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) {
            pids.push(pid);
        }
    }
    for pid in pids {
        if is_agent(data_dir, pid).await {
            tracing::warn!(pid, "ending an agent left from the previous server run");
            signal_pid(pid, false);
            for _ in 0..50 {
                if !is_agent(data_dir, pid).await {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if is_agent(data_dir, pid).await {
                signal_pid(pid, true);
            }
        }
        forget(data_dir, pid).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_own_agents_are_ended() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().to_string_lossy().into_owned();
        // `sh -c <script> <args>`: the arguments are visible in `ps`; the builtin loop leaves no child behind
        let run = |args: &[&str]| std::process::Command::new("sh").args(["-c", "while :; do read -r _ || exit 0; done"]).args(args).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let mut agent = run(&["--input-format", "stream-json", &data]);
        let mut other = run(&["--input-format", "stream-json", "/another/data/folder"]);
        for c in [&agent, &other] {
            remember(d.path(), c.id()).await;
        }
        reap(d.path()).await;
        assert!(agent.wait().unwrap().code().is_none(), "ended by a signal");
        assert!(other.try_wait().unwrap().is_none(), "a process of something else is left alone");
        assert_eq!(std::fs::read_dir(d.path().join("agents")).unwrap().count(), 0);
        other.kill().unwrap();
        other.wait().unwrap();
    }
}

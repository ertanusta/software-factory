//! Bash jobs Factory runs in the slot: test, setup command and commit.

use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::git::git_out;
use crate::model::Project;
use crate::slots::env::{command_env, slot_env};
use crate::slots::procs::{signal_group, tail_lines};

/// Line limit of the output returned to the agent
pub const TAIL_LINES: usize = 40;
/// Upper bound of output kept in memory (last bytes)
const KEEP_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestSummary {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub tail: String,
}

/// Kills the process group when dropped (if the job finished there is no group, the signal is a no-op).
struct GroupGuard(Option<u32>);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            signal_group(pid, true);
        }
    }
}

/// Runs `cmd` with `sh -c` in the slot worktree (stderr is merged into stdout).
/// The process group is killed on timeout.
/// `_permit`: tainted round gate (`guardrails::exec_permit`); setup and cleanup commands also run in the
/// worktree.
pub async fn run_shell(project: &Project, slot_id: &str, cmd: &str, timeout: Duration, _permit: crate::guardrails::ExecPermit) -> anyhow::Result<TestSummary> {
    run_shell_args(project, slot_id, cmd, &[], &[], timeout).await
}

/// Like `run_shell`; `extra_env` is added on top of the slot command environment (chain Script node).
pub async fn run_shell_env(
    project: &Project,
    slot_id: &str,
    cmd: &str,
    extra_env: &[(String, String)],
    timeout: Duration,
    _permit: crate::guardrails::ExecPermit,
) -> anyhow::Result<TestSummary> {
    run_shell_args(project, slot_id, cmd, &[], extra_env, timeout).await
}

/// Like `run_shell`; `args` are not embedded in the shell code, they are passed as separate arguments
/// via `"$@"` (so values sent by the agent cannot cause command injection).
async fn run_shell_args(
    project: &Project,
    slot_id: &str,
    cmd: &str,
    args: &[String],
    extra_env: &[(String, String)],
    timeout: Duration,
) -> anyhow::Result<TestSummary> {
    let env = slot_env(project, slot_id).ok_or_else(|| anyhow::anyhow!(tr!("Bilinmeyen slot", "Unknown slot")))?;
    let cwd = project.slots.slot_path(project, slot_id);
    if !cwd.is_dir() {
        anyhow::bail!(tr!("Slot klasörü yok: {}", "Slot folder does not exist: {}", cwd.display()));
    }
    let mut command = Command::new("sh");
    command
        .env_remove("SF_DATA_DIR")
        .arg("-c")
        .arg({
            let cmd = crate::slots::env::expand_command(cmd, &env);
            if args.is_empty() { format!("exec 2>&1\n{cmd}") } else { format!("exec 2>&1\n{cmd} \"$@\"") }
        })
        .arg("sh")
        .args(args)
        .current_dir(&cwd)
        .envs(command_env(project, &env))
        .envs(extra_env.iter().map(|(k, v)| (k, v)))
        // Agent credentials must not leak into user commands
        .env_remove("SF_TOKEN")
        .env_remove("SF_URL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let started = Instant::now();
    let mut child = command.spawn()?;
    let pid = child.id();
    // If the future is cancelled (chain node stopped), the whole process group must die, not just `sh`
    let _group = GroupGuard(pid);
    let mut stdout = child.stdout.take().expect("stdout piped");
    let reader = tokio::spawn(async move {
        let mut kept: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = stdout.read(&mut buf).await {
            if n == 0 {
                break;
            }
            kept.extend_from_slice(&buf[..n]);
            if kept.len() > KEEP_BYTES * 2 {
                kept.drain(..kept.len() - KEEP_BYTES);
            }
        }
        kept
    });

    let (status, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(st) => (st?, false),
        Err(_) => {
            if let Some(pid) = pid {
                signal_group(pid, true);
            }
            (child.wait().await?, true)
        }
    };
    if let Some(pid) = pid {
        // Grandchildren left in the background must not keep the pipe open
        signal_group(pid, true);
    }
    let output = match tokio::time::timeout(Duration::from_secs(2), reader).await {
        Ok(Ok(b)) => b,
        _ => Vec::new(),
    };
    Ok(TestSummary {
        ok: status.success() && !timed_out,
        exit_code: status.code(),
        duration_ms: started.elapsed().as_millis() as u64,
        timed_out,
        tail: tail_lines(&String::from_utf8_lossy(&output), TAIL_LINES),
    })
}

/// `_permit`: the tainted round gate was passed (`guardrails::exec_permit`)
pub async fn run_tests(project: &Project, slot_id: &str, filter: Option<&str>, timeout: Duration, _permit: crate::guardrails::ExecPermit) -> anyhow::Result<TestSummary> {
    let base = project.slots.test_command.trim();
    if base.is_empty() {
        anyhow::bail!(err_tr!("Bu proje için test komutu tanımlı değil", "No test command configured for this project"));
    }
    let args = match filter {
        Some(f) => filter_args(f).map_err(|e| anyhow::anyhow!(e))?,
        None => vec![],
    };
    run_shell_args(project, slot_id, base, &args, &[], timeout).await
}

/// Splits the test filter into arguments. Only safe characters (letters, digits, `_:./=@,+-`)
/// and words not starting with `-` are accepted; the agent cannot inject a command or an option to the
/// test tool through the filter.
pub fn filter_args(filter: &str) -> Result<Vec<String>, String> {
    let words: Vec<String> = filter.split_whitespace().map(str::to_string).collect();
    if words.len() > 20 || filter.len() > 500 {
        return Err(err_tr!("Test filtresi çok uzun", "Test filter is too long"));
    }
    for w in &words {
        let ok = !w.starts_with('-') && w.chars().all(|c| c.is_ascii_alphanumeric() || "_:./=@,+-".contains(c));
        if !ok {
            return Err(err_tr!(
                "Geçersiz test filtresi: '{w}' (harf, rakam ve _:./=@,+- kullanılabilir; '-' ile başlayamaz)",
                "Invalid test filter: '{w}' (letters, digits and _:./=@,+- allowed; must not start with '-')"
            ));
        }
    }
    Ok(words)
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitResult {
    pub repo: String,
    /// `None` = no changes to commit
    pub hash: Option<String>,
}

pub async fn commit(project: &Project, slot_id: &str, message: &str) -> anyhow::Result<Vec<CommitResult>> {
    let message = message.trim();
    if message.is_empty() {
        anyhow::bail!(err_tr!("Commit mesajı boş", "The commit message is empty"));
    }
    let mut out = vec![];
    for (repo, (_, dir)) in project.git.repos.iter().zip(crate::slots::worktree::repo_dirs(project, slot_id)) {
        if !dir.join(".git").exists() {
            anyhow::bail!(err_tr!("Slotta worktree yok: {}", "No worktree in the slot: {}", dir.display()));
        }
        git_out(&dir, &["add", "-A"]).await?;
        let hash = if git_out(&dir, &["status", "--porcelain"]).await?.is_empty() {
            None
        } else {
            git_out(&dir, &["commit", "-q", "-m", message]).await?;
            Some(git_out(&dir, &["rev-parse", "--short", "HEAD"]).await?)
        };
        out.push(CommitResult { repo: repo.name.clone(), hash });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::testutil::git_project;

    fn project_in(d: &std::path::Path, test_cmd: &str) -> Project {
        let mut p = crate::slots::env::tests::project(&d.to_string_lossy());
        p.slots.test_command = test_cmd.into();
        std::fs::create_dir_all(p.slots.slot_path(&p, "a")).unwrap();
        p
    }

    #[tokio::test]
    async fn test_timeout_kills() {
        let d = tempfile::tempdir().unwrap();
        let p = project_in(d.path(), "sleep 5");
        let t = Instant::now();
        let s = run_tests(&p, "a", None, Duration::from_secs(1), crate::guardrails::ExecPermit::for_test()).await.unwrap();
        assert!(s.timed_out && !s.ok);
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    }

    #[tokio::test]
    async fn test_summary_tail_is_capped() {
        let d = tempfile::tempdir().unwrap();
        let p = project_in(d.path(), "seq 1 100");
        let s = run_tests(&p, "a", None, Duration::from_secs(10), crate::guardrails::ExecPermit::for_test()).await.unwrap();
        assert!(s.ok);
        assert_eq!(s.exit_code, Some(0));
        assert_eq!(s.tail.lines().count(), 40);
        assert_eq!(s.tail.lines().last(), Some("100"));
    }

    #[tokio::test]
    async fn test_failure_filter_stderr_and_env() {
        let d = tempfile::tempdir().unwrap();
        let mut p = project_in(d.path(), "echo \"port=$PORT\" >&2; echo");
        p.slots.env = "PORT={port}".into();
        p.slots.test_command = "f() { echo \"port=$PORT\" >&2; echo \"args=$*\"; exit 3; }; f".into();
        let s = run_tests(&p, "a", Some("reports  unit"), Duration::from_secs(10), crate::guardrails::ExecPermit::for_test()).await.unwrap();
        assert!(!s.ok && !s.timed_out);
        assert_eq!(s.exit_code, Some(3));
        assert!(s.tail.contains("args=reports unit"), "{}", s.tail);
        assert!(s.tail.contains("port=5100"), "{}", s.tail);
        p.slots.test_command = String::new();
        assert!(run_tests(&p, "a", None, Duration::from_secs(1), crate::guardrails::ExecPermit::for_test()).await.is_err());
    }

    #[tokio::test]
    async fn test_command_handles_odd_paths() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("my proj's");
        // "$SF_PATH" for a path with spaces; hand-quoted "{path}"/"{db}" does not break either
        let p = project_in(&root, "printf '%s|' \"$SF_PATH\" \"{path}\" \"{db}\" \"$SF_DB\"");
        let s = run_tests(&p, "a", None, Duration::from_secs(10), crate::guardrails::ExecPermit::for_test()).await.unwrap();
        assert!(s.ok, "{}", s.tail);
        let wt = p.slots.slot_path(&p, "a");
        assert_eq!(s.tail.trim_end(), format!("{0}|{0}|order-service_a|order-service_a|", wt.to_string_lossy()));
    }

    #[tokio::test]
    async fn path_placeholder_cannot_inject_shell() {
        let d = tempfile::tempdir().unwrap();
        for name in ["a$(touch pwned)b", "a;touch pwned;b", "a`touch pwned`b"] {
            let root = d.path().join(name);
            // unquoted use does not interpret the value as source either (it is only split on spaces);
            // double-quoted use yields the path as is
            let p = project_in(&root, "ls {path} >/dev/null 2>&1; printf '%s|' \"{path}\" \"{db}\"");
            let s = run_tests(&p, "a", None, Duration::from_secs(10), crate::guardrails::ExecPermit::for_test()).await.unwrap();
            assert!(s.ok, "{}", s.tail);
            let wt = p.slots.slot_path(&p, "a");
            assert_eq!(s.tail.trim_end(), format!("{}|order-service_a|", wt.to_string_lossy()), "{name}");
            assert!(!wt.join("pwned").exists() && !d.path().join("pwned").exists(), "{name}");
        }
    }

    #[tokio::test]
    async fn filter_cannot_inject_shell() {
        let d = tempfile::tempdir().unwrap();
        let p = project_in(d.path(), "echo ok");
        for bad in ["x; touch pwned", "$(touch pwned)", "`id`", "a|b", "--config=evil", "a && b", "a>b"] {
            assert!(filter_args(bad).is_err(), "{bad}");
            assert!(run_tests(&p, "a", Some(bad), Duration::from_secs(5), crate::guardrails::ExecPermit::for_test()).await.is_err(), "{bad}");
        }
        assert!(!d.path().join(".worktrees/a/pwned").exists());
        assert_eq!(filter_args("web/src/a.spec.ts reports:unit").unwrap().len(), 2);
    }

    #[tokio::test]
    async fn commit_nothing_is_ok() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let r = commit(&p, "a", "empty").await.unwrap();
        assert_eq!(r.len(), 1);
        assert!(r[0].hash.is_none());
    }

    #[tokio::test]
    async fn commit_returns_hash() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let path = crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        std::fs::write(path.join("new.txt"), "x").unwrap();
        let r = commit(&p, "a", "feat: new").await.unwrap();
        let h = r[0].hash.clone().unwrap();
        assert!(h.len() >= 7);
        assert_eq!(git_out(&path, &["log", "-1", "--format=%s"]).await.unwrap(), "feat: new");
        assert_eq!(commit(&p, "a", "again").await.unwrap()[0].hash, None);
        assert!(commit(&p, "a", "  ").await.is_err());
    }
}

//! Slot worktrees: one `git worktree` under `<slot path>/<rel_path>` for each git repo.

use std::path::{Path, PathBuf};

use crate::git::git_out;
use crate::model::{Project, RepoInfo};

/// Branch name from the job key: `SF-12` → `sf/sf-12`
pub fn branch_name(job_key: &str) -> String {
    format!("sf/{}", job_key.to_lowercase())
}

pub(crate) fn target_of(project: &Project, repo: &RepoInfo, slot_id: &str) -> PathBuf {
    let base = project.slots.slot_path(project, slot_id);
    if repo.rel_path == "." || repo.rel_path.is_empty() { base } else { base.join(&repo.rel_path) }
}

/// The slot worktree's working folder inside each repo (for commands and git operations).
pub fn repo_dirs(project: &Project, slot_id: &str) -> Vec<(String, PathBuf)> {
    project.git.repos.iter().map(|r| (r.rel_path.clone(), target_of(project, r, slot_id))).collect()
}

pub(crate) async fn branch_exists(root: &Path, branch: &str) -> bool {
    git_out(root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")]).await.is_ok()
}

/// Local short name of the repo's default branch: `origin/HEAD` (`origin/main` → `main`), else the branch
/// recorded when the repo was linked. Does not fall back to the main folder's current branch (or a
/// detached HEAD); error if neither exists.
pub async fn default_branch(root: &Path, repo: &RepoInfo) -> anyhow::Result<String> {
    if let Ok(b) = git_out(root, &["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"]).await
        && let Some(b) = b.strip_prefix("origin/").filter(|b| !b.is_empty())
    {
        return Ok(b.to_string());
    }
    match repo.branch.as_deref().filter(|b| !b.is_empty() && *b != "HEAD") {
        Some(b) => Ok(b.to_string()),
        None => {
            let name = &repo.name;
            anyhow::bail!(tr!(
                "{name}: varsayılan dal belirlenemedi (origin/HEAD ve kayıtlı dal yok); hedef dalı açıkça yazın",
                "{name}: could not determine the default branch (no origin/HEAD and no recorded branch); set the target branch explicitly"
            ))
        }
    }
}

/// Starting point of a new branch: `origin/HEAD`, else the repo's current branch, else `HEAD`.
pub(crate) async fn base_ref(root: &Path, repo: &RepoInfo) -> String {
    if let Ok(b) = git_out(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await
        && !b.is_empty()
    {
        return b;
    }
    if let Ok(b) = git_out(root, &["symbolic-ref", "--short", "-q", "HEAD"]).await
        && !b.is_empty()
    {
        return b;
    }
    repo.branch.clone().filter(|b| !b.is_empty()).unwrap_or_else(|| "HEAD".into())
}

/// If the slot worktree is not on the job's branch (e.g. the detached HEAD of a merge left half done in
/// an old version), repairs it: if HEAD is at or ahead of the branch tip, the branch is fast-forwarded to
/// HEAD and checked out (detached commits are not lost). If HEAD has diverged from the branch, it is not
/// touched and an error is returned. Returned list: names of the repaired repos.
pub async fn ensure_on_branch(project: &Project, slot_id: &str, branch: &str) -> anyhow::Result<Vec<String>> {
    let want = format!("refs/heads/{branch}");
    let mut fixed = vec![];
    for repo in &project.git.repos {
        let dir = target_of(project, repo, slot_id);
        if !dir.join(".git").exists() {
            continue;
        }
        let name = &repo.name;
        if git_out(&dir, &["symbolic-ref", "-q", "HEAD"]).await.is_ok_and(|r| r == want) {
            continue;
        }
        let rev = |r: String| {
            let dir = dir.clone();
            async move { git_out(&dir, &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")]).await.ok() }
        };
        let (Some(head), Some(tip)) = (rev("HEAD".into()).await, rev(want.clone()).await) else {
            anyhow::bail!(tr!("{name}: slot worktree'si '{branch}' dalında değil", "{name}: the slot worktree is not on branch '{branch}'"));
        };
        if head != tip {
            if git_out(&dir, &["merge-base", "--is-ancestor", &tip, &head]).await.is_err() {
                anyhow::bail!(tr!(
                    "{name}: slot worktree'si '{branch}' dalında değil ve dalla ayrışmış; elle düzeltin",
                    "{name}: the slot worktree is not on branch '{branch}' and has diverged from it; fix it manually"
                ));
            }
            git_out(&dir, &["update-ref", &want, &head, &tip]).await?;
        }
        let x = crate::git::neutralize_repo_drivers(&dir).await.ok_or_else(|| anyhow::anyhow!("{name}: unsafe repository configuration"))?;
        crate::git::git_out_with(&dir, &x, &["checkout", "-q", branch, "--"]).await?;
        fixed.push(name.clone());
    }
    Ok(fixed)
}

fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).map(|mut d| d.next().is_none()).unwrap_or(false)
}

/// Prepares the worktree for each repo and returns the slot folder path.
/// If the folder is already a worktree of the same branch it is left alone; if on another branch it is
/// removed and recreated.
/// `base`: if the branch does not exist yet, it is opened from this ref (from the default branch if not
/// given).
pub async fn prepare(project: &Project, slot_id: &str, branch: &str, base: Option<&str>) -> anyhow::Result<PathBuf> {
    if !project.git.linked || project.git.repos.is_empty() {
        anyhow::bail!(tr!("Proje bir git deposuna bağlı değil", "The project is not linked to a git repository"));
    }
    for repo in &project.git.repos {
        let root = Path::new(&repo.root);
        let target = target_of(project, repo, slot_id);
        let target_s = target.to_string_lossy().into_owned();
        // Prune leftover records of deleted folders
        let _ = git_out(root, &["worktree", "prune"]).await;
        if target.join(".git").exists() {
            // Full ref comparison: with a tag of the same name, the short name becomes "heads/<branch>"
            let current = git_out(&target, &["symbolic-ref", "-q", "HEAD"]).await.unwrap_or_default();
            if current == format!("refs/heads/{branch}") {
                continue;
            }
            git_out(root, &["worktree", "remove", "--force", &target_s]).await?;
        } else if target.exists() && !is_empty_dir(&target) {
            anyhow::bail!(tr!(
                "Slot klasörü boş değil ve bir worktree değil: {}",
                "The slot folder is not empty and is not a worktree: {}",
                target_s
            ));
        }
        if branch_exists(root, branch).await {
            git_out(root, &["worktree", "add", &target_s, branch]).await?;
        } else {
            let from = match base {
                Some(b) => b.to_string(),
                None => base_ref(root, repo).await,
            };
            git_out(root, &["worktree", "add", "-b", branch, &target_s, &from]).await?;
        }
    }
    let slot = project.slots.slot_path(project, slot_id);
    // SF files are not in the repo: copied so agents see them in the worktree too
    let (root, dst) = (std::path::PathBuf::from(&project.path), slot.clone());
    tokio::task::spawn_blocking(move || crate::workspace::copy_sf_files(&root, &dst)).await??;
    Ok(slot)
}

/// Uncommitted changes in the slot's worktrees (new files too, ignored ones not), as paths relative to the
/// slot folder. Error if a worktree that has files cannot be checked.
pub async fn uncommitted(project: &Project, slot_id: &str) -> anyhow::Result<Vec<String>> {
    let mut out = vec![];
    for (rel, dir) in repo_dirs(project, slot_id) {
        if !dir.exists() || is_empty_dir(&dir) {
            continue;
        }
        anyhow::ensure!(dir.join(".git").exists(), "not a worktree: {}", dir.display());
        for line in crate::git::repo_status(&dir, true).await?.lines() {
            // `XY path`; the first line may have lost its leading space
            let Some((_, path)) = line.trim_start().split_once(' ') else { continue };
            let path = path.trim_start();
            out.push(if rel == "." || rel.is_empty() { path.to_string() } else { format!("{rel}/{path}") });
        }
    }
    Ok(out)
}

/// Removes the worktrees (`--force`) and cleans leftovers; deletes the branch if `delete_branch` is given.
/// An error in one repo does not stop the others; the first error is returned at the end.
pub async fn remove(project: &Project, slot_id: &str, delete_branch: Option<&str>) -> anyhow::Result<()> {
    let mut first_err: Option<anyhow::Error> = None;
    for repo in &project.git.repos {
        let root = Path::new(&repo.root);
        let target = target_of(project, repo, slot_id);
        let target_s = target.to_string_lossy().into_owned();
        if target.exists()
            && let Err(e) = git_out(root, &["worktree", "remove", "--force", &target_s]).await
        {
            // If git does not know it (broken record), delete the folder directly
            if let Err(e2) = tokio::fs::remove_dir_all(&target).await {
                first_err.get_or_insert(anyhow::anyhow!("{e:#}; {e2}"));
            }
        }
        let _ = git_out(root, &["worktree", "prune"]).await;
        if let Some(b) = delete_branch
            && branch_exists(root, b).await
            && let Err(e) = git_out(root, &["branch", "-D", b]).await
        {
            first_err.get_or_insert(e);
        }
    }
    // In a multi-repo project, also remove the slot folder if it is left empty
    let _ = tokio::fs::remove_dir(project.slots.slot_path(project, slot_id)).await;
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::testutil::git_project;

    #[test]
    fn branch_names() {
        assert_eq!(branch_name("SF-12"), "sf/sf-12");
    }

    #[tokio::test]
    async fn prepare_creates_worktree_on_branch() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let path = prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        assert!(path.join("README.md").exists());
        let b = git_out(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).await.unwrap();
        assert_eq!(b, "sf/sf-1");
    }

    #[tokio::test]
    async fn prepare_copies_sf_files_into_slot() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        std::fs::create_dir_all(d.path().join(".claude/agents")).unwrap();
        std::fs::write(d.path().join(".claude/PROJECT.md"), "doc").unwrap();
        std::fs::write(d.path().join(".claude/agents/sf-reviewer.md"), "rev").unwrap();
        let path = prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        assert_eq!(std::fs::read_to_string(path.join(".claude/PROJECT.md")).unwrap(), "doc");
        assert!(path.join(".claude/agents/sf-reviewer.md").is_file());
    }

    #[tokio::test]
    async fn existing_worktree_is_reused() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let path = prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        std::fs::write(path.join("work.txt"), "x").unwrap();
        prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        assert!(path.join("work.txt").exists(), "must be reused, not deleted");
        // Another job's branch: recreated
        prepare(&p, "a", "sf/sf-2", None).await.unwrap();
        let b = git_out(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).await.unwrap();
        assert_eq!(b, "sf/sf-2");
        assert!(!path.join("work.txt").exists());
    }

    #[tokio::test]
    async fn existing_worktree_is_reused_despite_same_named_tag() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let path = prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        // tag with the same name as the branch: the short name becomes "heads/sf/sf-1", the worktree must still
        // be recognized
        git_out(d.path(), &["tag", "sf/sf-1"]).await.unwrap();
        std::fs::write(path.join("work.txt"), "x").unwrap();
        prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        assert!(path.join("work.txt").exists(), "uncommitted change was deleted");
    }

    #[tokio::test]
    async fn ensure_on_branch_repairs_detached_slot() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let path = prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let g = |args: &[&str]| crate::chain::merge::tests::sh(&path, args);
        // detached, at the branch tip
        g(&["checkout", "-q", "--detach"]);
        ensure_on_branch(&p, "a", "sf/sf-1").await.unwrap();
        assert_eq!(g(&["symbolic-ref", "HEAD"]), "refs/heads/sf/sf-1");
        // detached with a commit ahead of the branch: the branch is moved forward, the commit is not lost
        g(&["checkout", "-q", "--detach"]);
        std::fs::write(path.join("w.txt"), "w").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "detached work"]);
        let work = g(&["rev-parse", "HEAD"]);
        ensure_on_branch(&p, "a", "sf/sf-1").await.unwrap();
        assert_eq!(g(&["symbolic-ref", "HEAD"]), "refs/heads/sf/sf-1");
        assert_eq!(g(&["rev-parse", "refs/heads/sf/sf-1"]), work);
        // diverged: left untouched, error
        g(&["checkout", "-q", "--detach", "HEAD~1"]);
        std::fs::write(path.join("x.txt"), "x").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "diverged"]);
        assert!(ensure_on_branch(&p, "a", "sf/sf-1").await.is_err());
        assert_eq!(g(&["rev-parse", "refs/heads/sf/sf-1"]), work);
    }

    #[tokio::test]
    async fn existing_branch_is_checked_out() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        git_out(d.path(), &["branch", "sf/sf-3"]).await.unwrap();
        let path = prepare(&p, "b", "sf/sf-3", None).await.unwrap();
        assert_eq!(git_out(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).await.unwrap(), "sf/sf-3");
    }

    #[tokio::test]
    async fn remove_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let path = prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        remove(&p, "a", None).await.unwrap();
        assert!(!path.exists());
        let list = git_out(d.path(), &["worktree", "list"]).await.unwrap();
        assert_eq!(list.lines().count(), 1);
    }

    #[tokio::test]
    async fn delete_branch_removes_branch() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        remove(&p, "a", Some("sf/sf-1")).await.unwrap();
        assert!(!branch_exists(d.path(), "sf/sf-1").await);
    }

    #[tokio::test]
    async fn default_branch_strips_origin() {
        let d = tempfile::tempdir().unwrap();
        let origin = d.path().join("o");
        std::fs::create_dir_all(&origin).unwrap();
        let p = git_project(&origin);
        assert_eq!(default_branch(&origin, &p.git.repos[0]).await.unwrap(), "main");
        let clone = d.path().join("c");
        let st = std::process::Command::new("git").args(["clone", "-q"]).arg(&origin).arg(&clone).status().unwrap();
        assert!(st.success());
        std::process::Command::new("git").arg("-C").arg(&clone).args(["checkout", "-q", "-b", "dev"]).status().unwrap();
        assert_eq!(git_out(&clone, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await.unwrap(), "origin/main");
        assert_eq!(default_branch(&clone, &p.git.repos[0]).await.unwrap(), "main");
    }

    #[tokio::test]
    async fn default_branch_without_origin_uses_recorded_branch() {
        let d = tempfile::tempdir().unwrap();
        let mut p = git_project(d.path());
        // main folder on another branch or detached: the recorded branch (at linking) is used
        git_out(d.path(), &["checkout", "-q", "-b", "dev"]).await.unwrap();
        assert_eq!(default_branch(d.path(), &p.git.repos[0]).await.unwrap(), "main");
        git_out(d.path(), &["checkout", "-q", "--detach"]).await.unwrap();
        assert_eq!(default_branch(d.path(), &p.git.repos[0]).await.unwrap(), "main");
        p.git.repos[0].branch = None;
        assert!(default_branch(d.path(), &p.git.repos[0]).await.is_err());
        p.git.repos[0].branch = Some("HEAD".into());
        assert!(default_branch(d.path(), &p.git.repos[0]).await.is_err());
    }

    #[tokio::test]
    async fn not_linked_is_error() {
        let d = tempfile::tempdir().unwrap();
        let mut p = git_project(d.path());
        p.git.linked = false;
        assert!(prepare(&p, "a", "sf/x", None).await.is_err());
    }
}

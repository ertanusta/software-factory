//! Snapshot of the files a job changed: the fork point is recorded when the branch is first set up, and
//! at `Done` the `fork..branch` diff (file list + `--stat`) is written to the job record. So the job's
//! files are known even after the branch is merged into the target by a Merge node.

use std::path::Path;

use chrono::{DateTime, Utc};

use crate::git::git_out;
use crate::jobs::model::{BranchBase, ChangedFiles, ChangedSource, Job, RepoChanges, Stage};
use crate::model::Project;
use crate::slots::worktree;

pub const MAX_FILES: usize = 300;
pub const MAX_STAT_CHARS: usize = 4000;

/// The branch's fork point (`merge-base(base_ref, branch)`) for every repo that has no record or whose
/// record is invalid (not an ancestor of the branch). The caller replaces the old record of the
/// returned repos. A repo where it cannot be obtained is skipped.
pub async fn branch_bases(project: &Project, branch: &str, known: &[BranchBase]) -> Vec<BranchBase> {
    let mut out = vec![];
    for repo in &project.git.repos {
        if let Some(b) = known.iter().find(|b| b.repo == repo.rel_path)
            && git_out(Path::new(&repo.root), &["merge-base", "--is-ancestor", &b.sha, branch]).await.is_ok()
        {
            continue;
        }
        let root = Path::new(&repo.root);
        let base = worktree::base_ref(root, repo).await;
        if let Ok(sha) = git_out(root, &["merge-base", &base, branch]).await
            && !sha.is_empty()
        {
            out.push(BranchBase { repo: repo.rel_path.clone(), sha });
        }
    }
    out
}

fn clip_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}\n[truncated]", &s[..i]),
        None => s.to_string(),
    }
}

/// Changed files at `Done`. `Unavailable` if there is no branch or no repo has a range.
pub async fn capture(project: &Project, job: &Job, now: DateTime<Utc>) -> ChangedFiles {
    let mut repos = vec![];
    if let Some(branch) = job.branch.as_deref() {
        for repo in &project.git.repos {
            let root = Path::new(&repo.root);
            let Ok(tip) = git_out(root, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).await else { continue };
            let base = match job.branch_bases.iter().find(|b| b.repo == repo.rel_path) {
                Some(b) => b.sha.clone(),
                None => {
                    let r = worktree::base_ref(root, repo).await;
                    match git_out(root, &["merge-base", &r, &tip]).await {
                        Ok(b) => b,
                        Err(_) => continue,
                    }
                }
            };
            if base.is_empty() || base == tip {
                continue;
            }
            let q = ["-c", "core.quotePath=false"];
            let range = format!("{base}..{tip}");
            // If the main branch was merged into the branch (e.g. conflict resolution), a plain diff includes the
            // main branch's work too: in that case only the branch's own (first parent, non-merge) commits
            let merged = git_out(root, &["rev-list", "--merges", "--first-parent", &range]).await.map(|o| !o.trim().is_empty()).unwrap_or(false);
            let names = if merged {
                git_out(root, &[&q[..], &["log", "--first-parent", "--no-merges", "--name-only", "--format=", &range]].concat()).await
            } else {
                git_out(root, &[&q[..], &["diff", "--no-ext-diff", "--name-only", &base, &tip]].concat()).await
            };
            let Ok(names) = names else { continue };
            let mut files: Vec<String> = names.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
            files.sort();
            files.dedup();
            if files.is_empty() {
                continue;
            }
            files.truncate(MAX_FILES);
            let stat = if merged {
                String::new()
            } else {
                git_out(root, &[&q[..], &["diff", "--no-ext-diff", "--stat", &base, &tip]].concat()).await.unwrap_or_default()
            };
            repos.push(RepoChanges { repo: repo.rel_path.clone(), files, stat: clip_chars(&stat, MAX_STAT_CHARS) });
        }
    }
    let source = if repos.is_empty() { ChangedSource::Unavailable } else { ChangedSource::Git };
    ChangedFiles { at: now, source, repos }
}

/// If there is no changed files record: file list of the job's PRs (provider API). `None` if there is
/// no PR or any of them cannot be read (distilling goes on without files). `stat` is empty.
pub async fn pr_fallback(secrets: &crate::integrations::secrets::Secrets, project: &Project, job: &Job) -> Option<Vec<RepoChanges>> {
    if job.prs.is_empty() {
        return None;
    }
    let mut out: Vec<RepoChanges> = vec![];
    for pr in &job.prs {
        let (_, conn) = crate::integrations::conn_for(secrets, project, &pr.integration_id).await.ok()?;
        let files = conn.pr_files(&pr.scope, pr.number).await.ok()?;
        match out.iter_mut().find(|r| r.repo == pr.repo) {
            Some(r) => r.files.extend(files),
            None => out.push(RepoChanges { repo: pr.repo.clone(), files, stat: String::new() }),
        }
    }
    Some(out)
}

/// Is the job `Done` with no record taken yet for this `Done`
pub fn needs_capture(job: &Job) -> bool {
    job.stage == Stage::Done
        && !job.by_hand
        && match job.done_at {
            Some(done) => job.changed_files.as_ref().is_none_or(|c| c.at < done),
            None => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(st.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&st.stderr));
    }

    /// `a.rs` on `main`; on branch `sf/sf-1`, `a.rs` changes and `b/c.rs` is added; then back to `main`
    fn setup() -> (tempfile::TempDir, Project, Job) {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        std::fs::write(d.path().join("a.rs"), "fn a() {}\n").unwrap();
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "a"]);
        git(d.path(), &["switch", "-qc", "sf/sf-1"]);
        std::fs::write(d.path().join("a.rs"), "fn a() { 1; }\n").unwrap();
        std::fs::create_dir_all(d.path().join("b")).unwrap();
        std::fs::write(d.path().join("b/c.rs"), "fn c() {}\n").unwrap();
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "work"]);
        git(d.path(), &["switch", "-q", "main"]);
        let mut j = Job::new("p1", "SF-1".into());
        j.branch = Some("sf/sf-1".into());
        (d, p, j)
    }

    #[tokio::test]
    async fn capture_lists_branch_files_and_stat() {
        let (_d, p, j) = setup();
        let c = capture(&p, &j, Utc::now()).await;
        assert_eq!(c.source, ChangedSource::Git);
        assert_eq!(c.repos.len(), 1);
        assert_eq!(c.repos[0].repo, ".");
        assert_eq!(c.repos[0].files, vec!["a.rs", "b/c.rs"]);
        assert!(c.repos[0].stat.contains("2 files changed"), "{}", c.repos[0].stat);
    }

    #[tokio::test]
    async fn snapshot_after_merge_uses_recorded_base() {
        let (d, p, mut j) = setup();
        j.branch_bases = branch_bases(&p, "sf/sf-1", &[]).await;
        assert_eq!(j.branch_bases.len(), 1);
        assert!(branch_bases(&p, "sf/sf-1", &j.branch_bases).await.is_empty(), "known repos are skipped");
        let bogus = [BranchBase { repo: ".".into(), sha: "0000000000000000000000000000000000000001".into() }];
        assert_eq!(branch_bases(&p, "sf/sf-1", &bogus).await, j.branch_bases, "a base that is not an ancestor is replaced");
        git(d.path(), &["merge", "-q", "--no-ff", "-m", "merge", "sf/sf-1"]);
        let c = capture(&p, &j, Utc::now()).await;
        assert_eq!(c.source, ChangedSource::Git);
        assert_eq!(c.repos[0].files, vec!["a.rs", "b/c.rs"]);
        j.branch_bases.clear();
        assert_eq!(capture(&p, &j, Utc::now()).await.source, ChangedSource::Unavailable);
    }

    #[tokio::test]
    async fn main_merged_into_branch_is_not_counted() {
        let (d, p, mut j) = setup();
        j.branch_bases = branch_bases(&p, "sf/sf-1", &[]).await;
        std::fs::write(d.path().join("other.rs"), "fn o() {}\n").unwrap();
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "main work"]);
        git(d.path(), &["switch", "-q", "sf/sf-1"]);
        git(d.path(), &["merge", "-q", "--no-ff", "-m", "merge main", "main"]);
        std::fs::write(d.path().join("d.rs"), "fn d() {}\n").unwrap();
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "fix"]);
        git(d.path(), &["switch", "-q", "main"]);
        let c = capture(&p, &j, Utc::now()).await;
        assert_eq!(c.repos[0].files, vec!["a.rs", "b/c.rs", "d.rs"], "main's other.rs is not the job's file");
        assert!(!c.repos[0].stat.contains("other.rs"), "{}", c.repos[0].stat);
    }

    #[tokio::test]
    async fn missing_branch_is_unavailable() {
        let (_d, p, mut j) = setup();
        j.branch = Some("sf/nope".into());
        assert_eq!(capture(&p, &j, Utc::now()).await.source, ChangedSource::Unavailable);
        j.branch = None;
        assert_eq!(capture(&p, &j, Utc::now()).await.source, ChangedSource::Unavailable);
    }

    fn pr(iid: &str) -> crate::jobs::model::PrRef {
        crate::jobs::model::PrRef {
            repo: ".".into(),
            integration_id: iid.into(),
            provider: crate::integrations::Provider::Github,
            scope: "o/r".into(),
            number: 7,
            url: "u".into(),
            target_branch: "main".into(),
            head_sha: "abc".into(),
            pushed_at: Utc::now(),
            approvers_at_push: None,
        }
    }

    #[tokio::test]
    async fn pr_fallback_none_without_prs() {
        let (d, p, j) = setup();
        let secrets = crate::integrations::secrets::Secrets::load(d.path()).await.unwrap();
        assert!(pr_fallback(&secrets, &p, &j).await.is_none());
    }

    #[tokio::test]
    async fn pr_fallback_maps_repo() {
        use axum::routing::get;
        use axum::{Json, Router};
        let f = crate::integrations::testserver::serve(
            Router::new().route("/api/v3/repos/o/r/pulls/7/files", get(|| async { Json(serde_json::json!([{"filename": "src/x.rs"}, {"filename": "a.rs"}])) })),
        )
        .await;
        let (d, mut p, mut j) = setup();
        p.integrations.push(crate::integrations::Integration {
            id: "gh1".into(),
            provider: crate::integrations::Provider::Github,
            name: "gh".into(),
            url: f.url.as_str().trim_end_matches('/').to_string(),
            account: None,
            scopes: vec![],
            token_hint: None,
            insecure: false,
            status: Default::default(),
            created_at: Utc::now(),
        });
        let data = d.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let secrets = crate::integrations::secrets::Secrets::load(&data).await.unwrap();
        secrets.set("gh1", "tok-xyz").await.unwrap();
        j.prs = vec![pr("gh1")];
        let got = pr_fallback(&secrets, &p, &j).await.unwrap();
        assert_eq!(got, vec![RepoChanges { repo: ".".into(), files: vec!["a.rs".into(), "src/x.rs".into()], stat: String::new() }]);
        j.prs = vec![pr("missing")];
        assert!(pr_fallback(&secrets, &p, &j).await.is_none(), "unreadable PR → no fallback");
    }

    #[test]
    fn needs_capture_once_per_done() {
        let mut j = Job::new("p1", "SF-1".into());
        assert!(!needs_capture(&j));
        j.stage = Stage::Done;
        assert!(!needs_capture(&j), "no done_at");
        let t = Utc::now();
        j.done_at = Some(t);
        assert!(needs_capture(&j));
        j.changed_files = Some(ChangedFiles { at: t, source: ChangedSource::Unavailable, repos: vec![] });
        assert!(!needs_capture(&j));
        j.done_at = Some(t + chrono::Duration::seconds(1));
        assert!(needs_capture(&j), "done again");
    }
}

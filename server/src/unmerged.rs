//! Is the work of a finished job in what the project folder has checked out? SF never merges anything by
//! itself, so without a merge step in the chain the work stays on the job's branch.
//!
//! Cheap enough to ask when a page opens: one git call per repo lists the branches that are not merged, and the
//! comparison of a single branch is remembered by the two commits it depends on.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use serde::Serialize;

use crate::api::AppState;
use crate::error::ApiResult;
use crate::git::git_out;
use crate::jobs::model::{Job, Stage};
use crate::model::Project;

/// (HEAD, branch tip) → are the files the branch changed the same in both
static SAME_FILES: Mutex<Option<HashMap<(String, String), bool>>> = Mutex::new(None);
const CACHE_LIMIT: usize = 5000;
/// File names shown per overlapping job
const SHOWN_FILES: usize = 5;

/// Branches of a repo that its checked out commit does not contain
struct RepoState {
    root: String,
    rel_path: String,
    /// Checked out branch; the short commit if none is
    into: String,
    head: String,
    /// Every local branch and its tip
    tips: HashMap<String, String>,
    not_contained: HashSet<String>,
}

/// State of the project's repos, read once for any number of jobs
pub struct Merges(Vec<RepoState>);

impl Merges {
    pub async fn read(project: &Project) -> Self {
        let mut out = vec![];
        for repo in &project.git.repos {
            let root = Path::new(&repo.root);
            let refs = async |extra: &[&str]| git_out(root, &[&["for-each-ref", "--format=%(refname:lstrip=2) %(objectname)"], extra, &["refs/heads"]].concat()).await;
            let (Ok(head), Ok(all), Ok(open)) = (git_out(root, &["rev-parse", "--verify", "HEAD"]).await, refs(&[]).await, refs(&["--no-merged=HEAD"]).await) else { continue };
            let into = git_out(root, &["symbolic-ref", "--short", "-q", "HEAD"]).await.unwrap_or_else(|_| head.chars().take(8).collect());
            let pairs = |s: &str| s.lines().filter_map(|l| l.split_once(' ')).map(|(n, t)| (n.to_string(), t.to_string())).collect::<Vec<_>>();
            out.push(RepoState { root: repo.root.clone(), rel_path: repo.rel_path.clone(), into, head, tips: pairs(&all).into_iter().collect(), not_contained: pairs(&open).into_iter().map(|(n, _)| n).collect() });
        }
        Merges(out)
    }

    /// The first repo, if any, whose checked out commit lacks the job's work: the branch is not contained, and
    /// the files it changed differ (they would not after a squash or rebase merge, unless they were changed
    /// again since). A branch that is gone cannot be checked and counts as merged.
    async fn missing_in(&self, job: &Job) -> Option<&RepoState> {
        let branch = job.branch.as_deref()?;
        for r in &self.0 {
            if let Some(tip) = r.tips.get(branch).filter(|_| r.not_contained.contains(branch))
                && !same_files(r, tip).await
            {
                return Some(r);
            }
        }
        None
    }

    pub async fn contains(&self, job: &Job) -> bool {
        self.missing_in(job).await.is_none()
    }
}

async fn same_files(r: &RepoState, tip: &str) -> bool {
    let key = (r.head.clone(), tip.to_string());
    if let Some(known) = SAME_FILES.lock().unwrap().as_ref().and_then(|c| c.get(&key).copied()) {
        return known;
    }
    let names = async |range: String| git_out(Path::new(&r.root), &["diff", "--name-only", "--no-renames", "--no-ext-diff", "--no-textconv", &range, "--"]).await;
    let (Ok(changed), Ok(differs)) = (names(format!("{}...{tip}", r.head)).await, names(format!("{}..{tip}", r.head)).await) else { return false };
    let differs: HashSet<&str> = differs.lines().collect();
    let same = !changed.lines().any(|f| differs.contains(f));
    let mut cache = SAME_FILES.lock().unwrap();
    let cache = cache.get_or_insert_default();
    if cache.len() >= CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(key, same);
    same
}

/// Did the last look at the job's pull requests find them merged
fn pr_merged(job: &Job) -> bool {
    !job.prs.is_empty() && job.checks.iter().rev().find_map(|c| c.report.lines().next()?.strip_prefix("PR state: ")).is_some_and(|v| v.trim() == "merged")
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Unmerged {
    job_id: String,
    branch: String,
    /// Branch the project folder has checked out
    into: String,
    /// Other finished, unmerged jobs that changed the same files
    overlaps: Vec<Overlap>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Overlap {
    job_id: String,
    key: String,
    count: usize,
    /// The first few
    files: Vec<String>,
}

async fn unmerged(project: &Project, jobs: &[Job]) -> Vec<Unmerged> {
    let candidates: Vec<&Job> = jobs.iter().filter(|j| j.stage == Stage::Done && j.branch.is_some() && !pr_merged(j)).collect();
    if candidates.is_empty() {
        return vec![];
    }
    let merges = Merges::read(project).await;
    let mut open = vec![];
    for j in candidates {
        if let Some(r) = merges.missing_in(j).await {
            let files: Vec<String> = j.changed_files.iter().flat_map(|c| &c.repos).flat_map(|c| c.files.iter().map(move |f| if c.repo == "." { f.clone() } else { format!("{}/{f}", c.repo) })).collect();
            open.push((j, r, files));
        }
    }
    let overlap = |(j, _, files): &(&Job, &RepoState, Vec<String>)| -> Vec<Overlap> {
        let mine: HashSet<&String> = files.iter().collect();
        let others = open.iter().filter(|(o, _, _)| o.id != j.id);
        others
            .filter_map(|(o, _, theirs)| {
                let both: Vec<&String> = theirs.iter().filter(|f| mine.contains(f)).collect();
                (!both.is_empty()).then(|| Overlap { job_id: o.id.clone(), key: o.key.clone(), count: both.len(), files: both.into_iter().take(SHOWN_FILES).cloned().collect() })
            })
            .collect()
    };
    open.iter()
        .map(|o| {
            let into = if o.1.rel_path == "." || merges.0.len() == 1 { o.1.into.clone() } else { format!("{} ({})", o.1.into, o.1.rel_path) };
            Unmerged { job_id: o.0.id.clone(), branch: o.0.branch.clone().unwrap_or_default(), into, overlaps: overlap(o) }
        })
        .collect()
}

/// `GET /api/projects/{id}/unmerged`: finished jobs whose work is not in the project folder's branch
pub async fn list(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Vec<Unmerged>>> {
    let p = s.store.get(&id).await.ok_or_else(crate::jobs::routes::project_not_found)?;
    Ok(Json(unmerged(&p, &s.jobs.list(&id).await).await))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::git_out_blocking as git;
    use crate::jobs::model::JobState;
    use serde_json::json;

    fn done(key: &str, branch: &str, files: &[&str]) -> Job {
        let mut j = Job::new("p1", key.into());
        j.stage = Stage::Done;
        j.state = JobState::Done;
        j.branch = Some(branch.into());
        j.changed_files = Some(serde_json::from_value(json!({ "at": chrono::Utc::now(), "source": "git", "repos": [{ "repo": ".", "files": files }] })).unwrap());
        j
    }

    fn commit(root: &Path, branch: &str, file: &str) {
        git(root, &["checkout", "-q", "-b", branch, "main"]).unwrap();
        std::fs::write(root.join(file), branch).unwrap();
        git(root, &["add", file]).unwrap();
        git(root, &["commit", "-q", "-m", branch]).unwrap();
        git(root, &["checkout", "-q", "main"]).unwrap();
    }

    #[tokio::test]
    async fn finds_finished_jobs_that_are_not_in_the_checked_out_branch() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        let root = d.path();
        for (b, f) in [("sf/one", "a.txt"), ("sf/two", "a.txt"), ("sf/merged", "b.txt"), ("sf/squash", "c.txt"), ("sf/pr", "d.txt"), ("sf/open", "e.txt")] {
            commit(root, b, f);
        }
        git(root, &["merge", "-q", "--no-ff", "-m", "m", "sf/merged"]).unwrap();
        git(root, &["merge", "-q", "--squash", "sf/squash"]).unwrap();
        git(root, &["commit", "-q", "-m", "squash"]).unwrap();
        let mut by_pr = done("SF-5", "sf/pr", &["d.txt"]);
        by_pr.prs = vec![serde_json::from_value(json!({ "repo": ".", "integrationId": "i", "provider": "github", "scope": "o/r", "number": 1, "url": "u", "targetBranch": "main", "headSha": "x", "pushedAt": chrono::Utc::now() })).unwrap()];
        let pr_open = by_pr.clone();
        by_pr.checks = vec![serde_json::from_value(json!({ "id": "c", "stage": "chain", "round": 0, "passed": true, "report": "PR state: merged\n- o/r #1", "at": chrono::Utc::now() })).unwrap()];
        let mut running = done("SF-6", "sf/open", &["a.txt"]);
        running.stage = Stage::Development;
        let jobs = vec![done("SF-1", "sf/one", &["a.txt", "x.txt"]), done("SF-2", "sf/two", &["a.txt"]), done("SF-3", "sf/merged", &["a.txt"]), done("SF-4", "sf/squash", &["c.txt"]), by_pr, running, done("SF-7", "sf/gone", &["a.txt"])];
        let out = unmerged(&p, &jobs).await;
        assert_eq!(out.iter().map(|u| (u.branch.as_str(), u.into.as_str())).collect::<Vec<_>>(), [("sf/one", "main"), ("sf/two", "main")]);
        // the other job that changed the same file is named on both, merged and running ones are not
        assert_eq!(out[0].overlaps, [Overlap { job_id: jobs[1].id.clone(), key: "SF-2".into(), count: 1, files: vec!["a.txt".into()] }]);
        assert_eq!(out[1].overlaps.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(), ["SF-1"]);
        // without a known merge the pull request does not help
        assert_eq!(unmerged(&p, &[pr_open]).await.len(), 1);
        // merged later: found again although the answer before was remembered
        git(root, &["merge", "-q", "-m", "m", "sf/one"]).unwrap();
        let out = unmerged(&p, &jobs).await;
        assert_eq!(out.iter().map(|u| u.branch.as_str()).collect::<Vec<_>>(), ["sf/two"]);
        assert!(out[0].overlaps.is_empty());
    }

    #[tokio::test]
    async fn a_comparison_is_remembered_by_its_commits() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        commit(d.path(), "sf/one", "a.txt");
        let merges = Merges::read(&p).await;
        let key = (merges.0[0].head.clone(), merges.0[0].tips["sf/one"].clone());
        assert!(!merges.contains(&done("SF-1", "sf/one", &[])).await);
        assert_eq!(SAME_FILES.lock().unwrap().as_ref().unwrap().get(&key), Some(&false));
        // the remembered answer is used
        SAME_FILES.lock().unwrap().as_mut().unwrap().insert(key, true);
        assert!(merges.contains(&done("SF-1", "sf/one", &[])).await);
    }
}

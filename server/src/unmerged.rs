//! Is the work of a finished job in what the project folder has checked out? SF never merges anything by
//! itself, so without a merge step in the chain the work stays on the job's branch.
//!
//! Cheap enough to ask when a page opens: a few git calls per repo list the branches that are not merged, and
//! the comparison of a single branch is remembered: for good if it was merged, otherwise until the next commit.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use futures_util::StreamExt;
use serde::Serialize;

use crate::api::AppState;
use crate::error::ApiResult;
use crate::git::git_out;
use crate::jobs::model::{Job, Stage};
use crate::model::Project;

/// What is known about the branches of a repo, by tip
#[derive(Default)]
struct Known {
    /// Checked out commit `open` was compared with
    head: String,
    /// Merged by a squash or a rebase. Stays true for good: later changes to the same files do not undo a merge.
    merged: HashSet<String>,
    /// Not merged as of `head`
    open: HashSet<String>,
}

/// (repo, checked out branch) → what is known. The inner lock is held while comparing, so requests that come
/// at the same time share one round of work.
type Cache = HashMap<(String, String), Arc<tokio::sync::Mutex<Known>>>;
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
/// Repos and branches remembered at the same time
const CACHE_LIMIT: usize = 100;
/// Branches compared at the same time
const PARALLEL: usize = 6;
/// File names shown per overlapping job
const SHOWN_FILES: usize = 5;

/// Branches of a repo that its checked out commit does not contain
pub struct RepoState {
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

    /// The jobs whose work is missing in what is checked out, each with the first such repo: the branch is not
    /// contained, and the files it changed differ (they would not after a squash or rebase merge). A branch that
    /// is gone cannot be checked and counts as merged.
    pub async fn missing<'a>(&self, jobs: &[&'a Job]) -> Vec<(&'a Job, &RepoState)> {
        let mut found: Vec<Option<&RepoState>> = vec![None; jobs.len()];
        for r in &self.0 {
            let tip = |j: &Job| j.branch.as_ref().filter(|b| r.not_contained.contains(*b)).and_then(|b| r.tips.get(b));
            let tips: HashSet<&String> = jobs.iter().zip(&found).filter(|(_, f)| f.is_none()).filter_map(|(j, _)| tip(j)).collect();
            if tips.is_empty() {
                continue;
            }
            let open = open_tips(r, &tips).await;
            for (j, f) in jobs.iter().zip(&mut found) {
                if f.is_none() && tip(j).is_some_and(|t| open.contains(t)) {
                    *f = Some(r);
                }
            }
        }
        jobs.iter().zip(found).filter_map(|(j, f)| Some((*j, f?))).collect()
    }
}

/// Those of `tips` that are not merged
async fn open_tips(r: &RepoState, tips: &HashSet<&String>) -> HashSet<String> {
    let entry = {
        let mut cache = CACHE.lock().unwrap();
        let cache = cache.get_or_insert_default();
        let key = (r.root.clone(), r.into.clone());
        if cache.len() >= CACHE_LIMIT && !cache.contains_key(&key) {
            cache.clear();
        }
        cache.entry(key).or_default().clone()
    };
    let mut known = entry.lock().await;
    if known.head != r.head {
        // A branch that was reset or rewritten may have lost a merge
        if known.head.is_empty() || git_out(Path::new(&r.root), &["merge-base", "--is-ancestor", &known.head, &r.head]).await.is_err() {
            known.merged.clear();
        }
        known.open.clear();
        known.head = r.head.clone();
        let current: HashSet<&String> = r.tips.values().collect();
        known.merged.retain(|t| current.contains(t));
    }
    let todo: Vec<String> = tips.iter().filter(|t| !known.merged.contains(**t) && !known.open.contains(**t)).map(|t| t.to_string()).collect();
    let results: Vec<(String, Option<bool>)> = futures_util::stream::iter(todo)
        .map(|tip| async move {
            let same = same_files(r, &tip).await;
            (tip, same)
        })
        .buffer_unordered(PARALLEL)
        .collect()
        .await;
    let mut failed = HashSet::new();
    for (tip, same) in results {
        match same {
            Some(true) => known.merged.insert(tip),
            Some(false) => known.open.insert(tip),
            // Shown as not merged, asked again next time
            None => failed.insert(tip),
        };
    }
    tips.iter().filter(|t| known.open.contains(**t) || failed.contains(**t)).map(|t| t.to_string()).collect()
}

/// Are the files the branch changed the same in both; `None` if git could not tell
async fn same_files(r: &RepoState, tip: &str) -> Option<bool> {
    #[cfg(test)]
    tests::count(&r.root);
    let names = async |range: String| git_out(Path::new(&r.root), &["diff", "--name-only", "--no-renames", "--no-ext-diff", "--no-textconv", &range, "--"]).await;
    let (changed, differs) = (names(format!("{}...{tip}", r.head)).await.ok()?, names(format!("{}..{tip}", r.head)).await.ok()?);
    let differs: HashSet<&str> = differs.lines().collect();
    Some(!changed.lines().any(|f| differs.contains(f)))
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
    let files = |j: &Job| -> Vec<String> { j.changed_files.iter().flat_map(|c| &c.repos).flat_map(|c| c.files.iter().map(move |f| if c.repo == "." { f.clone() } else { format!("{}/{f}", c.repo) })).collect() };
    let open: Vec<_> = merges.missing(&candidates).await.into_iter().map(|(j, r)| (j, r, files(j))).collect();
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

    /// Repo → comparisons made
    static COMPARED: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

    pub fn count(root: &str) {
        *COMPARED.lock().unwrap().get_or_insert_default().entry(root.into()).or_default() += 1;
    }

    /// Comparisons made for the project since the last call
    fn compared(p: &Project) -> usize {
        COMPARED.lock().unwrap().get_or_insert_default().remove(&p.git.repos[0].root).unwrap_or(0)
    }

    #[tokio::test]
    async fn comparisons_are_remembered_and_shared() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let p = crate::slots::testutil::git_project(root);
        let mut jobs = vec![];
        for i in 0..8 {
            let (b, f) = (format!("sf/{i}"), format!("{i}.txt"));
            commit(root, &b, &f);
            jobs.push(done(&format!("SF-{i}"), &b, &[&f]));
        }
        for b in ["sf/0", "sf/1"] {
            git(root, &["merge", "-q", "--squash", b]).unwrap();
            git(root, &["commit", "-q", "-m", b]).unwrap();
        }
        // three requests at once: one round of comparisons
        let (a, b, c) = tokio::join!(unmerged(&p, &jobs), unmerged(&p, &jobs), unmerged(&p, &jobs));
        assert_eq!((a.len(), &a == &b && b == c, compared(&p)), (6, true, 8));
        // the next commit changes the squashed file again: still merged, and only the open ones are compared
        std::fs::write(root.join("0.txt"), "later").unwrap();
        git(root, &["commit", "-qam", "later"]).unwrap();
        assert_eq!((unmerged(&p, &jobs).await.len(), compared(&p)), (6, 6));
        assert_eq!((unmerged(&p, &jobs).await.len(), compared(&p)), (6, 0));
        // new work on a merged branch is a new tip
        git(root, &["checkout", "-q", "sf/1"]).unwrap();
        std::fs::write(root.join("1.txt"), "more").unwrap();
        git(root, &["commit", "-qam", "more"]).unwrap();
        git(root, &["checkout", "-q", "main"]).unwrap();
        assert_eq!((unmerged(&p, &jobs).await.len(), compared(&p)), (7, 1));
        // the merges are thrown away: nothing that was remembered holds
        git(root, &["reset", "-q", "--hard", "HEAD~3"]).unwrap();
        assert_eq!((unmerged(&p, &jobs).await.len(), compared(&p)), (8, 8));
    }
}

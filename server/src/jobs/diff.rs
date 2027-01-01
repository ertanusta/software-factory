//! The job's changes for the review screen, and the notes the user leaves on them. The diff runs from the
//! point where the branch left the main branch to the slot's working folder (uncommitted and new files too);
//! without a slot, to the tip of the branch.

use std::path::Path;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use serde::{Deserialize, Serialize};

use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::git::{git_out, git_raw, neutralize_repo_drivers};
use crate::jobs::model::{Job, JobState, Stage};
use crate::jobs::routes::{apply_action, job_not_found, project_not_found};
use crate::jobs::rules::Action;
use crate::model::{Project, RepoInfo};
use crate::slots::worktree;

/// Lines shown per file and in total; what does not fit is marked `truncated`
const MAX_FILE_LINES: usize = 2000;
const MAX_TOTAL_LINES: usize = 12_000;
const MAX_LINE_CHARS: usize = 1000;
/// New files larger than this are listed without content
const MAX_NEW_FILE_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hunk {
    /// Text after the second `@@` (the enclosing function)
    pub header: String,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Modified,
    Added,
    Deleted,
    Renamed,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: Status,
    pub added: usize,
    pub removed: usize,
    pub binary: bool,
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Serialize)]
pub struct RepoDiff {
    /// `RepoInfo.rel_path`
    pub repo: String,
    pub files: Vec<FileDiff>,
    /// The diff of this repo could not be read
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct JobDiff {
    /// From the slot's working folder (otherwise from the branch)
    pub live: bool,
    pub repos: Vec<RepoDiff>,
}

/// Git's C-style quoted path (`"a/t\303\274rk\tx"`)
fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else { return s.to_string() };
    let b = inner.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = b[i + 1];
        if (b'0'..=b'3').contains(&c) && i + 3 < b.len() {
            out.push((c - b'0') * 64 + (b[i + 2].wrapping_sub(b'0') & 7) * 8 + (b[i + 3].wrapping_sub(b'0') & 7));
            i += 4;
            continue;
        }
        out.push(match c {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            other => other,
        });
        i += 2;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Path in a `--- a/…` / `+++ b/…` line; `None` for `/dev/null`
fn side_path(s: &str) -> Option<String> {
    // Git ends the line with a tab if the name has a space
    let p = unquote(s.strip_suffix('\t').unwrap_or(s));
    p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")).map(str::to_string)
}

/// Path in `diff --git a/P b/P`, where both names are the same (binary files and mode changes have no other line
/// with the name)
fn same_path(rest: &str) -> String {
    let half = rest.len().saturating_sub(1) / 2;
    rest.get(..half).and_then(side_path).unwrap_or_else(|| rest.to_string())
}

/// `-a,b +c,d @@ header` → (a, b, c, d, header)
fn hunk_range(rest: &str) -> Option<(u32, u32, u32, u32, &str)> {
    let (range, header) = rest.split_once(" @@")?;
    let (old, new) = range.strip_prefix('-')?.split_once(" +")?;
    let pair = |s: &str| match s.split_once(',') {
        Some((a, n)) => Some((a.parse().ok()?, n.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    };
    let ((a, b), (c, d)) = (pair(old)?, pair(new)?);
    Some((a, b, c, d, header.trim()))
}

fn clip_line(s: &str) -> String {
    let s = s.strip_suffix('\r').unwrap_or(s);
    match s.char_indices().nth(MAX_LINE_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Parses `git diff` output. Lines inside a hunk are counted from its header, so file content that looks like a
/// diff header is not taken for one.
pub fn parse(text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = vec![];
    // Lines left in the hunk and the next line numbers, for the old and the new side
    let (mut left_old, mut left_new, mut old, mut new) = (0u32, 0u32, 0u32, 0u32);
    let mut shown = 0;
    for l in text.split('\n') {
        if let Some(rest) = l.strip_prefix("diff --git ").filter(|_| left_old == 0 && left_new == 0) {
            files.push(FileDiff { path: same_path(rest), ..Default::default() });
            shown = 0;
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if left_old > 0 || left_new > 0 {
            let (kind, body) = match l.as_bytes().first() {
                Some(b'+') => (LineKind::Add, &l[1..]),
                Some(b'-') => (LineKind::Del, &l[1..]),
                Some(b'\\') => continue,
                Some(_) => (LineKind::Context, l.strip_prefix(' ').unwrap_or(l)),
                None => (LineKind::Context, l),
            };
            let mut line = Line { kind, old: None, new: None, text: String::new() };
            if kind != LineKind::Add {
                line.old = Some(old);
                old += 1;
                left_old = left_old.saturating_sub(1);
            }
            if kind != LineKind::Del {
                line.new = Some(new);
                new += 1;
                left_new = left_new.saturating_sub(1);
            }
            f.added += usize::from(kind == LineKind::Add);
            f.removed += usize::from(kind == LineKind::Del);
            shown += 1;
            if shown > MAX_FILE_LINES {
                f.truncated = true;
            } else if let Some(h) = f.hunks.last_mut() {
                line.text = clip_line(body);
                h.lines.push(line);
            }
        } else if let Some(r) = l.strip_prefix("@@ ").and_then(hunk_range) {
            (old, left_old, new, left_new) = (r.0, r.1, r.2, r.3);
            if shown < MAX_FILE_LINES {
                f.hunks.push(Hunk { header: r.4.to_string(), lines: vec![] });
            }
        } else if l.starts_with("new file mode ") {
            f.status = Status::Added;
        } else if l.starts_with("deleted file mode ") {
            f.status = Status::Deleted;
        } else if let Some(p) = l.strip_prefix("rename from ") {
            f.status = Status::Renamed;
            f.old_path = Some(unquote(p));
        } else if let Some(p) = l.strip_prefix("rename to ") {
            f.path = unquote(p);
        } else if let Some(p) = l.strip_prefix("--- ").and_then(side_path) {
            // Overwritten by `+++` unless the file was deleted
            f.path = p;
        } else if let Some(p) = l.strip_prefix("+++ ").and_then(side_path) {
            f.path = p;
        } else if l.starts_with("Binary files ") || l == "GIT binary patch" {
            f.binary = true;
        }
    }
    files
}

/// A new file that git does not know yet, as if it were added
async fn new_file(dir: &Path, path: &str) -> FileDiff {
    let mut f = FileDiff { path: path.to_string(), status: Status::Added, ..Default::default() };
    let full = dir.join(path);
    // Links are not followed: they may point outside the project
    let Ok(meta) = tokio::fs::symlink_metadata(&full).await else { return f };
    if !meta.is_file() {
        f.binary = true;
        return f;
    }
    if meta.len() > MAX_NEW_FILE_BYTES {
        f.truncated = true;
        return f;
    }
    let Ok(bytes) = tokio::fs::read(&full).await else { return f };
    if bytes.contains(&0) {
        f.binary = true;
        return f;
    }
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    f.added = all.len();
    f.truncated = all.len() > MAX_FILE_LINES;
    let lines: Vec<Line> = all.iter().take(MAX_FILE_LINES).enumerate().map(|(i, l)| Line { kind: LineKind::Add, old: None, new: Some(i as u32 + 1), text: clip_line(l) }).collect();
    if !lines.is_empty() {
        f.hunks.push(Hunk { header: String::new(), lines });
    }
    f
}

/// Where the branch's own work starts. The merge base follows the main branch if that was merged into the
/// branch; once the branch itself is merged, only the recorded fork point is left.
async fn base_of(root: &Path, repo: &RepoInfo, job: &Job, tip: &str) -> anyhow::Result<String> {
    let main = worktree::base_ref(root, repo).await;
    let merge_base = git_out(root, &["merge-base", &main, tip]).await;
    if let Ok(b) = &merge_base
        && !b.is_empty()
        && b != tip
    {
        return Ok(b.clone());
    }
    match job.branch_bases.iter().find(|b| b.repo == repo.rel_path) {
        Some(b) => Ok(b.sha.clone()),
        None => merge_base,
    }
}

async fn repo_diff(repo: &RepoInfo, job: &Job, worktree: Option<&Path>) -> anyhow::Result<Vec<FileDiff>> {
    let root = Path::new(&repo.root);
    let dir = worktree.unwrap_or(root);
    let tip = match (worktree, job.branch.as_deref()) {
        (Some(d), _) => git_out(d, &["rev-parse", "HEAD"]).await?,
        (None, Some(b)) if worktree::branch_exists(root, b).await => git_out(root, &["rev-parse", &format!("refs/heads/{b}")]).await?,
        (None, _) => anyhow::bail!(tr!("işin dalı yok", "the job's branch does not exist")),
    };
    let base = base_of(root, repo, job, &tip).await?;
    let mut extra = neutralize_repo_drivers(dir).await.ok_or_else(|| anyhow::anyhow!("unsafe repository configuration"))?;
    // No index refresh: its lock could fail a commit the agent makes at the same moment
    extra.extend(["--no-optional-locks", "-c", "core.quotePath=false"].map(String::from));
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M", "-U3", "--src-prefix=a/", "--dst-prefix=b/", "--submodule=short", "--ignore-submodules=dirty", &base];
    if worktree.is_none() {
        args.push(&tip);
    }
    args.push("--");
    let mut files = parse(&git_raw(dir, &extra, &args).await?);
    if worktree.is_some() {
        let list = git_raw(dir, &extra, &["ls-files", "--others", "--exclude-standard", "-z"]).await?;
        for path in list.split('\0').filter(|p| !p.is_empty()) {
            files.push(new_file(dir, path).await);
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
    }
    Ok(files)
}

/// The job's changes in every repo of the project
pub async fn collect(state: &AppState, project: &Project, job: &Job) -> JobDiff {
    let slot = state.leases.for_job(&project.id, &job.id).await.map(|l| l.slot_id);
    let dirs = slot.map(|s| worktree::repo_dirs(project, &s)).unwrap_or_default();
    let mut out = JobDiff { live: false, repos: vec![] };
    let mut left = MAX_TOTAL_LINES;
    for repo in &project.git.repos {
        let dir = dirs.iter().find(|(r, d)| *r == repo.rel_path && d.join(".git").exists()).map(|(_, d)| d.as_path());
        out.live |= dir.is_some();
        let (mut files, error) = match repo_diff(repo, job, dir).await {
            Ok(f) => (f, None),
            Err(e) => (vec![], Some(format!("{e:#}"))),
        };
        for f in &mut files {
            let n = f.hunks.iter().map(|h| h.lines.len()).sum::<usize>();
            if n > left {
                f.hunks.clear();
                f.truncated = true;
            } else {
                left -= n;
            }
        }
        out.repos.push(RepoDiff { repo: repo.rel_path.clone(), files, error });
    }
    out
}

// ---------- notes ----------

const MAX_NOTES: usize = 50;
const MAX_NOTE_CHARS: usize = 4000;
const MAX_EXCERPT_CHARS: usize = 4000;
const MAX_TOTAL_CHARS: usize = 60_000;

#[derive(Debug, Clone, Deserialize)]
pub struct ReviewNote {
    /// `RepoInfo.rel_path`
    #[serde(default)]
    pub repo: String,
    pub path: String,
    /// Line numbers of the old version (the note is on removed lines)
    #[serde(default)]
    pub old: bool,
    pub start: u32,
    pub end: u32,
    /// The lines with their diff signs, so that the place is found after the numbers shift
    #[serde(default)]
    pub excerpt: String,
    pub text: String,
}

fn validate(notes: &[ReviewNote]) -> Result<(), ApiError> {
    if notes.is_empty() || notes.len() > MAX_NOTES {
        return Err(ApiError::invalid(tr!("1–{MAX_NOTES} not gönderilebilir", "Send between 1 and {MAX_NOTES} notes")));
    }
    let chars = |s: &str| s.chars().count();
    let bad = |n: &ReviewNote| n.text.trim().is_empty() || n.path.trim().is_empty() || chars(&n.text) > MAX_NOTE_CHARS || chars(&n.excerpt) > MAX_EXCERPT_CHARS || n.start == 0 || n.end < n.start;
    if notes.iter().any(bad) || notes.iter().map(|n| chars(&n.text) + chars(&n.excerpt)).sum::<usize>() > MAX_TOTAL_CHARS {
        return Err(ApiError::invalid(tr!("Not boş ya da çok uzun", "A note is empty or too long")));
    }
    Ok(())
}

/// The notes as the agent reads them: English around the user's own words
pub fn notes_prompt(notes: &[ReviewNote]) -> String {
    let mut out = format!(
        "The user reviewed the changes of this job and left {} note(s) on the diff. Handle every note: make the change it asks for, or answer it if it is a question. \
         Do not change anything the notes do not ask for. Line numbers are from the time of the review and may have shifted; find the place by the excerpt.\n",
        notes.len()
    );
    for (i, n) in notes.iter().enumerate() {
        let one_line = |s: &str| s.replace(['\n', '\r', '`'], " ");
        let path = if n.repo.is_empty() || n.repo == "." { one_line(&n.path) } else { format!("{}/{}", one_line(&n.repo), one_line(&n.path)) };
        let lines = if n.start == n.end { format!("line {}", n.start) } else { format!("lines {}-{}", n.start, n.end) };
        let side = if n.old { " of the old version (removed)" } else { "" };
        out.push_str(&format!("\n## {}. `{path}`, {lines}{side}\n", i + 1));
        if !n.excerpt.trim().is_empty() {
            let longest = n.excerpt.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(longest.max(2) + 1);
            out.push_str(&format!("{fence}diff\n{}\n{fence}\n", n.excerpt.trim_end_matches('\n')));
        }
        out.push_str(&format!("{}\n", n.text.trim()));
    }
    out
}

// ---------- endpoints ----------

pub async fn get_diff(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>) -> ApiResult<Json<JobDiff>> {
    let project = s.store.get(&id).await.ok_or_else(project_not_found)?;
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    Ok(Json(collect(&s, &project, &job).await))
}

#[derive(Deserialize)]
pub struct NotesInput {
    notes: Vec<ReviewNote>,
}

/// Sends the notes: to the development agent if it is running, otherwise as a new task that takes the job back
/// to development (then review and test run again as usual).
pub async fn send_notes(State(s): State<AppState>, UrlPath((id, job_id)): UrlPath<(String, String)>, Json(input): Json<NotesInput>) -> ApiResult<Json<Job>> {
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    validate(&input.notes)?;
    let text = notes_prompt(&input.notes);
    if job.state == JobState::Running && job.stage == Stage::Development {
        return Ok(Json(s.orch.send_message(&id, &job_id, text).await?));
    }
    if matches!(job.state, JobState::Running | JobState::Question) || s.orch.busy(&job_id) {
        return Err(ApiError::conflict(tr!("Bu aşama sürerken not gönderilemez; bitmesini bekleyin ya da durdurun", "Notes cannot be sent while this stage runs; wait for it or stop it")));
    }
    let job = apply_action(&s, &id, &job_id, Action::ReviewNotes { count: input.notes.len(), plan: text }).await?;
    s.orch.kick(&id);
    Ok(Json(job))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::routes::tests::{call, test_app};
    use crate::slots::testutil::git_project;
    use axum::http::StatusCode;
    use serde_json::json;

    fn git(dir: &Path, args: &[&str]) {
        crate::git::git_out_blocking(dir, &[&["-c", "user.name=t", "-c", "user.email=t@t"], args].concat()).unwrap();
    }

    #[test]
    fn parses_hunks_with_line_numbers() {
        let text = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -10,3 +10,4 @@ fn main() {\n keep\n--- old\n+++ new\n+diff --git a/x b/x\n\n\\ No newline at end of file\n@@ -40 +41 @@\n-x\n+y\n";
        let f = parse(text);
        assert_eq!(f.len(), 1, "content that looks like a header is content");
        let f = &f[0];
        assert_eq!((f.path.as_str(), f.status, f.added, f.removed, f.hunks.len()), ("src/a.rs", Status::Modified, 3, 2, 2));
        assert_eq!(f.hunks[0].header, "fn main() {");
        let l = &f.hunks[0].lines;
        assert_eq!(l[0], Line { kind: LineKind::Context, old: Some(10), new: Some(10), text: "keep".into() });
        assert_eq!(l[1], Line { kind: LineKind::Del, old: Some(11), new: None, text: "-- old".into() });
        assert_eq!(l[3], Line { kind: LineKind::Add, old: None, new: Some(12), text: "diff --git a/x b/x".into() });
        assert_eq!(l[4], Line { kind: LineKind::Context, old: Some(12), new: Some(13), text: String::new() });
        assert_eq!((f.hunks[1].lines[0].old, f.hunks[1].lines[1].new), (Some(40), Some(41)));
    }

    #[test]
    fn parses_names_and_kinds() {
        let text = "diff --git a/img.png b/img.png\nnew file mode 100644\nBinary files /dev/null and b/img.png differ\n\
            diff --git a/old name.txt b/new name.txt\nsimilarity index 100%\nrename from old name.txt\nrename to new name.txt\n\
            diff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n\
            diff --git \"a/t\\tab.txt\" \"b/t\\tab.txt\"\n--- \"a/t\\tab.txt\"\n+++ \"b/t\\tab.txt\"\n@@ -1 +1 @@\n-x\n+y\n\
            diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
        let f = parse(text);
        let got: Vec<_> = f.iter().map(|f| (f.path.as_str(), f.status, f.binary)).collect();
        assert_eq!(
            got,
            [
                ("img.png", Status::Added, true),
                ("new name.txt", Status::Renamed, false),
                ("gone.txt", Status::Deleted, false),
                ("t\tab.txt", Status::Modified, false),
                ("run.sh", Status::Modified, false),
            ]
        );
        assert_eq!(f[1].old_path.as_deref(), Some("old name.txt"));
        assert_eq!(unquote("\"t\\303\\274rk \\\"x\\\"\""), "türk \"x\"");
    }

    #[test]
    fn long_files_are_cut_but_counted() {
        let n = MAX_FILE_LINES + 50;
        let text = format!("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -0,0 +1,{n} @@\n{}", "+x\n".repeat(n));
        let f = &parse(&text)[0];
        assert!(f.truncated);
        assert_eq!((f.added, f.hunks[0].lines.len()), (n, MAX_FILE_LINES));
    }

    #[test]
    fn prompt_has_place_excerpt_and_note() {
        let note = |repo: &str, old, start, end, excerpt: &str| ReviewNote { repo: repo.into(), path: "src/a.rs".into(), old, start, end, excerpt: excerpt.into(), text: "adı değiştir ".into() };
        let p = notes_prompt(&[note(".", false, 3, 5, "+let x = 1;\n```"), note("web", true, 7, 7, "")]);
        assert!(p.contains("left 2 note(s)"));
        assert!(p.contains("## 1. `src/a.rs`, lines 3-5\n````diff\n+let x = 1;\n```\n````\nadı değiştir\n"), "{p}");
        assert!(p.contains("## 2. `web/src/a.rs`, line 7 of the old version (removed)\nadı değiştir\n"), "{p}");
    }

    #[tokio::test]
    async fn diff_follows_the_slot_then_the_branch() {
        let (app, s, d) = test_app().await;
        let p = git_project(d.path());
        s.store.update("p1", |x| *x = p.clone()).await.unwrap();
        let job = s.jobs.create("p1", "SF", |j| j.title = "x".into()).await.unwrap();
        let uri = format!("/api/projects/p1/jobs/{}/diff", job.id);
        let (st, v) = call(&app, "GET", &uri, None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(v["repos"][0]["error"].as_str().unwrap().contains("branch does not exist"), "{v}");

        crate::slots::routes::assign(&s, "p1", &job.id, None).await.unwrap();
        let slot = p.slots.slot_path(&p, "a");
        std::fs::write(slot.join("committed.txt"), "one\n").unwrap();
        git(&slot, &["add", "-A"]);
        git(&slot, &["commit", "-qm", "work"]);
        std::fs::write(slot.join("README.md"), "changed\n").unwrap();
        std::fs::write(slot.join("new.txt"), "a\nb\n").unwrap();
        std::os::unix::fs::symlink("/etc/hosts", slot.join("link")).unwrap();
        let (_, v) = call(&app, "GET", &uri, None).await;
        assert_eq!(v["live"], true);
        let files = v["repos"][0]["files"].as_array().unwrap();
        let names: Vec<_> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert_eq!(names, ["README.md", "committed.txt", "link", "new.txt"]);
        assert_eq!(files[3]["hunks"][0]["lines"][1], json!({"kind": "add", "new": 2, "text": "b"}));
        assert!(files[2]["hunks"].as_array().unwrap().is_empty(), "a link is not followed");

        // The main branch moves on and is merged into the branch: its work is not the job's
        std::fs::write(d.path().join("main.txt"), "m\n").unwrap();
        git(d.path(), &["add", "main.txt"]);
        git(d.path(), &["commit", "-qm", "main work"]);
        let main = crate::git::git_out_blocking(d.path(), &["symbolic-ref", "--short", "HEAD"]).unwrap();
        for f in ["new.txt", "link"] {
            std::fs::remove_file(slot.join(f)).unwrap();
        }
        git(&slot, &["checkout", "-q", "README.md"]);
        git(&slot, &["merge", "-q", "--no-edit", &main]);
        let only_own = |v: &serde_json::Value| v["repos"][0]["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let (_, v) = call(&app, "GET", &uri, None).await;
        assert_eq!(only_own(&v), ["committed.txt"]);

        // Slot gone: the branch is read
        crate::slots::teardown::release(&s, "p1", "a").await.unwrap();
        let (_, v) = call(&app, "GET", &uri, None).await;
        assert_eq!((v["live"].as_bool(), only_own(&v)), (Some(false), vec!["committed.txt".to_string()]));
        // Merged into main: still there, from the recorded fork point
        git(d.path(), &["merge", "-q", "--no-edit", "sf/sf-1"]);
        let (_, v) = call(&app, "GET", &uri, None).await;
        assert!(only_own(&v).contains(&"committed.txt".to_string()), "{v}");
    }

    #[tokio::test]
    async fn notes_take_the_job_back_to_development() {
        let (app, s, _d) = test_app().await;
        let job = s
            .jobs
            .create("p1", "SF", |j| {
                j.stage = Stage::Done;
                j.state = JobState::Done;
            })
            .await
            .unwrap();
        let uri = format!("/api/projects/p1/jobs/{}/notes", job.id);
        let note = |text: &str| json!({"notes": [{"repo": ".", "path": "a.rs", "start": 2, "end": 2, "excerpt": "+x", "text": text}]});
        for bad in [json!({"notes": []}), note("  "), note(&"x".repeat(MAX_NOTE_CHARS + 1))] {
            assert_eq!(call(&app, "POST", &uri, Some(bad)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        }
        let (st, v) = call(&app, "POST", &uri, Some(note("rename this"))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!((v["stage"].as_str(), v["tasks"][0]["state"].as_str()), (Some("development"), Some("todo")));
        assert!(v["tasks"][0]["plan"].as_str().unwrap().contains("rename this"));

        // Another stage is running: refused, nothing is added
        s.jobs
            .update("p1", &job.id, |j| {
                j.stage = Stage::Test;
                j.state = JobState::Running;
            })
            .await
            .unwrap();
        assert_eq!(call(&app, "POST", &uri, Some(note("more"))).await.0, StatusCode::CONFLICT);
        assert_eq!(s.jobs.get("p1", &job.id).await.unwrap().tasks.len(), 1);
    }
}

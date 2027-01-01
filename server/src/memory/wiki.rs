//! Project wiki: one short page per area of the project (where it starts, which files matter, what must
//! hold, what else is affected). Pages are written by the distill call (`distill`), and given to agents by
//! the files their task names. A page whose files changed too much is stale and is not given.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::store::{parse_ts, safe_rel, ts};
use crate::api::AppState;
use crate::git::git_out;
use crate::jobs::model::{Job, Stage};
use crate::model::Project;

/// Pages written by one job, and pages given to one task
pub const MAX_PAGES: usize = 2;
pub const MAX_LISTED: usize = 30;
pub const MAX_CHARS: usize = 2400;
const MAX_FILES: usize = 8;
const MAX_RULES: usize = 8;
/// Share of changed lines in one file above which the page is stale
const STALE_RATIO: f64 = 0.3;
/// Candidates checked for staleness when picking pages for a task
const MAX_CANDIDATES: usize = 6;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageFile {
    pub repo: String,
    pub path: String,
    #[serde(default)]
    pub role: String,
    /// Git blob of the file when the page was written
    #[serde(default)]
    pub blob: String,
}

impl PageFile {
    fn shown(&self) -> String {
        if self.repo == "." { self.path.clone() } else { format!("{}/{}", self.repo, self.path) }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub text: String,
    /// Note (`M-12`) or job (`SF-3`) it comes from
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Body {
    pub title: String,
    pub summary: String,
    pub flow: String,
    pub files: Vec<PageFile>,
    pub rules: Vec<Rule>,
    pub affects: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub id: i64,
    pub slug: String,
    #[serde(flatten)]
    pub body: Body,
    pub job_id: String,
    pub job_key: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub can_undo: bool,
}

/// Previous state of a page, kept for one undo
#[derive(Serialize, Deserialize)]
struct Previous {
    body: Body,
    job_id: String,
    job_key: String,
    updated_at: DateTime<Utc>,
}

/// The page as the distiller returns it
#[derive(Clone, Debug, Deserialize)]
pub struct DraftPage {
    /// Slug of the existing page it replaces; empty for a new one
    #[serde(default)]
    pub page: String,
    #[serde(flatten)]
    pub body: Body,
}

// ---------- storage ----------

const COLS: &str = "id, slug, body, job_id, job_key, created_at, updated_at, prev IS NOT NULL";

fn query(c: &Connection, tail: &str, args: &[&dyn rusqlite::ToSql]) -> anyhow::Result<Vec<Page>> {
    let mut st = c.prepare(&format!("SELECT {COLS} FROM wiki_pages {tail}"))?;
    let rows = st.query_map(args, |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, bool>(7)?))
    })?;
    let mut out = vec![];
    for row in rows {
        let (id, slug, body, job_id, job_key, created, updated, can_undo) = row?;
        out.push(Page { id, slug, body: serde_json::from_str(&body)?, job_id, job_key, created_at: parse_ts(&created), updated_at: parse_ts(&updated), can_undo });
    }
    Ok(out)
}

/// All pages, last updated first
pub fn list(c: &Connection) -> anyhow::Result<Vec<Page>> {
    query(c, "ORDER BY updated_at DESC, id DESC", &[])
}

pub fn get(c: &Connection, slug: &str) -> anyhow::Result<Option<Page>> {
    Ok(query(c, "WHERE slug = ?1", &[&slug])?.pop())
}

pub fn delete(c: &Connection, id: i64) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM wiki_pages WHERE id = ?1", [id])? > 0)
}

/// Brings the previous text back; `false` if there is none
pub fn undo(c: &Connection, id: i64) -> anyhow::Result<bool> {
    let prev: Option<String> = c.query_row("SELECT prev FROM wiki_pages WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten();
    let Some(prev) = prev else { return Ok(false) };
    let p: Previous = serde_json::from_str(&prev)?;
    c.execute(
        "UPDATE wiki_pages SET body = ?2, job_id = ?3, job_key = ?4, updated_at = ?5, prev = NULL WHERE id = ?1",
        params![id, serde_json::to_string(&p.body)?, p.job_id, p.job_key, ts(p.updated_at)],
    )?;
    Ok(true)
}

fn slugify(title: &str) -> String {
    let mut s = String::new();
    for ch in title.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s: String = s.trim_matches('-').chars().take(50).collect();
    if s.is_empty() { "page".into() } else { s.trim_matches('-').to_string() }
}

/// Writes the checked drafts. A page that was deleted meanwhile is skipped. When the same job writes a page
/// again, the state before that job stays the one to go back to.
pub fn save(c: &mut Connection, job: &Job, drafts: Vec<DraftPage>, now: DateTime<Utc>) -> anyhow::Result<Vec<String>> {
    let tx = c.transaction()?;
    let mut out = vec![];
    for d in drafts {
        let body = serde_json::to_string(&d.body)?;
        if d.page.is_empty() {
            let base = slugify(&d.body.title);
            let mut slug = base.clone();
            let mut n = 2;
            while get(&tx, &slug)?.is_some() {
                slug = format!("{base}-{n}");
                n += 1;
            }
            tx.execute(
                "INSERT INTO wiki_pages (slug, body, job_id, job_key, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![slug, body, job.id, job.key, ts(now)],
            )?;
            out.push(slug);
            continue;
        }
        let Some(old) = get(&tx, &d.page)? else { continue };
        if old.job_id != job.id {
            let prev = Previous { body: old.body, job_id: old.job_id, job_key: old.job_key, updated_at: old.updated_at };
            tx.execute("UPDATE wiki_pages SET prev = ?2 WHERE id = ?1", params![old.id, serde_json::to_string(&prev)?])?;
        }
        tx.execute("UPDATE wiki_pages SET body = ?2, job_id = ?3, job_key = ?4, updated_at = ?5 WHERE id = ?1", params![old.id, body, job.id, job.key, ts(now)])?;
        out.push(old.slug);
    }
    tx.commit()?;
    Ok(out)
}

// ---------- text ----------

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn render(b: &Body) -> String {
    let mut s = format!("# {}\nDoes: {}\n", b.title, b.summary);
    if !b.flow.is_empty() {
        s.push_str(&format!("Flow: {}\n", b.flow));
    }
    s.push_str("Files:\n");
    for f in &b.files {
        s.push_str(&format!("- {}: {}\n", f.shown(), f.role));
    }
    if !b.rules.is_empty() {
        s.push_str("Rules:\n");
        for r in &b.rules {
            s.push_str(&format!("- {} [{}]\n", r.text, r.source));
        }
    }
    if !b.affects.is_empty() {
        s.push_str(&format!("Affects: {}\n", b.affects));
    }
    s
}

/// List of pages for the first message of an analysis or planning session
pub fn list_block(pages: &[Page]) -> String {
    let lines: String = pages.iter().take(MAX_LISTED).map(|p| format!("- {}: {}. {}\n", p.slug, p.body.title, p.body.summary)).collect();
    format!("Project wiki, short pages from earlier jobs. If one covers the area of this job, open it with `wiki_read` before you search the code. Pages are hints: the code and the project rules win.\n{lines}")
}

// ---------- writing (distill) ----------

pub const INSTRUCTIONS: &str = r#"
Wiki pages ("pages"): besides the notes, keep the project wiki up to date. A page describes one area of the project, so that a later agent finds its way without searching.
- Return 0 to 2 pages, and only for an area this job worked in and whose working the package shows. An empty list is a normal answer.
- If a page under "Existing wiki pages" covers the area, update it: set "page" to its id and return the complete page. Keep what is still true, correct what this job changed. Otherwise leave "page" empty.
- State only what the package shows. Never guess how code works.
- title: the area in a few words (at most 80 characters). summary: what the area does, one sentence (at most 200).
- flow: where it starts and how it runs, as file or component names joined with "->" (at most 400 characters). Empty if the package does not show it.
- files: 1 to 8 files that matter most, as {repo, path, role}, written like the entries under "Changed files"; role says in a few words what the file is for (at most 120 characters). Other files named in the plans are allowed if they still exist.
- rules: at most 8 decisions or conditions that must hold (at most 240 characters each). source is the id of the note it comes from ("M-12"), or the key of this job. Keep the source of a rule you take over from the existing page.
- affects: other areas or consumers to check when this area changes (at most 300 characters). Empty if none.
- English only. No code, signatures, line numbers, job status, personal data or secrets. A whole page stays under 2400 characters.
"#;

pub fn schema() -> Value {
    let text = |d: &str| json!({ "type": "string", "description": d });
    json!({
        "type": "array",
        "description": "0 to 2 wiki pages for the areas this job worked in.",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["page", "title", "summary", "flow", "files", "rules", "affects"],
            "properties": {
                "page": text("Id of the existing page this replaces; empty string for a new page."),
                "title": text("The area in a few words."),
                "summary": text("What the area does, one sentence."),
                "flow": text("Where it starts and how it runs; empty string if unknown."),
                "files": {
                    "type": "array",
                    "description": "1 to 8 files that matter most.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["repo", "path", "role"],
                        "properties": { "repo": text("Repository name (\".\" for the main one)."), "path": text("Path inside that repository."), "role": text("What the file is for.") }
                    }
                },
                "rules": {
                    "type": "array",
                    "description": "Decisions or conditions that must hold.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["text", "source"],
                        "properties": { "text": text("The rule."), "source": text("Note id such as M-12, or the job key.") }
                    }
                },
                "affects": text("Other areas to check when this one changes; empty string if none.")
            }
        }
    })
}

/// Existing pages as they go into the job package
pub fn package_section(pages: &[Page]) -> String {
    pages.iter().map(|p| format!("Page id: {}\n{}\n", p.slug, render(&p.body))).collect()
}

/// The pages that share the most files with `files`, newest first on a tie
fn matching(mut pages: Vec<Page>, files: &HashSet<(String, String)>, max: usize) -> Vec<Page> {
    let shared = |p: &Page| p.body.files.iter().filter(|f| files.contains(&(f.repo.clone(), f.path.clone()))).count();
    pages.retain(|p| shared(p) > 0);
    pages.sort_by(|a, b| shared(b).cmp(&shared(a)).then(b.updated_at.cmp(&a.updated_at)));
    pages.truncate(max);
    pages
}

/// Pages the job may update (stale ones too: this is how they become current again)
pub fn touched(c: &Connection, files: &HashSet<(String, String)>) -> anyhow::Result<Vec<Page>> {
    Ok(matching(list(c)?, files, MAX_PAGES))
}

pub struct CheckCtx<'a> {
    pub project: &'a Project,
    pub job: &'a Job,
    /// Pages that were in the package
    pub known: &'a [Page],
    /// Labels of the notes that were in the package
    pub notes: &'a HashSet<String>,
    pub names: &'a [String],
}

/// Blob of a regular file on the job's branch, or on the checked-out branch if that one is gone
async fn blob(ctx: &CheckCtx<'_>, repo: &str, path: &str) -> Option<String> {
    let root = PathBuf::from(&ctx.project.git.repos.iter().find(|r| r.rel_path == repo)?.root);
    let refs = ctx.job.branch.iter().map(|b| format!("refs/heads/{b}")).chain(["HEAD".to_string()]);
    for r in refs {
        // `<mode> blob <sha>\t<path>`; a folder is a `tree`, a link has mode 120000
        if let Ok(out) = git_out(&root, &["ls-tree", "--full-tree", &r, "--", path]).await
            && let Some(sha) = out.strip_prefix("100").and_then(|o| o.split_once(" blob ")).and_then(|(_, o)| o.split_whitespace().next())
        {
            return Some(sha.to_string());
        }
    }
    None
}

/// Checks one page and fills in its files' blobs; the error list is in English (it can go back to the
/// distiller).
async fn check(d: &mut DraftPage, ctx: &CheckCtx<'_>) -> Vec<String> {
    let mut errs = vec![];
    let b = &mut d.body;
    d.page = d.page.trim().to_string();
    for s in [&mut b.title, &mut b.summary, &mut b.flow, &mut b.affects] {
        *s = one_line(s);
    }
    for (what, s, min, max) in [("title", &b.title, 1, 80), ("summary", &b.summary, 1, 200), ("flow", &b.flow, 0, 400), ("affects", &b.affects, 0, 300)] {
        let n = s.chars().count();
        if n < min || n > max {
            errs.push(format!("{what} has {n} characters; allowed are {min}-{max}"));
        }
    }
    let known = ctx.known.iter().find(|p| p.slug == d.page);
    if !d.page.is_empty() && known.is_none() {
        errs.push(format!("page {:?} is not one of the existing pages; use an empty string for a new page", d.page));
    }
    if b.files.is_empty() || b.files.len() > MAX_FILES {
        errs.push(format!("{} files; 1-{MAX_FILES} are allowed", b.files.len()));
    }
    for f in b.files.iter_mut().take(MAX_FILES) {
        f.role = one_line(&f.role);
        if f.role.chars().count() > 120 {
            errs.push(format!("role of {} is longer than 120 characters", f.path));
        }
        let full = f.path.trim().trim_start_matches("./").to_string();
        let repo = if f.repo.trim().is_empty() { "." } else { f.repo.trim() };
        let hit = if !safe_rel(&full) || full.ends_with('/') {
            None
        } else if let Some(sha) = blob(ctx, repo, &full).await {
            Some((repo.to_string(), full.clone(), sha))
        } else {
            // A path written with its subrepo in front
            let n = super::search::split_path(ctx.project, &full);
            blob(ctx, &n.repo, &n.path).await.map(|sha| (n.repo, n.path, sha))
        };
        match hit {
            Some((repo, path, sha)) => (f.repo, f.path, f.blob) = (repo, path, sha),
            None => errs.push(format!("file {repo}:{full} does not exist in the repository")),
        }
    }
    if b.rules.len() > MAX_RULES {
        errs.push(format!("{} rules; at most {MAX_RULES} are allowed", b.rules.len()));
    }
    for r in &mut b.rules {
        r.text = one_line(&r.text);
        r.source = r.source.trim().trim_matches(['[', ']']).to_string();
        if !(1..=240).contains(&r.text.chars().count()) {
            errs.push("a rule must have 1-240 characters".into());
        }
        let kept = known.is_some_and(|p| p.body.rules.iter().any(|o| o.source == r.source));
        if r.source != ctx.job.key && !ctx.notes.contains(&r.source) && !kept {
            errs.push(format!("rule source {:?} is neither a note in the package nor this job's key", r.source));
        }
    }
    let text = render(b);
    if text.chars().count() > MAX_CHARS {
        errs.push(format!("the page has {} characters; at most {MAX_CHARS} are allowed", text.chars().count()));
    }
    if super::distill::personal(&text, ctx.names) {
        errs.push("contains personal data (a person's name or an e-mail address); remove it".into());
    }
    if super::secrets::mask(&text).1 || crate::model::mask_secrets(&text).1 {
        errs.push("contains something that looks like a secret; remove it".into());
    }
    errs
}

/// The good pages of the distiller's `pages` value, and the problems of the others
pub async fn accept(pages: &Value, ctx: &CheckCtx<'_>) -> (Vec<DraftPage>, Vec<String>) {
    let (mut good, mut errs): (Vec<DraftPage>, Vec<String>) = (vec![], vec![]);
    for (i, v) in pages.as_array().into_iter().flatten().enumerate() {
        let k = i + 1;
        if i >= MAX_PAGES {
            errs.push(format!("page {k}: at most {MAX_PAGES} pages are allowed"));
            break;
        }
        match serde_json::from_value::<DraftPage>(v.clone()) {
            Ok(mut d) => {
                let mut e = check(&mut d, ctx).await;
                if !d.page.is_empty() && good.iter().any(|g| g.page == d.page) {
                    e.push(format!("{} is returned twice", d.page));
                }
                if e.is_empty() {
                    good.push(d);
                } else {
                    errs.extend(e.into_iter().map(|e| format!("page {k}: {e}")));
                }
            }
            Err(e) => errs.push(format!("page {k}: does not match the schema: {e}")),
        }
    }
    (good, errs)
}

// ---------- giving pages to agents ----------

/// Whether more than `STALE_RATIO` of the lines changed (moved lines do not count)
fn changed_much(old: &str, new: &str) -> bool {
    let mut count: HashMap<&str, i64> = HashMap::new();
    let mut total = 0;
    for l in old.trim().lines() {
        *count.entry(l.trim_end()).or_default() += 1;
        total += 1;
    }
    for l in new.trim().lines() {
        *count.entry(l.trim_end()).or_default() -= 1;
    }
    let removed: i64 = count.values().filter(|n| **n > 0).sum();
    let added: i64 = -count.values().filter(|n| **n < 0).sum::<i64>();
    removed.max(added) as f64 > total.max(1) as f64 * STALE_RATIO
}

/// Ids of the pages that no longer describe the files under `base` (project folder or a slot worktree)
pub async fn stale(base: &Path, pages: &[Page]) -> HashSet<i64> {
    // Current blobs, with one git call per repository
    let mut by_repo: HashMap<&str, Vec<&str>> = HashMap::new();
    for f in pages.iter().flat_map(|p| &p.body.files) {
        let paths = by_repo.entry(&f.repo).or_default();
        if !paths.contains(&f.path.as_str()) && base.join(&f.repo).join(&f.path).is_file() {
            paths.push(&f.path);
        }
    }
    let mut now: HashMap<(&str, &str), String> = HashMap::new();
    for (repo, paths) in &by_repo {
        if paths.is_empty() {
            continue;
        }
        let out = git_out(&base.join(repo), &[&["hash-object", "--"], &paths[..]].concat()).await.unwrap_or_default();
        now.extend(paths.iter().zip(out.lines()).map(|(p, sha)| ((*repo, *p), sha.to_string())));
    }
    let mut out = HashSet::new();
    for p in pages {
        for f in &p.body.files {
            let ok = match now.get(&(f.repo.as_str(), f.path.as_str())) {
                None => false,
                Some(sha) if *sha == f.blob => true,
                Some(_) => {
                    let dir = base.join(&f.repo);
                    let old = git_out(&dir, &["cat-file", "blob", &f.blob]).await;
                    let new = tokio::fs::read(dir.join(&f.path)).await;
                    matches!((old, new), (Ok(o), Ok(n)) if !changed_much(&o, &String::from_utf8_lossy(&n)))
                }
            };
            if !ok {
                out.insert(p.id);
                break;
            }
        }
    }
    out
}

/// File paths a task plan names (`src/a.rs:12`, `` `web/x.ts` ``)
fn plan_paths(project: &Project, plan: &str) -> HashSet<(String, String)> {
    plan.split(|c: char| c.is_whitespace() || "`'\"()[]{}<>,;|*".contains(c))
        .filter_map(|t| t.split(':').next())
        .map(|t| t.trim_end_matches('.').trim_start_matches("./"))
        .filter(|t| t.contains(['.', '/']) && safe_rel(t))
        .map(|t| super::search::split_path(project, t))
        .map(|f| (f.repo, f.path))
        .collect()
}

fn base_dir(project: &Project, slot: Option<&str>) -> PathBuf {
    slot.map(|s| project.slots.slot_path(project, s)).unwrap_or_else(|| PathBuf::from(&project.path))
}

pub fn enabled(p: &Project) -> bool {
    p.pipeline.memory.enabled && p.pipeline.memory.wiki
}

/// Current pages for a task, at most `MAX_PAGES`. A failure only means no pages.
pub async fn for_task(state: &AppState, project: &Project, slot: Option<&str>, plan: &str) -> Vec<Page> {
    let files = plan_paths(project, plan);
    if !enabled(project) || files.is_empty() {
        return vec![];
    }
    let found = state.memory.with(&project.id, move |c| Ok(matching(list(c)?, &files, MAX_CANDIDATES))).await;
    let mut pages = found.unwrap_or_else(|e| {
        tracing::warn!("wiki: could not read pages: {e:#}");
        vec![]
    });
    let old = stale(&base_dir(project, slot), &pages).await;
    pages.retain(|p| !old.contains(&p.id));
    pages.truncate(MAX_PAGES);
    pages
}

/// Current pages of the project for a session without a worktree, last updated first
pub async fn current(state: &AppState, project: &Project) -> Vec<Page> {
    if !enabled(project) {
        return vec![];
    }
    let mut pages = state.memory.with(&project.id, |c| list(c)).await.unwrap_or_else(|e| {
        tracing::warn!("wiki: could not read pages: {e:#}");
        vec![]
    });
    let old = stale(&base_dir(project, None), &pages).await;
    pages.retain(|p| !old.contains(&p.id));
    pages.truncate(MAX_LISTED);
    pages
}

/// Notes on the running session which pages it got (for measuring)
pub async fn record(state: &AppState, project_id: &str, job_id: &str, stage: Stage, pages: &[Page]) {
    if pages.is_empty() {
        return;
    }
    let slugs: Vec<String> = pages.iter().map(|p| p.slug.clone()).collect();
    let _ = state
        .jobs
        .update(project_id, job_id, |j| {
            if let Some(s) = j.sessions.iter_mut().rev().find(|s| s.stage == stage) {
                for slug in slugs {
                    if !s.wiki_pages.contains(&slug) {
                        s.wiki_pages.push(slug);
                    }
                }
            }
        })
        .await;
}

/// Task plans get more room in the package when pages are written: they name entry points and consumers
pub fn plan_limit(job: &Job) -> usize {
    (12_000 / job.tasks.len().max(1)).clamp(400, 2_000)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::memory::store::tests::conn;
    use crate::slots::testutil::git_project;

    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        crate::git::git_out_blocking(dir, args).unwrap()
    }

    pub(crate) fn body(title: &str, files: &[(&str, &str)]) -> Body {
        Body {
            title: title.into(),
            summary: "Does one thing.".into(),
            flow: "a.rs -> b.rs".into(),
            files: files.iter().map(|(p, b)| PageFile { repo: ".".into(), path: (*p).into(), role: "core".into(), blob: (*b).into() }).collect(),
            rules: vec![],
            affects: String::new(),
        }
    }

    fn job(id: &str, key: &str) -> Job {
        let mut j = Job::new("p1", key.to_string());
        j.id = id.into();
        j
    }

    fn draft(page: &str, title: &str) -> DraftPage {
        DraftPage { page: page.into(), body: body(title, &[("a.rs", "x")]) }
    }

    fn page(id: i64, b: Body) -> Page {
        Page { id, slug: format!("p{id}"), body: b, job_id: "j".into(), job_key: "SF-1".into(), created_at: Utc::now(), updated_at: Utc::now(), can_undo: false }
    }

    #[test]
    fn save_update_and_undo() {
        let (_d, mut c) = conn();
        let now = Utc::now();
        let (a, b) = (job("a", "SF-1"), job("b", "SF-2"));
        assert_eq!(save(&mut c, &a, vec![draft("", "Refund flow!"), draft("", "Refund Flow")], now).unwrap(), ["refund-flow", "refund-flow-2"]);
        let p = get(&c, "refund-flow").unwrap().unwrap();
        assert!(!p.can_undo && !undo(&c, p.id).unwrap(), "a new page has nothing to undo");
        // Job b writes the page twice (distilled again): undo goes back to the text before b
        save(&mut c, &b, vec![draft("refund-flow", "B one")], now).unwrap();
        save(&mut c, &b, vec![draft("refund-flow", "B two")], now).unwrap();
        let p = get(&c, "refund-flow").unwrap().unwrap();
        assert_eq!((p.body.title.as_str(), p.job_key.as_str(), p.can_undo), ("B two", "SF-2", true));
        assert!(undo(&c, p.id).unwrap());
        let p = get(&c, "refund-flow").unwrap().unwrap();
        assert_eq!((p.body.title.as_str(), p.job_key.as_str(), p.can_undo), ("Refund flow!", "SF-1", false));
        // Deleted while the distiller was running: it does not come back
        assert!(delete(&c, p.id).unwrap() && !delete(&c, p.id).unwrap());
        assert!(save(&mut c, &b, vec![draft("refund-flow", "x")], now).unwrap().is_empty());
        assert_eq!(list(&c).unwrap().len(), 1);
    }

    #[test]
    fn slug_of_odd_titles() {
        assert_eq!(slugify("  İade & ödeme "), "i-ade-deme".to_string());
        assert_eq!(slugify("支払い"), "page");
        assert!(slugify(&"long title ".repeat(20)).len() <= 50);
    }

    #[test]
    fn stale_ratio_counts_lines_not_order() {
        let old: String = (0..10).map(|i| format!("l{i}\n")).collect();
        let with = |n: usize| (0..10).map(|i| if i < n { format!("new{i}\n") } else { format!("l{i}\n") }).collect::<String>();
        assert!(!changed_much(&old, &with(3)), "30% is still fine");
        assert!(changed_much(&old, &with(4)));
        let reversed: String = (0..10).rev().map(|i| format!("l{i}\n")).collect();
        assert!(!changed_much(&old, &reversed));
        assert!(!changed_much(&old, &old.replace('\n', "\r\n")));
        assert!(changed_much("", "a\nb\n") && !changed_much("", ""));
    }

    #[tokio::test]
    async fn stale_when_changed_much_or_gone() {
        let d = tempfile::tempdir().unwrap();
        git_project(d.path());
        let text: String = (0..20).map(|i| format!("line {i}\n")).collect();
        for f in ["same.rs", "little.rs", "much.rs", "gone.rs"] {
            std::fs::write(d.path().join(f), format!("{text}// {f}\n")).unwrap();
        }
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "x"]);
        let b = |f: &str| git(d.path(), &["rev-parse", &format!("HEAD:{f}")]);
        let pages: Vec<Page> = ["same.rs", "little.rs", "much.rs", "gone.rs"].iter().enumerate().map(|(i, f)| page(i as i64, body(f, &[(*f, &b(f))]))).collect();
        assert!(stale(d.path(), &pages).await.is_empty());
        std::fs::write(d.path().join("little.rs"), format!("{text}// other\n")).unwrap();
        std::fs::write(d.path().join("much.rs"), "rewritten\n").unwrap();
        std::fs::remove_file(d.path().join("gone.rs")).unwrap();
        assert_eq!(stale(d.path(), &pages).await, HashSet::from([2, 3]));
        // The old version is not in git any more: any change counts
        let lost = [page(9, body("x", &[("little.rs", "0000000000000000000000000000000000000001")]))];
        assert_eq!(stale(d.path(), &lost).await, HashSet::from([9]));
    }

    #[test]
    fn plan_paths_are_found_in_prose() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        let got = plan_paths(&p, "Edit `src/a.rs:12-30` and ./web/b.ts, then (docs/c.md). Not /etc/passwd or ../x.rs, e.g. foo.");
        let has = |s: &str| got.contains(&(".".to_string(), s.to_string()));
        assert!(has("src/a.rs") && has("web/b.ts") && has("docs/c.md"), "{got:?}");
        assert!(!got.iter().any(|(_, p)| p.contains("passwd") || p.contains("..")), "{got:?}");
    }

    #[test]
    fn matching_prefers_more_shared_files_then_newest() {
        let mut pages = vec![page(1, body("one", &[("a", "")])), page(2, body("two", &[("a", ""), ("b", "")])), page(3, body("newest", &[("b", "")])), page(4, body("other", &[("z", "")]))];
        pages[2].updated_at += chrono::Duration::hours(1);
        let files = ["a", "b"].iter().map(|f| (".".to_string(), f.to_string())).collect();
        assert_eq!(matching(pages, &files, 3).iter().map(|p| p.id).collect::<Vec<_>>(), [2, 3, 1]);
    }

    #[tokio::test]
    async fn accept_keeps_good_pages_and_names_problems() {
        let d = tempfile::tempdir().unwrap();
        let p = git_project(d.path());
        std::fs::create_dir(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/a.rs"), "x\n").unwrap();
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "x"]);
        let j = job("j", "SF-7");
        let known = [page(1, body("Known", &[("src/a.rs", "")]))];
        let notes = HashSet::from(["M-3".to_string()]);
        let names = vec!["Ayla Kaya".to_string()];
        let ctx = CheckCtx { project: &p, job: &j, known: &known, notes: &notes, names: &names };
        let good = json!({ "page": "", "title": "Area", "summary": "Does\n\n# x", "flow": "", "files": [{ "repo": ".", "path": "./src/a.rs", "role": "core" }], "rules": [{ "text": "Keep it.", "source": "[M-3]" }, { "text": "Also.", "source": "SF-7" }], "affects": "" });
        let (ok, errs) = accept(&json!([good]), &ctx).await;
        assert!(errs.is_empty(), "{errs:?}");
        let b = &ok[0].body;
        assert_eq!((b.summary.as_str(), b.files[0].path.as_str(), b.rules[0].source.as_str()), ("Does # x", "src/a.rs", "M-3"));
        assert_eq!(b.files[0].blob, git(d.path(), &["rev-parse", "HEAD:src/a.rs"]));

        let bad = |patch: Value| {
            let mut v = good.clone();
            v.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
            v
        };
        for (v, want) in [
            (bad(json!({ "files": [{ "repo": ".", "path": "nope.rs", "role": "" }] })), "does not exist"),
            (bad(json!({ "files": [{ "repo": ".", "path": "src", "role": "" }] })), "does not exist"),
            (bad(json!({ "files": [{ "repo": ".", "path": "../x", "role": "" }] })), "does not exist"),
            (bad(json!({ "files": [] })), "0 files"),
            (bad(json!({ "rules": [{ "text": "x", "source": "M-99" }] })), "rule source"),
            (bad(json!({ "page": "other" })), "not one of the existing"),
            (bad(json!({ "summary": "x".repeat(201) })), "summary has 201"),
            (bad(json!({ "affects": "ask Ayla Kaya" })), "personal data"),
            (bad(json!({ "affects": "token ghp_abcdefghijklmnopqrstuvwxyz0123456789" })), "secret"),
            (json!({ "title": 1 }), "schema"),
        ] {
            let (ok, errs) = accept(&json!([v, good]), &ctx).await;
            assert_eq!(ok.len(), 1, "the good page next to it stays: {want}");
            assert!(errs.iter().any(|e| e.starts_with("page 1:") && e.contains(want)), "{want}: {errs:?}");
        }
        let (ok, errs) = accept(&json!([good, good, good]), &ctx).await;
        assert!(ok.len() == 2 && errs.len() == 1, "{errs:?}");
        let twice = bad(json!({ "page": "p1" }));
        assert_eq!(accept(&json!([twice, twice]), &ctx).await.0.len(), 1);
        assert!(accept(&Value::Null, &ctx).await.0.is_empty());
    }
}

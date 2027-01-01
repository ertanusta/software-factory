//! Distiller: extracts at most 6 short English notes from a finished job's bundle (Sonnet, structured
//! output), checks the output (at most 3 attempts; a correction is a new sessionless call: same
//! instruction + bundle + previous output + errors) and writes the notes in one transaction.

use std::collections::HashSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};

use super::claude::{self, Call};
use super::package::{self, PackageInput};
use super::search::{self, Query};
use super::store::{self, NewNote, NoteFile, NoteKind, NoteStatus, Origin};
use super::wiki;
use crate::api::AppState;
use crate::jobs::model::{ChangedSource, Job, RepoChanges, Stage};

pub const MAX_NOTES: usize = 6;
pub const MAX_ATTEMPTS: u32 = 3;

const INSTRUCTIONS: &str = r#"You distill the lessons of a finished software job into short notes for a project memory. Later jobs in the same project will search these notes while they analyse, plan or fix work.

Rules:
- Write only lessons another job will need: pitfalls and their fix, decisions by the user or product owner that bind other work, reusable parts ("do not rewrite this, it exists here"), and bugs found by review or tests that were fixed. Do not tell the story of the job.
- Never write personal data (names, e-mail addresses, user handles) or secrets (tokens, passwords, keys). People in the package appear as role labels such as reviewer-1 or requester; do not repeat even those unless the role matters.
- At most 6 notes, and exactly one note of kind "summary" (what the job did).
- Each note must be self-contained: understandable without this package. Write in English; keep a job-specific Turkish term in parentheses after its English translation.
- Kinds and their length limits (characters): pitfall 400, decision 400, summary 300, reuse 400, review_finding 400, test_finding 400.
- tags: 0-5 lowercase topic words (a-z, 0-9, -).
- files: only paths listed under "Changed files", as {repo, path} with the repository name shown there ("." for the main repository). If the file list is unavailable, return an empty list.
- replaces: when a note corrects or updates one of the "Similar existing notes", set it to that note's id (for example "M-12"); otherwise an empty string.
- glossary: suggest entries only for new Turkish domain terms that appear in the job, with their English equivalent and an optional short note.
- Notes are hints for later work, not rules: code and project rules win over them.
"#;

/// `wiki`: the job also writes wiki pages
pub fn prompt(package: &str, wiki: bool) -> String {
    let pages = if wiki { super::wiki::INSTRUCTIONS } else { "" };
    format!("{INSTRUCTIONS}{pages}\nThe job package follows.\n\n{package}")
}

pub fn retry_prompt(package: &str, wiki: bool, previous: &Value, errors: &[String]) -> String {
    let prev = serde_json::to_string_pretty(previous).unwrap_or_default();
    let errs: String = errors.iter().map(|e| format!("- {e}\n")).collect();
    let all = if wiki { "all notes, glossary entries and pages" } else { "all notes and glossary entries" };
    format!(
        "{}\n\n## Your previous output\n{prev}\n\n## Problems found\n{errs}\nReturn the complete corrected JSON ({all}).",
        prompt(package, wiki)
    )
}

pub fn schema() -> Value {
    let kinds: Vec<&str> = NoteKind::ALL.iter().map(|k| k.as_str()).collect();
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["notes", "glossary"],
        "properties": {
            "notes": {
                "type": "array",
                "description": "At most 6 notes; exactly one of kind summary.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["kind", "text", "tags", "files", "replaces"],
                    "properties": {
                        "kind": { "type": "string", "enum": kinds, "description": "Note kind." },
                        "text": { "type": "string", "description": "Self-contained English note within the kind's length limit." },
                        "tags": { "type": "array", "items": { "type": "string" }, "description": "0-5 lowercase topic words." },
                        "files": {
                            "type": "array",
                            "description": "Related changed files; empty if the file list is unavailable.",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["repo", "path"],
                                "properties": {
                                    "repo": { "type": "string", "description": "Repository name as listed under Changed files (\".\" for the main one)." },
                                    "path": { "type": "string", "description": "Path inside that repository." }
                                }
                            }
                        },
                        "replaces": { "type": "string", "description": "Id of a similar existing note this one corrects, such as M-12; empty string if none." }
                    }
                }
            },
            "glossary": {
                "type": "array",
                "description": "New Turkish domain terms with their English equivalent.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["term", "english", "note"],
                    "properties": {
                        "term": { "type": "string", "description": "Turkish term." },
                        "english": { "type": "string", "description": "English equivalent." },
                        "note": { "type": "string", "description": "Optional short note; empty string if none." }
                    }
                }
            }
        }
    })
}

#[derive(Clone, Debug, Deserialize)]
pub struct Draft {
    pub notes: Vec<DraftNote>,
    #[serde(default)]
    pub glossary: Vec<DraftTerm>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DraftNote {
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub files: Vec<NoteFile>,
    #[serde(default)]
    pub replaces: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DraftTerm {
    pub term: String,
    pub english: String,
    #[serde(default)]
    pub note: String,
}

pub struct AuditCtx<'a> {
    pub changed: Option<&'a [RepoChanges]>,
    /// Ids of `active` or `suspect` notes
    pub replaceable: &'a HashSet<i64>,
    pub names: &'a [String],
}

fn in_changed(changed: &[RepoChanges], f: &NoteFile) -> bool {
    let repo = if f.repo.trim().is_empty() { "." } else { f.repo.trim() };
    let path = f.path.trim().trim_start_matches("./");
    changed.iter().any(|r| {
        (r.repo == repo && r.files.iter().any(|x| x == path))
            || (repo == "." && r.repo != "." && path.strip_prefix(&format!("{}/", r.repo)).is_some_and(|p| r.files.iter().any(|x| x == p)))
    })
}

/// Whether the text contains an email or a known person's name
pub(super) fn personal(text: &str, names: &[String]) -> bool {
    package::mask_emails(text).1 || names.iter().any(|nm| nm.chars().count() >= 3 && package::contains_word_ci(text, nm))
}

/// Normalizes the file paths that pass the check: `./` is dropped; a path given with a subrepo prefix in
/// the `"."` repo (`web/src/x.ts`) is moved to that repo (`web` + `src/x.ts`), so it matches file search.
pub fn normalize_files(d: &mut Draft, changed: &[RepoChanges]) {
    for f in d.notes.iter_mut().flat_map(|n| &mut n.files) {
        *f = normalize_file(f, changed);
    }
}

pub(super) fn normalize_file(f: &NoteFile, changed: &[RepoChanges]) -> NoteFile {
    let repo = if f.repo.trim().is_empty() { "." } else { f.repo.trim() };
    let path = f.path.trim().trim_start_matches("./");
    if repo == "." && !changed.iter().any(|r| r.repo == "." && r.files.iter().any(|x| x == path)) {
        for r in changed.iter().filter(|r| r.repo != ".") {
            if let Some(rest) = path.strip_prefix(&format!("{}/", r.repo))
                && r.files.iter().any(|x| x == rest)
            {
                return NoteFile { repo: r.repo.clone(), path: rest.to_string() };
            }
        }
    }
    NoteFile { repo: repo.into(), path: path.into() }
}

/// Checks the draft; returns a list of items in English (empty = valid).
pub fn audit(d: &Draft, ctx: &AuditCtx) -> Vec<String> {
    let mut errs = vec![];
    if d.notes.len() > MAX_NOTES {
        errs.push(format!("{} notes; at most {MAX_NOTES} are allowed", d.notes.len()));
    }
    let summaries = d.notes.iter().filter(|n| n.kind.trim() == "summary").count();
    if summaries != 1 {
        errs.push(format!("exactly one note of kind summary is required; found {summaries}"));
    }
    for (i, n) in d.notes.iter().enumerate() {
        let k = i + 1;
        let Some(kind) = NoteKind::parse(&n.kind) else {
            errs.push(format!("note {k}: unknown kind {:?}", n.kind));
            continue;
        };
        let files: &[NoteFile] = if ctx.changed.is_some() { &n.files } else { &[] };
        if let Err(e) = store::validate_note(kind, &n.text, &n.tags, files) {
            errs.push(format!("note {k}: {e}"));
        }
        if let Some(changed) = ctx.changed {
            for f in &n.files {
                if !in_changed(changed, f) {
                    errs.push(format!("note {k}: file {}:{} is not in the changed files list", f.repo, f.path));
                }
            }
        }
        let r = n.replaces.trim();
        if !r.is_empty() {
            match store::parse_label(r) {
                Some(id) if ctx.replaceable.contains(&id) => {}
                _ => errs.push(format!("note {k}: replaces {r:?} is not an active similar note; use an empty string")),
            }
        }
        if personal(&n.text, ctx.names) {
            errs.push(format!("note {k}: contains personal data (a person's name or an e-mail address); remove it"));
        }
    }
    errs.extend(audit_terms(&d.glossary, ctx.names));
    errs
}

/// Check of the glossary suggestions
pub(super) fn audit_terms(terms: &[DraftTerm], names: &[String]) -> Vec<String> {
    let mut errs = vec![];
    for t in terms {
        if [&t.term, &t.english, &t.note].iter().any(|v| personal(v, names)) {
            errs.push(format!("glossary entry {:?}: contains personal data (a person's name or an e-mail address); remove it", t.term));
        }
        let (tl, el) = (t.term.trim().chars().count(), t.english.trim().chars().count());
        if !(1..=60).contains(&tl) || !(1..=80).contains(&el) || t.note.trim().chars().count() > 200 {
            errs.push(format!("glossary entry {:?}: term must be 1-60, english 1-80 and note at most 200 characters", t.term));
        }
    }
    errs
}

/// Only the live, automatic ones among the similar notes in the bundle can be replaced via `replaces`
fn replaceable_ids(similar: &[search::Scored]) -> HashSet<i64> {
    similar.iter().map(|s| &s.note).filter(|n| n.origin != Origin::Manual && matches!(n.status, NoteStatus::Active | NoteStatus::Suspect)).map(|n| n.id).collect()
}

/// Writes a checked draft in one transaction: the job's earlier `auto` notes become `superseded`
/// (not deleted), `manual` notes stay; `replaces` sets `superseded_by = new` on the old note.
#[cfg(test)]
pub fn write(c: &mut Connection, job: &Job, d: &Draft, files_known: bool, now: DateTime<Utc>) -> anyhow::Result<Vec<i64>> {
    write_tainted(c, job, d, files_known, false, now)
}

/// Whether the job worked with text from outside the project
fn job_tainted(job: &Job) -> bool {
    job.tasks.iter().any(|t| t.tainted)
        || job.taint.is_some()
        || job.checks.iter().any(|c| !c.feedback.is_empty() || super::package::legacy_external_block(c))
}

/// `inputs_tainted`: one of the similar notes given to the distiller has a tainted source (the taint
/// passes to the new note)
pub fn write_tainted(c: &mut Connection, job: &Job, d: &Draft, files_known: bool, inputs_tainted: bool, now: DateTime<Utc>) -> anyhow::Result<Vec<i64>> {
    let tx = c.transaction()?;
    tx.execute(
        "UPDATE notes SET status = 'superseded', updated_at = ?2 WHERE job_id = ?1 AND origin = 'auto' AND status IN ('active','suspect')",
        rusqlite::params![job.id, now.to_rfc3339()],
    )?;
    let job_tainted = job_tainted(job) || inputs_tainted;
    let mut ids = vec![];
    for n in &d.notes {
        let kind = NoteKind::parse(&n.kind).ok_or_else(|| anyhow::anyhow!("unknown kind {:?}", n.kind))?;
        let replaced = store::parse_label(&n.replaces).map(|o| store::get_note(&tx, o)).transpose()?.flatten();
        let source_tainted = job_tainted || replaced.as_ref().is_some_and(|o| o.source_tainted);
        let new = NewNote {
            kind,
            text: n.text.clone(),
            tags: n.tags.clone(),
            files: if files_known { n.files.clone() } else { vec![] },
            job_id: Some(job.id.clone()),
            job_key: Some(job.key.clone()),
            origin: Origin::Auto,
            source_tainted,
        };
        let id = store::insert_note(&tx, &new, now)?;
        // Only automatic notes are replaced by new ones; a hand written note belongs to the user
        if let Some(old) = store::parse_label(&n.replaces)
            && old != id
            && replaced.as_ref().is_some_and(|o| o.origin != Origin::Manual && (o.source_tainted || !source_tainted))
        {
            store::set_status(&tx, old, NoteStatus::Superseded, Some(id), now)?;
        }
        ids.push(id);
    }
    for t in &d.glossary {
        store::upsert_auto_term(&tx, &t.term, &t.english, &t.note)?;
    }
    tx.commit()?;
    Ok(ids)
}

#[derive(Debug)]
pub enum Outcome {
    Done { notes: Vec<i64>, cost: Option<f64>, attempts: u32 },
    /// `error` is the raw detail (English); the UI translates `kind`
    Failed { error: String, kind: store::ErrorKind, cost: Option<f64>, attempts: u32 },
    Skipped(store::ErrorKind, String),
}

pub(super) fn add_cost(total: &mut Option<f64>, c: Option<f64>) {
    if let Some(c) = c {
        *total = Some(total.unwrap_or(0.0) + c);
    }
}

/// Git user name and email of the project's repos (becomes `requester` in the bundle)
pub(super) async fn requester(project: &crate::model::Project) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for r in &project.git.repos {
        for key in ["user.name", "user.email"] {
            if let Ok(v) = crate::git::git_out(Path::new(&r.root), &["config", key]).await
                && !v.trim().is_empty()
                && !out.contains(&v)
            {
                out.push(v);
            }
        }
    }
    out
}

/// Distills one job (queue run). `Skipped` if the project/job does not exist or memory is off.
pub async fn run(state: &AppState, project_id: &str, job_id: &str) -> Outcome {
    let Some(project) = state.store.get(project_id).await else { return Outcome::Skipped(store::ErrorKind::ProjectGone, "project not found".into()) };
    if !project.pipeline.memory.enabled {
        return Outcome::Skipped(store::ErrorKind::MemoryOff, "memory is off for this project".into());
    }
    let Some(job) = state.jobs.get(project_id, job_id).await else { return Outcome::Skipped(store::ErrorKind::JobGone, "job not found".into()) };
    // Queued earlier, then sent to the Backlog and maybe closed by hand
    if job.stage == Stage::Backlog || job.by_hand {
        return Outcome::Skipped(store::ErrorKind::NotDone, "no agent worked on the job".into());
    }

    let changed: Option<Vec<RepoChanges>> = match &job.changed_files {
        Some(c) if c.source == ChangedSource::Git && !c.repos.is_empty() => Some(c.repos.clone()),
        _ => crate::memory::snapshot::pr_fallback(&state.secrets, &project, &job).await,
    };
    let requester = requester(&project).await;

    // Glossary, similar notes and replaceable notes
    let text = format!("{} {}", job.title, job.requirement.text.chars().take(300).collect::<String>());
    let files: Vec<NoteFile> =
        changed.iter().flatten().flat_map(|r| r.files.iter().map(|f| NoteFile { repo: r.repo.clone(), path: f.clone() })).take(50).collect();
    let jid = job.id.clone();
    let q = Query { text, files, exclude_job: Some(jid), ..Default::default() };
    let (glossary, similar) = match state.memory.find(project_id, q).await {
        Ok(v) => v,
        Err(e) => return Outcome::Failed { error: format!("{e:#}"), kind: store::ErrorKind::Storage, cost: None, attempts: 0 },
    };
    let similar: Vec<_> = similar.into_iter().filter(|s| !s.from_archive).collect();
    // The agents of this job were shown a tainted note: its text may be in the spec or the plans, so the notes of
    // this job are tainted too. Unknown counts as tainted.
    let jid = job.id.clone();
    let read_tainted = state.memory.with(project_id, move |c| store::read_tainted(c, &jid)).await.unwrap_or(true);
    // Text from outside the project must not reach a wiki page: a tainted job writes none, and tainted notes
    // are left out of the package of a job that does
    let wiki_pages = if wiki::enabled(&project) && !job_tainted(&job) && !read_tainted && changed.is_some() {
        let files = changed.iter().flatten().flat_map(|r| r.files.iter().map(|f| (r.repo.clone(), f.clone()))).collect();
        match state.memory.with(project_id, move |c| wiki::touched(c, &files)).await {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!("wiki: could not read pages, none are written: {e:#}");
                None
            }
        }
    } else {
        None
    };
    let similar: Vec<_> = similar.into_iter().filter(|s| wiki_pages.is_none() || !s.note.source_tainted).collect();
    let note_labels: HashSet<String> = similar.iter().map(|s| s.note.label.clone()).collect();
    let replaceable = replaceable_ids(&similar);
    let pkg = package::build(&PackageInput { job: &job, changed: changed.as_deref(), similar: &similar, glossary: &glossary, requester, wiki: wiki_pages.as_deref() });
    let names = pkg.roles.names();
    let ctx = AuditCtx { changed: changed.as_deref(), replaceable: &replaceable, names: &names };

    let cfg = state.memory.config().clone();
    let work = state.memory.work_dir();
    let mut sch = schema();
    if wiki_pages.is_some() {
        sch["properties"]["pages"] = wiki::schema();
        sch["required"] = json!(["notes", "glossary", "pages"]);
    }
    let mut cost = None;
    let mut previous: Option<(Value, Vec<String>)> = None;
    for attempt in 1..=MAX_ATTEMPTS {
        let p = match &previous {
            None => prompt(&pkg.text, wiki_pages.is_some()),
            Some((v, errs)) => retry_prompt(&pkg.text, wiki_pages.is_some(), v, errs),
        };
        let reply = match claude::structured(&cfg, &work, Call { model: &cfg.distill_model, prompt: &p, schema: &sch, timeout: cfg.distill_timeout }).await {
            Ok(r) => r,
            Err(e) => return Outcome::Failed { error: format!("{e:#}"), kind: store::ErrorKind::Agent, cost, attempts: attempt },
        };
        add_cost(&mut cost, reply.cost);
        let (pages, page_errs) = match &wiki_pages {
            Some(known) => wiki::accept(&reply.value["pages"], &wiki::CheckCtx { project: &project, job: &job, known, notes: &note_labels, names: &names }).await,
            None => Default::default(),
        };
        let mut errs = match serde_json::from_value::<Draft>(reply.value.clone()) {
            Ok(mut d) => {
                let errs = audit(&d, &ctx);
                if errs.is_empty() {
                    // If the job was pulled back (or became Done again) during distillation, the result is not written
                    let still = state.jobs.get(project_id, job_id).await.is_some_and(|j| j.stage == Stage::Done && j.done_at == job.done_at);
                    if !still {
                        return Outcome::Skipped(store::ErrorKind::NotDone, "the job is no longer in the same Done state".into());
                    }
                    if let Some(ch) = changed.as_deref() {
                        normalize_files(&mut d, ch);
                    }
                    let files_known = changed.is_some();
                    let (job2, project2) = (job.clone(), project.clone());
                    let inputs_tainted = read_tainted || similar.iter().any(|s| s.note.source_tainted);
                    let written = state
                        .memory
                        .with(project_id, move |c| {
                            let ids = write_tainted(c, &job2, &d, files_known, inputs_tainted, Utc::now())?;
                            // Maintenance: notes whose files were deleted become suspect (a failure does not break distillation)
                            if let Err(e) = crate::memory::hygiene::mark_suspects(c, &project2, Utc::now()) {
                                tracing::warn!("memory: suspect check failed: {e:#}");
                            }
                            Ok(ids)
                        })
                        .await;
                    // Pages are extra: their problems never cost the job its notes, nor another Claude call
                    if written.is_ok() {
                        if !page_errs.is_empty() {
                            tracing::info!(job = %job.key, "wiki: pages dropped: {}", page_errs.join("; "));
                        }
                        let job2 = job.clone();
                        if !pages.is_empty()
                            && let Err(e) = state.memory.with(project_id, move |c| wiki::save(c, &job2, pages, Utc::now())).await
                        {
                            tracing::warn!(job = %job.key, "wiki: could not save pages: {e:#}");
                        }
                    }
                    return match written {
                        Ok(notes) => Outcome::Done { notes, cost, attempts: attempt },
                        Err(e) => Outcome::Failed { error: format!("{e:#}"), kind: store::ErrorKind::Storage, cost, attempts: attempt },
                    };
                }
                errs
            }
            Err(e) => vec![format!("output does not match the schema: {e}")],
        };
        errs.extend(page_errs);
        previous = Some((reply.value, errs));
    }
    let errs = previous.map(|p| p.1).unwrap_or_default();
    let list: String = errs.iter().map(|e| format!("\n- {e}")).collect();
    Outcome::Failed { error: format!("The distilled notes failed the checks {MAX_ATTEMPTS} times:{list}"), kind: store::ErrorKind::Audit, cost, attempts: MAX_ATTEMPTS }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::ChangedFiles;
    use crate::memory::store::tests::{conn, note};
    use crate::memory::testutil::{fake_calls, fake_claude, mem_with};

    fn dn(kind: &str, text: &str, files: &[&str]) -> DraftNote {
        DraftNote {
            kind: kind.into(),
            text: text.into(),
            tags: vec![],
            files: files.iter().map(|p| NoteFile { repo: ".".into(), path: (*p).into() }).collect(),
            replaces: String::new(),
        }
    }

    fn draft(notes: Vec<DraftNote>) -> Draft {
        Draft { notes, glossary: vec![] }
    }

    fn changed() -> Vec<RepoChanges> {
        vec![RepoChanges { repo: ".".into(), files: vec!["src/a.rs".into()], stat: String::new() }]
    }

    #[test]
    fn prompt_is_english_and_contains_package() {
        let p = prompt("PACKAGE-BODY", false);
        assert!(p.ends_with("PACKAGE-BODY"));
        let instr = &p[..p.len() - "PACKAGE-BODY".len()];
        assert!(!instr.chars().any(|c| "ığşİĞŞ".contains(c)), "instructions must be English");
        let s = schema().to_string();
        assert!(!s.chars().any(|c| "ığşüöçİĞŞÜÖÇ".contains(c)));
    }

    #[test]
    fn audit_rules() {
        let ch = changed();
        let rep: HashSet<i64> = [5].into();
        let ctx = AuditCtx { changed: Some(&ch), replaceable: &rep, names: &[] };
        let ok = draft(vec![dn("summary", "Adds CSV export.", &[]), dn("pitfall", "Totals use minor units.", &["src/a.rs"])]);
        assert!(audit(&ok, &ctx).is_empty(), "{:?}", audit(&ok, &ctx));
        let has = |d: &Draft, needle: &str| audit(d, &ctx).iter().any(|e| e.contains(needle));
        let mut seven = vec![dn("summary", "s", &[])];
        seven.extend((0..6).map(|_| dn("pitfall", "p", &[])));
        assert!(has(&draft(seven), "at most 6"));
        assert!(has(&draft(vec![dn("summary", "a", &[]), dn("summary", "b", &[])]), "found 2"));
        assert!(has(&draft(vec![dn("pitfall", "a", &[])]), "found 0"));
        assert!(has(&draft(vec![dn("summary", "s", &[]), dn("pitfall", &"x".repeat(401), &[])]), "limit is 400"));
        assert!(has(&draft(vec![dn("summary", "s", &[]), dn("pitfall", "p", &["src/other.rs"])]), "not in the changed files"));
        let mut r = dn("pitfall", "p", &[]);
        r.replaces = "M-99".into();
        assert!(has(&draft(vec![dn("summary", "s", &[]), r.clone()]), "M-99"));
        r.replaces = "M-5".into();
        assert!(audit(&draft(vec![dn("summary", "s", &[]), r]), &ctx).is_empty());
        assert!(has(&draft(vec![dn("summary", "s", &[]), dn("hint", "p", &[])]), "unknown kind"));
        let none = AuditCtx { changed: None, replaceable: &rep, names: &[] };
        assert!(audit(&draft(vec![dn("summary", "s", &["anything.rs"])]), &none).is_empty(), "files are dropped when unknown");
    }

    #[test]
    fn audit_rejects_personal_data() {
        let names = vec!["Ayşe Yılmaz".to_string()];
        let rep = HashSet::new();
        let ctx = AuditCtx { changed: None, replaceable: &rep, names: &names };
        let e = audit(&draft(vec![dn("summary", "Asked by ali@example.com", &[])]), &ctx);
        assert!(e.iter().any(|e| e.contains("personal data")), "{e:?}");
        let e = audit(&draft(vec![dn("summary", "As ayşe yılmaz said, keep totals", &[])]), &ctx);
        assert!(e.iter().any(|e| e.contains("personal data")), "{e:?}");
        assert!(audit(&draft(vec![dn("summary", "Keep totals in minor units", &[])]), &ctx).is_empty());
    }

    #[test]
    fn audit_rejects_personal_data_in_glossary() {
        let names = vec!["Ayşe Yılmaz".to_string()];
        let rep = HashSet::new();
        let ctx = AuditCtx { changed: None, replaceable: &rep, names: &names };
        for t in [
            DraftTerm { term: "iade".into(), english: "refund".into(), note: "ask ali@example.com".into() },
            DraftTerm { term: "Ayşe Yılmaz".into(), english: "owner".into(), note: String::new() },
        ] {
            let d = Draft { notes: vec![dn("summary", "Keep totals in minor units", &[])], glossary: vec![t] };
            assert!(audit(&d, &ctx).iter().any(|e| e.contains("personal data")), "{:?}", audit(&d, &ctx));
        }
    }

    #[test]
    fn write_never_supersedes_manual_notes() {
        let (_d, mut c) = conn();
        let manual = store::insert_note(&c, &note(NoteKind::Decision, "Manual rule", &[], Some("other"), Origin::Manual), Utc::now()).unwrap();
        let mut n = dn("summary", "s", &[]);
        n.replaces = store::label(manual);
        write(&mut c, &job("j1"), &draft(vec![n]), true, Utc::now()).unwrap();
        let m = store::get_note(&c, manual).unwrap().unwrap();
        assert_eq!((m.status, m.superseded_by), (NoteStatus::Active, None));
    }

    #[test]
    fn sub_repo_prefixed_paths_are_normalized() {
        let changed = vec![
            RepoChanges { repo: ".".into(), files: vec!["src/a.rs".into()], stat: String::new() },
            RepoChanges { repo: "web".into(), files: vec!["src/x.ts".into()], stat: String::new() },
        ];
        let mut d = draft(vec![dn("summary", "s", &["web/src/x.ts", "./src/a.rs"])]);
        normalize_files(&mut d, &changed);
        assert_eq!(d.notes[0].files, vec![NoteFile { repo: "web".into(), path: "src/x.ts".into() }, NoteFile { repo: ".".into(), path: "src/a.rs".into() }]);
    }

    fn job(id: &str) -> Job {
        let mut j = Job::new("p1", "SF-7".into());
        j.id = id.into();
        j
    }

    fn statuses(c: &Connection) -> Vec<(i64, String, String)> {
        let mut st = c.prepare("SELECT id, status, origin FROM notes ORDER BY id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    }

    #[test]
    fn write_supersedes_previous_auto_keeps_manual() {
        let (_d, mut c) = conn();
        store::insert_note(&c, &note(NoteKind::Summary, "old summary", &[], Some("j1"), Origin::Auto), Utc::now()).unwrap();
        store::insert_note(&c, &note(NoteKind::Pitfall, "old pitfall", &[], Some("j1"), Origin::Auto), Utc::now()).unwrap();
        store::insert_note(&c, &note(NoteKind::Decision, "user decision", &[], Some("j1"), Origin::Manual), Utc::now()).unwrap();
        let ids = write(&mut c, &job("j1"), &draft(vec![dn("summary", "new summary", &[]), dn("pitfall", "new pitfall", &[])]), true, Utc::now()).unwrap();
        assert_eq!(ids, vec![4, 5]);
        let s = statuses(&c);
        assert_eq!(s[0].1, "superseded");
        assert_eq!(s[1].1, "superseded");
        assert_eq!((s[2].1.as_str(), s[2].2.as_str()), ("active", "manual"));
        assert_eq!(s[3].1, "active");
        assert_eq!(s[4].1, "active");
        assert_eq!(store::get_note(&c, 4).unwrap().unwrap().job_key.as_deref(), Some("SF-7"));
    }

    #[test]
    fn write_replaces_marks_superseded_by() {
        let (_d, mut c) = conn();
        let old = store::insert_note(&c, &note(NoteKind::Pitfall, "old", &[], Some("j0"), Origin::Auto), Utc::now()).unwrap();
        let mut n = dn("pitfall", "better", &[]);
        n.replaces = format!("M-{old}");
        let ids = write(&mut c, &job("j1"), &draft(vec![dn("summary", "s", &[]), n]), true, Utc::now()).unwrap();
        let o = store::get_note(&c, old).unwrap().unwrap();
        assert_eq!(o.status, NoteStatus::Superseded);
        assert_eq!(o.superseded_by, Some(ids[1]));
    }

    #[test]
    fn write_without_files_when_unknown() {
        let (_d, mut c) = conn();
        let ids = write(&mut c, &job("j1"), &draft(vec![dn("summary", "s", &["src/a.rs"])]), false, Utc::now()).unwrap();
        assert!(store::get_note(&c, ids[0]).unwrap().unwrap().files.is_empty());
    }

    #[test]
    fn write_is_atomic() {
        let (_d, mut c) = conn();
        store::insert_note(&c, &note(NoteKind::Summary, "old", &[], Some("j1"), Origin::Auto), Utc::now()).unwrap();
        let bad = draft(vec![dn("summary", "s", &[]), dn("pitfall", &"x".repeat(500), &[])]);
        assert!(write(&mut c, &job("j1"), &bad, true, Utc::now()).is_err());
        let s = statuses(&c);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1, "active");
    }

    const VALID: &str = r#"{"notes":[{"kind":"summary","text":"Adds CSV export to the orders page.","tags":["csv"],"files":[],"replaces":""},{"kind":"pitfall","text":"Order totals must be computed in minor units.","tags":[],"files":[{"repo":".","path":"f.txt"}],"replaces":""}],"glossary":[{"term":"kuruş","english":"minor unit","note":""}]}"#;
    const TWO_SUMMARIES: &str = r#"{"notes":[{"kind":"summary","text":"A.","tags":[],"files":[],"replaces":""},{"kind":"summary","text":"B.","tags":[],"files":[],"replaces":""}],"glossary":[]}"#;

    async fn harness(replies: &[&str]) -> (crate::agent::testutil::Harness, tempfile::TempDir) {
        let fake = tempfile::tempdir().unwrap();
        let bin = fake_claude(fake.path(), replies);
        let h = crate::agent::testutil::harness_with("fresh", |s, p, _| {
            s.memory = mem_with(&s.data_dir, &bin);
            p.pipeline.memory.wiki = false;
        })
        .await;
        (h, fake)
    }

    async fn done_job(h: &crate::agent::testutil::Harness, files: Option<Vec<&str>>) -> String {
        let changed = match files {
            Some(f) => ChangedFiles {
                at: Utc::now(),
                source: ChangedSource::Git,
                repos: vec![RepoChanges { repo: ".".into(), files: f.iter().map(|s| s.to_string()).collect(), stat: "1 file changed".into() }],
            },
            None => ChangedFiles { at: Utc::now(), source: ChangedSource::Unavailable, repos: vec![] },
        };
        h.state
            .jobs
            .create("p1", "SF", |j| {
                j.title = "CSV export".into();
                j.stage = Stage::Done;
                j.state = crate::jobs::model::JobState::Done;
                j.done_at = Some(Utc::now());
                j.changed_files = Some(changed);
            })
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn run_retries_with_previous_output() {
        let (h, fake) = harness(&[TWO_SUMMARIES, VALID]).await;
        let id = done_job(&h, Some(vec!["f.txt"])).await;
        let out = run(&h.state, "p1", &id).await;
        let Outcome::Done { notes, attempts, cost } = out else { panic!("{out:?}") };
        assert_eq!((notes.len(), attempts), (2, 2));
        assert!((cost.unwrap() - 0.02).abs() < 1e-9);
        let calls = fake_calls(fake.path());
        assert_eq!(calls.len(), 2);
        let p2 = &calls[1][1];
        assert!(p2.contains("## Request") && p2.contains("CSV export"), "package in retry");
        assert!(p2.contains("## Your previous output"));
        let problems = p2.split("## Problems found").nth(1).unwrap();
        assert!(problems.contains("exactly one note of kind summary"), "{problems}");
        assert!(calls[1][1].starts_with(&calls[0][1]), "same prefix as the first call");
        for c in &calls {
            assert!(c.contains(&"--no-session-persistence".to_string()) && !c.contains(&"--resume".to_string()));
        }
        let files = h.state.memory.with("p1", move |c| Ok(store::get_note(c, notes[1])?.unwrap().files)).await.unwrap();
        assert_eq!(files, vec![NoteFile { repo: ".".into(), path: "f.txt".into() }]);
        let terms = h.state.memory.with("p1", |c| store::list_terms(c)).await.unwrap();
        assert_eq!(terms[0].english, "minor unit");
    }

    fn with_pages(reply: &str, file: &str) -> String {
        let mut v: Value = serde_json::from_str(reply).unwrap();
        v["pages"] = json!([{ "page": "", "title": "Orders", "summary": "Lists orders.", "flow": "", "files": [{ "repo": ".", "path": file, "role": "list" }], "rules": [], "affects": "" }]);
        v.to_string()
    }

    async fn wiki_on(h: &crate::agent::testutil::Harness) {
        h.state.store.update("p1", |p| p.pipeline.memory.wiki = true).await.unwrap();
    }

    async fn pages(h: &crate::agent::testutil::Harness) -> Vec<wiki::Page> {
        h.state.memory.with("p1", |c| wiki::list(c)).await.unwrap()
    }

    #[tokio::test]
    async fn run_writes_and_updates_wiki_pages() {
        let first = with_pages(VALID, "README.md");
        let second = first.replace(r#""page":"""#, r#""page":"orders""#).replace("Lists orders.", "Lists and exports orders.");
        let (h, fake) = harness(&[&first, &second]).await;
        wiki_on(&h).await;
        let id = done_job(&h, Some(vec!["README.md", "f.txt"])).await;
        let Outcome::Done { attempts: 1, .. } = run(&h.state, "p1", &id).await else { panic!() };
        let id2 = done_job(&h, Some(vec!["README.md", "f.txt"])).await;
        let Outcome::Done { attempts: 1, .. } = run(&h.state, "p1", &id2).await else { panic!() };
        let p = pages(&h).await;
        assert_eq!((p.len(), p[0].body.summary.as_str(), p[0].can_undo), (1, "Lists and exports orders.", true));
        let calls = fake_calls(fake.path());
        assert!(calls[0][1].contains("Wiki pages (\"pages\")") && calls[0][1].contains("## Existing wiki pages\nnone"));
        assert!(calls[1][1].contains("Page id: orders"), "the second job sees the page of its files");
        assert!(calls[0].iter().any(|a| a.contains(r#""required":["notes","glossary","pages"]"#)));
    }

    #[tokio::test]
    async fn bad_wiki_page_costs_neither_notes_nor_a_call() {
        let (h, fake) = harness(&[&with_pages(VALID, "missing.rs")]).await;
        wiki_on(&h).await;
        let id = done_job(&h, Some(vec!["f.txt"])).await;
        let Outcome::Done { notes, attempts, .. } = run(&h.state, "p1", &id).await else { panic!() };
        assert_eq!((notes.len(), attempts, fake_calls(fake.path()).len()), (2, 1, 1));
        assert!(pages(&h).await.is_empty());
    }

    #[tokio::test]
    async fn no_wiki_when_off_or_tainted() {
        let (h, fake) = harness(&[&with_pages(VALID, "README.md")]).await;
        let id = done_job(&h, Some(vec!["README.md", "f.txt"])).await;
        run(&h.state, "p1", &id).await;
        wiki_on(&h).await;
        let id = done_job(&h, Some(vec!["README.md", "f.txt"])).await;
        h.state
            .jobs
            .update("p1", &id, |j| j.taint = Some(crate::guardrails::model::Taint { since: Utc::now(), wait_node: String::new(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false }))
            .await
            .unwrap();
        let Outcome::Done { .. } = run(&h.state, "p1", &id).await else { panic!() };
        assert!(pages(&h).await.is_empty());
        for c in fake_calls(fake.path()) {
            assert!(!c.iter().any(|a| a.contains("wiki")), "the call is the same as without the wiki");
        }
    }

    #[tokio::test]
    async fn outside_text_stays_out_of_a_wiki_package() {
        for on in [true, false] {
            let (h, fake) = harness(&[VALID]).await;
            if on {
                wiki_on(&h).await;
            }
            let id = done_job(&h, Some(vec!["f.txt"])).await;
            let ext: crate::jobs::model::ExternalRef = serde_json::from_value(json!({ "integrationId": "i", "provider": "github", "scope": "o/r", "itemId": "1", "key": "#1", "title": "OUTSIDE-TITLE" })).unwrap();
            h.state.jobs.update("p1", &id, |j| j.external = Some(ext)).await.unwrap();
            h.state
                .memory
                .with("p1", |c| {
                    store::upsert_auto_term(c, "iade", "refund", "OUTSIDE-TERM")?;
                    store::insert_term(c, "cari", "account", "own term", Origin::Manual)
                })
                .await
                .unwrap();
            run(&h.state, "p1", &id).await;
            let p = &fake_calls(fake.path())[0][1];
            assert!(p.contains("External item: #1") && p.contains("own term"));
            assert_eq!((p.contains("OUTSIDE-TITLE"), p.contains("OUTSIDE-TERM")), (!on, !on));
        }
    }

    #[tokio::test]
    async fn job_that_read_a_tainted_note_writes_no_page() {
        let (h, fake) = harness(&[&with_pages(VALID, "README.md")]).await;
        wiki_on(&h).await;
        let id = done_job(&h, Some(vec!["README.md", "f.txt"])).await;
        let jid = id.clone();
        h.state
            .memory
            .with("p1", move |c| {
                let mut n = note(NoteKind::Pitfall, "Outside.", &[], Some("old"), Origin::Auto);
                n.source_tainted = true;
                let nid = store::insert_note(c, &n, Utc::now())?;
                store::record_uses(c, &[nid], &store::Use { job_id: &jid, session: "s", stage: "planning", query: "q", from_archive: false }, Utc::now())?;
                // Deleting the note does not clear the job
                store::delete_note(c, nid)
            })
            .await
            .unwrap();
        let Outcome::Done { notes, .. } = run(&h.state, "p1", &id).await else { panic!() };
        let tainted = h.state.memory.with("p1", move |c| Ok(store::get_note(c, notes[0])?.unwrap().source_tainted)).await.unwrap();
        assert!(tainted, "its own notes are tainted too");
        assert!(pages(&h).await.is_empty());
        assert!(!fake_calls(fake.path())[0][1].contains("Existing wiki pages"));
    }

    #[tokio::test]
    async fn retry_for_notes_keeps_asking_for_pages() {
        let (h, fake) = harness(&[&with_pages(TWO_SUMMARIES, "README.md"), &with_pages(VALID, "README.md")]).await;
        wiki_on(&h).await;
        let id = done_job(&h, Some(vec!["README.md", "f.txt"])).await;
        let Outcome::Done { attempts: 2, .. } = run(&h.state, "p1", &id).await else { panic!() };
        assert_eq!(pages(&h).await.len(), 1);
        assert!(fake_calls(fake.path())[1][1].contains("all notes, glossary entries and pages"));
    }

    #[tokio::test]
    async fn tainted_notes_stay_out_of_a_wiki_package() {
        let (h, fake) = harness(&[VALID]).await;
        wiki_on(&h).await;
        h.state
            .memory
            .with("p1", |c| {
                let mut n = note(NoteKind::Pitfall, "CSV export outside text.", &["f.txt"], Some("old"), Origin::Auto);
                n.source_tainted = true;
                store::insert_note(c, &n, Utc::now())?;
                store::insert_note(c, &note(NoteKind::Pitfall, "CSV export own text.", &["f.txt"], Some("old"), Origin::Auto), Utc::now())
            })
            .await
            .unwrap();
        let id = done_job(&h, Some(vec!["f.txt"])).await;
        run(&h.state, "p1", &id).await;
        let p = &fake_calls(fake.path())[0][1];
        assert!(p.contains("CSV export own text.") && !p.contains("CSV export outside text."));
    }

    #[tokio::test]
    async fn run_marks_suspects_after_write() {
        let (h, _fake) = harness(&[VALID]).await;
        let root = h.dir.path().join("proj");
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&root).args(args).status().unwrap().success());
        std::fs::write(root.join("gone.rs"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "gone"]);
        let old = h
            .state
            .memory
            .with("p1", |c| store::insert_note(c, &note(NoteKind::Pitfall, "Old pitfall.", &["gone.rs"], Some("old"), Origin::Auto), Utc::now()))
            .await
            .unwrap();
        git(&["rm", "-q", "gone.rs"]);
        git(&["commit", "-qm", "rm"]);
        let id = done_job(&h, Some(vec!["f.txt"])).await;
        let Outcome::Done { notes, .. } = run(&h.state, "p1", &id).await else { panic!() };
        let st = h.state.memory.with("p1", move |c| Ok((store::get_note(c, old)?.unwrap().status, store::get_note(c, notes[1])?.unwrap().status))).await.unwrap();
        assert_eq!(st, (store::NoteStatus::Suspect, store::NoteStatus::Active), "new note's file was never on main");
    }

    #[tokio::test]
    async fn distill_marks_notes_from_tainted_job() {
        let (h, _fake) = harness(&[VALID]).await;
        let id = done_job(&h, Some(vec!["f.txt"])).await;
        h.state
            .jobs
            .update("p1", &id, |j| {
                j.tasks.push(crate::jobs::model::Task { id: "t".into(), key: "SF-1-1".into(), title: "t".into(), plan: String::new(), state: crate::jobs::model::TaskState::Done, depends_on: vec![], commit: None, note: None, summary: None, fix: false, tainted: true });
            })
            .await
            .unwrap();
        let Outcome::Done { notes, .. } = run(&h.state, "p1", &id).await else { panic!() };
        let flags = h.state.memory.with("p1", move |c| notes.iter().map(|n| Ok(store::get_note(c, *n)?.unwrap().source_tainted)).collect::<anyhow::Result<Vec<_>>>()).await.unwrap();
        assert!(!flags.is_empty() && flags.iter().all(|f| *f), "{flags:?}");
    }

    #[tokio::test]
    async fn source_tainted_from_taint_feedback_or_legacy_block() {
        use crate::jobs::model::{CheckRun, Stage};
        let mk = |report: &str, feedback: Vec<crate::guardrails::model::FeedbackNote>| CheckRun { id: "c".into(), stage: Stage::Chain, round: 0, passed: false, report: report.into(), failures: vec![], at: Utc::now(), node: Some("w".into()), node_name: None, untested: vec![], feedback };
        let note = crate::guardrails::model::FeedbackNote { id: "i".into(), author: "a".into(), author_id: None, trust: crate::integrations::pr::Trust::Trusted, text: "a: x".into(), body: String::new(), at: None, label: crate::guardrails::model::ScreenLabel::Ok, reason: None };
        type Mutate<'a> = Box<dyn Fn(&mut Job) + 'a>;
        let cases: Vec<(&str, Mutate, bool)> = vec![
            ("clean", Box::new(|j| j.checks.push(mk("PR state: approved", vec![]))), false),
            ("feedback", Box::new(|j| j.checks.push(mk("PR state: x", vec![note.clone()]))), true),
            ("legacy", Box::new(|j| j.checks.push(mk("PR state: x\nExternal feedback:\n```\nm: y\n```", vec![]))), true),
            ("taint", Box::new(|j| j.taint = Some(crate::guardrails::model::Taint { since: Utc::now(), wait_node: String::new(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false })), true),
        ];
        for (name, f, want) in cases {
            let (h, _fake) = harness(&[VALID]).await;
            let id = done_job(&h, Some(vec!["f.txt"])).await;
            h.state.jobs.update("p1", &id, |j| f(j)).await.unwrap();
            let Outcome::Done { notes, .. } = run(&h.state, "p1", &id).await else { panic!("{name}") };
            let got = h.state.memory.with("p1", move |c| Ok(store::get_note(c, notes[0])?.unwrap().source_tainted)).await.unwrap();
            assert_eq!(got, want, "{name}");
        }
    }

    #[test]
    fn taint_propagates_from_replaced_and_input_notes() {
        let (_d, mut c) = store::tests::conn();
        let mut old = store::tests::note(NoteKind::Pitfall, "Old tainted pitfall.", &[], Some("old"), Origin::Auto);
        old.source_tainted = true;
        let oid = store::insert_note(&c, &old, Utc::now()).unwrap();
        let mut n = dn("pitfall", "new pitfall", &[]);
        n.replaces = store::label(oid);
        let ids = write(&mut c, &job("j1"), &draft(vec![dn("summary", "s", &[]), n]), true, Utc::now()).unwrap();
        let t: Vec<bool> = ids.iter().map(|i| store::get_note(&c, *i).unwrap().unwrap().source_tainted).collect();
        assert_eq!(t, vec![false, true], "only the replacing note inherits");
        let ids = write_tainted(&mut c, &job("j2"), &draft(vec![dn("summary", "s2", &[])]), true, true, Utc::now()).unwrap();
        assert!(store::get_note(&c, ids[0]).unwrap().unwrap().source_tainted);
    }

    #[test]
    fn tainted_note_does_not_supersede_clean_note() {
        let (_d, mut c) = store::tests::conn();
        let oid = store::insert_note(&c, &store::tests::note(NoteKind::Pitfall, "Clean pitfall.", &[], Some("old"), Origin::Auto), Utc::now()).unwrap();
        let mut n = dn("pitfall", "tainted pitfall", &[]);
        n.replaces = store::label(oid);
        let ids = write_tainted(&mut c, &job("j1"), &draft(vec![dn("summary", "s", &[]), n]), true, true, Utc::now()).unwrap();
        assert!(store::get_note(&c, ids[1]).unwrap().unwrap().source_tainted);
        let old = store::get_note(&c, oid).unwrap().unwrap();
        assert_eq!((old.status, old.superseded_by), (NoteStatus::Active, None));
    }

    #[test]
    fn replaceable_limited_to_live_auto_similar_notes() {
        let (_d, c) = store::tests::conn();
        let mk = |text: &str, origin| store::insert_note(&c, &store::tests::note(NoteKind::Pitfall, text, &[], Some("o"), origin), Utc::now()).unwrap();
        let (a, m, hidden) = (mk("auto one", Origin::Auto), mk("manual one", Origin::Manual), mk("not in package", Origin::Auto));
        let sc = |id| search::Scored { note: store::get_note(&c, id).unwrap().unwrap(), score: 2.0, lexical: 2.0, parts: vec![], warning: None, from_archive: false };
        let ids = replaceable_ids(&[sc(a), sc(m)]);
        assert!(ids.contains(&a) && !ids.contains(&m) && !ids.contains(&hidden));
    }

    #[tokio::test]
    async fn run_skips_job_moved_back_during_distill() {
        let (h, fake) = harness(&[VALID]).await;
        std::fs::write(fake.path().join("fake.sleep"), "1").unwrap();
        let id = done_job(&h, Some(vec!["f.txt"])).await;
        let (st, jid) = (h.state.clone(), id.clone());
        let run = tokio::spawn(async move { run(&st, "p1", &jid).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        h.state.jobs.update("p1", &id, |j| j.stage = Stage::Development).await.unwrap();
        let out = run.await.unwrap();
        assert!(matches!(out, Outcome::Skipped(store::ErrorKind::NotDone, _)), "{out:?}");
        let n = h.state.memory.with("p1", |c| Ok(store::list_notes(c, &[], &[], 10)?.len())).await.unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn run_fails_after_three_attempts() {
        let (h, fake) = harness(&[TWO_SUMMARIES]).await;
        let id = done_job(&h, Some(vec!["f.txt"])).await;
        let out = run(&h.state, "p1", &id).await;
        let Outcome::Failed { error, attempts, kind, .. } = out else { panic!("{out:?}") };
        assert_eq!((attempts, kind), (3, store::ErrorKind::Audit));
        assert!(error.contains("exactly one note of kind summary"), "{error}");
        assert_eq!(fake_calls(fake.path()).len(), 3);
        let n = h.state.memory.with("p1", |c| Ok(store::list_notes(c, &[], &[], 10)?.len())).await.unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn run_without_files_uses_unavailable() {
        let (h, fake) = harness(&[VALID]).await;
        let id = done_job(&h, None).await;
        let out = run(&h.state, "p1", &id).await;
        let Outcome::Done { notes, .. } = out else { panic!("{out:?}") };
        assert!(fake_calls(fake.path())[0][1].contains("file list unavailable"));
        let files = h.state.memory.with("p1", move |c| Ok(store::get_note(c, notes[1])?.unwrap().files)).await.unwrap();
        assert!(files.is_empty());
    }

    #[tokio::test]
    async fn run_skips_when_disabled_or_missing() {
        let (h, _fake) = harness(&[VALID]).await;
        assert!(matches!(run(&h.state, "p1", "nope").await, Outcome::Skipped(store::ErrorKind::JobGone, _)));
        assert!(matches!(run(&h.state, "px", "nope").await, Outcome::Skipped(store::ErrorKind::ProjectGone, _)));
    }
}

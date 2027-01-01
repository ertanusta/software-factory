//! Memory maintenance: retiring by track record, marking notes whose files were deleted as suspect,
//! turning a note found useful in two separate jobs into a rule suggestion, and writing rules the user
//! approved into the project's hidden `.claude/sf-rules.md` file / undoing that.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::store::{self, Note, NoteStatus, Origin};
use crate::model::Project;

/// An automatic note shown in this many separate jobs and never found useful is retired
pub const RETIRE_MIN_JOBS: u32 = 5;
/// A note found useful in this many separate jobs becomes a rule suggestion
pub const PROPOSE_MIN_JOBS: u32 = 2;
pub const RULES_FILE: &str = ".claude/sf-rules.md";
pub const MAX_RULES_CHARS: usize = 8000;

fn distinct_jobs(c: &Connection, id: i64, useful_only: bool) -> rusqlite::Result<u32> {
    let sql = if useful_only {
        "SELECT count(DISTINCT job_id) FROM note_uses WHERE note_id = ?1 AND verdict = 'useful'"
    } else {
        "SELECT count(DISTINCT job_id) FROM note_uses WHERE note_id = ?1"
    };
    c.query_row(sql, [id], |r| r.get(0))
}

/// After being shown: automatic active notes shown in 5 separate jobs and never found useful are
/// retired. Returns the retired ids; hand written notes are not touched.
pub fn after_uses(c: &Connection, ids: &[i64], now: DateTime<Utc>) -> anyhow::Result<Vec<i64>> {
    let mut out = vec![];
    for &id in ids {
        let Some(n) = store::get_note(c, id)? else { continue };
        if n.origin == Origin::Manual || n.status != NoteStatus::Active {
            continue;
        }
        if distinct_jobs(c, id, false)? >= RETIRE_MIN_JOBS && distinct_jobs(c, id, true)? == 0 {
            store::set_status(c, id, NoteStatus::Retired, None, now)?;
            out.push(id);
        }
    }
    Ok(out)
}

/// After a verdict: an open suggestion for a note found useful in two separate jobs and not suggested
/// before.
pub fn after_feedback(c: &Connection, id: i64, now: DateTime<Utc>) -> anyhow::Result<bool> {
    if distinct_jobs(c, id, true)? < PROPOSE_MIN_JOBS {
        return Ok(false);
    }
    let n = c.execute("INSERT OR IGNORE INTO rule_proposals (note_id, state, at) VALUES (?1, 'open', ?2)", params![id, store::ts(now)])?;
    Ok(n > 0)
}

/// Paths deleted (or moved) in the repo's history; nothing before `since` is scanned
fn deleted_paths(root: &Path, since: DateTime<Utc>) -> Option<HashSet<String>> {
    let since = format!("--since={}", since.to_rfc3339());
    let out = crate::git::git_out_blocking(root, &["-c", "core.quotePath=false", "log", "--no-renames", "--diff-filter=D", "--name-only", "--format=", &since]).ok()?;
    Some(out.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
}

/// For notes tied to files: if more than half of the files are missing from the working tree and deleted
/// in the repo history, the note is `suspect`; if the ratio drops back to half or below, `active`. A file
/// that never reached main (e.g. waiting on its PR) does not count as deleted; a file in a repo whose
/// root cannot be found is not counted.
/// Returns the number of new suspects.
pub fn mark_suspects(c: &Connection, project: &Project, now: DateTime<Utc>) -> anyhow::Result<u32> {
    let notes: Vec<Note> = store::query_notes(c, "WHERE status IN ('active','suspect') AND id IN (SELECT note_id FROM note_files)", &[])?;
    let Some(oldest) = notes.iter().map(|n| n.created_at).min() else { return Ok(0) };
    let since = oldest - chrono::Duration::days(1);
    let mut deleted: std::collections::HashMap<String, Option<HashSet<String>>> = Default::default();
    let mut marked = 0;
    for n in notes {
        let (mut total, mut missing) = (0u32, 0u32);
        for f in &n.files {
            let Some(repo) = project.git.repos.iter().find(|r| r.rel_path == f.repo) else { continue };
            let root = PathBuf::from(&repo.root);
            if !root.is_dir() {
                continue;
            }
            total += 1;
            if root.join(&f.path).exists() {
                continue;
            }
            let gone = deleted.entry(repo.rel_path.clone()).or_insert_with(|| deleted_paths(&root, since));
            if gone.as_ref().is_some_and(|g| g.contains(&f.path)) {
                missing += 1;
            }
        }
        if total == 0 {
            continue;
        }
        let suspect = missing * 2 > total;
        match (n.status, suspect) {
            (NoteStatus::Active, true) => {
                store::set_status(c, n.id, NoteStatus::Suspect, None, now)?;
                marked += 1;
            }
            (NoteStatus::Suspect, false) => {
                store::set_status(c, n.id, NoteStatus::Active, None, now)?;
            }
            _ => {}
        }
    }
    Ok(marked)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProposalAction {
    Accept,
    Keep,
    Dismiss,
}

fn proposal_state(c: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
    c.query_row("SELECT state FROM rule_proposals WHERE note_id = ?1", [id], |r| r.get(0)).optional()
}

/// `.claude` folder and rule file; refused if `.claude` is a symlink (nothing is written outside the
/// project)
fn rules_dir(project: &Project) -> anyhow::Result<PathBuf> {
    let dir = Path::new(&project.path).join(".claude");
    if let Ok(m) = std::fs::symlink_metadata(&dir)
        && !m.is_dir()
    {
        bail!("{}", tr!(".claude düzenli bir klasör değil", ".claude is not a regular directory"));
    }
    Ok(dir)
}

const RULES_NAME: &str = "sf-rules.md";

fn read_file(project: &Project) -> anyhow::Result<String> {
    let path = rules_dir(project)?.join(RULES_NAME);
    match std::fs::symlink_metadata(&path) {
        Err(_) => Ok(String::new()),
        Ok(m) if m.is_file() => Ok(std::fs::read_to_string(&path)?),
        Ok(_) => bail!("{}", tr!("{RULES_FILE} düzenli bir dosya değil", "{RULES_FILE} is not a regular file")),
    }
}

/// Whether the rule file is tracked in the repo that contains the project (no if there is no git)
fn is_tracked(project: &Project) -> bool {
    crate::git::git_out_blocking(Path::new(&project.path), &["ls-files", "--error-unmatch", "--", RULES_FILE]).is_ok()
}

fn rule_line(n: &Note) -> String {
    let text: String = n.text.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("- {text} ({})", n.label)
}

/// Open suggestions only. Accept: the line is added to the rule file, the note is retired, the
/// suggestion is `accepted`.
/// Leave: the suggestion is `kept_as_note` (not suggested again). Delete: the note is removed for good.
pub fn decide(c: &mut Connection, project: &Project, id: i64, action: ProposalAction, now: DateTime<Utc>) -> anyhow::Result<()> {
    let tx = c.transaction()?;
    if proposal_state(&tx, id)?.as_deref() != Some("open") {
        bail!("{}", tr!("M-{id} için açık bir kural önerisi yok", "There is no open rule proposal for M-{id}"));
    }
    match action {
        ProposalAction::Accept => {
            let n = store::get_note(&tx, id)?.context("note not found")?;
            // Hide first; if the file is tracked in git (the project committed it), SF does not write to it
            crate::workspace::ensure_excludes(project)?;
            if is_tracked(project) {
                bail!("{}", tr!(
                    "{RULES_FILE} git'te izleniyor; Software Factory izlenen dosyaya yazmaz",
                    "{RULES_FILE} is tracked by git; Software Factory does not write tracked files"
                ));
            }
            let mut text = read_file(project)?;
            let suffix = format!("({})", n.label);
            // On a retry (if the previous operation failed after writing) the line is not duplicated
            if !text.lines().any(|l| l.trim_end().ends_with(&suffix)) {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&rule_line(&n));
                text.push('\n');
                crate::memory_audit::write_atomic(&rules_dir(project)?, RULES_NAME, text.as_bytes())?;
            }
            store::set_status(&tx, id, NoteStatus::Retired, None, now)?;
            tx.execute("UPDATE rule_proposals SET state = 'accepted', at = ?2 WHERE note_id = ?1", params![id, store::ts(now)])?;
        }
        ProposalAction::Keep => {
            tx.execute("UPDATE rule_proposals SET state = 'kept_as_note', at = ?2 WHERE note_id = ?1", params![id, store::ts(now)])?;
        }
        ProposalAction::Dismiss => {
            store::delete_note(&tx, id)?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Open suggestions (oldest first)
pub fn open_proposals(c: &Connection) -> anyhow::Result<Vec<(Note, DateTime<Utc>)>> {
    proposals(c, "open", "ASC")
}

/// Accepted rules (newest first)
pub fn accepted_rules(c: &Connection) -> anyhow::Result<Vec<(Note, DateTime<Utc>)>> {
    proposals(c, "accepted", "DESC")
}

fn proposals(c: &Connection, state: &str, order: &str) -> anyhow::Result<Vec<(Note, DateTime<Utc>)>> {
    let mut st = c.prepare(&format!("SELECT note_id, at FROM rule_proposals WHERE state = ?1 ORDER BY at {order}, note_id {order}"))?;
    let rows: Vec<(i64, String)> = st.query_map([state], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (id, at) in rows {
        if let Some(n) = store::get_note(c, id)? {
            out.push((n, store::parse_ts(&at)));
        }
    }
    Ok(out)
}

/// Undoes an accepted rule: lines ending with `(M-<id>)` are removed from the file (the file is deleted
/// if left empty), the note is `active`, the suggestion `kept_as_note`. `Ok(false)` if no line is found.
pub fn undo_rule(c: &mut Connection, project: &Project, id: i64, now: DateTime<Utc>) -> anyhow::Result<bool> {
    let tx = c.transaction()?;
    if proposal_state(&tx, id)?.as_deref() != Some("accepted") {
        bail!("{}", tr!("M-{id} kabul edilmiş bir kural değil", "M-{id} is not an accepted rule"));
    }
    let suffix = format!("({})", store::label(id));
    if is_tracked(project) {
        bail!("{}", tr!(
            "{RULES_FILE} git'te izleniyor; Software Factory izlenen dosyaya yazmaz",
            "{RULES_FILE} is tracked by git; Software Factory does not write tracked files"
        ));
    }
    let text = read_file(project)?;
    let kept: String = text.split_inclusive('\n').filter(|l| !l.trim_end().ends_with(&suffix)).collect();
    let removed = kept.len() != text.len();
    if removed {
        let dir = rules_dir(project)?;
        if kept.trim().is_empty() {
            std::fs::remove_file(dir.join(RULES_NAME))?;
        } else {
            crate::memory_audit::write_atomic(&dir, RULES_NAME, kept.as_bytes())?;
        }
    }
    store::set_status(&tx, id, NoteStatus::Active, None, now)?;
    tx.execute("UPDATE rule_proposals SET state = 'kept_as_note', at = ?2 WHERE note_id = ?1", params![id, store::ts(now)])?;
    tx.commit()?;
    Ok(removed)
}

/// Rules to add to agent sessions; `None` if the file is missing/empty, cut if long.
pub fn read_rules(project: &Project) -> Option<String> {
    let text = read_file(project).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    Some(match text.char_indices().nth(MAX_RULES_CHARS) {
        Some((i, _)) => format!("{}\n[truncated]", &text[..i]),
        None => text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::tests::{conn, note};
    use crate::memory::store::{insert_note, record_uses, set_verdict, NoteKind, Use, Verdict};

    fn show(c: &Connection, id: i64, job: &str, session: &str) {
        let u = Use { job_id: job, session, stage: "planning", query: "q", from_archive: false };
        record_uses(c, &[id], &u, Utc::now()).unwrap();
    }

    fn status(c: &Connection, id: i64) -> NoteStatus {
        store::get_note(c, id).unwrap().unwrap().status
    }

    fn add(c: &Connection, origin: Origin, files: &[&str]) -> i64 {
        insert_note(c, &note(NoteKind::Pitfall, "Totals must use minor units.", files, Some("j0"), origin), Utc::now()).unwrap()
    }

    #[test]
    fn retire_after_five_jobs_without_use() {
        let (_d, c) = conn();
        let id = add(&c, Origin::Auto, &[]);
        for j in 1..=4 {
            show(&c, id, &format!("j{j}"), &format!("s{j}"));
            assert!(after_uses(&c, &[id], Utc::now()).unwrap().is_empty());
        }
        assert_eq!(status(&c, id), NoteStatus::Active);
        show(&c, id, "j5", "s5");
        assert_eq!(after_uses(&c, &[id], Utc::now()).unwrap(), vec![id]);
        assert_eq!(status(&c, id), NoteStatus::Retired);

        let same = add(&c, Origin::Auto, &[]);
        for s in 0..6 {
            show(&c, same, "j1", &format!("s{s}"));
        }
        assert!(after_uses(&c, &[same], Utc::now()).unwrap().is_empty());

        let manual = add(&c, Origin::Manual, &[]);
        let useful = add(&c, Origin::Auto, &[]);
        for j in 1..=5 {
            show(&c, manual, &format!("j{j}"), &format!("m{j}"));
            show(&c, useful, &format!("j{j}"), &format!("u{j}"));
        }
        set_verdict(&c, useful, "u1", Verdict::Useful).unwrap();
        assert!(after_uses(&c, &[manual, useful], Utc::now()).unwrap().is_empty());
        assert_eq!((status(&c, manual), status(&c, useful)), (NoteStatus::Active, NoteStatus::Active));
    }

    #[test]
    fn proposal_after_two_useful_jobs() {
        let (_d, c) = conn();
        let id = add(&c, Origin::Auto, &[]);
        for s in ["a", "b"] {
            show(&c, id, "j1", s);
            set_verdict(&c, id, s, Verdict::Useful).unwrap();
            assert!(!after_feedback(&c, id, Utc::now()).unwrap());
        }
        show(&c, id, "j2", "c");
        set_verdict(&c, id, "c", Verdict::Useful).unwrap();
        assert!(after_feedback(&c, id, Utc::now()).unwrap());
        assert!(!after_feedback(&c, id, Utc::now()).unwrap());
        let n: i64 = c.query_row("SELECT count(*) FROM rule_proposals WHERE state = 'open'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        assert_eq!(open_proposals(&c).unwrap().len(), 1);
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    #[test]
    fn suspect_when_most_files_missing_and_back() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        for f in ["a.rs", "b.rs", "c.rs"] {
            std::fs::write(d.path().join(f), "x\n").unwrap();
        }
        git(d.path(), &["add", "-A"]);
        git(d.path(), &["commit", "-qm", "files"]);
        let (_cd, c) = conn();
        let two = add(&c, Origin::Auto, &["a.rs", "b.rs", "c.rs"]);
        let never = add(&c, Origin::Auto, &["new1.rs", "new2.rs"]);
        git(d.path(), &["rm", "-q", "a.rs", "b.rs"]);
        git(d.path(), &["commit", "-qm", "rm"]);
        assert_eq!(mark_suspects(&c, &p, Utc::now()).unwrap(), 1);
        assert_eq!(status(&c, two), NoteStatus::Suspect);
        assert_eq!(status(&c, never), NoteStatus::Active, "files never on the branch are not deleted");
        let one = add(&c, Origin::Auto, &["a.rs", "c.rs", "README.md"]);
        mark_suspects(&c, &p, Utc::now()).unwrap();
        assert_eq!(status(&c, one), NoteStatus::Active);
        std::fs::write(d.path().join("a.rs"), "x\n").unwrap();
        std::fs::write(d.path().join("b.rs"), "x\n").unwrap();
        assert_eq!(mark_suspects(&c, &p, Utc::now()).unwrap(), 0);
        assert_eq!(status(&c, two), NoteStatus::Active, "files came back");
    }

    fn proposed(c: &Connection, text: &str) -> i64 {
        let id = insert_note(c, &note(NoteKind::Decision, text, &[], Some("j0"), Origin::Auto), Utc::now()).unwrap();
        c.execute("INSERT INTO rule_proposals (note_id, state, at) VALUES (?1, 'open', ?2)", params![id, store::ts(Utc::now())]).unwrap();
        id
    }

    #[test]
    fn accept_writes_rules_file_and_excludes() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        let (_cd, mut c) = conn();
        let id = proposed(&c, "Always keep totals\nin minor units.");
        decide(&mut c, &p, id, ProposalAction::Accept, Utc::now()).unwrap();
        let file = std::fs::read_to_string(d.path().join(RULES_FILE)).unwrap();
        assert_eq!(file, format!("- Always keep totals in minor units. (M-{id})\n"));
        let exclude = std::fs::read_to_string(d.path().join(".git/info/exclude")).unwrap();
        assert!(exclude.contains(".claude/sf-rules.md"), "{exclude}");
        assert_eq!(git(d.path(), &["status", "--porcelain"]).trim(), "");
        assert_eq!(status(&c, id), NoteStatus::Retired);
        assert_eq!(proposal_state(&c, id).unwrap().as_deref(), Some("accepted"));
        assert!(decide(&mut c, &p, id, ProposalAction::Accept, Utc::now()).is_err());
        assert_eq!(read_rules(&p).unwrap(), file);
    }

    #[test]
    fn accept_refuses_tracked_file_and_does_not_duplicate() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        let (_cd, mut c) = conn();
        let id = proposed(&c, "Rule A.");
        // as if a previous attempt wrote the line and the DB operation failed
        std::fs::create_dir_all(d.path().join(".claude")).unwrap();
        std::fs::write(d.path().join(RULES_FILE), format!("- Rule A. (M-{id})\n")).unwrap();
        decide(&mut c, &p, id, ProposalAction::Accept, Utc::now()).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join(RULES_FILE)).unwrap(), format!("- Rule A. (M-{id})\n"));
        // If the project committed the file, SF does not write it
        git(d.path(), &["add", "-f", RULES_FILE]);
        git(d.path(), &["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-qm", "rules"]);
        let b = proposed(&c, "Rule B.");
        let e = decide(&mut c, &p, b, ProposalAction::Accept, Utc::now()).unwrap_err().to_string();
        assert!(e.contains("tracked"), "{e}");
        assert!(!std::fs::read_to_string(d.path().join(RULES_FILE)).unwrap().contains("Rule B."));
        assert_eq!(proposal_state(&c, b).unwrap().as_deref(), Some("open"));
    }

    #[test]
    fn dismiss_deletes_keep_stays() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        let (_cd, mut c) = conn();
        let a = proposed(&c, "A rule.");
        let b = proposed(&c, "B rule.");
        decide(&mut c, &p, a, ProposalAction::Dismiss, Utc::now()).unwrap();
        assert!(store::get_note(&c, a).unwrap().is_none());
        decide(&mut c, &p, b, ProposalAction::Keep, Utc::now()).unwrap();
        assert_eq!(status(&c, b), NoteStatus::Active);
        assert_eq!(proposal_state(&c, b).unwrap().as_deref(), Some("kept_as_note"));
        assert!(!after_feedback(&c, b, Utc::now()).unwrap());
        assert!(!d.path().join(RULES_FILE).exists());
        assert!(read_rules(&p).is_none());
    }

    #[test]
    fn undo_rule_removes_line_and_reactivates() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        let (_cd, mut c) = conn();
        let a = proposed(&c, "Rule A.");
        let b = proposed(&c, "Rule B.");
        decide(&mut c, &p, a, ProposalAction::Accept, Utc::now()).unwrap();
        decide(&mut c, &p, b, ProposalAction::Accept, Utc::now()).unwrap();
        assert_eq!(accepted_rules(&c).unwrap().len(), 2);
        assert!(undo_rule(&mut c, &p, a, Utc::now()).unwrap());
        let file = std::fs::read_to_string(d.path().join(RULES_FILE)).unwrap();
        assert_eq!(file, format!("- Rule B. (M-{b})\n"));
        assert_eq!(status(&c, a), NoteStatus::Active);
        assert_eq!(proposal_state(&c, a).unwrap().as_deref(), Some("kept_as_note"));
        let acc = accepted_rules(&c).unwrap();
        assert_eq!(acc.len(), 1);
        assert_eq!(acc[0].0.id, b);
        assert!(undo_rule(&mut c, &p, b, Utc::now()).unwrap());
        assert!(!d.path().join(RULES_FILE).exists());
        // line deleted by hand
        let e = proposed(&c, "Rule E.");
        decide(&mut c, &p, e, ProposalAction::Accept, Utc::now()).unwrap();
        std::fs::write(d.path().join(RULES_FILE), "- my own rule\n").unwrap();
        assert!(!undo_rule(&mut c, &p, e, Utc::now()).unwrap());
        assert_eq!(status(&c, e), NoteStatus::Active);
        assert_eq!(std::fs::read_to_string(d.path().join(RULES_FILE)).unwrap(), "- my own rule\n");
        let open = proposed(&c, "Open.");
        assert!(undo_rule(&mut c, &p, open, Utc::now()).is_err());
    }

    #[test]
    fn read_rules_truncates() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        std::fs::create_dir_all(d.path().join(".claude")).unwrap();
        std::fs::write(d.path().join(RULES_FILE), "x".repeat(MAX_RULES_CHARS + 10)).unwrap();
        let r = read_rules(&p).unwrap();
        assert!(r.ends_with("\n[truncated]") && r.len() == MAX_RULES_CHARS + 12);
        std::fs::write(d.path().join(RULES_FILE), "  \n").unwrap();
        assert!(read_rules(&p).is_none());
    }
}

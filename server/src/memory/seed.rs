//! Seeding memory from an existing project: runs, package queue, processed sources and proposals.
//! Proposals (`P-<id>`) live only in `seed_proposals` until approved; no search sees them.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use super::store::{self, ErrorKind, Finish, NewNote, NoteFile, NoteKind, NotePatch, NoteStatus, Origin, QueueState, WaitReason};

/// Allowed kinds for seed notes
pub const KINDS: [NoteKind; 4] = [NoteKind::Decision, NoteKind::Pitfall, NoteKind::Reuse, NoteKind::ReviewFinding];

/// A single source in a package
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Item {
    Doc { repo: String, path: String, blob: String },
    Pr { repo: String, number: u64 },
    Commit { repo: String, sha: String },
}

impl Item {
    pub fn source_ref(&self) -> String {
        match self {
            Self::Doc { repo, path, blob } => format!("doc:{repo}:{path}@{blob}"),
            Self::Pr { repo, number } => format!("pr:{repo}#{number}"),
            Self::Commit { repo, sha } => format!("commit:{repo}:{sha}"),
        }
    }
}

/// Version independent key of the source (same source even if the document changes)
pub fn source_key(source_ref: &str) -> &str {
    match source_ref.rsplit_once('@') {
        Some((k, _)) if source_ref.starts_with("doc:") => k,
        _ => source_ref,
    }
}

/// Short source name shown in the note list (`job_key`)
fn job_key(source_ref: &str) -> String {
    match source_ref.split_once(':') {
        Some(("pr", r)) => format!("PR#{}", r.rsplit('#').next().unwrap_or_default()),
        Some(("commit", _)) => "GIT".into(),
        _ => "DOC".into(),
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunView {
    pub id: i64,
    pub docs: bool,
    pub git: bool,
    pub limit: u32,
    /// `running` | `paused` | `done`
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub total: u32,
    pub done: u32,
    pub failed: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    pub id: i64,
    pub run_id: i64,
    #[serde(skip)]
    pub items: Vec<Item>,
    pub state: QueueState,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub error_kind: Option<ErrorKind>,
    pub wait_reason: Option<WaitReason>,
    pub cost_usd: Option<f64>,
}

const PKG_COLS: &str = "id, run_id, items, state, attempts, last_error, error_kind, wait_reason, cost_usd";

fn pkg_from_row(r: &Row) -> rusqlite::Result<Package> {
    Ok(Package {
        id: r.get(0)?,
        run_id: r.get(1)?,
        items: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
        state: QueueState::parse(&r.get::<_, String>(3)?).unwrap_or(QueueState::Failed),
        attempts: r.get(4)?,
        last_error: r.get(5)?,
        error_kind: r.get::<_, Option<String>>(6)?.and_then(|s| ErrorKind::parse(&s)),
        wait_reason: r.get::<_, Option<String>>(7)?.and_then(|s| WaitReason::parse(&s)),
        cost_usd: r.get(8)?,
    })
}

// ---------- run and queue ----------

/// New run; `None` if there is an unfinished run
pub fn create_run(c: &mut Connection, docs: bool, git: bool, limit: u32, packages: &[Vec<Item>], now: DateTime<Utc>) -> anyhow::Result<Option<i64>> {
    let tx = c.transaction()?;
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM seed_runs WHERE state <> 'done')", [], |r| r.get(0))? {
        return Ok(None);
    }
    tx.execute("INSERT INTO seed_runs (docs, git, max_items, created_at) VALUES (?1, ?2, ?3, ?4)", params![docs, git, limit, store::ts(now)])?;
    let id = tx.last_insert_rowid();
    for p in packages {
        tx.execute("INSERT INTO seed_packages (run_id, items) VALUES (?1, ?2)", params![id, serde_json::to_string(p)?])?;
    }
    tx.commit()?;
    Ok(Some(id))
}

pub fn last_run(c: &Connection) -> anyhow::Result<Option<RunView>> {
    Ok(c.query_row(
        "SELECT r.id, r.docs, r.git, r.max_items, r.state, r.created_at, r.finished_at,
           (SELECT count(*) FROM seed_packages p WHERE p.run_id = r.id),
           (SELECT count(*) FROM seed_packages p WHERE p.run_id = r.id AND p.state IN ('done','skipped')),
           (SELECT count(*) FROM seed_packages p WHERE p.run_id = r.id AND p.state = 'failed')
         FROM seed_runs r ORDER BY r.id DESC LIMIT 1",
        [],
        |r| {
            Ok(RunView {
                id: r.get(0)?,
                docs: r.get(1)?,
                git: r.get(2)?,
                limit: r.get(3)?,
                state: r.get(4)?,
                created_at: store::parse_ts(&r.get::<_, String>(5)?),
                finished_at: r.get::<_, Option<String>>(6)?.map(|s| store::parse_ts(&s)),
                total: r.get(7)?,
                done: r.get(8)?,
                failed: r.get(9)?,
            })
        },
    )
    .optional()?)
}

/// Pauses/resumes the unfinished run; `false` if there is no such run
pub fn set_paused(c: &Connection, paused: bool) -> anyhow::Result<bool> {
    Ok(c.execute("UPDATE seed_runs SET state = ?1 WHERE state <> 'done'", [if paused { "paused" } else { "running" }])? > 0)
}

pub fn package(c: &Connection, id: i64) -> anyhow::Result<Option<Package>> {
    Ok(c.query_row(&format!("SELECT {PKG_COLS} FROM seed_packages WHERE id = ?1"), [id], pkg_from_row).optional()?)
}

pub fn packages(c: &Connection, run_id: i64) -> anyhow::Result<Vec<Package>> {
    let mut st = c.prepare(&format!("SELECT {PKG_COLS} FROM seed_packages WHERE run_id = ?1 ORDER BY id"))?;
    Ok(st.query_map([run_id], pkg_from_row)?.collect::<rusqlite::Result<_>>()?)
}

/// Next package (insertion order: documents first); a paused run is skipped
pub fn next(c: &Connection) -> anyhow::Result<Option<Package>> {
    let sql = format!("SELECT {PKG_COLS} FROM seed_packages WHERE state = 'queued' AND run_id IN (SELECT id FROM seed_runs WHERE state = 'running') ORDER BY id LIMIT 1");
    Ok(c.query_row(&sql, [], pkg_from_row).optional()?)
}

pub fn start(c: &Connection, id: i64, now: DateTime<Utc>) -> anyhow::Result<Option<Package>> {
    let n = c.execute("UPDATE seed_packages SET state = 'running', started_at = ?2, finished_at = NULL, wait_reason = NULL WHERE id = ?1 AND state = 'queued'", params![id, store::ts(now)])?;
    if n == 0 { Ok(None) } else { package(c, id) }
}

pub fn finish(c: &Connection, id: i64, f: &Finish, now: DateTime<Utc>) -> anyhow::Result<()> {
    c.execute(
        "UPDATE seed_packages SET state = ?2, last_error = ?3, error_kind = ?4, attempts = ?5, finished_at = ?6,
           cost_usd = CASE WHEN ?7 IS NULL THEN cost_usd ELSE round(coalesce(cost_usd, 0) + ?7, 4) END WHERE id = ?1",
        params![id, f.state.as_str(), f.error, f.kind.map(|k| k.as_str()), f.attempts, store::ts(now), f.cost],
    )?;
    settle(c, now)
}

/// A run with no pending/running package finishes
fn settle(c: &Connection, now: DateTime<Utc>) -> anyhow::Result<()> {
    c.execute(
        "UPDATE seed_runs SET state = 'done', finished_at = ?1 WHERE state <> 'done'
           AND NOT EXISTS (SELECT 1 FROM seed_packages p WHERE p.run_id = seed_runs.id AND p.state IN ('queued','running'))",
        [store::ts(now)],
    )?;
    Ok(())
}

/// Requeues a failed/skipped package and reopens its run. `false` if another run is open or the
/// package is not eligible.
pub fn retry(c: &mut Connection, id: i64) -> anyhow::Result<bool> {
    let tx = c.transaction()?;
    let run: Option<i64> = tx.query_row("SELECT run_id FROM seed_packages WHERE id = ?1 AND state IN ('failed','skipped')", [id], |r| r.get(0)).optional()?;
    let Some(run) = run else { return Ok(false) };
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM seed_runs WHERE state <> 'done' AND id <> ?1)", [run], |r| r.get(0))? {
        return Ok(false);
    }
    tx.execute("UPDATE seed_packages SET state = 'queued', attempts = 0, last_error = NULL, error_kind = NULL, wait_reason = NULL, started_at = NULL, finished_at = NULL WHERE id = ?1", [id])?;
    tx.execute("UPDATE seed_runs SET state = 'running', finished_at = NULL WHERE id = ?1 AND state = 'done'", [run])?;
    tx.commit()?;
    Ok(true)
}

pub fn set_reason(c: &Connection, r: Option<WaitReason>) -> anyhow::Result<()> {
    c.execute("UPDATE seed_packages SET wait_reason = ?1 WHERE state = 'queued'", [r.map(|r| r.as_str())])?;
    Ok(())
}

pub fn reset_running(c: &Connection) -> anyhow::Result<()> {
    c.execute("UPDATE seed_packages SET state = 'queued', started_at = NULL WHERE state = 'running'", [])?;
    settle(c, Utc::now())
}

/// Sources not successfully processed before
pub fn unseen(c: &Connection, items: Vec<Item>) -> anyhow::Result<Vec<Item>> {
    let mut st = c.prepare("SELECT EXISTS(SELECT 1 FROM seed_seen WHERE ref = ?1)")?;
    let mut out = vec![];
    for i in items {
        if !st.query_row([i.source_ref()], |r| r.get::<_, bool>(0))? {
            out.push(i);
        }
    }
    Ok(out)
}

pub fn dismissed(c: &Connection) -> anyhow::Result<bool> {
    Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE key = 'seed_dismissed')", [], |r| r.get(0))?)
}

pub fn dismiss(c: &Connection) -> anyhow::Result<()> {
    c.execute("INSERT OR IGNORE INTO meta (key, value) VALUES ('seed_dismissed', 'yes')", [])?;
    Ok(())
}

// ---------- proposals ----------

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub id: i64,
    pub label: String,
    pub run_id: i64,
    pub kind: NoteKind,
    pub text: String,
    pub tags: Vec<String>,
    pub files: Vec<NoteFile>,
    pub source_ref: String,
    pub source_tainted: bool,
    /// Note it will replace once approved (`M-<id>`)
    pub replaces: Option<i64>,
    /// Edited by the user: later packages cannot put a new one in its place
    pub edited: bool,
    pub created_at: DateTime<Utc>,
}

impl Proposal {
    /// A note affected by external text cannot replace a clean proposal; one the user edited never changes
    pub fn replaceable_by(&self, tainted: bool) -> bool {
        !self.edited && (self.source_tainted || !tainted)
    }
}

/// Record the distiller wants to change
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replaces {
    /// Pending proposal of the same run: deleted
    Proposal(i64),
    /// Approved note from the same source: becomes `superseded` at approval
    Note(i64),
}

#[derive(Clone, Debug)]
pub struct NewProposal {
    pub kind: NoteKind,
    pub text: String,
    pub tags: Vec<String>,
    pub files: Vec<NoteFile>,
    pub source_ref: String,
    pub source_tainted: bool,
    pub replaces: Option<Replaces>,
}

/// (term, English, note)
pub type NewTerm = (String, String, String);

const PROP_COLS: &str = "id, run_id, kind, text, tags, files, source_ref, source_tainted, replaces, created_at, edited";

fn prop_from_row(r: &Row) -> rusqlite::Result<Proposal> {
    let id: i64 = r.get(0)?;
    Ok(Proposal {
        id,
        label: format!("P-{id}"),
        run_id: r.get(1)?,
        kind: NoteKind::parse(&r.get::<_, String>(2)?).unwrap_or(NoteKind::Pitfall),
        text: r.get(3)?,
        tags: store::split_tags(&r.get::<_, String>(4)?),
        files: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        source_ref: r.get(6)?,
        source_tainted: r.get(7)?,
        replaces: r.get(8)?,
        created_at: store::parse_ts(&r.get::<_, String>(9)?),
        edited: r.get(10)?,
    })
}

/// Writes the package result in one transaction: proposals, glossary and "processed" records. Nothing
/// is written if the package is no longer running.
pub fn add_proposals(c: &mut Connection, pkg: &Package, new: &[NewProposal], terms: &[NewTerm], now: DateTime<Utc>) -> anyhow::Result<Vec<i64>> {
    let tx = c.transaction()?;
    if package(&tx, pkg.id)?.is_none_or(|p| p.state != QueueState::Running) {
        anyhow::bail!("the package is no longer running");
    }
    let mut ids = vec![];
    for n in new {
        store::validate_note(n.kind, &n.text, &n.tags, &n.files).map_err(anyhow::Error::msg)?;
        let key = source_key(&n.source_ref);
        let note = match n.replaces {
            Some(Replaces::Proposal(old)) => {
                // The user may have edited/approved it during the Claude call: permission is checked again here
                match proposal(&tx, old)?.filter(|p| p.run_id == pkg.run_id && p.replaceable_by(n.source_tainted)) {
                    Some(p) => {
                        tx.execute("DELETE FROM seed_proposals WHERE id = ?1", [old])?;
                        // The note the deleted proposal was going to replace passes to the new one if the source is the same
                        p.replaces.filter(|_| source_key(&p.source_ref) == key)
                    }
                    None => None,
                }
            }
            Some(Replaces::Note(id)) => Some(id),
            None => None,
        };
        tx.execute(
            "INSERT INTO seed_proposals (run_id, kind, text, tags, files, source_ref, source_tainted, replaces, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![pkg.run_id, n.kind.as_str(), n.text.trim(), store::join_tags(&n.tags), serde_json::to_string(&n.files)?, n.source_ref, n.source_tainted, note, store::ts(now)],
        )?;
        ids.push(tx.last_insert_rowid());
    }
    for (t, e, n) in terms {
        store::upsert_auto_term(&tx, t, e, n)?;
    }
    for i in &pkg.items {
        tx.execute("INSERT OR IGNORE INTO seed_seen (ref) VALUES (?1)", [i.source_ref()])?;
    }
    // Finished in the same transaction as the result: a server shut down in between does not distill the
    // package again (`finish` adds the cost)
    tx.execute("UPDATE seed_packages SET state = 'done' WHERE id = ?1", [pkg.id])?;
    tx.commit()?;
    Ok(ids)
}

pub fn proposals(c: &Connection) -> anyhow::Result<Vec<Proposal>> {
    let mut st = c.prepare(&format!("SELECT {PROP_COLS} FROM seed_proposals ORDER BY id"))?;
    Ok(st.query_map([], prop_from_row)?.collect::<rusqlite::Result<_>>()?)
}

pub fn proposal(c: &Connection, id: i64) -> anyhow::Result<Option<Proposal>> {
    Ok(c.query_row(&format!("SELECT {PROP_COLS} FROM seed_proposals WHERE id = ?1"), [id], prop_from_row).optional()?)
}

pub fn pending(c: &Connection) -> anyhow::Result<u32> {
    Ok(c.query_row("SELECT count(*) FROM seed_proposals", [], |r| r.get(0))?)
}

/// Edit: stays a proposal. Invalid field gives `Err` (English text).
pub fn edit(c: &Connection, id: i64, p: &NotePatch) -> anyhow::Result<Option<Proposal>> {
    let Some(old) = proposal(c, id)? else { return Ok(None) };
    let kind = p.kind.unwrap_or(old.kind);
    let text = p.text.clone().unwrap_or(old.text);
    let tags = p.tags.clone().unwrap_or(old.tags);
    let files = p.files.clone().unwrap_or(old.files);
    if !KINDS.contains(&kind) {
        anyhow::bail!("{} is not allowed for a project note", kind.as_str());
    }
    store::validate_note(kind, &text, &tags, &files).map_err(anyhow::Error::msg)?;
    c.execute(
        "UPDATE seed_proposals SET kind = ?2, text = ?3, tags = ?4, files = ?5, edited = 1 WHERE id = ?1",
        params![id, kind.as_str(), text.trim(), store::join_tags(&tags), serde_json::to_string(&files)?],
    )?;
    proposal(c, id)
}

/// Approval: the proposal becomes an active `seed` note; a still active older seed note from the same
/// source gives up its place. Returns the new note id (`None` if there is no proposal).
pub fn approve(c: &mut Connection, id: i64, now: DateTime<Utc>) -> anyhow::Result<Option<i64>> {
    let tx = c.transaction()?;
    let Some(p) = proposal(&tx, id)? else { return Ok(None) };
    let new = NewNote { kind: p.kind, text: p.text, tags: p.tags, files: p.files, job_id: None, job_key: Some(job_key(&p.source_ref)), origin: Origin::Seed, source_tainted: p.source_tainted };
    let nid = store::insert_note(&tx, &new, now)?;
    tx.execute("UPDATE notes SET source_ref = ?2, seed_run_id = ?3 WHERE id = ?1", params![nid, p.source_ref, p.run_id])?;
    if let Some(old) = p.replaces.map(|o| store::get_note(&tx, o)).transpose()?.flatten()
        && old.origin == Origin::Seed
        && (old.source_tainted || !p.source_tainted)
        && matches!(old.status, NoteStatus::Active | NoteStatus::Suspect)
        && old.source_ref.as_deref().map(source_key) == Some(source_key(&p.source_ref))
    {
        store::set_status(&tx, old.id, NoteStatus::Superseded, Some(nid), now)?;
    }
    tx.execute("DELETE FROM seed_proposals WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(Some(nid))
}

pub fn discard(c: &Connection, id: i64) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM seed_proposals WHERE id = ?1", [id])? > 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::memory::{hygiene, search, testutil};

    fn db() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys = ON; CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        crate::db::migrate(&mut c, store::SCHEMA).unwrap();
        c
    }

    fn doc(path: &str, blob: &str) -> Item {
        Item::Doc { repo: ".".into(), path: path.into(), blob: blob.into() }
    }

    pub(crate) fn prop(text: &str, source: &Item) -> NewProposal {
        NewProposal { kind: NoteKind::Decision, text: text.into(), tags: vec!["refund".into()], files: vec![], source_ref: source.source_ref(), source_tainted: false, replaces: None }
    }

    fn done() -> Finish {
        Finish { state: QueueState::Done, error: None, kind: None, cost: Some(0.01), attempts: 1 }
    }

    fn started(c: &mut Connection, items: Vec<Item>) -> Package {
        create_run(c, true, false, 50, &[items], Utc::now()).unwrap().unwrap();
        let id = next(c).unwrap().unwrap().id;
        start(c, id, Utc::now()).unwrap().unwrap()
    }

    /// A later package of the same run takes its place
    fn rerun(c: &Connection, id: i64) {
        c.execute("UPDATE seed_packages SET state = 'running' WHERE id = ?1", [id]).unwrap();
    }

    #[test]
    fn clean_or_edited_proposals_survive_later_packages() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        let mut t = prop("Tainted", &p.items[0]);
        t.source_tainted = true;
        let ids = add_proposals(&mut c, &p, &[prop("Clean", &p.items[0]), prop("Edited", &p.items[0]), t], &[], Utc::now()).unwrap();
        edit(&c, ids[1], &NotePatch { text: Some("My words".into()), ..Default::default() }).unwrap();
        rerun(&c, p.id);
        let new = |old, tainted| {
            let mut n = prop("Later", &p.items[0]);
            n.replaces = Some(Replaces::Proposal(old));
            n.source_tainted = tainted;
            n
        };
        add_proposals(&mut c, &p, &[new(ids[0], true), new(ids[1], false), new(ids[2], true)], &[], Utc::now()).unwrap();
        let left: Vec<String> = proposals(&c).unwrap().into_iter().map(|p| p.text).collect();
        assert_eq!(left, ["Clean", "My words", "Later", "Later", "Later"]);
    }

    #[test]
    fn target_is_not_inherited_across_sources() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1"), doc("b.md", "1")]);
        let mut a = prop("A", &p.items[0]);
        a.replaces = Some(Replaces::Note(12));
        let first = add_proposals(&mut c, &p, &[a], &[], Utc::now()).unwrap()[0];
        rerun(&c, p.id);
        let mut b = prop("B", &p.items[1]);
        b.replaces = Some(Replaces::Proposal(first));
        let id = add_proposals(&mut c, &p, &[b], &[], Utc::now()).unwrap()[0];
        assert_eq!(proposal(&c, id).unwrap().unwrap().replaces, None);
    }

    #[test]
    fn crash_after_result_does_not_redistill() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        add_proposals(&mut c, &p, &[prop("Once", &p.items[0])], &[], Utc::now()).unwrap();
        // server shut down before `finish`
        store::reset_running(&c).unwrap();
        assert!(next(&c).unwrap().is_none());
        assert_eq!(last_run(&c).unwrap().unwrap().state, "done");
    }

    #[test]
    fn one_open_run() {
        let mut c = db();
        let p = vec![vec![doc("a.md", "1")]];
        assert!(create_run(&mut c, true, true, 50, &p, Utc::now()).unwrap().is_some());
        assert!(create_run(&mut c, true, true, 50, &p, Utc::now()).unwrap().is_none());
        assert!(set_paused(&c, true).unwrap());
        assert!(next(&c).unwrap().is_none(), "paused");
        assert!(create_run(&mut c, true, true, 50, &p, Utc::now()).unwrap().is_none());
    }

    #[test]
    fn docs_first_then_done() {
        let mut c = db();
        let pr = Item::Pr { repo: ".".into(), number: 7 };
        create_run(&mut c, true, true, 50, &[vec![doc("a.md", "1")], vec![pr.clone()]], Utc::now()).unwrap();
        let a = next(&c).unwrap().unwrap();
        assert_eq!(a.items, vec![doc("a.md", "1")]);
        start(&c, a.id, Utc::now()).unwrap().unwrap();
        finish(&c, a.id, &done(), Utc::now()).unwrap();
        assert_eq!(last_run(&c).unwrap().unwrap().state, "running");
        let b = next(&c).unwrap().unwrap();
        assert_eq!(b.items, vec![pr]);
        start(&c, b.id, Utc::now()).unwrap();
        finish(&c, b.id, &Finish { state: QueueState::Failed, error: Some("x".into()), kind: Some(ErrorKind::Source), cost: None, attempts: 0 }, Utc::now()).unwrap();
        let r = last_run(&c).unwrap().unwrap();
        assert_eq!((r.state.as_str(), r.total, r.done, r.failed), ("done", 2, 1, 1));
        assert!(retry(&mut c, b.id).unwrap());
        assert_eq!(last_run(&c).unwrap().unwrap().state, "running");
        assert!(!retry(&mut c, a.id).unwrap(), "finished package is not retried");
    }

    #[test]
    fn approve_moves_to_notes_as_seed() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        let ids = add_proposals(&mut c, &p, &[prop("Refunds keep the tax line", &p.items[0])], &[("iade".into(), "refund".into(), "".into())], Utc::now()).unwrap();
        assert_eq!(pending(&c).unwrap(), 1);
        let e = edit(&c, ids[0], &NotePatch { text: Some("Refunds must keep the tax line".into()), ..Default::default() }).unwrap().unwrap();
        assert_eq!(e.label, format!("P-{}", ids[0]));
        assert!(edit(&c, ids[0], &NotePatch { kind: Some(NoteKind::Summary), ..Default::default() }).is_err());
        let nid = approve(&mut c, ids[0], Utc::now()).unwrap().unwrap();
        let n = store::get_note(&c, nid).unwrap().unwrap();
        assert_eq!((n.origin, n.status, n.job_key.as_deref()), (Origin::Seed, NoteStatus::Active, Some("DOC")));
        assert_eq!(n.text, "Refunds must keep the tax line");
        assert_eq!(n.source_ref.as_deref(), Some("doc:.:a.md@1"));
        assert_eq!(pending(&c).unwrap(), 0);
        assert!(approve(&mut c, ids[0], Utc::now()).unwrap().is_none(), "second click");
        assert_eq!(store::list_terms(&c).unwrap().len(), 1);
        // a seed note edited later stays `seed`
        let n = store::update_note(&c, nid, &NotePatch { text: Some("Edited".into()), ..Default::default() }, Utc::now()).unwrap().unwrap();
        assert_eq!(n.origin, Origin::Seed);
    }

    #[test]
    fn approve_supersedes_same_source() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        let a = add_proposals(&mut c, &p, &[prop("Old decision", &p.items[0])], &[], Utc::now()).unwrap()[0];
        let old = approve(&mut c, a, Utc::now()).unwrap().unwrap();
        finish(&c, p.id, &done(), Utc::now()).unwrap();
        let p = started(&mut c, vec![doc("a.md", "2")]);
        let mut n = prop("New decision", &p.items[0]);
        n.replaces = Some(Replaces::Note(old));
        let first = add_proposals(&mut c, &p, &[n], &[], Utc::now()).unwrap()[0];
        rerun(&c, p.id);
        // if a proposal is renewed in the same run, the target is kept and the old proposal does not remain
        let mut n = prop("Newer decision", &p.items[0]);
        n.replaces = Some(Replaces::Proposal(first));
        let b = add_proposals(&mut c, &p, &[n], &[], Utc::now()).unwrap()[0];
        assert_eq!(proposals(&c).unwrap().len(), 1);
        assert_eq!(store::get_note(&c, old).unwrap().unwrap().status, NoteStatus::Active, "until approval");
        let new = approve(&mut c, b, Utc::now()).unwrap().unwrap();
        let o = store::get_note(&c, old).unwrap().unwrap();
        assert_eq!((o.status, o.superseded_by), (NoteStatus::Superseded, Some(new)));
    }

    #[test]
    fn approve_with_missing_target() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        let manual = store::insert_note(&c, &store::tests::note(NoteKind::Decision, "Mine", &[], None, Origin::Manual), Utc::now()).unwrap();
        let (mut x, mut y) = (prop("One", &p.items[0]), prop("Two", &p.items[0]));
        x.replaces = Some(Replaces::Note(999));
        y.replaces = Some(Replaces::Note(manual));
        for id in add_proposals(&mut c, &p, &[x, y], &[], Utc::now()).unwrap() {
            assert!(approve(&mut c, id, Utc::now()).unwrap().is_some());
        }
        assert_eq!(store::get_note(&c, manual).unwrap().unwrap().status, NoteStatus::Active, "user note is never replaced");
    }

    #[test]
    fn restart_requeues_once() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        store::reset_running(&c).unwrap();
        assert_eq!(next(&c).unwrap().unwrap().id, p.id);
        // the late result of the run from before the restart is not written
        assert!(add_proposals(&mut c, &p, &[prop("Late", &p.items[0])], &[], Utc::now()).is_err());
        assert_eq!(pending(&c).unwrap(), 0);
    }

    #[test]
    fn seen_only_after_success() {
        let mut c = db();
        let items = vec![doc("a.md", "1"), doc("b.md", "1")];
        let p = started(&mut c, vec![items[0].clone()]);
        assert_eq!(unseen(&c, items.clone()).unwrap().len(), 2);
        add_proposals(&mut c, &p, &[], &[], Utc::now()).unwrap();
        assert_eq!(unseen(&c, items).unwrap(), vec![doc("b.md", "1")]);
        assert_eq!(unseen(&c, vec![doc("a.md", "2")]).unwrap().len(), 1, "changed document");
    }

    #[test]
    fn pending_never_in_search() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        let id = add_proposals(&mut c, &p, &[prop("Refund webhook retries twice", &p.items[0])], &[], Utc::now()).unwrap()[0];
        let q = search::Query { text: "refund webhook retries".into(), ..Default::default() };
        assert!(search::shortlist(&c, &q, &[], Utc::now()).unwrap().is_empty());
        assert_eq!(store::metrics(&c, Utc::now()).unwrap().total, 0);
        approve(&mut c, id, Utc::now()).unwrap();
        assert_eq!(search::shortlist(&c, &q, &[], Utc::now()).unwrap().len(), 1);
    }

    #[test]
    fn seed_note_retires_like_auto() {
        let mut c = db();
        let p = started(&mut c, vec![doc("a.md", "1")]);
        let id = add_proposals(&mut c, &p, &[prop("Never useful", &p.items[0])], &[], Utc::now()).unwrap()[0];
        let nid = approve(&mut c, id, Utc::now()).unwrap().unwrap();
        for j in 0..hygiene::RETIRE_MIN_JOBS {
            let job = format!("j{j}");
            store::record_uses(&c, &[nid], &store::Use { job_id: &job, session: "s", stage: "analysis", query: "q", from_archive: false }, Utc::now()).unwrap();
        }
        assert_eq!(hygiene::after_uses(&c, &[nid], Utc::now()).unwrap(), vec![nid]);
    }

    #[tokio::test]
    async fn dismiss_is_remembered() {
        let d = tempfile::tempdir().unwrap();
        let m = testutil::mem(d.path());
        m.with("p1", |c| { assert!(!dismissed(c)?); dismiss(c)?; dismiss(c) }).await.unwrap();
        m.close("p1");
        assert!(m.with("p1", |c| dismissed(c)).await.unwrap());
    }
}

//! SQL layer of the memory database: schema, notes, note files, FTS sync, glossary.
//! Other memory modules run SQL only through this file.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

const V1: &str = r#"
CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, text TEXT NOT NULL, tags TEXT NOT NULL DEFAULT '',
  job_id TEXT, job_key TEXT, origin TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', superseded_by INTEGER,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, useful_count INTEGER NOT NULL DEFAULT 0,
  irrelevant_count INTEGER NOT NULL DEFAULT 0, shown_count INTEGER NOT NULL DEFAULT 0);
CREATE INDEX notes_job ON notes(job_id);
CREATE TABLE note_files (note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE, repo TEXT NOT NULL, path TEXT NOT NULL);
CREATE INDEX note_files_path ON note_files(repo, path);
CREATE VIRTUAL TABLE notes_fts USING fts5(text, tags, tokenize='trigram');
CREATE TABLE note_uses (id INTEGER PRIMARY KEY AUTOINCREMENT, note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
  job_id TEXT NOT NULL, session TEXT NOT NULL, stage TEXT NOT NULL, query TEXT NOT NULL, at TEXT NOT NULL, verdict TEXT,
  from_archive INTEGER NOT NULL DEFAULT 0);
CREATE INDEX note_uses_note ON note_uses(note_id);
CREATE TABLE distill_queue (job_id TEXT PRIMARY KEY, job_key TEXT NOT NULL, state TEXT NOT NULL, source TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0, last_error TEXT, wait_reason TEXT, job_done_at TEXT NOT NULL, queued_at TEXT NOT NULL,
  started_at TEXT, finished_at TEXT, cost_usd REAL);
CREATE TABLE glossary (id INTEGER PRIMARY KEY AUTOINCREMENT, term TEXT NOT NULL, english TEXT NOT NULL, note TEXT NOT NULL DEFAULT '', origin TEXT NOT NULL);
CREATE UNIQUE INDEX glossary_term ON glossary(lower(term));
CREATE TABLE rule_proposals (note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE, state TEXT NOT NULL, at TEXT NOT NULL);
"#;

/// v2: kind of the queue error (the UI translates it; `last_error` stays as raw detail)
const V2: &str = "ALTER TABLE distill_queue ADD COLUMN error_kind TEXT;";

/// v3: did the note's source job see external (untrusted) content; lowers the search score
const V3: &str = "ALTER TABLE notes ADD COLUMN source_tainted INTEGER NOT NULL DEFAULT 0;";

/// v4: seeding from an existing project. Proposals are in a separate table, not in `notes`: they cannot
/// enter search, scorecard, health or rule suggestions before approval.
const V4: &str = r#"
ALTER TABLE notes ADD COLUMN source_ref TEXT;
ALTER TABLE notes ADD COLUMN seed_run_id INTEGER;
CREATE TABLE seed_runs (id INTEGER PRIMARY KEY AUTOINCREMENT, docs INTEGER NOT NULL, git INTEGER NOT NULL, max_items INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'running', created_at TEXT NOT NULL, finished_at TEXT);
CREATE TABLE seed_packages (id INTEGER PRIMARY KEY AUTOINCREMENT, run_id INTEGER NOT NULL REFERENCES seed_runs(id) ON DELETE CASCADE,
  items TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'queued', attempts INTEGER NOT NULL DEFAULT 0, last_error TEXT, error_kind TEXT,
  wait_reason TEXT, started_at TEXT, finished_at TEXT, cost_usd REAL);
CREATE TABLE seed_seen (ref TEXT PRIMARY KEY);
CREATE TABLE seed_proposals (id INTEGER PRIMARY KEY AUTOINCREMENT, run_id INTEGER NOT NULL, kind TEXT NOT NULL, text TEXT NOT NULL,
  tags TEXT NOT NULL DEFAULT '', files TEXT NOT NULL DEFAULT '[]', source_ref TEXT NOT NULL, source_tainted INTEGER NOT NULL DEFAULT 0,
  replaces INTEGER, created_at TEXT NOT NULL, edited INTEGER NOT NULL DEFAULT 0);
"#;

/// v5: local semantic search vectors (`vectors`)
const V5: &str = r#"
CREATE TABLE note_vectors (note_id INTEGER PRIMARY KEY REFERENCES notes(id) ON DELETE CASCADE, model TEXT NOT NULL, vec BLOB NOT NULL);
"#;

/// v6: project wiki (`wiki`). `body` and `prev` are JSON.
const V6: &str = r#"
CREATE TABLE wiki_pages (id INTEGER PRIMARY KEY AUTOINCREMENT, slug TEXT NOT NULL UNIQUE, body TEXT NOT NULL, job_id TEXT NOT NULL,
  job_key TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, prev TEXT);
"#;

/// v7: jobs whose agents were shown a tainted note. Kept apart from `note_uses`, whose rows go away with the
/// note.
const V7: &str = r#"
CREATE TABLE tainted_jobs (job_id TEXT PRIMARY KEY);
INSERT INTO tainted_jobs SELECT DISTINCT u.job_id FROM note_uses u JOIN notes n ON n.id = u.note_id WHERE n.source_tainted = 1;
"#;

pub const SCHEMA: &[&str] = &[V1, V2, V3, V4, V5, V6, V7];

pub const MAX_TAGS: usize = 5;
pub const MAX_FILES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    Pitfall,
    Decision,
    Summary,
    Reuse,
    ReviewFinding,
    TestFinding,
}

impl NoteKind {
    pub const ALL: [NoteKind; 6] = [Self::Pitfall, Self::Decision, Self::Summary, Self::Reuse, Self::ReviewFinding, Self::TestFinding];

    /// Character limit of the note text
    pub fn limit(self) -> usize {
        match self {
            Self::Summary => 300,
            _ => 400,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pitfall => "pitfall",
            Self::Decision => "decision",
            Self::Summary => "summary",
            Self::Reuse => "reuse",
            Self::ReviewFinding => "review_finding",
            Self::TestFinding => "test_finding",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s.trim())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteStatus {
    Active,
    Retired,
    Superseded,
    Suspect,
}

impl NoteStatus {
    pub const ALL: [NoteStatus; 4] = [Self::Active, Self::Retired, Self::Superseded, Self::Suspect];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retired => "retired",
            Self::Superseded => "superseded",
            Self::Suspect => "suspect",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s.trim())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Auto,
    Manual,
    /// Note extracted from an existing project and approved by the user; maintained like `auto`
    Seed,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::Seed => "seed",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "auto" => Self::Auto,
            "seed" => Self::Seed,
            _ => Self::Manual,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteFile {
    pub repo: String,
    pub path: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: i64,
    pub label: String,
    pub kind: NoteKind,
    pub text: String,
    pub tags: Vec<String>,
    pub files: Vec<NoteFile>,
    pub job_id: Option<String>,
    pub job_key: Option<String>,
    pub origin: Origin,
    pub status: NoteStatus,
    pub superseded_by: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub useful_count: u32,
    pub irrelevant_count: u32,
    pub shown_count: u32,
    pub source_tainted: bool,
    /// Source of the seed note (`doc:.:docs/a.md@<blob>`, `pr:.#12`, `commit:.:<sha>`)
    pub source_ref: Option<String>,
}

#[derive(Clone, Debug)]
pub struct NewNote {
    pub kind: NoteKind,
    pub text: String,
    pub tags: Vec<String>,
    pub files: Vec<NoteFile>,
    pub job_id: Option<String>,
    pub job_key: Option<String>,
    pub origin: Origin,
    pub source_tainted: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotePatch {
    pub kind: Option<NoteKind>,
    pub text: Option<String>,
    pub tags: Option<Vec<String>>,
    pub files: Option<Vec<NoteFile>>,
}

pub fn label(id: i64) -> String {
    format!("M-{id}")
}

/// `"M-12"`, `"m-12"` ya da `"12"`
pub fn parse_label(s: &str) -> Option<i64> {
    let s = s.trim();
    let n = s.strip_prefix("M-").or_else(|| s.strip_prefix("m-")).unwrap_or(s);
    n.parse::<i64>().ok().filter(|n| *n > 0)
}

pub(crate) fn safe_rel(p: &str) -> bool {
    let p = p.trim();
    !p.is_empty()
        && !p.starts_with('/')
        && !p.starts_with('\\')
        && !p.contains(':')
        && !p.split(['/', '\\']).any(|seg| seg == "..")
}

fn norm_tag(t: &str) -> String {
    t.trim().to_lowercase()
}

/// Checks the note fields; the error text is in English (it also goes to the distiller as is).
pub fn validate_note(kind: NoteKind, text: &str, tags: &[String], files: &[NoteFile]) -> Result<(), String> {
    let n = text.trim().chars().count();
    if n == 0 {
        return Err("note text is empty".into());
    }
    if n > kind.limit() {
        return Err(format!("{} note is {n} characters; the limit is {}", kind.as_str(), kind.limit()));
    }
    if tags.len() > MAX_TAGS {
        return Err(format!("{} tags; at most {MAX_TAGS} are allowed", tags.len()));
    }
    for t in tags {
        let t = norm_tag(t);
        let len = t.chars().count();
        if !(1..=30).contains(&len) || !t.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(format!("invalid tag {t:?}: use 1-30 characters of a-z, 0-9 and -"));
        }
    }
    if files.len() > MAX_FILES {
        return Err(format!("{} files; at most {MAX_FILES} are allowed", files.len()));
    }
    for f in files {
        if !safe_rel(&f.path) || (f.repo != "." && !safe_rel(&f.repo)) {
            return Err(format!("invalid file path {:?}: use a path relative to the repository, without ..", f.path));
        }
    }
    Ok(())
}

pub(crate) fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339()
}

pub(crate) fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc)).unwrap_or_default()
}

pub(crate) fn join_tags(tags: &[String]) -> String {
    tags.iter().map(|t| norm_tag(t)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(",")
}

pub(crate) fn split_tags(s: &str) -> Vec<String> {
    s.split(',').filter(|t| !t.is_empty()).map(str::to_string).collect()
}

const NOTE_COLS: &str = "id, kind, text, tags, job_id, job_key, origin, status, superseded_by, created_at, updated_at, useful_count, irrelevant_count, shown_count, source_tainted, source_ref";

fn note_from_row(r: &Row) -> rusqlite::Result<Note> {
    let id: i64 = r.get(0)?;
    let kind: String = r.get(1)?;
    let status: String = r.get(7)?;
    let origin: String = r.get(6)?;
    Ok(Note {
        id,
        label: label(id),
        kind: NoteKind::parse(&kind).unwrap_or(NoteKind::Pitfall),
        text: r.get(2)?,
        tags: split_tags(&r.get::<_, String>(3)?),
        files: vec![],
        job_id: r.get(4)?,
        job_key: r.get(5)?,
        origin: Origin::parse(&origin),
        status: NoteStatus::parse(&status).unwrap_or(NoteStatus::Active),
        superseded_by: r.get(8)?,
        created_at: parse_ts(&r.get::<_, String>(9)?),
        updated_at: parse_ts(&r.get::<_, String>(10)?),
        useful_count: r.get(11)?,
        irrelevant_count: r.get(12)?,
        shown_count: r.get(13)?,
        source_tainted: r.get::<_, i64>(14)? != 0,
        source_ref: r.get(15)?,
    })
}

fn files_of(c: &Connection, id: i64) -> rusqlite::Result<Vec<NoteFile>> {
    let mut st = c.prepare_cached("SELECT repo, path FROM note_files WHERE note_id = ?1 ORDER BY rowid")?;
    st.query_map([id], |r| Ok(NoteFile { repo: r.get(0)?, path: r.get(1)? }))?.collect()
}

fn with_files(c: &Connection, mut notes: Vec<Note>) -> anyhow::Result<Vec<Note>> {
    for n in &mut notes {
        n.files = files_of(c, n.id)?;
    }
    Ok(notes)
}

/// Reads notes with an arbitrary `WHERE` (only this module and its siblings; values as parameters)
pub(crate) fn query_notes(c: &Connection, where_sql: &str, args: &[&dyn rusqlite::ToSql]) -> anyhow::Result<Vec<Note>> {
    let sql = format!("SELECT {NOTE_COLS} FROM notes {where_sql}");
    let mut st = c.prepare(&sql)?;
    let notes = st.query_map(args, note_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    with_files(c, notes)
}

fn write_files(c: &Connection, id: i64, files: &[NoteFile]) -> rusqlite::Result<()> {
    c.execute("DELETE FROM note_files WHERE note_id = ?1", [id])?;
    for f in files {
        let repo = if f.repo.trim().is_empty() { "." } else { f.repo.trim() };
        c.execute("INSERT INTO note_files (note_id, repo, path) VALUES (?1, ?2, ?3)", params![id, repo, f.path.trim()])?;
    }
    Ok(())
}

fn fts_files(files: &[NoteFile]) -> String {
    files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>().join(" ")
}

/// Syncs the FTS row with the note: text + (tags and file paths). The vector goes stale and is deleted
/// (`vectors::pending` gets it regenerated).
fn reindex(c: &Connection, id: i64) -> anyhow::Result<()> {
    c.execute("DELETE FROM note_vectors WHERE note_id = ?1", [id])?;
    c.execute("DELETE FROM notes_fts WHERE rowid = ?1", [id])?;
    if let Some((text, tags)) = c
        .query_row("SELECT text, tags FROM notes WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .optional()?
    {
        let files = files_of(c, id)?;
        let tags = format!("{} {}", tags.replace(',', " "), fts_files(&files));
        c.execute("INSERT INTO notes_fts (rowid, text, tags) VALUES (?1, ?2, ?3)", params![id, text, tags.trim()])?;
    }
    Ok(())
}

pub fn insert_note(c: &Connection, n: &NewNote, now: DateTime<Utc>) -> anyhow::Result<i64> {
    if let Err(e) = validate_note(n.kind, &n.text, &n.tags, &n.files) {
        anyhow::bail!(e);
    }
    c.execute(
        "INSERT INTO notes (kind, text, tags, job_id, job_key, origin, status, created_at, updated_at, source_tainted) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', ?7, ?7, ?8)",
        params![n.kind.as_str(), n.text.trim(), join_tags(&n.tags), n.job_id, n.job_key, n.origin.as_str(), ts(now), n.source_tainted as i64],
    )?;
    let id = c.last_insert_rowid();
    write_files(c, id, &n.files)?;
    reindex(c, id)?;
    Ok(id)
}

pub fn get_note(c: &Connection, id: i64) -> anyhow::Result<Option<Note>> {
    Ok(query_notes(c, "WHERE id = ?1", &[&id])?.pop())
}

/// Manual edit: the note is now the user's (`manual`), redistilling does not touch it. A seed note
/// stays `seed`.
pub fn update_note(c: &Connection, id: i64, p: &NotePatch, now: DateTime<Utc>) -> anyhow::Result<Option<Note>> {
    let Some(old) = get_note(c, id)? else { return Ok(None) };
    let kind = p.kind.unwrap_or(old.kind);
    let text = p.text.clone().unwrap_or(old.text);
    let tags = p.tags.clone().unwrap_or(old.tags);
    let files = p.files.clone().unwrap_or(old.files);
    if let Err(e) = validate_note(kind, &text, &tags, &files) {
        anyhow::bail!(e);
    }
    c.execute(
        "UPDATE notes SET kind = ?2, text = ?3, tags = ?4, origin = CASE origin WHEN 'seed' THEN 'seed' ELSE 'manual' END, updated_at = ?5 WHERE id = ?1",
        params![id, kind.as_str(), text.trim(), join_tags(&tags), ts(now)],
    )?;
    write_files(c, id, &files)?;
    reindex(c, id)?;
    get_note(c, id)
}

/// Permanent delete (only at the user's request): including files, uses, proposal and FTS row.
pub fn delete_note(c: &Connection, id: i64) -> anyhow::Result<bool> {
    c.execute("DELETE FROM notes_fts WHERE rowid = ?1", [id])?;
    c.execute("UPDATE notes SET superseded_by = NULL WHERE superseded_by = ?1", [id])?;
    Ok(c.execute("DELETE FROM notes WHERE id = ?1", [id])? > 0)
}

pub fn set_status(c: &Connection, id: i64, status: NoteStatus, superseded_by: Option<i64>, now: DateTime<Utc>) -> anyhow::Result<bool> {
    Ok(c.execute(
        "UPDATE notes SET status = ?2, superseded_by = ?3, updated_at = ?4 WHERE id = ?1",
        params![id, status.as_str(), superseded_by, ts(now)],
    )? > 0)
}

pub fn notes_of_job(c: &Connection, job_id: &str) -> anyhow::Result<Vec<Note>> {
    query_notes(c, "WHERE job_id = ?1 ORDER BY id", &[&job_id])
}

fn in_list(col: &str, values: &[&'static str]) -> String {
    if values.is_empty() {
        return String::new();
    }
    let v = values.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
    format!("{col} IN ({v})")
}

/// Lists notes newest to oldest; empty filter = all.
pub fn list_notes(c: &Connection, statuses: &[NoteStatus], kinds: &[NoteKind], limit: usize) -> anyhow::Result<Vec<Note>> {
    let st: Vec<&str> = statuses.iter().map(|s| s.as_str()).collect();
    let kd: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
    let conds: Vec<String> = [in_list("status", &st), in_list("kind", &kd)].into_iter().filter(|s| !s.is_empty()).collect();
    let w = if conds.is_empty() { String::new() } else { format!("WHERE {}", conds.join(" AND ")) };
    let limit = limit as i64;
    query_notes(c, &format!("{w} ORDER BY id DESC LIMIT ?1"), &[&limit])
}

// ---------- glossary ----------

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Term {
    pub id: i64,
    pub term: String,
    pub english: String,
    pub note: String,
    pub origin: Origin,
}

fn term_from_row(r: &Row) -> rusqlite::Result<Term> {
    Ok(Term { id: r.get(0)?, term: r.get(1)?, english: r.get(2)?, note: r.get(3)?, origin: Origin::parse(&r.get::<_, String>(4)?) })
}

pub fn list_terms(c: &Connection) -> anyhow::Result<Vec<Term>> {
    let mut st = c.prepare("SELECT id, term, english, note, origin FROM glossary ORDER BY lower(term)")?;
    Ok(st.query_map([], term_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_term(c: &Connection, id: i64) -> anyhow::Result<Option<Term>> {
    Ok(c.query_row("SELECT id, term, english, note, origin FROM glossary WHERE id = ?1", [id], term_from_row).optional()?)
}

/// Term comparison key: case insensitive; the Turkish İ/ı/I distinction is ignored
/// ("İADE", "Iade", "iade" are the same term)
pub(crate) fn term_key(term: &str) -> String {
    term.trim().replace('İ', "i").to_lowercase().replace('ı', "i")
}

fn term_id(c: &Connection, term: &str) -> anyhow::Result<Option<(i64, Origin)>> {
    // SQLite `lower` only converts ASCII; the comparison is done in Rust
    let key = term_key(term);
    Ok(list_terms(c)?.into_iter().find(|t| term_key(&t.term) == key).map(|t| (t.id, t.origin)))
}

/// `Ok(None)` if the same term (case insensitive) exists.
pub fn insert_term(c: &Connection, term: &str, english: &str, note: &str, origin: Origin) -> anyhow::Result<Option<i64>> {
    if term_id(c, term)?.is_some() {
        return Ok(None);
    }
    c.execute(
        "INSERT INTO glossary (term, english, note, origin) VALUES (?1, ?2, ?3, ?4)",
        params![term.trim(), english.trim(), note.trim(), origin.as_str()],
    )?;
    Ok(Some(c.last_insert_rowid()))
}

/// Manual edit (becomes `manual`). `Err` if the term collides with another record.
pub fn update_term(c: &Connection, id: i64, term: &str, english: &str, note: &str) -> anyhow::Result<Option<Term>> {
    if let Some((other, _)) = term_id(c, term)?
        && other != id
    {
        anyhow::bail!("term exists");
    }
    let n = c.execute(
        "UPDATE glossary SET term = ?2, english = ?3, note = ?4, origin = 'manual' WHERE id = ?1",
        params![id, term.trim(), english.trim(), note.trim()],
    )?;
    if n == 0 {
        return Ok(None);
    }
    get_term(c, id)
}

pub fn delete_term(c: &Connection, id: i64) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM glossary WHERE id = ?1", [id])? > 0)
}

/// The distiller's glossary suggestion: does not touch a manually entered term; updates if `auto`;
/// adds otherwise.
pub fn upsert_auto_term(c: &Connection, term: &str, english: &str, note: &str) -> anyhow::Result<bool> {
    match term_id(c, term)? {
        Some((_, Origin::Manual)) => Ok(false),
        Some((id, Origin::Auto | Origin::Seed)) => {
            c.execute("UPDATE glossary SET english = ?2, note = ?3 WHERE id = ?1", params![id, english.trim(), note.trim()])?;
            Ok(true)
        }
        None => Ok(insert_term(c, term, english, note, Origin::Auto)?.is_some()),
    }
}

// ---------- usage and scorecard ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Useful,
    Irrelevant,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Useful => "useful",
            Self::Irrelevant => "irrelevant",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "useful" => Some(Self::Useful),
            "irrelevant" => Some(Self::Irrelevant),
            _ => None,
        }
    }
}

/// Context of the notes returned by a search
pub struct Use<'a> {
    pub job_id: &'a str,
    pub session: &'a str,
    pub stage: &'a str,
    pub query: &'a str,
    pub from_archive: bool,
}

/// Records the returned notes; `shown_count` goes up if the note is shown for the first time in this
/// job (`shown_count` = number of distinct jobs it was shown in).
pub fn record_uses(c: &Connection, ids: &[i64], u: &Use, now: DateTime<Utc>) -> anyhow::Result<()> {
    for id in ids {
        c.execute("INSERT OR IGNORE INTO tainted_jobs SELECT ?1 FROM notes WHERE id = ?2 AND source_tainted = 1", params![u.job_id, id])?;
    }
    for id in ids {
        let seen: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM note_uses WHERE note_id = ?1 AND job_id = ?2)", params![id, u.job_id], |r| r.get(0))?;
        c.execute(
            "INSERT INTO note_uses (note_id, job_id, session, stage, query, at, from_archive) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, u.job_id, u.session, u.stage, u.query, ts(now), u.from_archive],
        )?;
        if !seen {
            c.execute("UPDATE notes SET shown_count = shown_count + 1 WHERE id = ?1", [id])?;
        }
    }
    Ok(())
}

/// Writes the verdict on the session's last use row for that note; counters are recounted from the
/// verdict rows. `false` for a note not shown in this session.
pub fn set_verdict(c: &Connection, note_id: i64, session: &str, verdict: Verdict) -> anyhow::Result<bool> {
    let n = c.execute(
        "UPDATE note_uses SET verdict = ?3 WHERE id = (SELECT max(id) FROM note_uses WHERE note_id = ?1 AND session = ?2)",
        params![note_id, session, verdict.as_str()],
    )?;
    if n == 0 {
        return Ok(false);
    }
    c.execute(
        "UPDATE notes SET useful_count = (SELECT count(*) FROM note_uses WHERE note_id = ?1 AND verdict = 'useful'),
           irrelevant_count = (SELECT count(*) FROM note_uses WHERE note_id = ?1 AND verdict = 'irrelevant') WHERE id = ?1",
        [note_id],
    )?;
    Ok(true)
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct StatusCounts {
    pub active: u32,
    pub retired: u32,
    pub superseded: u32,
    pub suspect: u32,
}

pub fn status_counts(c: &Connection) -> anyhow::Result<StatusCounts> {
    let mut out = StatusCounts::default();
    let mut st = c.prepare("SELECT status, count(*) FROM notes GROUP BY status")?;
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))? {
        let (s, n) = row?;
        match NoteStatus::parse(&s) {
            Some(NoteStatus::Active) => out.active = n,
            Some(NoteStatus::Retired) => out.retired = n,
            Some(NoteStatus::Superseded) => out.superseded = n,
            Some(NoteStatus::Suspect) => out.suspect = n,
            None => {}
        }
    }
    Ok(out)
}

/// Notes that are not live (withdrawn), newest first
pub fn withdrawn(c: &Connection, limit: usize) -> anyhow::Result<Vec<Note>> {
    let limit = limit as i64;
    query_notes(c, "WHERE status <> 'active' ORDER BY updated_at DESC, id DESC LIMIT ?1", &[&limit])
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    pub total: u32,
    pub shown30: u32,
    pub useful30: u32,
    pub irrelevant30: u32,
    /// useful / (useful + irrelevant); `None` if there is no verdict
    pub useful_rate: Option<f64>,
}

/// Show and verdict counts of the last 30 days
pub fn metrics(c: &Connection, now: DateTime<Utc>) -> anyhow::Result<Metrics> {
    let since = ts(now - chrono::Duration::days(30));
    let total: u32 = c.query_row("SELECT count(*) FROM notes", [], |r| r.get(0))?;
    let (shown30, useful30, irrelevant30): (u32, u32, u32) = c.query_row(
        "SELECT count(*), coalesce(sum(verdict = 'useful'), 0), coalesce(sum(verdict = 'irrelevant'), 0) FROM note_uses WHERE at >= ?1",
        [since],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let judged = useful30 + irrelevant30;
    let useful_rate = (judged > 0).then(|| useful30 as f64 / judged as f64);
    Ok(Metrics { total, shown30, useful30, irrelevant30, useful_rate })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteUse {
    pub note: Note,
    pub stage: String,
    pub query: String,
    pub at: DateTime<Utc>,
    pub verdict: Option<Verdict>,
    pub from_archive: bool,
}

/// Whether the job's agents were ever shown a tainted note (also one that was deleted since)
pub fn read_tainted(c: &Connection, job_id: &str) -> anyhow::Result<bool> {
    Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM tainted_jobs WHERE job_id = ?1)", [job_id], |r| r.get(0))?)
}

/// Notes shown in the job's agent sessions (oldest first); deleted notes drop out
pub fn uses_of_job(c: &Connection, job_id: &str) -> anyhow::Result<Vec<NoteUse>> {
    let mut st = c.prepare("SELECT note_id, stage, query, at, verdict, from_archive FROM note_uses WHERE job_id = ?1 ORDER BY id")?;
    let rows: Vec<(i64, String, String, String, Option<String>, bool)> =
        st.query_map([job_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for (id, stage, query, at, verdict, from_archive) in rows {
        if let Some(note) = get_note(c, id)? {
            out.push(NoteUse { note, stage, query, at: parse_ts(&at), verdict: verdict.as_deref().and_then(Verdict::parse), from_archive });
        }
    }
    Ok(out)
}

// ---------- queue ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueState {
    Queued,
    Running,
    Done,
    Failed,
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueSource {
    Done,
    Backfill,
}

/// Why the queue record is waiting (translated in the client)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaitReason {
    Agents,
    Window,
    Limit,
    Disabled,
}

/// Why the distill record failed/was skipped (translated in the client)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Memory database could not be read/written
    Storage,
    /// Claude call failed (process, timeout, no output)
    Agent,
    /// The draft failed the check three times
    Audit,
    /// Distill task crashed
    Crashed,
    ProjectGone,
    MemoryOff,
    JobGone,
    /// The job is no longer in the same `Done` state
    NotDone,
    /// The seed package's source (git/PR) could not be read
    Source,
}

macro_rules! str_enum {
    ($t:ty, $($v:ident => $s:literal),+) => {
        impl $t {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$v => $s),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some(Self::$v),)+ _ => None }
            }
        }
    };
}
str_enum!(QueueState, Queued => "queued", Running => "running", Done => "done", Failed => "failed", Skipped => "skipped");
str_enum!(QueueSource, Done => "done", Backfill => "backfill");
str_enum!(ErrorKind, Storage => "storage", Agent => "agent", Audit => "audit", Crashed => "crashed", ProjectGone => "project_gone", MemoryOff => "memory_off", JobGone => "job_gone", NotDone => "not_done", Source => "source");
str_enum!(WaitReason, Agents => "agents", Window => "window", Limit => "limit", Disabled => "disabled");

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub job_id: String,
    pub job_key: String,
    pub state: QueueState,
    pub source: QueueSource,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub error_kind: Option<ErrorKind>,
    pub wait_reason: Option<WaitReason>,
    pub job_done_at: DateTime<Utc>,
    pub queued_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub cost_usd: Option<f64>,
}

const QUEUE_COLS: &str = "job_id, job_key, state, source, attempts, last_error, wait_reason, job_done_at, queued_at, started_at, finished_at, cost_usd, error_kind";

fn queue_from_row(r: &Row) -> rusqlite::Result<QueueItem> {
    let opt_ts = |v: Option<String>| v.map(|s| parse_ts(&s));
    Ok(QueueItem {
        job_id: r.get(0)?,
        job_key: r.get(1)?,
        state: QueueState::parse(&r.get::<_, String>(2)?).unwrap_or(QueueState::Queued),
        source: QueueSource::parse(&r.get::<_, String>(3)?).unwrap_or(QueueSource::Done),
        attempts: r.get(4)?,
        last_error: r.get(5)?,
        wait_reason: r.get::<_, Option<String>>(6)?.and_then(|s| WaitReason::parse(&s)),
        job_done_at: parse_ts(&r.get::<_, String>(7)?),
        queued_at: parse_ts(&r.get::<_, String>(8)?),
        started_at: opt_ts(r.get(9)?),
        finished_at: opt_ts(r.get(10)?),
        cost_usd: r.get(11)?,
        error_kind: r.get::<_, Option<String>>(12)?.and_then(|s| ErrorKind::parse(&s)),
    })
}

pub fn queue_get(c: &Connection, job_id: &str) -> anyhow::Result<Option<QueueItem>> {
    Ok(c.query_row(&format!("SELECT {QUEUE_COLS} FROM distill_queue WHERE job_id = ?1"), [job_id], queue_from_row).optional()?)
}

/// Adds to the queue. If a record exists and `job_done_at` differs (the job became `Done` again): if it
/// is running only `job_done_at` is updated (it re-queues when finished), otherwise `queued` again.
/// A second call for the same `Done` is a no-op (`false`).
pub fn enqueue(c: &Connection, job_id: &str, job_key: &str, source: QueueSource, job_done_at: DateTime<Utc>, now: DateTime<Utc>) -> anyhow::Result<bool> {
    match queue_get(c, job_id)? {
        None => {
            c.execute(
                "INSERT INTO distill_queue (job_id, job_key, state, source, job_done_at, queued_at) VALUES (?1, ?2, 'queued', ?3, ?4, ?5)",
                params![job_id, job_key, source.as_str(), ts(job_done_at), ts(now)],
            )?;
            Ok(true)
        }
        Some(q) if q.job_done_at == job_done_at => Ok(false),
        Some(q) if q.state == QueueState::Running => {
            c.execute("UPDATE distill_queue SET job_done_at = ?2 WHERE job_id = ?1", params![job_id, ts(job_done_at)])?;
            Ok(true)
        }
        Some(_) => {
            c.execute(
                "UPDATE distill_queue SET state = 'queued', source = ?2, attempts = 0, last_error = NULL, error_kind = NULL, wait_reason = NULL, job_done_at = ?3, queued_at = ?4, started_at = NULL, finished_at = NULL, job_key = ?5 WHERE job_id = ?1",
                params![job_id, source.as_str(), ts(job_done_at), ts(now), job_key],
            )?;
            Ok(true)
        }
    }
}

/// Order: normal records by `queued_at` ascending, then backfill records by `job_done_at` descending
pub fn queue_list(c: &Connection) -> anyhow::Result<Vec<QueueItem>> {
    let mut st = c.prepare(&format!("SELECT {QUEUE_COLS} FROM distill_queue"))?;
    let mut v = st.query_map([], queue_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    v.sort_by(|a, b| match (a.source, b.source) {
        (QueueSource::Done, QueueSource::Done) => a.queued_at.cmp(&b.queued_at),
        (QueueSource::Backfill, QueueSource::Backfill) => b.job_done_at.cmp(&a.job_done_at),
        (QueueSource::Done, QueueSource::Backfill) => std::cmp::Ordering::Less,
        (QueueSource::Backfill, QueueSource::Done) => std::cmp::Ordering::Greater,
    });
    Ok(v)
}

/// Next `queued` record; backfill records only while the flag is on
pub fn queue_next(c: &Connection) -> anyhow::Result<Option<QueueItem>> {
    let backfill = backfill_get(c)?;
    Ok(queue_list(c)?.into_iter().find(|q| q.state == QueueState::Queued && (q.source == QueueSource::Done || backfill)))
}

pub fn queue_start(c: &Connection, job_id: &str, now: DateTime<Utc>) -> anyhow::Result<Option<QueueItem>> {
    c.execute(
        "UPDATE distill_queue SET state = 'running', started_at = ?2, finished_at = NULL, wait_reason = NULL WHERE job_id = ?1",
        params![job_id, ts(now)],
    )?;
    queue_get(c, job_id)
}

/// Result of the run
pub struct Finish {
    pub state: QueueState,
    pub error: Option<String>,
    pub kind: Option<ErrorKind>,
    pub cost: Option<f64>,
    pub attempts: u32,
}

/// Finishes the run. If the job became `Done` again while running (`job_done_at` differs from the one
/// at start), the record becomes `queued` again.
pub fn queue_finish(c: &Connection, job_id: &str, started_done_at: DateTime<Utc>, f: &Finish, now: DateTime<Utc>) -> anyhow::Result<()> {
    let Some(q) = queue_get(c, job_id)? else { return Ok(()) };
    if q.job_done_at != started_done_at {
        c.execute(
            "UPDATE distill_queue SET state = 'queued', attempts = 0, last_error = NULL, error_kind = NULL, started_at = NULL, finished_at = NULL, queued_at = ?2 WHERE job_id = ?1",
            params![job_id, ts(now)],
        )?;
        return Ok(());
    }
    // Hides floating point residue (0.30000000000000004): 4 decimals
    let cost = match (q.cost_usd, f.cost) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
    }
    .map(|c| (c * 10_000.0).round() / 10_000.0);
    c.execute(
        "UPDATE distill_queue SET state = ?2, last_error = ?3, cost_usd = ?4, attempts = ?5, finished_at = ?6, error_kind = ?7 WHERE job_id = ?1",
        params![job_id, f.state.as_str(), f.error, cost, f.attempts, ts(now), f.kind.map(|k| k.as_str())],
    )?;
    backfill_settle(c)
}

/// Writes the wait reason of all waiting records (`None` clears it)
pub fn queue_set_reason(c: &Connection, reason: Option<WaitReason>) -> anyhow::Result<()> {
    c.execute("UPDATE distill_queue SET wait_reason = ?1 WHERE state = 'queued'", [reason.map(|r| r.as_str())])?;
    Ok(())
}

/// Requeues a finished/failed/skipped record. Since it is requested by hand it becomes a normal record
/// (runs even while the backfill flag is off).
pub fn queue_retry(c: &Connection, job_id: &str, now: DateTime<Utc>) -> anyhow::Result<bool> {
    Ok(c.execute(
        "UPDATE distill_queue SET state = 'queued', source = 'done', attempts = 0, last_error = NULL, error_kind = NULL, wait_reason = NULL, queued_at = ?2, started_at = NULL, finished_at = NULL WHERE job_id = ?1 AND state IN ('failed','skipped','done')",
        params![job_id, ts(now)],
    )? > 0)
}

pub fn dequeue(c: &Connection, job_id: &str) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM distill_queue WHERE job_id = ?1", [job_id])? > 0)
}

pub fn backfill_get(c: &Connection) -> anyhow::Result<bool> {
    Ok(c.query_row("SELECT value FROM meta WHERE key = 'backfill'", [], |r| r.get::<_, String>(0)).optional()?.as_deref() == Some("on"))
}

pub fn backfill_set(c: &Connection, on: bool) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO meta (key, value) VALUES ('backfill', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [if on { "on" } else { "off" }],
    )?;
    Ok(())
}

/// Turns the backfill flag off if it is on but no pending/running backfill record is left
pub fn backfill_settle(c: &Connection) -> anyhow::Result<()> {
    if !backfill_get(c)? {
        return Ok(());
    }
    let left: i64 = c.query_row("SELECT COUNT(*) FROM distill_queue WHERE source = 'backfill' AND state IN ('queued','running')", [], |r| r.get(0))?;
    if left == 0 {
        backfill_set(c, false)?;
    }
    Ok(())
}

/// Half-done distills are requeued at server startup
pub fn reset_running(c: &Connection) -> anyhow::Result<()> {
    c.execute("UPDATE distill_queue SET state = 'queued', started_at = NULL WHERE state = 'running'", [])?;
    super::seed::reset_running(c)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db;

    pub fn conn() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let mut c = db::open(&dir.path().join("m.db")).unwrap();
        db::migrate(&mut c, SCHEMA).unwrap();
        (dir, c)
    }

    pub fn note(kind: NoteKind, text: &str, files: &[&str], job: Option<&str>, origin: Origin) -> NewNote {
        NewNote {
            kind,
            text: text.into(),
            tags: vec![],
            files: files.iter().map(|p| NoteFile { repo: ".".into(), path: (*p).into() }).collect(),
            job_id: job.map(str::to_string),
            job_key: job.map(|j| format!("SF-{j}")),
            origin,
            source_tainted: false,
        }
    }

    fn fts_ids(c: &Connection, q: &str) -> Vec<i64> {
        let mut st = c.prepare("SELECT rowid FROM notes_fts WHERE notes_fts MATCH ?1 ORDER BY rowid").unwrap();
        st.query_map([q], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    #[test]
    fn note_roundtrip_with_files_and_fts() {
        let (_d, c) = conn();
        let mut n = note(NoteKind::Pitfall, "Partial refund must keep the tax line", &["src/pay.rs"], Some("j1"), Origin::Auto);
        n.tags = vec!["Payments".into()];
        let id = insert_note(&c, &n, Utc::now()).unwrap();
        let got = get_note(&c, id).unwrap().unwrap();
        assert_eq!(got.label, "M-1");
        assert_eq!(got.kind, NoteKind::Pitfall);
        assert_eq!(got.text, "Partial refund must keep the tax line");
        assert_eq!(got.tags, vec!["payments"]);
        assert_eq!(got.files, vec![NoteFile { repo: ".".into(), path: "src/pay.rs".into() }]);
        assert_eq!(got.job_id.as_deref(), Some("j1"));
        assert_eq!(got.origin, Origin::Auto);
        assert_eq!(got.status, NoteStatus::Active);
        assert_eq!(fts_ids(&c, "\"refund\""), vec![1]);
    }

    #[test]
    fn fts5_trigram_matches_turkish_and_paths() {
        let (_d, c) = conn();
        insert_note(&c, &note(NoteKind::Decision, "Sipariş iptalinde stok geri eklenir", &[], None, Origin::Manual), Utc::now()).unwrap();
        let mut n = note(NoteKind::Reuse, "Use the cancel helper", &[], None, Origin::Manual);
        n.files = vec![NoteFile { repo: ".".into(), path: "src/orders/cancel.rs".into() }];
        insert_note(&c, &n, Utc::now()).unwrap();
        assert_eq!(fts_ids(&c, "\"iptal\""), vec![1]);
        assert_eq!(fts_ids(&c, "\"cancel.rs\""), vec![2]);
    }

    #[test]
    fn update_makes_manual_and_reindexes() {
        let (_d, c) = conn();
        let id = insert_note(&c, &note(NoteKind::Pitfall, "old wording here", &[], Some("j"), Origin::Auto), Utc::now()).unwrap();
        let p = NotePatch { text: Some("brand new wording".into()), ..Default::default() };
        let n = update_note(&c, id, &p, Utc::now()).unwrap().unwrap();
        assert_eq!(n.origin, Origin::Manual);
        assert_eq!(n.text, "brand new wording");
        assert!(fts_ids(&c, "\"wording\"").contains(&id));
        assert!(fts_ids(&c, "\"old\"").is_empty());
        assert!(update_note(&c, 99, &p, Utc::now()).unwrap().is_none());
    }

    #[test]
    fn delete_cascades() {
        let (_d, c) = conn();
        let id = insert_note(&c, &note(NoteKind::Pitfall, "some refund trap", &["a.rs"], Some("j"), Origin::Auto), Utc::now()).unwrap();
        c.execute("INSERT INTO note_uses (note_id, job_id, session, stage, query, at) VALUES (?1,'j2','s','planning','q','t')", [id]).unwrap();
        c.execute("INSERT INTO rule_proposals (note_id, state, at) VALUES (?1,'open','t')", [id]).unwrap();
        assert!(delete_note(&c, id).unwrap());
        for t in ["note_files", "note_uses", "rule_proposals", "notes_fts", "notes"] {
            let n: i64 = c.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).unwrap();
            assert_eq!(n, 0, "{t}");
        }
        assert!(!delete_note(&c, id).unwrap());
    }

    #[test]
    fn validate_note_limits() {
        let e = validate_note(NoteKind::Summary, &"x".repeat(301), &[], &[]).unwrap_err();
        assert!(e.contains("limit is 300"), "{e}");
        assert!(validate_note(NoteKind::Pitfall, &"x".repeat(400), &[], &[]).is_ok());
        assert!(validate_note(NoteKind::Pitfall, &"ş".repeat(400), &[], &[]).is_ok(), "counts characters, not bytes");
        let six: Vec<String> = (0..6).map(|i| format!("t{i}")).collect();
        assert!(validate_note(NoteKind::Pitfall, "x", &six, &[]).is_err());
        assert!(validate_note(NoteKind::Pitfall, "x", &["bad tag".into()], &[]).is_err());
        assert!(validate_note(NoteKind::Pitfall, "   ", &[], &[]).is_err());
        let f = |p: &str| vec![NoteFile { repo: ".".into(), path: p.into() }];
        assert!(validate_note(NoteKind::Pitfall, "x", &[], &f("../x")).is_err());
        assert!(validate_note(NoteKind::Pitfall, "x", &[], &f("/etc/passwd")).is_err());
        assert!(validate_note(NoteKind::Pitfall, "x", &[], &f("src/a.rs")).is_ok());
    }

    #[test]
    fn parse_label_forms() {
        assert_eq!(parse_label("M-12"), Some(12));
        assert_eq!(parse_label("m-12"), Some(12));
        assert_eq!(parse_label(" 12 "), Some(12));
        assert_eq!(parse_label("M-x"), None);
        assert_eq!(parse_label("M-0"), None);
        assert_eq!(parse_label(""), None);
    }

    #[test]
    fn auto_term_does_not_override_manual() {
        let (_d, c) = conn();
        insert_term(&c, "sipariş", "order", "", Origin::Manual).unwrap();
        assert!(!upsert_auto_term(&c, "Sipariş", "purchase", "x").unwrap());
        let t = list_terms(&c).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].english, "order");
        assert!(upsert_auto_term(&c, "iade", "refund", "").unwrap());
        assert!(upsert_auto_term(&c, "IADE", "refunds", "").unwrap());
        let t = list_terms(&c).unwrap();
        assert_eq!(t.len(), 2);
        assert!(t.iter().any(|t| t.term == "iade" && t.english == "refunds"));
    }

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z").unwrap().with_timezone(&Utc)
    }

    #[test]
    fn enqueue_is_idempotent_per_done_at() {
        let (_d, c) = conn();
        assert!(enqueue(&c, "j1", "SF-1", QueueSource::Done, t0(), t0()).unwrap());
        assert!(!enqueue(&c, "j1", "SF-1", QueueSource::Done, t0(), t0()).unwrap());
        assert_eq!(queue_list(&c).unwrap().len(), 1);
    }

    #[test]
    fn queue_cost_is_rounded() {
        let (_d, c) = conn();
        let fin = |cost| Finish { state: QueueState::Done, error: None, kind: None, cost: Some(cost), attempts: 1 };
        enqueue(&c, "j1", "SF-1", QueueSource::Done, t0(), t0()).unwrap();
        queue_start(&c, "j1", t0()).unwrap();
        queue_finish(&c, "j1", t0(), &fin(0.1 + 0.2), t0()).unwrap();
        assert_eq!(queue_get(&c, "j1").unwrap().unwrap().cost_usd, Some(0.3));
        queue_retry(&c, "j1", t0()).unwrap();
        queue_start(&c, "j1", t0()).unwrap();
        queue_finish(&c, "j1", t0(), &fin(0.012_345_6), t0()).unwrap();
        assert_eq!(queue_get(&c, "j1").unwrap().unwrap().cost_usd, Some(0.3123), "summed, 4 decimals");
    }

    #[test]
    fn redone_job_is_requeued_once() {
        let (_d, c) = conn();
        enqueue(&c, "j1", "SF-1", QueueSource::Done, t0(), t0()).unwrap();
        queue_start(&c, "j1", t0()).unwrap();
        queue_finish(&c, "j1", t0(), &Finish { state: QueueState::Done, error: None, kind: None, cost: Some(0.1), attempts: 2 }, t0()).unwrap();
        let again = t0() + chrono::Duration::hours(1);
        assert!(enqueue(&c, "j1", "SF-1", QueueSource::Done, again, again).unwrap());
        let q = queue_get(&c, "j1").unwrap().unwrap();
        assert_eq!((q.state, q.attempts, q.job_done_at), (QueueState::Queued, 0, again));
        assert!(!enqueue(&c, "j1", "SF-1", QueueSource::Done, again, again).unwrap());
        assert_eq!(queue_list(&c).unwrap().len(), 1);
    }

    #[test]
    fn requeue_while_running_after_finish() {
        let (_d, c) = conn();
        enqueue(&c, "j1", "SF-1", QueueSource::Done, t0(), t0()).unwrap();
        let started = queue_start(&c, "j1", t0()).unwrap().unwrap();
        let again = t0() + chrono::Duration::hours(1);
        assert!(enqueue(&c, "j1", "SF-1", QueueSource::Done, again, again).unwrap());
        assert_eq!(queue_get(&c, "j1").unwrap().unwrap().state, QueueState::Running);
        queue_finish(&c, "j1", started.job_done_at, &Finish { state: QueueState::Done, error: None, kind: None, cost: None, attempts: 1 }, again).unwrap();
        assert_eq!(queue_get(&c, "j1").unwrap().unwrap().state, QueueState::Queued);
    }

    #[test]
    fn backfill_entries_wait_for_flag_and_order_newest_first() {
        let (_d, c) = conn();
        enqueue(&c, "old", "SF-1", QueueSource::Backfill, t0(), t0()).unwrap();
        enqueue(&c, "new", "SF-2", QueueSource::Backfill, t0() + chrono::Duration::days(1), t0()).unwrap();
        assert!(queue_next(&c).unwrap().is_none(), "flag off");
        backfill_set(&c, true).unwrap();
        assert_eq!(queue_next(&c).unwrap().unwrap().job_id, "new");
        enqueue(&c, "d", "SF-3", QueueSource::Done, t0(), t0() + chrono::Duration::days(2)).unwrap();
        assert_eq!(queue_next(&c).unwrap().unwrap().job_id, "d", "normal entries first");
        assert_eq!(queue_list(&c).unwrap().iter().map(|q| q.job_id.as_str()).collect::<Vec<_>>(), vec!["d", "new", "old"]);
        backfill_set(&c, false).unwrap();
        assert!(!backfill_get(&c).unwrap());
    }

    #[test]
    fn backfill_turns_itself_off_when_no_work_remains() {
        let (_d, c) = conn();
        let fin = |state| Finish { state, error: None, kind: None, cost: None, attempts: 1 };
        backfill_set(&c, true).unwrap();
        backfill_settle(&c).unwrap();
        assert!(!backfill_get(&c).unwrap(), "nothing to do: flag off at once");

        enqueue(&c, "a", "SF-1", QueueSource::Backfill, t0(), t0()).unwrap();
        enqueue(&c, "b", "SF-2", QueueSource::Backfill, t0(), t0()).unwrap();
        backfill_set(&c, true).unwrap();
        backfill_settle(&c).unwrap();
        assert!(backfill_get(&c).unwrap(), "work left: stays on");
        let a = queue_start(&c, "a", t0()).unwrap().unwrap();
        queue_finish(&c, "a", a.job_done_at, &fin(QueueState::Done), t0()).unwrap();
        assert!(backfill_get(&c).unwrap(), "b still queued");
        let b = queue_start(&c, "b", t0()).unwrap().unwrap();
        queue_finish(&c, "b", b.job_done_at, &fin(QueueState::Failed), t0()).unwrap();
        assert!(!backfill_get(&c).unwrap(), "last entry finished: flag off");

        // Manual retry runs even while the flag is off
        assert!(queue_retry(&c, "b", t0()).unwrap());
        assert_eq!(queue_next(&c).unwrap().unwrap().job_id, "b");
    }

    #[tokio::test]
    async fn running_entry_resets_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let m = crate::memory::testutil::mem(dir.path());
        m.with("p1", |c| {
            enqueue(c, "j1", "SF-1", QueueSource::Done, t0(), t0())?;
            queue_start(c, "j1", t0())?;
            Ok(())
        })
        .await
        .unwrap();
        m.close("p1");
        let q = m.with("p1", |c| queue_get(c, "j1")).await.unwrap().unwrap();
        assert_eq!(q.state, QueueState::Queued);
    }

    #[test]
    fn migration_v3_adds_source_tainted() {
        let (_d, c) = conn();
        let mut n = note(NoteKind::Pitfall, "Tainted source.", &[], Some("j"), Origin::Auto);
        let clean = insert_note(&c, &n, Utc::now()).unwrap();
        n.source_tainted = true;
        let id = insert_note(&c, &n, Utc::now()).unwrap();
        assert!(get_note(&c, id).unwrap().unwrap().source_tainted);
        assert!(!get_note(&c, clean).unwrap().unwrap().source_tainted);
    }

    #[test]
    fn retry_and_reason() {
        let (_d, c) = conn();
        enqueue(&c, "j1", "SF-1", QueueSource::Done, t0(), t0()).unwrap();
        assert!(!queue_retry(&c, "j1", t0()).unwrap(), "queued entries are not retried");
        queue_set_reason(&c, Some(WaitReason::Agents)).unwrap();
        assert_eq!(queue_get(&c, "j1").unwrap().unwrap().wait_reason, Some(WaitReason::Agents));
        queue_start(&c, "j1", t0()).unwrap();
        queue_finish(&c, "j1", t0(), &Finish { state: QueueState::Failed, error: Some("x".into()), kind: Some(ErrorKind::Audit), cost: None, attempts: 3 }, t0()).unwrap();
        assert_eq!(queue_get(&c, "j1").unwrap().unwrap().error_kind, Some(ErrorKind::Audit));
        assert!(queue_retry(&c, "j1", t0()).unwrap());
        let q = queue_get(&c, "j1").unwrap().unwrap();
        assert_eq!((q.state, q.attempts, q.last_error, q.error_kind), (QueueState::Queued, 0, None, None));
        assert!(dequeue(&c, "j1").unwrap());
        assert!(queue_get(&c, "j1").unwrap().is_none());
    }
}

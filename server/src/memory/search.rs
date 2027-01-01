//! Memory search funnel: collect candidates (same file + FTS5 trigram keyword + glossary expansion +
//! semantic similarity, if available) → scoring (kind, age, irrelevance multipliers) → reranking (if
//! available) → narrowing (2 per job, at most 8) → (Haiku final screen, `final_pick`). The local models
//! are outside this module (`Memory::find`); only the query vector and ready scores are used here.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::Serialize;

use super::store::{self, Note, NoteFile, NoteKind, NoteStatus, Term};
use crate::model::Project;

/// Score constants (single place)
pub mod w {
    use super::NoteKind;

    pub const FILE_EXACT: f64 = 3.0;
    pub const FILE_DIR: f64 = 1.0;
    /// At most this many file matches count per note
    pub const FILE_CAP: usize = 2;
    pub const KEYWORD: f64 = 2.5;
    /// Semantic score of the note closest to the query; a note `SEMANTIC_SPAN` behind gets 0. e5
    /// similarities are packed in a narrow range and are high even for unrelated questions: only the gap
    /// to the top means anything.
    pub const SEMANTIC: f64 = 2.5;
    pub const SEMANTIC_SPAN: f64 = 0.06;
    pub const SEMANTIC_MAX: usize = 20;
    /// Max notes that go into reranking
    pub const RERANK_POOL: usize = 20;
    /// This many notes with an exact file match are not dropped in reranking
    pub const FILE_KEEP: usize = 2;
    /// Max notes added from the archive when the active candidates are only semantically close
    pub const ARCHIVE_JOIN: usize = 3;
    pub const OLD_DAYS: i64 = 365;
    pub const OLD: f64 = 0.7;
    pub const IRRELEVANT_MIN: u32 = 3;
    pub const IRRELEVANT_RATIO: f64 = 0.6;
    pub const IRRELEVANT: f64 = 0.6;
    /// Multiplier for notes whose source job saw external content
    pub const TAINTED: f64 = 0.8;
    pub const MIN_SCORE: f64 = 1.0;
    pub const MAX_CANDIDATES: usize = 40;
    pub const PER_JOB: usize = 2;
    pub const SHORTLIST: usize = 8;
    pub const MAX_RESULTS: usize = 3;
    pub const MAX_TERMS: usize = 12;

    pub fn kind(k: NoteKind) -> f64 {
        match k {
            NoteKind::Pitfall | NoteKind::Reuse => 1.25,
            NoteKind::ReviewFinding | NoteKind::TestFinding => 1.0,
            NoteKind::Decision => 0.8,
            NoteKind::Summary => 0.6,
        }
    }
}

pub const SUSPECT_WARNING: &str = "Suspect: linked files moved or were deleted; verify against the code first.";

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub text: String,
    pub files: Vec<NoteFile>,
    pub kinds: Vec<NoteKind>,
    pub exclude_job: Option<String>,
    pub statuses: Vec<NoteStatus>,
    /// Vector of the question (`None` without a local model: no semantic search)
    pub vector: Option<Vec<f32>>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScorePart {
    /// `"file" | "dir" | "keyword" | "semantic" | "kind" | "age" | "irrelevant" | "tainted"`
    pub source: &'static str,
    pub value: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scored {
    pub note: Note,
    pub score: f64,
    /// `score` without the semantic score: semantic closeness alone does not show a note is relevant
    #[serde(skip)]
    pub lexical: f64,
    pub parts: Vec<ScorePart>,
    pub warning: Option<String>,
    pub from_archive: bool,
}

/// Candidate source: returns a list of (note id, score item). Filters (status, kind, own job) are
/// applied inside the source.
pub trait CandidateSource {
    fn name(&self) -> &'static str;
    fn collect(&self, c: &Connection, q: &Query, terms: &[String]) -> anyhow::Result<Vec<(i64, ScorePart)>>;
}

/// The query's status/kind/own job filter (for `notes` aliased `n`). Values come from enums; the job
/// id is bound with `?{job_param}` (empty = no filter).
fn filter_sql(q: &Query, job_param: usize) -> String {
    let list = |v: Vec<&str>| v.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
    let mut conds = vec![format!("(?{job_param} = '' OR n.job_id IS NULL OR n.job_id <> ?{job_param})")];
    if !q.statuses.is_empty() {
        conds.push(format!("n.status IN ({})", list(q.statuses.iter().map(|s| s.as_str()).collect())));
    }
    if !q.kinds.is_empty() {
        conds.push(format!("n.kind IN ({})", list(q.kinds.iter().map(|k| k.as_str()).collect())));
    }
    conds.join(" AND ")
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn top(mut v: Vec<(i64, ScorePart)>) -> Vec<(i64, ScorePart)> {
    v.sort_by(|a, b| b.1.value.total_cmp(&a.1.value).then(b.0.cmp(&a.0)));
    v.truncate(w::MAX_CANDIDATES);
    v
}

/// Same file (exact match) or same folder
pub struct FileSource;

impl CandidateSource for FileSource {
    fn name(&self) -> &'static str {
        "file"
    }

    fn collect(&self, c: &Connection, q: &Query, _terms: &[String]) -> anyhow::Result<Vec<(i64, ScorePart)>> {
        let job = q.exclude_job.clone().unwrap_or_default();
        // note → best match per query file (FILE_EXACT or FILE_DIR)
        let mut per: HashMap<i64, Vec<f64>> = HashMap::new();
        let exact_sql = format!("SELECT DISTINCT f.note_id FROM note_files f JOIN notes n ON n.id = f.note_id WHERE f.repo = ?1 AND f.path = ?2 AND {}", filter_sql(q, 3));
        let dir_sql = format!(
            "SELECT DISTINCT f.note_id FROM note_files f JOIN notes n ON n.id = f.note_id WHERE f.repo = ?1 AND f.path LIKE ?2 ESCAPE '\\' AND {}",
            filter_sql(q, 3)
        );
        for qf in &q.files {
            let mut best: HashMap<i64, f64> = HashMap::new();
            let mut st = c.prepare(&dir_sql)?;
            if let Some((dir, _)) = qf.path.rsplit_once('/') {
                let pat = format!("{}/%", like_escape(dir));
                for id in st.query_map(params![qf.repo, pat, job], |r| r.get::<_, i64>(0))? {
                    best.insert(id?, w::FILE_DIR);
                }
            }
            let mut st = c.prepare(&exact_sql)?;
            for id in st.query_map(params![qf.repo, qf.path, job], |r| r.get::<_, i64>(0))? {
                best.insert(id?, w::FILE_EXACT);
            }
            for (id, v) in best {
                per.entry(id).or_default().push(v);
            }
        }
        let mut out = vec![];
        for (id, mut vals) in per {
            vals.sort_by(|a, b| b.total_cmp(a));
            vals.truncate(w::FILE_CAP);
            let exact: f64 = vals.iter().filter(|v| **v == w::FILE_EXACT).sum();
            let dir: f64 = vals.iter().filter(|v| **v == w::FILE_DIR).sum();
            if exact > 0.0 {
                out.push((id, ScorePart { source: "file", value: exact }));
            }
            if dir > 0.0 {
                out.push((id, ScorePart { source: "dir", value: dir }));
            }
        }
        Ok(top(out))
    }
}

/// FTS5 trigram keyword search; score `KEYWORD × matched_terms / terms`
pub struct KeywordSource;

fn fts_phrase(t: &str) -> String {
    format!("\"{}\"", t.replace('"', "\"\""))
}

impl CandidateSource for KeywordSource {
    fn name(&self) -> &'static str {
        "keyword"
    }

    fn collect(&self, c: &Connection, q: &Query, terms: &[String]) -> anyhow::Result<Vec<(i64, ScorePart)>> {
        if terms.is_empty() {
            return Ok(vec![]);
        }
        let job = q.exclude_job.clone().unwrap_or_default();
        let sql = format!("SELECT notes_fts.rowid FROM notes_fts JOIN notes n ON n.id = notes_fts.rowid WHERE notes_fts MATCH ?1 AND {}", filter_sql(q, 2));
        let mut st = c.prepare(&sql)?;
        let mut hits: HashMap<i64, usize> = HashMap::new();
        for t in terms {
            // "iade|refund": term expanded from the glossary; if any option matches, the term counts as matched
            let m = t.split('|').map(fts_phrase).collect::<Vec<_>>().join(" OR ");
            for id in st.query_map(params![m, job], |r| r.get::<_, i64>(0))? {
                *hits.entry(id?).or_default() += 1;
            }
        }
        let n = terms.len() as f64;
        Ok(top(hits.into_iter().map(|(id, k)| (id, ScorePart { source: "keyword", value: w::KEYWORD * k as f64 / n })).collect()))
    }
}

/// Semantic similarity with the local embedding model (if `Query::vector` is set)
pub struct SemanticSource;

impl CandidateSource for SemanticSource {
    fn name(&self) -> &'static str {
        "semantic"
    }

    fn collect(&self, c: &Connection, q: &Query, _terms: &[String]) -> anyhow::Result<Vec<(i64, ScorePart)>> {
        let Some(v) = &q.vector else { return Ok(vec![]) };
        let near = super::vectors::similar(c, v, &filter_sql(q, 1), q.exclude_job.as_deref().unwrap_or_default())?;
        let Some(top) = near.first().map(|x| x.1) else { return Ok(vec![]) };
        Ok(near
            .into_iter()
            .take(w::SEMANTIC_MAX)
            .map(|(id, s)| (id, w::SEMANTIC * (1.0 - (top - s) as f64 / w::SEMANTIC_SPAN)))
            .filter(|(_, value)| *value > 0.0)
            .map(|(id, value)| (id, ScorePart { source: "semantic", value }))
            .collect())
    }
}

const STOP: &[&str] = &["the", "and", "for", "with", "this", "that", "from", "into", "what", "when", "how", "are", "was", "bir", "ve", "ile", "için", "bu"];

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|ch: char| !(ch.is_alphabetic() || ch.is_numeric() || matches!(ch, '.' | '_' | '/' | '-')))
        .map(|t| t.trim_matches(|c: char| matches!(c, '.' | '-' | '/')))
        .filter(|t| t.chars().count() >= 3 && !STOP.contains(t))
        .map(str::to_string)
        .collect()
}

/// Search terms from the question: lowercase, at least 3 characters, no stop words, unique, at most 12.
/// A Turkish term found in the glossary is expanded with its English equivalent (`"iade|refund"`).
pub fn terms(text: &str, glossary: &[Term]) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut out: Vec<String> = vec![];
    for t in words(text) {
        if !out.contains(&t) {
            out.push(t);
        }
        if out.len() >= w::MAX_TERMS {
            break;
        }
    }
    for g in glossary {
        let key = g.term.trim().to_lowercase();
        if key.chars().count() < 3 || !lower.contains(&key) {
            continue;
        }
        let eng = words(&g.english);
        if eng.is_empty() {
            continue;
        }
        // The term in the question (or a word containing it) is joined with its English equivalents
        let alts = eng.join("|");
        let full = out.len() >= w::MAX_TERMS;
        match out.iter_mut().find(|t| t.contains(&key)) {
            Some(t) => *t = format!("{t}|{alts}"),
            None if !full => out.push(format!("{key}|{alts}")),
            None => {}
        }
    }
    out
}

/// Splits a path relative to the project (or worktree) root into `(repo, path inside repo)`: longest
/// matching `rel_path` prefix; `"."` if none matches.
pub fn split_path(project: &Project, path: &str) -> NoteFile {
    let p = path.trim().trim_start_matches("./").trim_start_matches('/');
    let mut best: Option<&str> = None;
    for r in &project.git.repos {
        let rp = r.rel_path.trim_matches('/');
        if rp.is_empty() || rp == "." {
            continue;
        }
        if p.starts_with(&format!("{rp}/")) && best.is_none_or(|b| rp.len() > b.len()) {
            best = Some(rp);
        }
    }
    match best {
        Some(rp) => NoteFile { repo: rp.to_string(), path: p[rp.len() + 1..].to_string() },
        None => NoteFile { repo: ".".into(), path: p.to_string() },
    }
}

/// Raw ranking: collects the sources, applies the multipliers, sorts by score descending (newer note
/// first on ties).
pub fn rank(c: &Connection, q: &Query, glossary: &[Term], now: DateTime<Utc>) -> anyhow::Result<Vec<Scored>> {
    let terms = terms(&q.text, glossary);
    let sources: [&dyn CandidateSource; 3] = [&FileSource, &KeywordSource, &SemanticSource];
    let mut parts: HashMap<i64, Vec<ScorePart>> = HashMap::new();
    let mut order: Vec<i64> = vec![];
    for s in sources {
        let found = s.collect(c, q, &terms)?;
        tracing::trace!(source = s.name(), candidates = found.len(), "memory search source");
        for (id, part) in found {
            if !parts.contains_key(&id) {
                order.push(id);
            }
            parts.entry(id).or_default().push(part);
        }
    }
    // Total candidate limit: notes with a file score first, then total score
    let file_score = |id: &i64| parts[id].iter().filter(|p| p.source == "file" || p.source == "dir").map(|p| p.value).sum::<f64>();
    let total = |id: &i64| parts[id].iter().map(|p| p.value).sum::<f64>();
    // Total score is only looked at when there are semantic candidates: order without a model is unchanged
    order.sort_by(|a, b| file_score(b).total_cmp(&file_score(a)).then(if q.vector.is_some() { total(b).total_cmp(&total(a)) } else { std::cmp::Ordering::Equal }));
    order.truncate(w::MAX_CANDIDATES);

    let mut out = vec![];
    for id in order {
        let Some(note) = store::get_note(c, id)? else { continue };
        let mut ps = parts.remove(&id).unwrap_or_default();
        let base: f64 = ps.iter().map(|p| p.value).sum();
        let lexical: f64 = ps.iter().filter(|p| p.source != "semantic").map(|p| p.value).sum();
        let mut mult = w::kind(note.kind);
        ps.push(ScorePart { source: "kind", value: w::kind(note.kind) });
        if (now - note.created_at).num_days() > w::OLD_DAYS {
            mult *= w::OLD;
            ps.push(ScorePart { source: "age", value: w::OLD });
        }
        let verdicts = note.useful_count + note.irrelevant_count;
        if verdicts >= w::IRRELEVANT_MIN && note.irrelevant_count as f64 / verdicts as f64 > w::IRRELEVANT_RATIO {
            mult *= w::IRRELEVANT;
            ps.push(ScorePart { source: "irrelevant", value: w::IRRELEVANT });
        }
        if note.source_tainted {
            mult *= w::TAINTED;
            ps.push(ScorePart { source: "tainted", value: w::TAINTED });
        }
        let warning = (note.status == NoteStatus::Suspect).then(|| SUSPECT_WARNING.to_string());
        out.push(Scored { score: base * mult, lexical: lexical * mult, parts: ps, warning, from_archive: false, note });
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(b.note.id.cmp(&a.note.id)));
    Ok(out)
}

/// At most `PER_JOB` from the same job, `SHORTLIST` in total. Notes in `keep` get their places first;
/// the result is always in the given order.
fn narrow(ranked: Vec<Scored>, keep: &[i64]) -> Vec<Scored> {
    let mut per: HashMap<&str, usize> = HashMap::new();
    let mut chosen: Vec<i64> = vec![];
    let kept = ranked.iter().filter(|s| keep.contains(&s.note.id));
    let rest = ranked.iter().filter(|s| !keep.contains(&s.note.id));
    for s in kept.chain(rest) {
        if chosen.len() >= w::SHORTLIST {
            break;
        }
        if let Some(j) = &s.note.job_id {
            let n = per.entry(j).or_default();
            if *n >= w::PER_JOB {
                continue;
            }
            *n += 1;
        }
        chosen.push(s.note.id);
    }
    ranked.into_iter().filter(|s| chosen.contains(&s.note.id)).collect()
}

/// Candidates before reranking
pub struct Pool {
    /// Live (`active` + `suspect`) notes in score order; the first `RERANK_POOL` are reranked
    pub live: Vec<Scored>,
    /// Archive (`retired` + `superseded`): filled only if no live note passes the threshold by file or
    /// keyword
    pub archive: Vec<Scored>,
}

pub fn pool(c: &Connection, q: &Query, glossary: &[Term], now: DateTime<Utc>) -> anyhow::Result<Pool> {
    let pass = |q: Query| -> anyhow::Result<Vec<Scored>> {
        Ok(rank(c, &q, glossary, now)?.into_iter().filter(|s| s.score >= w::MIN_SCORE).collect())
    };
    let live = pass(Query { statuses: vec![NoteStatus::Active, NoteStatus::Suspect], ..q.clone() })?;
    let mut archive = vec![];
    if !live.iter().any(|s| s.lexical >= w::MIN_SCORE) {
        // No semantic search in the archive: every question would bring the "closest" retired notes
        archive = pass(Query { statuses: vec![NoteStatus::Retired, NoteStatus::Superseded], vector: None, ..q.clone() })?;
        for s in &mut archive {
            s.from_archive = true;
        }
    }
    Ok(Pool { live, archive })
}

/// Shortlist. `scores`: reranking scores of the first notes in `live`; those without a score stay at
/// the end (`None`: score order is kept).
pub fn assemble(p: Pool, scores: Option<Vec<f32>>) -> Vec<Scored> {
    let Pool { mut live, archive } = p;
    let mut keep: Vec<i64> = vec![];
    if let Some(scores) = scores.filter(|s| s.len() <= live.len()) {
        keep = live.iter().filter(|s| s.parts.iter().any(|p| p.source == "file")).take(w::FILE_KEEP).map(|s| s.note.id).collect();
        let rest = live.split_off(scores.len());
        let mut v: Vec<(f32, Scored)> = scores.into_iter().zip(live).collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0));
        live = v.into_iter().map(|x| x.1).chain(rest).collect();
    }
    let mut live = narrow(live, &keep);
    let mut archive = narrow(archive, &[]);
    if !live.is_empty() {
        archive.truncate(w::ARCHIVE_JOIN);
        live.truncate(w::SHORTLIST - archive.len());
    }
    live.extend(archive);
    live
}

/// Shortlist without a model
#[cfg(test)]
pub fn shortlist(c: &Connection, q: &Query, glossary: &[Term], now: DateTime<Utc>) -> anyhow::Result<Vec<Scored>> {
    Ok(assemble(pool(c, q, glossary, now)?, None))
}

/// Prompt for the final screen (Haiku): at most 3 notes from the shortlist that would really change
/// the work, or none
pub fn select_prompt(question: &str, shortlist: &[Scored]) -> String {
    let mut s = String::from(
        "You decide which past project notes would really change how the current work is done. \
A note qualifies only if knowing it would change a decision, a step or a test in this work; a note that is merely on the same topic does not. \
Return at most 3 ids, or an empty list if none would change anything. Prefer none over weak matches.\n\n## Current work\n",
    );
    s.push_str(question.trim());
    s.push_str("\n\n## Candidate notes\n");
    for c in shortlist {
        let n = &c.note;
        let files = n.files.iter().map(|f| if f.repo == "." { f.path.clone() } else { format!("{}:{}", f.repo, f.path) }).collect::<Vec<_>>().join(", ");
        let files = if files.is_empty() { String::new() } else { format!(" ({files})") };
        s.push_str(&format!("{} [{}] {}{files}\n", n.label, n.kind.as_str(), n.text));
    }
    s
}

pub fn select_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["selected", "reason"],
        "properties": {
            "selected": { "type": "array", "items": { "type": "string" }, "description": "Ids of at most 3 notes (such as M-12) that would change the work; empty if none." },
            "reason": { "type": "string", "description": "One short sentence explaining the choice." }
        }
    })
}

/// Haiku final screen. Empty shortlist → no call. If Haiku says "none", the result is empty (no fallback
/// to the archive); on a call/parse error, the first 3 notes whose file or keyword score passes
/// `MIN_SCORE` (a note that is only semantically close is not given to the agent unscreened).
pub async fn final_pick(cfg: &super::MemoryConfig, cwd: &std::path::Path, question: &str, shortlist: Vec<Scored>) -> Vec<Scored> {
    if shortlist.is_empty() {
        return vec![];
    }
    let prompt = select_prompt(question, &shortlist);
    let schema = select_schema();
    let call = super::claude::Call { model: &cfg.select_model, prompt: &prompt, schema: &schema, timeout: cfg.select_timeout };
    let picked: Option<Vec<i64>> = match super::claude::structured(cfg, cwd, call).await {
        Ok(r) => r.value.get("selected").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).filter_map(store::parse_label).collect()),
        Err(e) => {
            tracing::warn!("final memory selection failed, using threshold order: {e:#}");
            None
        }
    };
    match picked {
        Some(ids) => {
            let mut out = vec![];
            for id in ids {
                if out.len() >= w::MAX_RESULTS {
                    break;
                }
                if let Some(s) = shortlist.iter().find(|s| s.note.id == id)
                    && !out.iter().any(|o: &Scored| o.note.id == id)
                {
                    out.push(s.clone());
                }
            }
            out
        }
        None => shortlist.into_iter().filter(|s| s.lexical >= w::MIN_SCORE).take(w::MAX_RESULTS).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::tests::{conn, note};
    use crate::memory::store::{insert_note, insert_term, set_status, Origin};

    fn q(text: &str, files: &[&str]) -> Query {
        Query { text: text.into(), files: files.iter().map(|p| NoteFile { repo: ".".into(), path: (*p).into() }).collect(), ..Default::default() }
    }

    fn order(v: &[Scored]) -> Vec<i64> {
        v.iter().map(|s| s.note.id).collect()
    }

    fn add(c: &Connection, kind: NoteKind, text: &str, files: &[&str], job: Option<&str>) -> i64 {
        insert_note(c, &note(kind, text, files, job, Origin::Auto), Utc::now()).unwrap()
    }

    #[test]
    fn file_exact_beats_dir_beats_keyword() {
        let (_d, c) = conn();
        let a = add(&c, NoteKind::Pitfall, "Totals use minor units", &["src/a.rs"], Some("j1"));
        let b = add(&c, NoteKind::Pitfall, "Keep the handler small", &["src/b.rs"], Some("j2"));
        let cc = add(&c, NoteKind::Pitfall, "Partial refund keeps tax", &[], Some("j3"));
        let r = rank(&c, &q("refund flow for the orders page", &["src/a.rs"]), &[], Utc::now()).unwrap();
        assert_eq!(order(&r), vec![a, b, cc]);
        assert_eq!(r[0].parts[0], ScorePart { source: "file", value: 3.0 });
        assert_eq!(r[1].parts[0], ScorePart { source: "dir", value: 1.0 });
        assert_eq!(r[2].parts[0].source, "keyword");
        assert!(r.iter().all(|s| s.parts.iter().any(|p| p.source == "kind")));
    }

    #[test]
    fn kind_and_age_weights() {
        let (_d, c) = conn();
        let s = add(&c, NoteKind::Summary, "refund export", &[], None);
        let p = add(&c, NoteKind::Pitfall, "refund export", &[], None);
        let r = rank(&c, &q("refund export", &[]), &[], Utc::now()).unwrap();
        assert_eq!(order(&r), vec![p, s]);
        let later = Utc::now() + chrono::Duration::days(400);
        let r = rank(&c, &q("refund export", &[]), &[], later).unwrap();
        assert!(r[0].parts.contains(&ScorePart { source: "age", value: 0.7 }));
        assert!((r[0].score - 2.5 * 1.25 * 0.7).abs() < 1e-9, "{}", r[0].score);
    }

    #[test]
    fn irrelevant_ratio_penalty() {
        let (_d, c) = conn();
        let id = add(&c, NoteKind::Pitfall, "refund export", &[], None);
        c.execute("UPDATE notes SET useful_count = 1, irrelevant_count = 3 WHERE id = ?1", [id]).unwrap();
        let r = rank(&c, &q("refund", &[]), &[], Utc::now()).unwrap();
        assert!(r[0].parts.contains(&ScorePart { source: "irrelevant", value: 0.6 }));
        c.execute("UPDATE notes SET useful_count = 0, irrelevant_count = 2 WHERE id = ?1", [id]).unwrap();
        let r = rank(&c, &q("refund", &[]), &[], Utc::now()).unwrap();
        assert!(!r[0].parts.iter().any(|p| p.source == "irrelevant"));
    }

    #[test]
    fn tainted_note_score_multiplier() {
        let (_d, c) = conn();
        let clean = add(&c, NoteKind::Pitfall, "refund export", &[], Some("a"));
        let dirty = add(&c, NoteKind::Pitfall, "refund export", &[], Some("b"));
        c.execute("UPDATE notes SET source_tainted = 1 WHERE id = ?1", [dirty]).unwrap();
        let r = rank(&c, &q("refund export", &[]), &[], Utc::now()).unwrap();
        let by = |id: i64| r.iter().find(|s| s.note.id == id).unwrap();
        assert!((by(dirty).score / by(clean).score - 0.8).abs() < 1e-9);
        assert!(by(dirty).parts.contains(&ScorePart { source: "tainted", value: 0.8 }));
        assert!(!by(clean).parts.iter().any(|p| p.source == "tainted"));
    }

    #[test]
    fn own_job_excluded() {
        let (_d, c) = conn();
        add(&c, NoteKind::Pitfall, "refund export", &["a.rs"], Some("mine"));
        let other = add(&c, NoteKind::Pitfall, "refund export", &["a.rs"], Some("other"));
        let mut qq = q("refund", &["a.rs"]);
        qq.exclude_job = Some("mine".into());
        assert_eq!(order(&rank(&c, &qq, &[], Utc::now()).unwrap()), vec![other]);
    }

    #[test]
    fn kinds_filter() {
        let (_d, c) = conn();
        add(&c, NoteKind::Pitfall, "refund export", &[], None);
        let d = add(&c, NoteKind::Decision, "refund export", &[], None);
        let mut qq = q("refund", &[]);
        qq.kinds = vec![NoteKind::Decision];
        assert_eq!(order(&rank(&c, &qq, &[], Utc::now()).unwrap()), vec![d]);
    }

    #[test]
    fn narrow_caps_per_job_and_total() {
        let (_d, c) = conn();
        for _ in 0..4 {
            add(&c, NoteKind::Pitfall, "refund export", &[], Some("same"));
        }
        assert_eq!(narrow(rank(&c, &q("refund", &[]), &[], Utc::now()).unwrap(), &[]).len(), 2);
        let (_d, c) = conn();
        for i in 0..12 {
            add(&c, NoteKind::Pitfall, "refund export", &[], Some(&format!("j{i}")));
        }
        assert_eq!(narrow(rank(&c, &q("refund", &[]), &[], Utc::now()).unwrap(), &[]).len(), 8);
    }

    #[test]
    fn glossary_expands_turkish_terms() {
        let (_d, c) = conn();
        let id = add(&c, NoteKind::Pitfall, "Partial refund keeps the tax line", &[], None);
        insert_term(&c, "iade", "refund", "", Origin::Manual).unwrap();
        let g = store::list_terms(&c).unwrap();
        let r = shortlist(&c, &q("iade akışı", &[]), &g, Utc::now()).unwrap();
        assert_eq!(order(&r), vec![id]);
        assert!(rank(&c, &q("iade akışı", &[]), &[], Utc::now()).unwrap().is_empty(), "no glossary, no match");
    }

    #[test]
    fn short_terms_ignored() {
        let (_d, c) = conn();
        add(&c, NoteKind::Pitfall, "ui ok", &[], None);
        assert!(terms("ui ok", &[]).is_empty());
        assert!(rank(&c, &q("ui ok", &[]), &[], Utc::now()).unwrap().is_empty());
    }

    #[test]
    fn archive_only_when_no_active_candidate() {
        let (_d, c) = conn();
        // active note below threshold (summary, 1/4 terms), retired note matches
        add(&c, NoteKind::Summary, "export only", &[], None);
        let old = add(&c, NoteKind::Pitfall, "csv export totals rounding", &[], None);
        set_status(&c, old, NoteStatus::Retired, None, Utc::now()).unwrap();
        let r = shortlist(&c, &q("csv export totals rounding", &[]), &[], Utc::now()).unwrap();
        assert_eq!(order(&r), vec![old]);
        assert!(r[0].from_archive);
        let live = add(&c, NoteKind::Pitfall, "csv export totals", &[], None);
        let r = shortlist(&c, &q("csv export totals rounding", &[]), &[], Utc::now()).unwrap();
        assert_eq!(order(&r), vec![live]);
        assert!(!r[0].from_archive);
    }

    #[test]
    fn suspect_has_warning() {
        let (_d, c) = conn();
        let id = add(&c, NoteKind::Pitfall, "refund export", &[], None);
        set_status(&c, id, NoteStatus::Suspect, None, Utc::now()).unwrap();
        let r = shortlist(&c, &q("refund export", &[]), &[], Utc::now()).unwrap();
        assert_eq!(r[0].warning.as_deref(), Some(SUSPECT_WARNING));
        assert!(!r[0].from_archive);
    }

    use crate::memory::vectors::{self, tests::unit};

    fn vector(c: &Connection, id: i64, v: Vec<f32>) {
        let text = store::get_note(c, id).unwrap().unwrap().text;
        assert_eq!(vectors::save(c, &[(id, text, v)]).unwrap(), 1);
    }

    fn sem(text: &str, v: Vec<f32>) -> Query {
        Query { text: text.into(), vector: Some(v), ..Default::default() }
    }

    #[test]
    fn semantic_finds_note_without_shared_words() {
        let (_d, c) = conn();
        let near = add(&c, NoteKind::Pitfall, "Partial refund keeps the tax line", &[], None);
        let close = add(&c, NoteKind::Pitfall, "Invoices are immutable", &[], None);
        let far = add(&c, NoteKind::Pitfall, "Dark mode palette", &[], None);
        for (id, a) in [(near, 0.86), (close, 0.84), (far, 0.79)] {
            vector(&c, id, unit(0, a));
        }
        let r = shortlist(&c, &sem("para geri verme", unit(0, 1.0)), &[], Utc::now()).unwrap();
        assert_eq!(order(&r), vec![near, close], "far is more than 0.06 behind the best");
        let p = &r[0].parts[0];
        assert_eq!(p.source, "semantic");
        assert!((p.value - w::SEMANTIC).abs() < 1e-6);
        assert_eq!(r[0].lexical, 0.0);
    }

    #[test]
    fn semantic_respects_filters() {
        let (_d, c) = conn();
        let mine = add(&c, NoteKind::Pitfall, "alpha note", &[], Some("mine"));
        let dec = add(&c, NoteKind::Decision, "beta note", &[], Some("x"));
        let pit = add(&c, NoteKind::Pitfall, "gamma note", &[], Some("y"));
        for id in [mine, dec, pit] {
            vector(&c, id, unit(0, 0.9));
        }
        let q = Query { exclude_job: Some("mine".into()), kinds: vec![NoteKind::Pitfall], ..sem("zzz", unit(0, 1.0)) };
        assert_eq!(order(&rank(&c, &q, &[], Utc::now()).unwrap()), vec![pit]);
    }

    /// The semantically closest note is not cut at the candidate limit when many notes match by keyword
    #[test]
    fn semantic_candidate_survives_many_keyword_hits() {
        let (_d, c) = conn();
        let best = add(&c, NoteKind::Pitfall, "Partial payback keeps the tax line", &[], None);
        vector(&c, best, unit(0, 0.9));
        for _ in 0..60 {
            add(&c, NoteKind::Pitfall, "export screen", &[], None);
        }
        let r = rank(&c, &sem("export money return rounding", unit(0, 1.0)), &[], Utc::now()).unwrap();
        assert_eq!(r[0].note.id, best);
    }

    #[test]
    fn no_vector_keeps_old_order() {
        let (_d, c) = conn();
        let a = add(&c, NoteKind::Pitfall, "refund export", &[], None);
        let b = add(&c, NoteKind::Summary, "refund export", &[], None);
        vector(&c, b, unit(0, 1.0));
        let r = shortlist(&c, &q("refund export", &[]), &[], Utc::now()).unwrap();
        assert_eq!(order(&r), vec![a, b]);
        assert!(r.iter().all(|s| s.lexical == s.score));
    }

    #[test]
    fn archive_joins_when_live_is_semantic_only() {
        let (_d, c) = conn();
        for i in 0..7 {
            let id = add(&c, NoteKind::Pitfall, "Dark mode palette", &[], Some(&format!("j{i}")));
            vector(&c, id, unit(0, 0.8));
        }
        let mut old = vec![];
        for i in 0..4 {
            let id = add(&c, NoteKind::Pitfall, "csv totals rounding", &[], Some(&format!("a{i}")));
            vector(&c, id, unit(0, 1.0));
            set_status(&c, id, NoteStatus::Retired, None, Utc::now()).unwrap();
            old.push(id);
        }
        let r = shortlist(&c, &sem("csv totals rounding", unit(0, 1.0)), &[], Utc::now()).unwrap();
        assert_eq!(r.iter().filter(|s| !s.from_archive).count(), 5);
        assert_eq!(r.iter().filter(|s| s.from_archive).count(), 3);
        // the archive is not searched if a live note matches by keyword
        add(&c, NoteKind::Pitfall, "csv totals rounding", &[], None);
        let r = shortlist(&c, &sem("csv totals rounding", unit(0, 1.0)), &[], Utc::now()).unwrap();
        assert!(r.iter().all(|s| !s.from_archive));
    }

    /// Without a model a file match reserves no place in the shortlist (previous behavior)
    #[test]
    fn no_models_shortlist_is_by_score_only() {
        let (_d, c) = conn();
        let file = add(&c, NoteKind::Summary, "Totals use minor units", &["src/a.rs"], None);
        for i in 0..8 {
            add(&c, NoteKind::Pitfall, "refund export", &[], Some(&format!("j{i}")));
        }
        let r = order(&shortlist(&c, &q("refund export", &["src/a.rs"]), &[], Utc::now()).unwrap());
        assert_eq!(r.len(), 8);
        assert!(!r.contains(&file));
    }

    /// If the first 20 candidates belong to two jobs, notes from other jobs fill the list
    #[test]
    fn job_cap_is_filled_from_beyond_the_rerank_pool() {
        let (_d, c) = conn();
        for i in 0..6 {
            add(&c, NoteKind::Pitfall, "refund export", &[], Some(&format!("j{i}")));
        }
        for i in 0..22 {
            add(&c, NoteKind::Pitfall, "refund export", &[], Some(if i % 2 == 0 { "a" } else { "b" }));
        }
        let p = || pool(&c, &q("refund export", &[]), &[], Utc::now()).unwrap();
        assert_eq!(assemble(p(), None).len(), 8);
        assert_eq!(assemble(p(), Some(vec![0.0; w::RERANK_POOL])).len(), 8);
    }

    #[test]
    fn rerank_decides_order() {
        let (_d, c) = conn();
        let ids: Vec<i64> = (0..12).map(|i| add(&c, NoteKind::Pitfall, "refund export", &[], Some(&format!("j{i}")))).collect();
        let p = pool(&c, &q("refund", &[]), &[], Utc::now()).unwrap();
        assert_eq!(p.live.len(), 12);
        // highest score to the oldest note
        let scores: Vec<f32> = p.live.iter().map(|s| -(s.note.id as f32)).collect();
        assert_eq!(order(&assemble(p, Some(scores))), ids[..8].to_vec());
    }

    #[test]
    fn exact_file_survives_rerank() {
        let (_d, c) = conn();
        let files: Vec<i64> = (0..3).map(|i| add(&c, NoteKind::Pitfall, "Totals use minor units", &["src/a.rs"], Some(&format!("f{i}")))).collect();
        for i in 0..12 {
            add(&c, NoteKind::Pitfall, "refund export", &[], Some(&format!("j{i}")));
        }
        let p = pool(&c, &q("refund", &["src/a.rs"]), &[], Utc::now()).unwrap();
        // reranking puts the file notes last
        let scores: Vec<f32> = p.live.iter().map(|s| if files.contains(&s.note.id) { -100.0 } else { 0.0 }).collect();
        let r = order(&assemble(p, Some(scores)));
        assert_eq!(r.len(), 8);
        assert_eq!(r[6..], [files[2], files[1]], "best two file matches stay, last");
    }

    #[tokio::test]
    async fn semantic_only_is_dropped_when_haiku_fails() {
        let d = tempfile::tempdir().unwrap();
        let bin = crate::memory::testutil::fake_claude(d.path(), &["EXIT1"]);
        let cfg = crate::memory::testutil::cfg(&bin);
        let list = vec![Scored { lexical: 0.4, ..scored(1, 3.0) }, Scored { lexical: 1.2, ..scored(2, 2.0) }];
        assert_eq!(pick_ids(&final_pick(&cfg, d.path(), "q", list).await), vec![2]);
    }

    fn scored(id: i64, score: f64) -> Scored {
        let (_d, c) = conn();
        for _ in 0..id {
            add(&c, NoteKind::Pitfall, "refund export", &[], None);
        }
        let note = store::get_note(&c, id).unwrap().unwrap();
        Scored { note, score, lexical: score, parts: vec![], warning: None, from_archive: false }
    }

    fn pick_ids(v: &[Scored]) -> Vec<i64> {
        v.iter().map(|s| s.note.id).collect()
    }

    #[tokio::test]
    async fn haiku_selection_intersects_shortlist() {
        let d = tempfile::tempdir().unwrap();
        let bin = crate::memory::testutil::fake_claude(d.path(), &[r#"{"selected":["M-3","M-99","M-1"],"reason":"x"}"#]);
        let cfg = crate::memory::testutil::cfg(&bin);
        let list = vec![scored(1, 3.0), scored(2, 2.0), scored(3, 1.5)];
        let got = final_pick(&cfg, d.path(), "q", list).await;
        assert_eq!(pick_ids(&got), vec![3, 1]);
        let args = &crate::memory::testutil::fake_calls(d.path())[0];
        assert!(args.contains(&"claude-haiku-test".to_string()));
        assert!(args.contains(&"--no-session-persistence".to_string()));
    }

    #[tokio::test]
    async fn haiku_none_returns_empty() {
        let d = tempfile::tempdir().unwrap();
        let bin = crate::memory::testutil::fake_claude(d.path(), &[r#"{"selected":[],"reason":"nothing applies"}"#]);
        let got = final_pick(&crate::memory::testutil::cfg(&bin), d.path(), "q", vec![scored(1, 3.0)]).await;
        assert!(got.is_empty());
    }

    #[tokio::test]
    async fn haiku_failure_falls_back_to_threshold() {
        let d = tempfile::tempdir().unwrap();
        let bin = crate::memory::testutil::fake_claude(d.path(), &["EXIT1"]);
        let cfg = crate::memory::testutil::cfg(&bin);
        let list = vec![scored(1, 3.0), scored(2, 2.0), scored(3, 1.5), scored(4, 1.2), scored(5, 0.5)];
        assert_eq!(pick_ids(&final_pick(&cfg, d.path(), "q", list).await), vec![1, 2, 3]);
        assert!(final_pick(&cfg, d.path(), "q", vec![scored(1, 0.5)]).await.is_empty(), "nothing above the threshold");
    }

    #[tokio::test]
    async fn empty_shortlist_skips_call() {
        let d = tempfile::tempdir().unwrap();
        let bin = crate::memory::testutil::fake_claude(d.path(), &["EXIT1"]);
        assert!(final_pick(&crate::memory::testutil::cfg(&bin), d.path(), "q", vec![]).await.is_empty());
        assert!(!d.path().join("fake.args").exists());
    }

    #[test]
    fn select_prompt_is_english() {
        let p = select_prompt("csv totals", &[scored(1, 2.0)]);
        assert!(p.contains("M-1 [pitfall] refund export"));
        assert!(p.contains("Prefer none over weak matches"));
    }

    #[test]
    fn split_path_multi_repo() {
        let d = tempfile::tempdir().unwrap();
        let mut p = crate::slots::testutil::git_project(d.path());
        let mut web = p.git.repos[0].clone();
        web.rel_path = "web".into();
        p.git.repos.push(web);
        assert_eq!(split_path(&p, "web/src/x.ts"), NoteFile { repo: "web".into(), path: "src/x.ts".into() });
        assert_eq!(split_path(&p, "./server/y.rs"), NoteFile { repo: ".".into(), path: "server/y.rs".into() });
        assert_eq!(split_path(&p, "webapp/z.ts"), NoteFile { repo: ".".into(), path: "webapp/z.ts".into() });
    }
}

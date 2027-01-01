//! LLM memory audit: a `claude -p` agent produces proposals for auto-memory,
//! applied if the user approves them one by one (backup first). Nothing is written without approval.
//!
//! Exception for writing to `~/.claude`: writes/deletes happen only in the project's auto-memory folder
//! and only in the `apply` of a single approved proposal.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::context_budget::{claude_home, estimate_tokens, frontmatter_value, read_small, regular_meta};
use crate::memory_lint::{self, Finding, MemoryFile, Rule, Severity};

const MAX_PROPOSALS: usize = 15;
const MAX_WRITE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProposalKind {
    Duplicate,
    Conflict,
    Derivable,
    TaskState,
    ToHook,
    Stale,
    Merge,
    Condense,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Op {
    /// Delete the memory file + remove the `](file)` line(s) in MEMORY.md
    Delete { file: String },
    /// Write the file with full content (new or overwrite). If `index_line` is given, replace this file's
    /// line in MEMORY.md, or append it if there is none.
    Write { file: String, content: String, index_line: Option<String> },
}

impl Op {
    fn file(&self) -> &str {
        match self {
            Op::Delete { file } | Op::Write { file, .. } => file,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProposalStatus {
    Pending,
    Applied,
    Rejected,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    /// Memory file name (`feedback-x.md`) or path relative to the project root (`CLAUDE.md`, `.claude/skills/x/SKILL.md`)
    pub file: String,
    /// Verbatim quote of the rule in that file (at most 300 characters)
    pub quote: String,
    /// Server's verification: is the quote there in the state after apply
    #[serde(default)]
    pub found: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub id: String,
    pub kind: ProposalKind,
    pub title: String,
    /// What: what the problem is (in the UI language)
    pub what: String,
    /// Outcome: what changes once approved (in the UI language)
    pub outcome: String,
    /// What it gains (in the UI language)
    pub benefit: String,
    pub files: Vec<String>,
    /// If empty, information only (to be done by hand)
    pub ops: Vec<Op>,
    pub saved_always: i64,
    pub saved_on_demand: i64,
    pub status: ProposalStatus,
    pub error: Option<String>,
    /// Where else the rules that would be lost live (absent in old records)
    #[serde(default)]
    pub covered_by: Vec<Coverage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuditState {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Audit {
    pub state: AuditState,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub cost_usd: Option<f64>,
    pub summary: Option<String>,
    pub proposals: Vec<Proposal>,
    /// File content hashes at audit time: file name -> hash (hex)
    pub snapshot: BTreeMap<String, String>,
}

// ---------- input collection ----------

#[derive(Debug, Default)]
pub struct AuditInput {
    pub memory_index: Option<String>,
    pub memory_files: Vec<(String, String)>,
    pub claude_md: Vec<(String, String)>,
    pub listing: Vec<(String, String)>,
    pub lint: Vec<Finding>,
}

fn read_regular(abs: &Path) -> Option<String> {
    let meta = regular_meta(abs)?;
    read_small(abs, &meta)
}

/// Names of the non-hidden `.md` files in the folder (sorted); symlinks are skipped
fn md_names(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (!name.starts_with('.') && name.ends_with(".md") && regular_meta(&e.path()).is_some()).then_some(name)
        })
        .collect();
    out.sort();
    out
}

fn push_listing(out: &mut Vec<(String, String)>, abs: &Path, fallback: &str, prefix: &str) {
    let Some(content) = read_regular(abs) else { return };
    let name = frontmatter_value(&content, "name").filter(|s| !s.is_empty()).unwrap_or(fallback);
    let desc = frontmatter_value(&content, "description").unwrap_or("");
    out.push((format!("{prefix}{name}"), desc.to_string()));
}

pub fn gather(root: &Path, memdir: &Path) -> AuditInput {
    let mut input = AuditInput { memory_index: read_regular(&memdir.join("MEMORY.md")), ..Default::default() };
    for name in md_names(memdir) {
        if name == "MEMORY.md" {
            continue;
        }
        if let Some(c) = read_regular(&memdir.join(&name)) {
            input.memory_files.push((name, c));
        }
    }
    for rel in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
        if let Some(c) = read_regular(&root.join(rel)) {
            input.claude_md.push((rel.to_string(), c));
        }
    }
    if let Some(c) = read_regular(&claude_home().join("CLAUDE.md")) {
        input.claude_md.push(("~/.claude/CLAUDE.md".to_string(), c));
    }
    // skill / command / agent: name -> description
    if let Ok(rd) = std::fs::read_dir(root.join(".claude/skills")) {
        let mut dirs: Vec<_> = rd.flatten().collect();
        dirs.sort_by_key(|e| e.file_name());
        for e in dirs {
            let n = e.file_name().to_string_lossy().into_owned();
            push_listing(&mut input.listing, &e.path().join("SKILL.md"), &n, "skill:");
        }
    }
    for (sub, prefix) in [("commands", "command:"), ("agents", "agent:")] {
        let dir = root.join(".claude").join(sub);
        for name in md_names(&dir) {
            let stem = name.trim_end_matches(".md").to_string();
            push_listing(&mut input.listing, &dir.join(&name), &stem, prefix);
        }
    }
    input.lint = memory_lint::lint_dir(memdir, root, Utc::now()).findings;
    input
}

fn hash_bytes(b: &[u8]) -> String {
    let mut h = DefaultHasher::new();
    b.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn file_hash(memdir: &Path, name: &str) -> Option<String> {
    std::fs::read(memdir.join(name)).ok().map(|b| hash_bytes(&b))
}

pub fn snapshot(memdir: &Path) -> BTreeMap<String, String> {
    md_names(memdir).into_iter().filter_map(|n| file_hash(memdir, &n).map(|h| (n, h))).collect()
}

// ---------- prompt and schema ----------

const KIND_DEFS: [(&str, &str); 8] = [
    ("duplicate", "repeats another memory file or CLAUDE.md"),
    ("conflict", "contradicts another rule or memory"),
    ("derivable", "can already be found in the code, git history, CLAUDE.md or skills"),
    ("task-state", "describes task status; it belongs in the task tracker"),
    ("to-hook", "is a deterministic rule that should be a hook, script or pipeline step"),
    ("stale", "is no longer true"),
    ("merge", "several files should be combined into one file"),
    ("condense", "is too long or scattered and should be shortened"),
];

pub fn build_prompt(input: &AuditInput, lang: &str) -> String {
    let mut p = String::new();
    p.push_str("You audit a project's Claude Code auto-memory to keep it small, correct and non-redundant.\n\n");
    p.push_str("A memory file should exist only if it holds information that cannot be found in the code, git history, CLAUDE.md, skills, or the task tracker, AND not knowing it would cause mistakes. One fact per file.\n\n");
    p.push_str("Proposal kinds:\n");
    for (k, d) in KIND_DEFS {
        p.push_str(&format!("- {k}: the memory {d}\n"));
    }
    p.push_str(&format!(
        "\nRULES:\n\
- Return at most {MAX_PROPOSALS} proposals, only ones with a clear benefit, highest benefit first.\n\
- `ops` may only target files inside the memory folder: a plain file name, no `/`, ending in `.md`. MEMORY.md cannot be targeted; the server updates the index itself.\n\
- Every `write` content must start with frontmatter containing `name`, `description` and `metadata.type` (one of user|feedback|project|reference).\n\
- A merge is one `write` plus a `delete` for each of the other files.\n\
- Proposals that need a CLAUDE.md, hook or code change must return `ops: []` and describe the manual work in `outcome`.\n\
- Before proposing to delete a file, verify with Read/Grep that the information really exists elsewhere.\n\
- Make `what`, `outcome` and `benefit` concrete: name the files and say what changes in one sentence.\n\
- For every proposal that deletes or rewrites memory content (`delete`, `merge`, `condense`, `duplicate`, `derivable`), list in `coveredBy` where each rule or fact that disappears will still live after the change: the file (memory file name, or a path relative to the project root) and a verbatim quote of at most 300 characters copied exactly from that file. If a fact will not live anywhere else, say so in `outcome` and leave it out of `coveredBy`. Never invent quotes.\n\n\
OUTPUT LANGUAGE: write title, what, outcome, benefit and summary in {lang}. Keep file names, code and memory file contents as they are (memory contents stay in their current language).\n\n\
INPUTS:\n"
    ));
    let block = |p: &mut String, name: &str, content: &str| {
        p.push_str(&format!("<file name=\"{name}\">\n{content}\n</file>\n"));
    };
    if let Some(idx) = &input.memory_index {
        block(&mut p, "MEMORY.md", idx);
    }
    for (n, c) in &input.memory_files {
        block(&mut p, n, c);
    }
    for (n, c) in &input.claude_md {
        block(&mut p, n, c);
    }
    if !input.listing.is_empty() {
        p.push_str("\nSkills, commands and agents (name: description):\n");
        for (n, d) in &input.listing {
            p.push_str(&format!("- {n}: {d}\n"));
        }
    }
    if !input.lint.is_empty() {
        p.push_str("\nRule-based lint findings (rule file:line subject):\n");
        for f in &input.lint {
            let rule = serde_json::to_value(f.rule).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            let line = f.line.map(|l| format!(":{l}")).unwrap_or_default();
            p.push_str(&format!("- {rule} {}{line} {}\n", f.file, f.subject.as_deref().unwrap_or("")));
        }
    }
    p
}

pub fn output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "summary": { "type": "string", "description": "Short overall assessment of the memory folder." },
            "proposals": {
                "type": "array",
                "description": "Cleanup proposals, highest benefit first.",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string", "enum": ["duplicate", "conflict", "derivable", "task-state", "to-hook", "stale", "merge", "condense"] },
                        "title": { "type": "string", "description": "Short title." },
                        "what": { "type": "string", "description": "What the problem is, concretely." },
                        "outcome": { "type": "string", "description": "What changes if the user approves (files deleted or rewritten), or the manual work to do if ops is empty." },
                        "benefit": { "type": "string", "description": "What the user gains." },
                        "files": { "type": "array", "items": { "type": "string" }, "description": "Affected memory file names." },
                        "coveredBy": {
                            "type": "array",
                            "description": "Where each rule or fact that disappears will still live after the change.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "file": { "type": "string", "description": "Memory file name, or a path relative to the project root." },
                                    "quote": { "type": "string", "description": "Verbatim quote (max 300 characters) copied exactly from that file." }
                                },
                                "required": ["file", "quote"]
                            }
                        },
                        "ops": {
                            "type": "array",
                            "description": "File operations inside the memory folder. Empty when the proposal is informational.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "op": { "type": "string", "enum": ["delete", "write"] },
                                    "file": { "type": "string", "description": "Plain memory file name ending in .md; never MEMORY.md." },
                                    "content": { "type": "string", "description": "Full file content for write, starting with frontmatter (name, description, metadata.type)." },
                                    "indexLine": { "type": "string", "description": "One-line MEMORY.md entry for the written file, e.g. - [Title](file.md) - hook." }
                                },
                                "required": ["op", "file"]
                            }
                        }
                    },
                    "required": ["kind", "title", "what", "outcome", "benefit", "files", "ops"]
                }
            }
        },
        "required": ["summary", "proposals"]
    })
}

#[derive(Deserialize)]
struct RawOutput {
    summary: Option<String>,
    #[serde(default)]
    proposals: Vec<RawProposal>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProposal {
    kind: ProposalKind,
    title: String,
    #[serde(default)]
    what: String,
    #[serde(default)]
    outcome: String,
    #[serde(default)]
    benefit: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    ops: Vec<Op>,
    #[serde(default)]
    covered_by: Vec<RawCoverage>,
}

#[derive(Deserialize)]
struct RawCoverage {
    file: String,
    #[serde(default)]
    quote: String,
}

/// Is it a plain `.md` name inside the memory folder (excluding MEMORY.md and hidden files)
fn valid_file_name(f: &str) -> bool {
    !f.is_empty() && !f.contains(['/', '\\']) && !f.contains("..") && !f.starts_with('.') && f.ends_with(".md") && f != "MEMORY.md"
}

pub fn parse_output(v: Value, memdir_files: &BTreeSet<String>) -> anyhow::Result<(Option<String>, Vec<Proposal>)> {
    let raw: RawOutput = serde_json::from_value(v).with_context(|| tr!("Ajan çıktısı beklenen biçimde değil", "Agent output is not in the expected format"))?;
    let mut out = Vec::new();
    for (i, r) in raw.proposals.into_iter().take(MAX_PROPOSALS).enumerate() {
        let mut ops = r.ops;
        let mut error = None;
        let bad = ops.iter().find(|op| {
            let f = op.file();
            !valid_file_name(f) || (matches!(op, Op::Delete { .. }) && !memdir_files.contains(f))
        });
        if let Some(op) = bad {
            let f = op.file().to_string();
            error = Some(tr!(
                "Önerideki işlemler geçersiz ({f}); yalnızca bilgi olarak gösterilir.",
                "The proposed operations are invalid ({f}); shown as information only."
            ));
            ops.clear();
        }
        out.push(Proposal {
            id: format!("P{}", i + 1),
            kind: r.kind,
            title: r.title,
            what: r.what,
            outcome: r.outcome,
            benefit: r.benefit,
            files: r.files,
            ops,
            saved_always: 0,
            saved_on_demand: 0,
            status: ProposalStatus::Pending,
            error,
            covered_by: r.covered_by.into_iter().map(|c| Coverage { file: c.file, quote: c.quote.chars().take(300).collect(), found: false }).collect(),
        });
    }
    Ok((raw.summary, out))
}

// ---------- savings ----------

fn links_to(line: &str, file: &str) -> bool {
    line.contains(&format!("]({file})"))
}

/// Total token estimate of the MEMORY.md lines that link to the file
fn index_tokens(index: &str, file: &str) -> i64 {
    index.lines().filter(|l| links_to(l, file)).map(|l| estimate_tokens(l.len() as u64 + 1) as i64).sum()
}

pub fn estimate_savings(p: &mut Proposal, memdir: &Path) {
    p.saved_always = 0;
    p.saved_on_demand = 0;
    let index = read_regular(&memdir.join("MEMORY.md")).unwrap_or_default();
    let size = |f: &str| std::fs::symlink_metadata(memdir.join(f)).map(|m| estimate_tokens(m.len()) as i64).unwrap_or(0);
    for op in &p.ops {
        match op {
            Op::Delete { file } => {
                p.saved_on_demand += size(file);
                p.saved_always += index_tokens(&index, file);
            }
            Op::Write { file, content, index_line } => {
                p.saved_on_demand += size(file) - estimate_tokens(content.len() as u64) as i64;
                if let Some(line) = index_line {
                    p.saved_always += index_tokens(&index, file) - estimate_tokens(line.len() as u64 + 1) as i64;
                }
            }
        }
    }
}

// ---------- rule coverage ----------

/// Ignores whitespace and line ending differences
fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reads a regular file under `base` with no `..`/absolute path/symlink
fn read_under(base: &Path, rel: &str) -> Option<String> {
    let mut cur = base.to_path_buf();
    let comps: Vec<&str> = rel.split('/').collect();
    for (i, c) in comps.iter().enumerate() {
        if c.is_empty() || *c == "." || *c == ".." || c.contains('\\') {
            return None;
        }
        cur.push(c);
        let m = std::fs::symlink_metadata(&cur).ok()?;
        if m.file_type().is_symlink() || (i + 1 < comps.len() && !m.is_dir()) {
            return None;
        }
    }
    read_regular(&cur)
}

/// Checks every quote assuming the proposal is applied, and fills the `found` fields.
/// Reading: from memdir if it is a memory file name, otherwise from the project root. Files this
/// proposal deletes are ignored, files it writes are evaluated with the new content.
pub fn check_coverage(p: &mut Proposal, memdir: &Path, root: &Path) {
    let ops = p.ops.clone();
    for c in &mut p.covered_by {
        let quote = normalize_ws(&c.quote);
        let plain = !c.file.contains('/');
        let content: Option<String> = if quote.is_empty() || c.file.starts_with('/') {
            None
        } else if plain {
            // plain name: first the proposal's ops, then the memory folder, then the project root (CLAUDE.md)
            match ops.iter().rev().find(|o| o.file() == c.file) {
                Some(Op::Delete { .. }) => None,
                Some(Op::Write { content, .. }) => Some(content.clone()),
                None => read_under(memdir, &c.file).or_else(|| read_under(root, &c.file)),
            }
        } else {
            read_under(root, &c.file)
        };
        c.found = content.is_some_and(|t| normalize_ws(&t).contains(&quote));
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CoverageLost(pub String);

// ---------- apply ----------

/// Files the proposal touches (op targets only, excluding MEMORY.md)
pub fn touched_files(p: &Proposal) -> Vec<String> {
    let mut v: Vec<String> = p.ops.iter().map(|o| o.file().to_string()).collect();
    v.sort();
    v.dedup();
    v
}

/// Atomic write: randomly named temp file + rename; a symlink target is refused
pub(crate) fn write_atomic(dir: &Path, name: &str, content: &[u8]) -> anyhow::Result<()> {
    let abs = dir.join(name);
    if let Ok(m) = std::fs::symlink_metadata(&abs)
        && !(m.is_file() && !m.file_type().is_symlink())
    {
        bail!("{}", tr!("{name} düzenli bir dosya değil", "{name} is not a regular file"));
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.{}.sf-tmp", uuid::Uuid::new_v4()));
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        std::io::Write::write_all(&mut f, content)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &abs)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Removes the index lines that link to a file (line endings are kept)
fn remove_index_lines(index: &str, file: &str) -> String {
    index.split_inclusive('\n').filter(|l| !links_to(l, file)).collect()
}

/// Replaces the file's index line; appends if there is none
fn replace_index_line(index: &str, file: &str, line: &str) -> String {
    let mut out = String::new();
    let mut done = false;
    for l in index.split_inclusive('\n') {
        if links_to(l, file) {
            if !done {
                out.push_str(line.trim_end());
                out.push('\n');
                done = true;
            }
        } else {
            out.push_str(l);
        }
    }
    if !done {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Backs up auto-memory files before writing: `<backup_root>/<time>-<label>/<name>`.
/// Names that are not regular files (missing, symlink) are skipped. Returns the backup folder.
pub(crate) fn backup_files(memdir: &Path, backup_root: &Path, label: &str, now: DateTime<Utc>, names: &[&str]) -> anyhow::Result<PathBuf> {
    let backup = backup_root.join(format!("{}-{label}", now.format("%Y%m%d-%H%M%S")));
    std::fs::create_dir_all(&backup)?;
    for name in names {
        let src = memdir.join(name);
        if regular_meta(&src).is_some() {
            std::fs::copy(&src, backup.join(name)).with_context(|| tr!("{name} yedeklenemedi", "Could not back up {name}"))?;
        }
    }
    Ok(backup)
}

pub fn apply(memdir: &Path, root: &Path, backup_root: &Path, audit: &Audit, proposal_id: &str, now: DateTime<Utc>, accept_loss: bool) -> anyhow::Result<()> {
    let p = audit.proposals.iter().find(|p| p.id == proposal_id).with_context(|| tr!("Öneri bulunamadı", "Proposal not found"))?;
    if p.status != ProposalStatus::Pending {
        bail!("{}", tr!("Bu öneri artık beklemede değil", "This proposal is no longer pending"));
    }
    if p.ops.is_empty() {
        bail!("{}", tr!("Bu öneri yalnızca bilgi içerir; elle uygulanır", "This proposal is informational; apply it manually"));
    }
    // Path safety (even if it got past parse_output)
    for op in &p.ops {
        if !valid_file_name(op.file()) {
            bail!("{}", tr!("Geçersiz dosya adı: {}", "Invalid file name: {}", op.file()));
        }
    }
    // Rule coverage: verify again against the file state at apply time
    if !accept_loss {
        let mut checked = p.clone();
        check_coverage(&mut checked, memdir, root);
        if let Some(c) = checked.covered_by.iter().find(|c| !c.found) {
            let f = &c.file;
            bail!(CoverageLost(tr!(
                "Kural kapsaması doğrulanamadı: {f}. Yine de uygulamak için kaybı kabul edin.",
                "Rule coverage could not be verified: {f}. Accept the loss to apply anyway."
            )));
        }
    }
    let files = touched_files(p);

    // Change check: whether the file is unchanged since the audit
    for name in files.iter().map(String::as_str).chain(["MEMORY.md"]) {
        if file_hash(memdir, name) != audit.snapshot.get(name).cloned() {
            bail!("{}", tr!("Dosya denetimden sonra değişmiş: {name}. Yeniden denetleyin.", "File changed since the audit: {name}. Run the audit again."));
        }
    }

    // Target kind and lint gate
    for op in &p.ops {
        let target = memdir.join(op.file());
        let exists = std::fs::symlink_metadata(&target).is_ok();
        if exists && regular_meta(&target).is_none() {
            bail!("{}", tr!("{} düzenli bir dosya değil", "{} is not a regular file", op.file()));
        }
        match op {
            Op::Delete { file } => {
                if !exists {
                    bail!("{}", tr!("Silinecek dosya yok: {file}", "File to delete does not exist: {file}"));
                }
            }
            Op::Write { file, content, .. } => {
                if content.len() > MAX_WRITE_BYTES {
                    bail!("{}", tr!("İçerik çok büyük: {file}", "Content is too large: {file}"));
                }
                let mf = MemoryFile { name: file.clone(), bytes: content.len() as u64, content: Some(content.clone()), modified_at: None };
                let findings = memory_lint::lint(None, &[mf], now, &|_| true);
                if let Some(f) = findings.iter().find(|f| f.severity == Severity::Error && !matches!(f.rule, Rule::OrphanFile | Rule::OldFile)) {
                    let msg = memory_lint::hook_message(f);
                    bail!("{}", tr!("{file} içeriği geçersiz: {msg}", "Content of {file} is invalid: {msg}"));
                }
            }
        }
    }

    // Backup
    let backed: Vec<&str> = files.iter().map(String::as_str).chain(["MEMORY.md"]).collect();
    let backup = backup_files(memdir, backup_root, &p.id, now, &backed)?;

    let run = || -> anyhow::Result<()> {
        let old_index = read_regular(&memdir.join("MEMORY.md"));
        let mut index = old_index.clone().unwrap_or_default();
        for op in &p.ops {
            match op {
                Op::Delete { file } => {
                    std::fs::remove_file(memdir.join(file)).with_context(|| tr!("{file} silinemedi", "Could not delete {file}"))?;
                    index = remove_index_lines(&index, file);
                }
                Op::Write { file, content, index_line } => {
                    write_atomic(memdir, file, content.as_bytes())?;
                    if let Some(line) = index_line {
                        index = replace_index_line(&index, file, line);
                    }
                }
            }
        }
        if old_index.as_deref() != Some(index.as_str()) && !(old_index.is_none() && index.is_empty()) {
            write_atomic(memdir, "MEMORY.md", index.as_bytes())?;
        }
        Ok(())
    };
    if let Err(e) = run() {
        // Restore from backup; files with no backup (new) are deleted
        for name in &backed {
            let b = backup.join(name);
            let dst = memdir.join(name);
            if b.is_file() {
                let _ = std::fs::copy(&b, &dst);
            } else if name != &"MEMORY.md" {
                let _ = std::fs::remove_file(&dst);
            }
        }
        return Err(e);
    }
    Ok(())
}

/// After a successful `apply`: marks the proposal `Applied` and updates the snapshot records of the
/// touched files (and MEMORY.md), so the other proposals of the same audit stay applicable.
pub fn mark_applied(audit: &mut Audit, memdir: &Path, proposal_id: &str) {
    let Some(i) = audit.proposals.iter().position(|p| p.id == proposal_id) else { return };
    audit.proposals[i].status = ProposalStatus::Applied;
    audit.proposals[i].error = None;
    let names: Vec<String> = touched_files(&audit.proposals[i]).into_iter().chain(["MEMORY.md".to_string()]).collect();
    for n in names {
        match file_hash(memdir, &n) {
            Some(h) => audit.snapshot.insert(n, h),
            None => audit.snapshot.remove(&n),
        };
    }
}

// ---------- persistent state ----------

/// Only one audit can run at a time per project
static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
/// Serializes the operations that read, modify and write the audit file
static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct AlreadyRunning(pub String);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct NoAudit(pub String);

pub fn audit_path(data_dir: &Path, project_id: &str) -> PathBuf {
    data_dir.join("memory-audits").join(format!("{project_id}.json"))
}

pub fn backup_root(data_dir: &Path, project_id: &str) -> PathBuf {
    data_dir.join("memory-backups").join(project_id)
}

/// Is an audit running in any project (memory distilling waits)
pub fn any_running() -> bool {
    RUNNING.lock().map(|r| !r.is_empty()).unwrap_or(false)
}

fn is_running(project_id: &str) -> bool {
    RUNNING.lock().map(|r| r.contains(project_id)).unwrap_or(false)
}

fn read_audit(data_dir: &Path, project_id: &str) -> Option<Audit> {
    let bytes = std::fs::read(audit_path(data_dir, project_id)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save(data_dir: &Path, project_id: &str, audit: &Audit) -> anyhow::Result<()> {
    let path = audit_path(data_dir, project_id);
    let dir = path.parent().context("no parent")?;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(audit)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Reads the last audit. A `Running` record with nothing running in this process counts as `Failed`.
pub fn load(data_dir: &Path, project_id: &str) -> Option<Audit> {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut a = read_audit(data_dir, project_id)?;
    if a.state == AuditState::Running && !is_running(project_id) {
        a.state = AuditState::Failed;
        a.finished_at = Some(Utc::now());
        a.error = Some(tr!("Sunucu yeniden başladı", "The server restarted"));
        let _ = save(data_dir, project_id, &a);
    }
    Some(a)
}

// ---------- runner ----------

#[derive(Clone, Debug)]
pub struct AuditConfig {
    pub claude_bin: String,
    pub model: String,
    pub effort: String,
    pub timeout: Duration,
}

impl AuditConfig {
    pub fn from_env() -> Self {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        Self {
            claude_bin: env("SF_CLAUDE_BIN", "claude"),
            model: env("SF_MEMORY_AUDIT_MODEL", "claude-sonnet-5-6"),
            effort: env("SF_MEMORY_AUDIT_EFFORT", "medium"),
            timeout: Duration::from_secs(15 * 60),
        }
    }
}

/// Removes the running audit record (even on panic)
struct RunningGuard(String);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        if let Ok(mut r) = RUNNING.lock() {
            r.remove(&self.0);
        }
    }
}

struct Outcome {
    summary: Option<String>,
    proposals: Vec<Proposal>,
    cost: Option<f64>,
    snapshot: BTreeMap<String, String>,
}

/// Starts the audit in the background; returns the `Running` record. `AlreadyRunning` if already running.
pub async fn start(data_dir: PathBuf, project_id: String, root: PathBuf, memdir: PathBuf, cfg: AuditConfig) -> anyhow::Result<Audit> {
    {
        let mut r = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if !r.insert(project_id.clone()) {
            bail!(AlreadyRunning(tr!("Bu proje için denetim zaten çalışıyor", "An audit is already running for this project")));
        }
    }
    let guard = RunningGuard(project_id.clone());
    let running = Audit {
        state: AuditState::Running,
        started_at: Utc::now(),
        finished_at: None,
        error: None,
        cost_usd: None,
        summary: None,
        proposals: vec![],
        snapshot: BTreeMap::new(),
    };
    {
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        save(&data_dir, &project_id, &running)?;
    }
    let result = running.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let res = tokio::time::timeout(cfg.timeout, run(&cfg, &root, &memdir)).await;
        let mut a = running;
        a.finished_at = Some(Utc::now());
        match res {
            Ok(Ok(o)) => {
                a.state = AuditState::Done;
                a.summary = o.summary;
                a.proposals = o.proposals;
                a.cost_usd = o.cost;
                a.snapshot = o.snapshot;
            }
            Ok(Err(e)) => {
                a.state = AuditState::Failed;
                a.error = Some(format!("{e:#}"));
            }
            Err(_) => {
                a.state = AuditState::Failed;
                let mins = cfg.timeout.as_secs() / 60;
                a.error = Some(tr!("Denetim {mins} dakikada tamamlanamadı ve durduruldu.", "The audit did not finish within {mins} minutes and was stopped."));
            }
        }
        let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = save(&data_dir, &project_id, &a) {
            tracing::error!("memory audit could not be saved: {e:#}");
        }
    });
    Ok(result)
}

async fn run(cfg: &AuditConfig, root: &Path, memdir: &Path) -> anyhow::Result<Outcome> {
    let lang = if crate::i18n::is_en() { "English" } else { "Turkish" };
    let (prompt, snap, files) = tokio::task::spawn_blocking({
        let (root, memdir) = (root.to_path_buf(), memdir.to_path_buf());
        move || {
            let input = gather(&root, &memdir);
            let files: BTreeSet<String> = input.memory_files.iter().map(|(n, _)| n.clone()).collect();
            (build_prompt(&input, lang), snapshot(&memdir), files)
        }
    })
    .await?;

    let mut child = Command::new(&cfg.claude_bin)
        .current_dir(root)
        .args(["-p", &prompt])
        .args(["--model", &cfg.model, "--effort", &cfg.effort])
        .args(["--output-format", "stream-json", "--verbose"])
        .args(["--no-session-persistence", "--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands"])
        .args(["--tools", "Read,Glob,Grep", "--permission-mode", "dontAsk"])
        .args(crate::agent::runner::data_dir_deny_args())
        .args(["--json-schema", &output_schema().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| {
            let b = &cfg.claude_bin;
            tr!("'{b}' çalıştırılamadı. Claude Code kurulu ve PATH'te mi?", "Could not run '{b}'. Is Claude Code installed and on PATH?")
        })?;
    let stdout = child.stdout.take().context("stdout")?;
    let mut stderr = child.stderr.take().context("stderr")?;
    let stderr_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut final_result: Option<Value> = None;
    while let Some(line) = lines.next_line().await? {
        if let Ok(ev) = serde_json::from_str::<Value>(&line)
            && ev.get("type").and_then(Value::as_str) == Some("result")
        {
            final_result = Some(ev);
        }
    }
    let status = child.wait().await?;
    let stderr = stderr_task.await.unwrap_or_default();
    let result = final_result.ok_or_else(|| {
        let tail: String = stderr.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        anyhow::anyhow!(tr!("Ajan sonuç üretmeden kapandı (çıkış: {status}). {tail}", "Agent exited without a result (exit: {status}). {tail}"))
    })?;
    let cost = result.get("total_cost_usd").and_then(Value::as_f64);
    if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        let msg = result.get("result").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| tr!("bilinmeyen hata", "unknown error"));
        bail!(tr!("Ajan hata verdi: {msg}", "Agent reported an error: {msg}"));
    }
    let structured = result.get("structured_output").cloned().with_context(|| tr!("Ajan yapılandırılmış çıktı döndürmedi", "Agent returned no structured output"))?;
    let (summary, mut proposals) = parse_output(structured, &files)?;
    for p in &mut proposals {
        estimate_savings(p, memdir);
        check_coverage(p, memdir, root);
    }
    Ok(Outcome { summary, proposals, cost, snapshot: snap })
}

// ---------- endpoint operations ----------

/// Applies the proposal and saves the result. On an apply error the proposal becomes `Failed` and the
/// error is returned.
pub fn apply_proposal(data_dir: &Path, project_id: &str, memdir: &Path, root: &Path, proposal_id: &str, now: DateTime<Utc>, accept_loss: bool) -> anyhow::Result<Audit> {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut audit = read_audit(data_dir, project_id).ok_or_else(|| NoAudit(tr!("Denetim bulunamadı", "Audit not found")))?;
    let res = apply(memdir, root, &backup_root(data_dir, project_id), &audit, proposal_id, now, accept_loss);
    match res {
        Ok(()) => {
            mark_applied(&mut audit, memdir, proposal_id);
            save(data_dir, project_id, &audit)?;
            Ok(audit)
        }
        Err(e) => {
            // A coverage refusal does not break the proposal: the user can retry by accepting the loss
            if !e.is::<CoverageLost>()
                && let Some(p) = audit.proposals.iter_mut().find(|p| p.id == proposal_id)
                && p.status == ProposalStatus::Pending
                && !p.ops.is_empty()
            {
                p.status = ProposalStatus::Failed;
                p.error = Some(format!("{e:#}"));
                let _ = save(data_dir, project_id, &audit);
            }
            Err(e)
        }
    }
}

pub fn reject_proposal(data_dir: &Path, project_id: &str, proposal_id: &str) -> anyhow::Result<Audit> {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut audit = read_audit(data_dir, project_id).ok_or_else(|| NoAudit(tr!("Denetim bulunamadı", "Audit not found")))?;
    let p = audit.proposals.iter_mut().find(|p| p.id == proposal_id).with_context(|| tr!("Öneri bulunamadı", "Proposal not found"))?;
    if p.status != ProposalStatus::Pending {
        bail!("{}", tr!("Bu öneri artık beklemede değil", "This proposal is no longer pending"));
    }
    p.status = ProposalStatus::Rejected;
    save(data_dir, project_id, &audit)?;
    Ok(audit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(name: &str, ty: &str) -> String {
        format!("---\nname: {name}\ndescription: desc of {name}\nmetadata:\n  type: {ty}\n---\nbody of {name}\n")
    }

    fn setup(files: &[(&str, &str)], index: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let mem = tmp.path().join("mem");
        std::fs::create_dir_all(&mem).unwrap();
        for (n, c) in files {
            std::fs::write(mem.join(n), c).unwrap();
        }
        std::fs::write(mem.join("MEMORY.md"), index).unwrap();
        let backup = tmp.path().join("backups");
        (tmp, mem, backup)
    }

    fn proposal(id: &str, ops: Vec<Op>) -> Proposal {
        Proposal {
            id: id.into(),
            kind: ProposalKind::Merge,
            title: "t".into(),
            what: "w".into(),
            outcome: "o".into(),
            benefit: "b".into(),
            files: vec![],
            ops,
            saved_always: 0,
            saved_on_demand: 0,
            status: ProposalStatus::Pending,
            error: None,
            covered_by: vec![],
        }
    }

    fn audit_of(mem: &Path, proposals: Vec<Proposal>) -> Audit {
        Audit {
            state: AuditState::Done,
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
            error: None,
            cost_usd: None,
            summary: None,
            proposals,
            snapshot: snapshot(mem),
        }
    }

    fn del(f: &str) -> Op {
        Op::Delete { file: f.into() }
    }

    #[test]
    fn prompt_is_english_and_contains_inputs() {
        let input = AuditInput {
            memory_index: Some("- [A](a.md) - first".into()),
            memory_files: vec![("a.md".into(), "alpha".into())],
            claude_md: vec![("CLAUDE.md".into(), "rules".into())],
            listing: vec![("skill:x".into(), "does x".into())],
            lint: vec![],
        };
        let p = build_prompt(&input, "Turkish");
        assert!(p.is_ascii());
        assert!(p.contains("A memory file should exist only if it holds information that cannot be found in the code, git history, CLAUDE.md, skills, or the task tracker, AND not knowing it would cause mistakes. One fact per file."));
        assert!(p.contains("<file name=\"MEMORY.md\">"));
        assert!(p.contains("<file name=\"a.md\">"));
        assert!(p.contains("OUTPUT LANGUAGE: write title, what, outcome, benefit and summary in Turkish."));
    }

    #[test]
    fn parse_assigns_ids_and_drops_bad_ops() {
        let v = json!({
            "summary": "s",
            "proposals": [
                {"kind": "stale", "title": "1", "what": "w", "outcome": "o", "benefit": "b", "files": ["a.md"], "ops": [{"op": "delete", "file": "a.md"}]},
                {"kind": "merge", "title": "2", "what": "w", "outcome": "o", "benefit": "b", "files": [], "ops": [{"op": "delete", "file": "../x.md"}]},
                {"kind": "to-hook", "title": "3", "what": "w", "outcome": "o", "benefit": "b", "files": [], "ops": []}
            ]
        });
        let set: BTreeSet<String> = ["a.md".to_string()].into();
        let (summary, ps) = parse_output(v, &set).unwrap();
        assert_eq!(summary.as_deref(), Some("s"));
        assert_eq!(ps.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["P1", "P2", "P3"]);
        assert_eq!(ps[0].ops.len(), 1);
        assert!(ps[0].error.is_none());
        assert!(ps[1].ops.is_empty());
        assert!(ps[1].error.is_some());
        assert!(ps.iter().all(|p| p.status == ProposalStatus::Pending));
    }

    #[test]
    fn parse_rejects_memory_index_and_missing_delete_target() {
        let v = json!({"summary": "", "proposals": [
            {"kind": "stale", "title": "1", "what": "", "outcome": "", "benefit": "", "files": [], "ops": [{"op": "delete", "file": "MEMORY.md"}]},
            {"kind": "stale", "title": "2", "what": "", "outcome": "", "benefit": "", "files": [], "ops": [{"op": "delete", "file": "gone.md"}]},
            {"kind": "stale", "title": "3", "what": "", "outcome": "", "benefit": "", "files": [], "ops": [{"op": "write", "file": "new.txt", "content": "x"}]}
        ]});
        let (_, ps) = parse_output(v, &BTreeSet::new()).unwrap();
        assert!(ps.iter().all(|p| p.ops.is_empty() && p.error.is_some()));
    }

    #[test]
    fn savings_for_delete_and_write() {
        let a = "a".repeat(40); // 10 token
        let b = "b".repeat(100); // 25 token
        let index = "- [A](a.md) - first\n- [B](b.md) - second\n";
        let (_t, mem, _) = setup(&[("a.md", &a), ("b.md", &b)], index);
        // "- [A](a.md) - first" 19 characters + \n = 20 -> 5 tokens
        let mut p = proposal("P1", vec![del("a.md")]);
        estimate_savings(&mut p, &mem);
        assert_eq!(p.saved_on_demand, 10);
        assert_eq!(p.saved_always, 5);

        // b.md 25 tokens -> new 40 bytes = 10 tokens; index: old line "- [B](b.md) - second" 20+1=21 -> 6; new 8 characters+1 = 9 -> 3
        let mut p = proposal("P2", vec![Op::Write { file: "b.md".into(), content: "c".repeat(40), index_line: Some("- [B](b.md)".into()) }]);
        estimate_savings(&mut p, &mem);
        assert_eq!(p.saved_on_demand, 15);
        assert_eq!(p.saved_always, 6 - 3);

        // new file: negative
        let mut p = proposal("P3", vec![Op::Write { file: "n.md".into(), content: "c".repeat(40), index_line: None }]);
        estimate_savings(&mut p, &mem);
        assert_eq!(p.saved_on_demand, -10);
    }

    #[test]
    fn apply_delete_removes_file_and_index_line_and_backs_up() {
        let (_t, mem, backup) = setup(&[("a.md", &doc("a", "user")), ("b.md", &doc("b", "user"))], "- [A](a.md) - one\n- [B](b.md) - two\n");
        let audit = audit_of(&mem, vec![proposal("P1", vec![del("a.md")])]);
        apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).unwrap();
        assert!(!mem.join("a.md").exists());
        assert!(mem.join("b.md").exists());
        assert_eq!(std::fs::read_to_string(mem.join("MEMORY.md")).unwrap(), "- [B](b.md) - two\n");
        let dirs: Vec<_> = std::fs::read_dir(&backup).unwrap().flatten().collect();
        assert_eq!(dirs.len(), 1);
        let d = dirs[0].path();
        assert!(d.file_name().unwrap().to_string_lossy().ends_with("-P1"));
        assert!(d.join("a.md").exists());
        assert!(d.join("MEMORY.md").exists());
    }

    #[test]
    fn apply_merge_writes_new_and_deletes_old() {
        let (_t, mem, backup) = setup(&[("a.md", &doc("a", "user")), ("b.md", &doc("b", "user"))], "- [A](a.md) - one\n- [B](b.md) - two\n- [C](c.md) - three\n");
        std::fs::write(mem.join("c.md"), doc("c", "user")).unwrap();
        let ops = vec![
            Op::Write { file: "ab.md".into(), content: doc("ab", "feedback"), index_line: Some("- [AB](ab.md) - merged".into()) },
            del("a.md"),
            del("b.md"),
        ];
        let audit = audit_of(&mem, vec![proposal("P1", ops)]);
        apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).unwrap();
        assert!(mem.join("ab.md").exists());
        assert!(!mem.join("a.md").exists() && !mem.join("b.md").exists());
        let idx = std::fs::read_to_string(mem.join("MEMORY.md")).unwrap();
        assert_eq!(idx, "- [C](c.md) - three\n- [AB](ab.md) - merged\n");
    }

    #[test]
    fn apply_refuses_when_file_changed() {
        let (_t, mem, backup) = setup(&[("a.md", &doc("a", "user"))], "- [A](a.md) - one\n");
        let audit = audit_of(&mem, vec![proposal("P1", vec![del("a.md")])]);
        std::fs::write(mem.join("a.md"), "changed").unwrap();
        let err = apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).unwrap_err().to_string();
        assert!(err.contains("a.md"));
        assert!(mem.join("a.md").exists());
        assert_eq!(std::fs::read_to_string(mem.join("MEMORY.md")).unwrap(), "- [A](a.md) - one\n");
        assert!(!backup.exists());
    }

    #[test]
    fn apply_refuses_invalid_write() {
        let (_t, mem, backup) = setup(&[("a.md", &doc("a", "user"))], "- [A](a.md) - one\n");
        let ops = vec![Op::Write { file: "a.md".into(), content: doc("a", "bogus"), index_line: None }];
        let audit = audit_of(&mem, vec![proposal("P1", ops)]);
        assert!(apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).is_err());
        assert_eq!(std::fs::read_to_string(mem.join("a.md")).unwrap(), doc("a", "user"));
        assert!(!backup.exists());
    }

    #[test]
    fn apply_rejects_paths_outside_memdir() {
        let (t, mem, backup) = setup(&[("a.md", &doc("a", "user"))], "- [A](a.md) - one\n");
        std::fs::write(t.path().join("evil.md"), "x").unwrap();
        for f in ["../evil.md", "sub/x.md", "MEMORY.md"] {
            let audit = audit_of(&mem, vec![proposal("P1", vec![del(f)])]);
            assert!(apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).is_err(), "{f}");
        }
        assert!(t.path().join("evil.md").exists());
        assert!(mem.join("MEMORY.md").exists());
    }

    #[test]
    fn apply_twice_fails() {
        let (_t, mem, backup) = setup(&[("a.md", &doc("a", "user"))], "- [A](a.md) - one\n");
        let mut audit = audit_of(&mem, vec![proposal("P1", vec![del("a.md")])]);
        apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).unwrap();
        mark_applied(&mut audit, &mem, "P1");
        assert!(apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).is_err());
    }

    #[test]
    fn second_proposal_still_applies_after_snapshot_refresh() {
        let (_t, mem, backup) = setup(&[("a.md", &doc("a", "user")), ("b.md", &doc("b", "user"))], "- [A](a.md) - one\n- [B](b.md) - two\n");
        let mut audit = audit_of(&mem, vec![proposal("P1", vec![del("a.md")]), proposal("P2", vec![del("b.md")])]);
        apply(&mem, mem.parent().unwrap(), &backup, &audit, "P1", Utc::now(), false).unwrap();
        mark_applied(&mut audit, &mem, "P1");
        apply(&mem, mem.parent().unwrap(), &backup, &audit, "P2", Utc::now(), false).unwrap();
        assert_eq!(std::fs::read_to_string(mem.join("MEMORY.md")).unwrap(), "");
    }

    #[tokio::test]
    async fn runner_with_fake_claude_then_apply() {
        use std::os::unix::fs::PermissionsExt;
        let (t, mem, _) = setup(&[("a.md", &doc("a", "user"))], "- [A](a.md) - one\n");
        let data = t.path().join("data");
        let root = t.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let bin = t.path().join("fake-claude.sh");
        let line = r#"{"type":"result","is_error":false,"total_cost_usd":0.02,"structured_output":{"summary":"ok","proposals":[{"kind":"task-state","title":"t","what":"w","outcome":"o","benefit":"b","files":["a.md"],"ops":[{"op":"delete","file":"a.md"}]}]}}"#;
        let args_file = t.path().join("args.txt");
        std::fs::write(&bin, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat <<'EOF'\n{line}\nEOF\n", args_file.display())).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = AuditConfig { claude_bin: bin.to_string_lossy().into_owned(), model: "m".into(), effort: "low".into(), timeout: Duration::from_secs(20) };

        let started = start(data.clone(), "pid1".into(), root, mem.clone(), cfg.clone()).await.unwrap();
        assert_eq!(started.state, AuditState::Running);
        let again = start(data.clone(), "pid1".into(), t.path().join("proj"), mem.clone(), cfg).await;
        assert!(again.unwrap_err().is::<AlreadyRunning>());

        let mut audit = None;
        for _ in 0..100 {
            let a = load(&data, "pid1").unwrap();
            if a.state != AuditState::Running {
                audit = Some(a);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let audit = audit.expect("audit did not finish");
        let args: Vec<String> = std::fs::read_to_string(&args_file).unwrap().lines().map(str::to_string).collect();
        let i = args.iter().position(|x| x == "--disallowedTools").expect("data dir deny args");
        assert_eq!(args[i + 1], crate::agent::runner::data_dir_denied(&crate::agent::runner::server_data_dir()));
        assert_eq!(audit.state, AuditState::Done, "{:?}", audit.error);
        assert_eq!(audit.proposals.len(), 1);
        assert_eq!(audit.proposals[0].id, "P1");
        assert!(audit.proposals[0].saved_on_demand > 0);
        assert_eq!(audit.cost_usd, Some(0.02));

        let after = apply_proposal(&data, "pid1", &mem, &t.path().join("proj"), "P1", Utc::now(), false).unwrap();
        assert_eq!(after.proposals[0].status, ProposalStatus::Applied);
        assert!(!mem.join("a.md").exists());
        assert!(backup_root(&data, "pid1").is_dir());
        assert_eq!(load(&data, "pid1").unwrap().proposals[0].status, ProposalStatus::Applied);
    }

    #[test]
    fn stale_running_record_becomes_failed() {
        let t = tempfile::tempdir().unwrap();
        let a = Audit { state: AuditState::Running, started_at: Utc::now(), finished_at: None, error: None, cost_usd: None, summary: None, proposals: vec![], snapshot: BTreeMap::new() };
        save(t.path(), "ghost", &a).unwrap();
        assert_eq!(load(t.path(), "ghost").unwrap().state, AuditState::Failed);
    }

    #[test]
    fn failed_apply_marks_proposal_failed() {
        let (t, mem, _) = setup(&[("a.md", &doc("a", "user"))], "- [A](a.md) - one\n");
        let data = t.path().join("data");
        let audit = audit_of(&mem, vec![proposal("P1", vec![del("a.md")])]);
        save(&data, "p", &audit).unwrap();
        std::fs::write(mem.join("a.md"), "changed").unwrap();
        assert!(apply_proposal(&data, "p", &mem, t.path(), "P1", Utc::now(), false).is_err());
        let a = read_audit(&data, "p").unwrap();
        assert_eq!(a.proposals[0].status, ProposalStatus::Failed);
        assert!(a.proposals[0].error.is_some());
    }

    fn cov(file: &str, quote: &str) -> Coverage {
        Coverage { file: file.into(), quote: quote.into(), found: false }
    }

    fn proj() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let (t, mem, backup) = setup(&[("a.md", &doc("a", "user")), ("b.md", &doc("b", "user"))], "- [A](a.md) - one\n- [B](b.md) - two\n");
        let root = t.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("CLAUDE.md"), "# Rules\nAlways   write\ntests first.\n").unwrap();
        (t, mem, backup, root)
    }

    #[test]
    fn parse_reads_coverage() {
        let v = json!({"summary": "", "proposals": [
            {"kind": "duplicate", "title": "1", "what": "", "outcome": "", "benefit": "", "files": [], "ops": [],
             "coveredBy": [{"file": "CLAUDE.md", "quote": "tests first"}]}
        ]});
        let (_, ps) = parse_output(v, &BTreeSet::new()).unwrap();
        assert_eq!(ps[0].covered_by, vec![cov("CLAUDE.md", "tests first")]);
    }

    #[test]
    fn coverage_found_in_claude_md() {
        let (_t, mem, _, root) = proj();
        let mut p = proposal("P1", vec![del("a.md")]);
        p.covered_by = vec![cov("CLAUDE.md", "Always write tests   first."), cov("CLAUDE.md", "never write tests")];
        check_coverage(&mut p, &mem, &root);
        assert!(p.covered_by[0].found);
        assert!(!p.covered_by[1].found);
    }

    #[test]
    fn coverage_in_deleted_file_fails() {
        let (_t, mem, _, root) = proj();
        let mut p = proposal("P1", vec![del("a.md")]);
        p.covered_by = vec![cov("a.md", "body of a"), cov("b.md", "body of b")];
        check_coverage(&mut p, &mem, &root);
        assert!(!p.covered_by[0].found);
        assert!(p.covered_by[1].found);
    }

    #[test]
    fn coverage_in_written_file_uses_new_content() {
        let (_t, mem, _, root) = proj();
        let mut p = proposal("P1", vec![Op::Write { file: "b.md".into(), content: doc("b", "user") + "brand new rule\n", index_line: None }, del("a.md")]);
        p.covered_by = vec![cov("b.md", "brand new rule"), cov("b.md", "body of b")];
        check_coverage(&mut p, &mem, &root);
        assert!(p.covered_by[0].found);
        assert!(p.covered_by[1].found);
        p.ops = vec![Op::Write { file: "b.md".into(), content: "other".into(), index_line: None }];
        check_coverage(&mut p, &mem, &root);
        assert!(!p.covered_by[0].found);
    }

    #[test]
    fn coverage_rejects_outside_paths() {
        let (t, mem, _, root) = proj();
        std::fs::write(t.path().join("x.md"), "secret rule").unwrap();
        std::os::unix::fs::symlink(t.path().join("x.md"), root.join("link.md")).unwrap();
        std::os::unix::fs::symlink(t.path(), root.join("dirlink")).unwrap();
        let abs = t.path().join("x.md").to_string_lossy().into_owned();
        let mut p = proposal("P1", vec![del("a.md")]);
        p.covered_by = vec![cov("../x.md", "secret rule"), cov(&abs, "secret rule"), cov("link.md", "secret rule"), cov("dirlink/x.md", "secret rule"), cov("../mem/b.md", "body of b")];
        check_coverage(&mut p, &mem, &root);
        assert!(p.covered_by.iter().all(|c| !c.found));
    }

    #[test]
    fn apply_refuses_on_lost_rule() {
        let (_t, mem, backup, root) = proj();
        let mut p = proposal("P1", vec![del("a.md")]);
        p.covered_by = vec![cov("CLAUDE.md", "never write tests")];
        let audit = audit_of(&mem, vec![p]);
        let err = apply(&mem, &root, &backup, &audit, "P1", Utc::now(), false).unwrap_err();
        assert!(err.is::<CoverageLost>());
        assert!(mem.join("a.md").exists());
        assert!(!backup.exists());
        apply(&mem, &root, &backup, &audit, "P1", Utc::now(), true).unwrap();
        assert!(!mem.join("a.md").exists());
    }

    #[test]
    fn apply_with_verified_coverage_works_and_refusal_keeps_pending() {
        let (t, mem, _, root) = proj();
        let data = t.path().join("data");
        let mut p = proposal("P1", vec![del("a.md")]);
        p.covered_by = vec![cov("CLAUDE.md", "tests first")];
        let mut q = proposal("P2", vec![del("b.md")]);
        q.covered_by = vec![cov("CLAUDE.md", "nope")];
        save(&data, "p", &audit_of(&mem, vec![p, q])).unwrap();
        assert!(apply_proposal(&data, "p", &mem, &root, "P2", Utc::now(), false).is_err());
        assert_eq!(read_audit(&data, "p").unwrap().proposals[1].status, ProposalStatus::Pending);
        apply_proposal(&data, "p", &mem, &root, "P1", Utc::now(), false).unwrap();
        assert!(!mem.join("a.md").exists());
    }

    #[test]
    fn apply_without_coverage_still_works() {
        let (_t, mem, backup, root) = proj();
        let audit = audit_of(&mem, vec![proposal("P1", vec![del("a.md")])]);
        apply(&mem, &root, &backup, &audit, "P1", Utc::now(), false).unwrap();
        // old JSON: no coveredBy field
        let old: Proposal = serde_json::from_value(json!({"id":"P1","kind":"stale","title":"t","what":"","outcome":"","benefit":"","files":[],"ops":[],"savedAlways":0,"savedOnDemand":0,"status":"pending","error":null})).unwrap();
        assert!(old.covered_by.is_empty());
    }
}

//! Rule based check of the Claude Code auto-memory folder (no LLM).
//! Read-only: only produces findings, changes no file.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::context_budget::{frontmatter_value, modified, read_small, regular_meta};

const VALID_TYPES: [&str; 4] = ["user", "feedback", "project", "reference"];
const MAX_INDEX_LINE: usize = 160;
const LARGE_BYTES: u64 = 3000;
const OLD_DAYS: i64 = 90;

const TASK_PHRASES: [&str; 11] = [
    "todo",
    "wip",
    "in progress",
    "next step",
    "- [ ]",
    "şu an ",
    "şu anda",
    "devam ediyor",
    "yapılacak",
    "sıradaki",
    "henüz bitmedi",
];
const DATE_PHRASES: [&str; 11] = [
    "yesterday",
    "today",
    "tomorrow",
    "last week",
    "next week",
    "dün",
    "bugün",
    "yarın",
    "geçen hafta",
    "gelecek hafta",
    "önümüzdeki hafta",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    MissingFrontmatter,
    MissingField,
    InvalidType,
    DeadIndexLink,
    OrphanFile,
    DuplicateName,
    BrokenWikilink,
    StalePath,
    LongIndexLine,
    TaskStatus,
    RelativeDate,
    LargeFile,
    OldFile,
}

impl Rule {
    pub fn severity(self) -> Severity {
        match self {
            Rule::MissingFrontmatter | Rule::MissingField | Rule::InvalidType | Rule::DeadIndexLink => Severity::Error,
            Rule::OrphanFile | Rule::DuplicateName | Rule::BrokenWikilink | Rule::StalePath | Rule::LongIndexLine => Severity::Warning,
            Rule::TaskStatus | Rule::RelativeDate | Rule::LargeFile | Rule::OldFile => Severity::Info,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub rule: Rule,
    pub severity: Severity,
    pub file: String,
    pub line: Option<u32>,
    pub subject: Option<String>,
}

/// A file to check (independent of IO)
pub struct MemoryFile {
    /// File name relative to the folder
    pub name: String,
    pub bytes: u64,
    /// None if larger than 1 MB
    pub content: Option<String>,
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LintReport {
    pub memory_dir: String,
    pub exists: bool,
    pub files_checked: u32,
    pub findings: Vec<Finding>,
}

fn push(out: &mut Vec<Finding>, rule: Rule, file: &str, line: Option<usize>, subject: Option<String>) {
    out.push(Finding { rule, severity: rule.severity(), file: file.to_string(), line: line.map(|l| l as u32), subject });
}

/// Index (0 based) of the first line after the frontmatter block's body, and the frontmatter text.
/// None without an opening or closing `---`.
fn split_frontmatter(content: &str) -> Option<(usize, String)> {
    let mut lines = content.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let mut fm = Vec::new();
    for (i, l) in lines.enumerate() {
        if l.trim_end() == "---" {
            return Some((i + 2, fm.join("\n")));
        }
        fm.push(l);
    }
    None
}

/// The `type` value: top level, or an indented line under `metadata:`
fn type_value(content: &str, fm: &str) -> Option<String> {
    if let Some(v) = frontmatter_value(content, "type") {
        return Some(v.to_string());
    }
    for l in fm.lines() {
        if l.starts_with("  ")
            && let Some(v) = l.trim_start().strip_prefix("type:")
        {
            return Some(v.trim().trim_matches(['"', '\'']).trim().to_string());
        }
    }
    None
}

fn is_alnum(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

/// Searches a lowercased line for a phrase; returns the first match under the word boundary rule
fn find_phrase<'a>(lower: &str, phrases: &[&'a str]) -> Option<&'a str> {
    for p in phrases {
        let mut from = 0;
        while let Some(pos) = lower[from..].find(p) {
            let start = from + pos;
            let end = start + p.len();
            let before_ok = !is_alnum(lower[..start].chars().next_back());
            let after_ok = p.ends_with(' ') || *p == "- [ ]" || !is_alnum(lower[end..].chars().next());
            if before_ok && after_ok {
                return Some(p);
            }
            from = start + lower[start..].chars().next().map_or(1, |c| c.len_utf8());
        }
    }
    None
}

/// The backtick parts that look like paths
fn candidate_paths(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, part) in line.split('`').enumerate() {
        if i % 2 == 0 {
            continue;
        }
        if part.contains(char::is_whitespace) || part.contains("://") || part.contains(['*', '<', '{']) {
            continue;
        }
        let mut p = part;
        if let Some((head, tail)) = p.rsplit_once(':')
            && !tail.is_empty()
            && tail.chars().all(|c| c.is_ascii_digit())
        {
            p = head;
        }
        let Some((_, name)) = p.rsplit_once('/') else { continue };
        let Some((_, ext)) = name.rsplit_once('.') else { continue };
        if (1..=6).contains(&ext.chars().count()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
            out.push(p.to_string());
        }
    }
    out
}

/// `](x.md)` targets (with line number)
fn index_links(index: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, line) in index.lines().enumerate() {
        let mut rest = line;
        while let Some(pos) = rest.find("](") {
            rest = &rest[pos + 2..];
            let Some(end) = rest.find(')') else { break };
            let target = rest[..end].trim();
            if target.ends_with(".md") && !target.contains("://") {
                out.push((i + 1, target.to_string()));
            }
            rest = &rest[end..];
        }
    }
    out
}

fn wikilinks(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(pos) = rest.find("[[") {
        rest = &rest[pos + 2..];
        let Some(end) = rest.find("]]") else { break };
        let slug = rest[..end].trim();
        if !slug.is_empty() {
            out.push(slug.to_string());
        }
        rest = &rest[end + 2..];
    }
    out
}

/// Pure core. `index` is the content of MEMORY.md (None if missing). `path_exists` is injected for the
/// path check, so tests and the M3 hook do not depend on the disk.
pub fn lint(index: Option<&str>, files: &[MemoryFile], now: DateTime<Utc>, path_exists: &dyn Fn(&str) -> bool) -> Vec<Finding> {
    let mut out = Vec::new();

    // Each file's frontmatter is parsed once
    struct Parsed<'a> {
        file: &'a MemoryFile,
        body_start: Option<usize>,
        name: Option<String>,
    }
    let mut parsed = Vec::new();
    for f in files {
        let mut body_start = None;
        let mut name = None;
        if let Some(content) = f.content.as_deref() {
            match split_frontmatter(content) {
                None => push(&mut out, Rule::MissingFrontmatter, &f.name, None, None),
                Some((start, fm)) => {
                    body_start = Some(start);
                    let n = frontmatter_value(content, "name").unwrap_or("");
                    let d = frontmatter_value(content, "description").unwrap_or("");
                    if n.is_empty() {
                        push(&mut out, Rule::MissingField, &f.name, None, Some("name".into()));
                    } else {
                        name = Some(n.to_string());
                    }
                    if d.is_empty() {
                        push(&mut out, Rule::MissingField, &f.name, None, Some("description".into()));
                    }
                    match type_value(content, &fm) {
                        None => push(&mut out, Rule::MissingField, &f.name, None, Some("type".into())),
                        Some(t) if t.is_empty() => push(&mut out, Rule::MissingField, &f.name, None, Some("type".into())),
                        Some(t) if !VALID_TYPES.contains(&t.as_str()) => push(&mut out, Rule::InvalidType, &f.name, None, Some(t)),
                        Some(_) => {}
                    }
                }
            }
        }
        parsed.push(Parsed { file: f, body_start, name });
    }

    // Index rules
    let links = index.map(index_links).unwrap_or_default();
    if let Some(index) = index {
        let existing: HashSet<&str> = files.iter().map(|f| f.name.as_str()).collect();
        for (line, target) in &links {
            if !existing.contains(target.as_str()) {
                push(&mut out, Rule::DeadIndexLink, "MEMORY.md", Some(*line), Some(target.clone()));
            }
        }
        for (i, l) in index.lines().enumerate() {
            let n = l.chars().count();
            if n > MAX_INDEX_LINE {
                push(&mut out, Rule::LongIndexLine, "MEMORY.md", Some(i + 1), Some(n.to_string()));
            }
        }
    }
    let linked: HashSet<&str> = links.iter().map(|(_, t)| t.as_str()).collect();
    for f in files {
        if !linked.contains(f.name.as_str()) {
            push(&mut out, Rule::OrphanFile, &f.name, None, None);
        }
    }

    // Duplicate names
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for p in &parsed {
        if let Some(n) = &p.name {
            *by_name.entry(n.as_str()).or_default() += 1;
        }
    }
    for p in &parsed {
        if let Some(n) = &p.name
            && by_name[n.as_str()] > 1
        {
            push(&mut out, Rule::DuplicateName, &p.file.name, None, Some(n.clone()));
        }
    }

    // File level and body rules
    let known: HashSet<&str> = by_name.keys().copied().collect();
    for p in &parsed {
        let f = p.file;
        if f.bytes > LARGE_BYTES {
            push(&mut out, Rule::LargeFile, &f.name, None, Some(f.bytes.to_string()));
        }
        if let Some(m) = f.modified_at {
            let days = (now - m).num_days();
            if days > OLD_DAYS {
                push(&mut out, Rule::OldFile, &f.name, None, Some(days.to_string()));
            }
        }
        let (Some(content), Some(start)) = (f.content.as_deref(), p.body_start) else { continue };
        let mut in_code = false;
        for (i, line) in content.lines().enumerate().skip(start) {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
                continue;
            }
            if in_code {
                continue;
            }
            let ln = Some(i + 1);
            for slug in wikilinks(line) {
                if !known.contains(slug.as_str()) {
                    push(&mut out, Rule::BrokenWikilink, &f.name, ln, Some(slug));
                }
            }
            if let Some(path) = candidate_paths(line).into_iter().find(|c| !path_exists(c)) {
                push(&mut out, Rule::StalePath, &f.name, ln, Some(path));
            }
            let lower = line.to_lowercase();
            if let Some(p) = find_phrase(&lower, &TASK_PHRASES) {
                push(&mut out, Rule::TaskStatus, &f.name, ln, Some(p.trim().to_string()));
            }
            if let Some(p) = find_phrase(&lower, &DATE_PHRASES) {
                push(&mut out, Rule::RelativeDate, &f.name, ln, Some(p.to_string()));
            }
        }
    }

    out.sort_by(|a, b| (a.severity, &a.file, a.line).cmp(&(b.severity, &b.file, b.line)));
    out
}

/// Resolution in the rule: `/` absolute, `~/` home directory, otherwise relative to the project root
fn resolve(root: &Path, p: &str) -> std::path::PathBuf {
    if p.starts_with('/') {
        p.into()
    } else if let Some(rest) = p.strip_prefix("~/") {
        dirs::home_dir().unwrap_or_default().join(rest)
    } else {
        root.join(p)
    }
}

/// Reads from disk and calls `lint`. `project_root` is for stale-path resolution.
pub fn lint_dir(memory_dir: &Path, project_root: &Path, now: DateTime<Utc>) -> LintReport {
    let root = project_root.to_path_buf();
    lint_dir_with(memory_dir, now, &move |p: &str| std::fs::symlink_metadata(resolve(&root, p)).is_ok())
}

fn lint_dir_with(memory_dir: &Path, now: DateTime<Utc>, path_exists: &dyn Fn(&str) -> bool) -> LintReport {
    let mut report = LintReport { memory_dir: memory_dir.to_string_lossy().into_owned(), exists: memory_dir.is_dir(), files_checked: 0, findings: Vec::new() };
    if !report.exists {
        return report;
    }
    let mut files = Vec::new();
    if let Ok(rd) = std::fs::read_dir(memory_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !name.ends_with(".md") || name == "MEMORY.md" {
                continue;
            }
            let abs = entry.path();
            let Some(meta) = regular_meta(&abs) else { continue };
            files.push(MemoryFile { name, bytes: meta.len(), content: read_small(&abs, &meta), modified_at: modified(&meta) });
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));

    let index_path = memory_dir.join("MEMORY.md");
    let index = regular_meta(&index_path).and_then(|m| read_small(&index_path, &m));
    report.files_checked = files.len() as u32 + u32::from(index.is_some());
    report.findings = lint(index.as_deref(), &files, now, path_exists);
    report
}

/// Rules not reported in hook mode: a newly written file may not be in the index yet (file first, then
/// index) and a newly written file cannot be old.
const HOOK_SKIP: [Rule; 2] = [Rule::OrphanFile, Rule::OldFile];

/// If `file_path` is an auto-memory file (`<claude_home>/projects/<x>/memory/<name>.md`, compared with
/// both sides `canonicalize`d), returns that file's findings; otherwise `None`. `cwd` is used as the
/// project root for stale-path resolution; if it is not a folder the stale-path check is skipped (the
/// path is assumed to exist).
pub fn check_for_hook(file_path: &Path, cwd: Option<&Path>, claude_home: &Path, now: DateTime<Utc>) -> Option<Vec<Finding>> {
    let file = file_path.canonicalize().ok()?;
    let home = claude_home.canonicalize().ok()?;
    let rel = file.strip_prefix(home.join("projects")).ok()?;
    let parts: Vec<_> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if parts.len() != 3 || parts[1] != "memory" || !parts[2].ends_with(".md") || parts[2].starts_with('.') {
        return None;
    }
    let name = &parts[2];
    let memory_dir = file.parent()?;
    let root = cwd.filter(|c| c.is_dir()).map(Path::to_path_buf);
    let exists = move |p: &str| match &root {
        Some(r) => std::fs::symlink_metadata(resolve(r, p)).is_ok(),
        None => true,
    };
    let report = lint_dir_with(memory_dir, now, &exists);
    Some(report.findings.into_iter().filter(|f| &f.file == name && !HOOK_SKIP.contains(&f.rule)).collect())
}

/// One line English description that goes to Claude, e.g.
/// "line 6: path no longer exists: src/missing.rs"
pub fn hook_message(f: &Finding) -> String {
    let s = f.subject.as_deref().unwrap_or("");
    let text = match f.rule {
        Rule::MissingFrontmatter => "add a frontmatter block with name, description and type".to_string(),
        Rule::MissingField => format!("frontmatter field missing: {s}"),
        Rule::InvalidType => format!("type \"{s}\" must be one of user, feedback, project, reference"),
        Rule::DeadIndexLink => format!("MEMORY.md links to a missing file: {s}"),
        Rule::DuplicateName => format!("another memory already uses name \"{s}\"; update that one instead of creating a duplicate"),
        Rule::BrokenWikilink => format!("[[{s}]] does not match any memory name"),
        Rule::StalePath => format!("path no longer exists: {s}; fix or remove the reference"),
        Rule::LongIndexLine => format!("index line is {s} chars; keep MEMORY.md entries to one short line"),
        Rule::TaskStatus => format!("\"{s}\" looks like task status; task state belongs in the task tracker, not memory"),
        Rule::RelativeDate => format!("\"{s}\" is a relative date; use an absolute date"),
        Rule::LargeFile => format!("file is {s} bytes; keep one fact per memory file"),
        Rule::OrphanFile => "not listed in MEMORY.md".to_string(),
        Rule::OldFile => format!("not updated for {s} days"),
    };
    match f.line {
        Some(n) => format!("line {n}: {text}"),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mf(name: &str, content: &str) -> MemoryFile {
        MemoryFile { name: name.into(), bytes: content.len() as u64, content: Some(content.into()), modified_at: None }
    }

    fn doc(name: &str, ty: &str, body: &str) -> String {
        format!("---\nname: {name}\ndescription: short\ntype: {ty}\n---\n{body}\n")
    }

    fn run(index: Option<&str>, files: &[MemoryFile]) -> Vec<Finding> {
        lint(index, files, Utc::now(), &|_| true)
    }

    fn has(f: &[Finding], rule: Rule, file: &str) -> bool {
        f.iter().any(|x| x.rule == rule && x.file == file)
    }

    fn find(f: &[Finding], rule: Rule) -> &Finding {
        f.iter().find(|x| x.rule == rule).unwrap_or_else(|| panic!("{rule:?} missing: {f:?}"))
    }

    #[test]
    fn valid_file_has_no_findings() {
        let a = doc("a-one", "feedback", "body");
        let b = "---\nname: b-two\ndescription: \"second\"\nmetadata:\n  type: project\n  modified: 2026-12-08T13:30:46.548Z\n---\nSee [[a-one]]\n";
        let idx = "- [A](a.md) — one\n- [B](b.md) — two\n";
        let f = run(Some(idx), &[mf("a.md", &a), mf("b.md", b)]);
        assert!(f.is_empty(), "{f:?}");
    }

    #[test]
    fn missing_frontmatter() {
        let f = run(Some("- [A](a.md)\n"), &[mf("a.md", "plain text\n"), mf("b.md", "---\nname: x\n")]);
        assert!(has(&f, Rule::MissingFrontmatter, "a.md"));
        assert!(has(&f, Rule::MissingFrontmatter, "b.md"));
        assert_eq!(find(&f, Rule::MissingFrontmatter).severity, Severity::Error);
    }

    #[test]
    fn missing_field_and_invalid_type() {
        let c = "---\nname: \ndescription: d\n---\n";
        let f = run(Some("- [A](a.md)\n"), &[mf("a.md", c)]);
        let subjects: Vec<_> = f.iter().filter(|x| x.rule == Rule::MissingField).filter_map(|x| x.subject.clone()).collect();
        assert!(subjects.contains(&"name".to_string()) && subjects.contains(&"type".to_string()), "{f:?}");
        let f = run(Some("- [A](a.md)\n"), &[mf("a.md", &doc("a", "bogus", ""))]);
        assert_eq!(find(&f, Rule::InvalidType).subject.as_deref(), Some("bogus"));
        let f = run(Some("- [A](a.md)\n"), &[mf("a.md", "---\nname: a\n---\n")]);
        let subjects: Vec<_> = f.iter().filter(|x| x.rule == Rule::MissingField).filter_map(|x| x.subject.clone()).collect();
        assert!(subjects.contains(&"description".to_string()));
    }

    #[test]
    fn dead_link_orphan_and_long_line() {
        let long = format!("- [A](a.md) — {}\n- [X](gone.md)\n", "u".repeat(170));
        let f = run(Some(&long), &[mf("a.md", &doc("a", "user", "")), mf("o.md", &doc("o", "user", ""))]);
        let dead = find(&f, Rule::DeadIndexLink);
        assert_eq!((dead.line, dead.subject.as_deref(), dead.severity), (Some(2), Some("gone.md"), Severity::Error));
        assert!(has(&f, Rule::OrphanFile, "o.md") && !has(&f, Rule::OrphanFile, "a.md"));
        let l = find(&f, Rule::LongIndexLine);
        assert_eq!((l.line, l.file.as_str()), (Some(1), "MEMORY.md"));
    }

    #[test]
    fn no_index_makes_everything_orphan() {
        let f = run(None, &[mf("a.md", &doc("a", "user", ""))]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule, Rule::OrphanFile);
    }

    #[test]
    fn duplicate_name_and_broken_wikilink() {
        let a = doc("same", "user", "see [[nope]] and [[same]]");
        let f = run(Some("- [A](a.md)\n- [B](b.md)\n"), &[mf("a.md", &a), mf("b.md", &doc("same", "user", ""))]);
        assert_eq!(f.iter().filter(|x| x.rule == Rule::DuplicateName).count(), 2);
        let w = find(&f, Rule::BrokenWikilink);
        assert_eq!((w.line, w.subject.as_deref()), (Some(6), Some("nope")));
        assert_eq!(f.iter().filter(|x| x.rule == Rule::BrokenWikilink).count(), 1);
    }

    #[test]
    fn task_status_relative_date_large_and_old() {
        let body = "TODO: finish\nyarın bakılacak";
        let mut file = mf("a.md", &doc("a", "project", body));
        file.bytes = 3001;
        file.modified_at = Some(Utc::now() - chrono::Duration::days(100));
        let f = run(Some("- [A](a.md)\n"), &[file]);
        let t = find(&f, Rule::TaskStatus);
        assert_eq!((t.line, t.subject.as_deref(), t.severity), (Some(6), Some("todo"), Severity::Info));
        assert_eq!(find(&f, Rule::RelativeDate).subject.as_deref(), Some("yarın"));
        assert_eq!(find(&f, Rule::LargeFile).subject.as_deref(), Some("3001"));
        assert_eq!(find(&f, Rule::OldFile).subject.as_deref(), Some("100"));
    }

    #[test]
    fn task_words_respect_boundaries() {
        let body = "mastodon bugünkü todos şu anda";
        let f = run(Some("- [A](a.md)\n"), &[mf("a.md", &doc("a", "project", body))]);
        // "todos" and "şu anda" are caught, "mastodon" and "bugünkü" are not
        assert_eq!(f.iter().filter(|x| x.rule == Rule::TaskStatus).count(), 1);
        assert!(!f.iter().any(|x| x.rule == Rule::RelativeDate));
        let f = run(Some("- [A](a.md)\n"), &[mf("a.md", &doc("a", "project", "mastodon bugünkü"))]);
        assert!(f.is_empty(), "{f:?}");
    }

    #[test]
    fn code_blocks_and_frontmatter_are_skipped() {
        let body = "```\ntodo `no/such.rs` bugün\n```";
        let c = format!("---\nname: a\ndescription: todo bugün\ntype: user\n---\n{body}\n");
        let f = lint(Some("- [A](a.md)\n"), &[mf("a.md", &c)], Utc::now(), &|_| false);
        assert!(f.is_empty(), "{f:?}");
    }

    #[test]
    fn stale_path_via_injected_check() {
        let body = "`a/b.rs` `http://x/y.rs` `src/*.rs` `a b/c.rs` `noslash.rs`";
        let f = lint(Some("- [A](a.md)\n"), &[mf("a.md", &doc("a", "user", body))], Utc::now(), &|_| false);
        let stale: Vec<_> = f.iter().filter(|x| x.rule == Rule::StalePath).collect();
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].subject.as_deref(), Some("a/b.rs"));
    }

    #[test]
    fn findings_are_sorted() {
        let f = run(Some("- [A](a.md)\n- [X](gone.md)\n"), &[mf("a.md", &doc("a", "user", "todo")), mf("o.md", &doc("o", "user", ""))]);
        let sev: Vec<_> = f.iter().map(|x| x.severity).collect();
        let mut sorted = sev.clone();
        sorted.sort();
        assert_eq!(sev, sorted);
        assert_eq!(f[0].rule, Rule::DeadIndexLink);
    }

    #[test]
    fn stale_path_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "x").unwrap();
        let mem = dir.path().join("mem");
        std::fs::create_dir_all(&mem).unwrap();
        std::fs::write(mem.join("MEMORY.md"), "- [A](a.md)\n").unwrap();
        std::fs::write(mem.join("a.md"), doc("a", "user", "`src/a.rs`\n`src/b.rs`\n`src/a.rs:12`\n`src/*.rs`")).unwrap();
        let r = lint_dir(&mem, &root, Utc::now());
        let stale: Vec<_> = r.findings.iter().filter(|x| x.rule == Rule::StalePath).collect();
        assert_eq!(stale.len(), 1, "{:?}", r.findings);
        assert_eq!(stale[0].subject.as_deref(), Some("src/b.rs"));
        assert_eq!(stale[0].line, Some(7));
    }

    #[test]
    fn lint_dir_reads_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mem = dir.path().join("mem");
        std::fs::create_dir_all(&mem).unwrap();
        std::fs::write(mem.join("MEMORY.md"), "- [A](a.md)\n- [Z](z.md)\n").unwrap();
        std::fs::write(mem.join("a.md"), "none\n").unwrap();
        std::fs::write(mem.join("o.md"), doc("o", "user", "")).unwrap();
        std::fs::write(mem.join(".hidden.md"), "x").unwrap();
        std::fs::write(mem.join("notes.txt"), "x").unwrap();
        #[cfg(unix)]
        {
            std::fs::write(dir.path().join("real.md"), "x").unwrap();
            std::os::unix::fs::symlink(dir.path().join("real.md"), mem.join("link.md")).unwrap();
        }
        let r = lint_dir(&mem, dir.path(), Utc::now());
        assert!(r.exists);
        assert_eq!(r.files_checked, 3);
        assert!(has(&r.findings, Rule::MissingFrontmatter, "a.md"));
        assert!(has(&r.findings, Rule::DeadIndexLink, "MEMORY.md"));
        assert!(has(&r.findings, Rule::OrphanFile, "o.md"));
        assert!(!r.findings.iter().any(|x| x.file == "link.md" || x.file == ".hidden.md"));

        let none = lint_dir(&dir.path().join("nope"), dir.path(), Utc::now());
        assert!(!none.exists && none.files_checked == 0 && none.findings.is_empty());
    }

    #[test]
    fn hook_applies_only_to_memory_dir() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let mem = home.join("projects/-x/memory");
        std::fs::create_dir_all(&mem).unwrap();
        std::fs::write(mem.join("a.md"), doc("a", "user", "")).unwrap();
        std::fs::write(mem.join("a.txt"), "x").unwrap();
        std::fs::write(home.join("projects/-x/a.md"), "x").unwrap();
        let other = dir.path().join("other/memory");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("a.md"), "x").unwrap();
        let now = Utc::now();
        assert!(check_for_hook(&mem.join("a.md"), None, &home, now).is_some());
        assert!(check_for_hook(&mem.join("a.txt"), None, &home, now).is_none());
        assert!(check_for_hook(&home.join("projects/-x/a.md"), None, &home, now).is_none());
        assert!(check_for_hook(&other.join("a.md"), None, &home, now).is_none());
        assert!(check_for_hook(&mem.join("missing.md"), None, &home, now).is_none());
    }

    #[test]
    fn hook_filters_findings() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let mem = home.join("projects/-x/memory");
        std::fs::create_dir_all(&mem).unwrap();
        std::fs::write(mem.join("MEMORY.md"), "- [Z](z.md)\n").unwrap();
        std::fs::write(mem.join("bad.md"), doc("bad", "bogus", "")).unwrap();
        let f = check_for_hook(&mem.join("bad.md"), None, &home, Utc::now()).unwrap();
        assert!(has(&f, Rule::InvalidType, "bad.md"), "{f:?}");
        assert!(f.iter().all(|x| x.file == "bad.md"));
        assert!(!f.iter().any(|x| matches!(x.rule, Rule::OrphanFile | Rule::OldFile)));
        let f = check_for_hook(&mem.join("MEMORY.md"), None, &home, Utc::now()).unwrap();
        assert!(has(&f, Rule::DeadIndexLink, "MEMORY.md"), "{f:?}");
        assert!(f.iter().all(|x| x.file == "MEMORY.md"));
    }

    #[test]
    fn hook_messages_are_english() {
        let rules = [
            Rule::MissingFrontmatter, Rule::MissingField, Rule::InvalidType, Rule::DeadIndexLink, Rule::OrphanFile, Rule::DuplicateName,
            Rule::BrokenWikilink, Rule::StalePath, Rule::LongIndexLine, Rule::TaskStatus, Rule::RelativeDate, Rule::LargeFile, Rule::OldFile,
        ];
        for rule in rules {
            let f = Finding { rule, severity: rule.severity(), file: "a.md".into(), line: Some(6), subject: Some("x".into()) };
            let m = hook_message(&f);
            assert!(!m.is_empty() && m.is_ascii(), "{rule:?}: {m}");
            assert!(m.starts_with("line 6: "));
        }
    }
}

//! Measures the instruction and memory files that enter context for this project when a
//! Claude Code session opens. Read-only: writes no file.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;

const MAX_READ: u64 = 1024 * 1024;
/// Claude Code loads only this many lines of MEMORY.md
pub const MEMORY_INDEX_MAX_LINES: usize = 200;
/// Warn if a single file loaded in every session is larger than this
pub const LARGE_ALWAYS_TOKENS: u64 = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Load {
    Always,
    Listing,
    OnDemand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Project,
    Global,
    AutoMemory,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetItem {
    /// Display path: project files relative to the root (`.claude/CLAUDE.md`),
    /// global `~/.claude/CLAUDE.md`, auto-memory `memory/<name>.md`
    pub path: String,
    pub load: Load,
    pub source: Source,
    pub bytes: u64,
    pub tokens: u64,
    pub lines: u64,
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub always: u64,
    pub listing: u64,
    pub on_demand: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Warning {
    MemoryIndexLong { lines: u64 },
    LargeAlwaysFile { path: String, tokens: u64 },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBudget {
    /// Absolute path of the auto-memory folder (even if it does not exist)
    pub memory_dir: String,
    pub memory_dir_exists: bool,
    pub items: Vec<BudgetItem>,
    pub totals: Totals,
    pub warnings: Vec<Warning>,
}

pub fn estimate_tokens(bytes: u64) -> u64 {
    bytes.div_ceil(4)
}

/// How Claude Code turns a project path into a folder name: every non ASCII alphanumeric char is `-`
pub fn encode_path(root: &Path) -> String {
    root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

pub fn claude_home() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => dirs::home_dir().unwrap_or_default().join(".claude"),
    }
}

pub fn memory_dir(claude_home: &Path, root: &Path) -> PathBuf {
    claude_home.join("projects").join(encode_path(root)).join("memory")
}

pub(crate) fn modified(meta: &std::fs::Metadata) -> Option<DateTime<Utc>> {
    meta.modified().ok().map(DateTime::<Utc>::from)
}

/// Returns the metadata if it is not a symlink and is a regular file
pub(crate) fn regular_meta(abs: &Path) -> Option<std::fs::Metadata> {
    let meta = std::fs::symlink_metadata(abs).ok()?;
    (meta.is_file() && !meta.file_type().is_symlink()).then_some(meta)
}

pub(crate) fn read_small(abs: &Path, meta: &std::fs::Metadata) -> Option<String> {
    if meta.len() > MAX_READ {
        return None;
    }
    std::fs::read(abs).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn count_lines(content: &str) -> u64 {
    let n = content.matches('\n').count() as u64;
    if content.is_empty() || content.ends_with('\n') {
        n
    } else {
        n + 1
    }
}

fn file_item(abs: &Path, display: String, load: Load, source: Source) -> Option<BudgetItem> {
    let meta = regular_meta(abs)?;
    let lines = read_small(abs, &meta).map(|c| count_lines(&c)).unwrap_or(0);
    Some(BudgetItem {
        path: display,
        load,
        source,
        bytes: meta.len(),
        tokens: estimate_tokens(meta.len()),
        lines,
        modified_at: modified(&meta),
    })
}

/// The `key:` value in the frontmatter (quotes trimmed)
pub(crate) fn frontmatter_value<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let rest = content.strip_prefix("---\n").or_else(|| content.strip_prefix("---\r\n"))?;
    let end = rest.find("\n---").unwrap_or(rest.len());
    let prefix = format!("{key}:");
    for line in rest[..end].lines() {
        if let Some(v) = line.strip_prefix(prefix.as_str()) {
            return Some(v.trim().trim_matches(['"', '\'']).trim());
        }
    }
    None
}

/// The part that goes into the skill/command/agent listing: only `name` + `description`
fn listing_item(abs: &Path, display: String, fallback_name: &str) -> Option<BudgetItem> {
    let meta = regular_meta(abs)?;
    let content = read_small(abs, &meta).unwrap_or_default();
    let name = frontmatter_value(&content, "name").filter(|s| !s.is_empty()).unwrap_or(fallback_name);
    let desc = frontmatter_value(&content, "description").unwrap_or("");
    let bytes = (name.len() + desc.len()) as u64;
    Some(BudgetItem {
        path: display,
        load: Load::Listing,
        source: Source::Project,
        bytes,
        tokens: estimate_tokens(bytes),
        lines: 1,
        modified_at: modified(&meta),
    })
}

/// Non-hidden `.md` files in the folder (name, absolute path); symlinks are skipped
fn md_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (!name.starts_with('.') && name.ends_with(".md") && regular_meta(&e.path()).is_some()).then(|| (name, e.path()))
        })
        .collect();
    out.sort();
    out
}

/// Blocking IO. `claude_home` is a parameter so tests can pass a fake directory.
pub fn measure(root: &Path, claude_home: &Path) -> ContextBudget {
    let mut items: Vec<BudgetItem> = Vec::new();

    // Loaded in every session
    for rel in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
        items.extend(file_item(&root.join(rel), rel.into(), Load::Always, Source::Project));
    }
    items.extend(file_item(&claude_home.join("CLAUDE.md"), "~/.claude/CLAUDE.md".into(), Load::Always, Source::Global));

    // Auto-memory
    let memdir = memory_dir(claude_home, root);
    let memory_dir_exists = std::fs::symlink_metadata(&memdir).map(|m| m.is_dir()).unwrap_or(false);
    let mut memory_index_lines = None;
    for (name, abs) in md_files(&memdir) {
        let load = if name == "MEMORY.md" { Load::Always } else { Load::OnDemand };
        if let Some(mut it) = file_item(&abs, format!("memory/{name}"), load, Source::AutoMemory) {
            if name == "MEMORY.md" {
                memory_index_lines = Some(it.lines);
                // Only the first 200 lines are loaded
                if it.lines as usize > MEMORY_INDEX_MAX_LINES
                    && let Ok(b) = std::fs::read(&abs)
                {
                    let c = String::from_utf8_lossy(&b);
                    let head: usize = c.split_inclusive('\n').take(MEMORY_INDEX_MAX_LINES).map(str::len).sum();
                    it.bytes = head as u64;
                    it.tokens = estimate_tokens(it.bytes);
                }
            }
            items.push(it);
        }
    }

    // Skill / command / agent listing
    let skills = root.join(".claude/skills");
    if let Ok(rd) = std::fs::read_dir(&skills) {
        let mut dirs: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with('.')).collect();
        dirs.sort();
        for d in dirs {
            items.extend(listing_item(&skills.join(&d).join("SKILL.md"), format!(".claude/skills/{d}/SKILL.md"), &d));
        }
    }
    for sub in ["commands", "agents"] {
        for (name, abs) in md_files(&root.join(".claude").join(sub)) {
            let stem = name.trim_end_matches(".md");
            items.extend(listing_item(&abs, format!(".claude/{sub}/{name}"), stem));
        }
    }

    // Read when needed
    items.extend(file_item(&root.join(".claude/PROJECT.md"), ".claude/PROJECT.md".into(), Load::OnDemand, Source::Project));
    for (name, abs) in md_files(&root.join(".claude/subprojects")) {
        items.extend(file_item(&abs, format!(".claude/subprojects/{name}"), Load::OnDemand, Source::Project));
    }

    let rank = |l: Load| match l {
        Load::Always => 0,
        Load::Listing => 1,
        Load::OnDemand => 2,
    };
    items.sort_by(|a, b| rank(a.load).cmp(&rank(b.load)).then(b.tokens.cmp(&a.tokens)));

    let mut totals = Totals::default();
    for i in &items {
        match i.load {
            Load::Always => totals.always += i.tokens,
            Load::Listing => totals.listing += i.tokens,
            Load::OnDemand => totals.on_demand += i.tokens,
        }
    }

    let mut warnings = Vec::new();
    if let Some(lines) = memory_index_lines.filter(|l| *l as usize > MEMORY_INDEX_MAX_LINES) {
        warnings.push(Warning::MemoryIndexLong { lines });
    }
    for i in items.iter().filter(|i| i.load == Load::Always && i.tokens > LARGE_ALWAYS_TOKENS) {
        warnings.push(Warning::LargeAlwaysFile { path: i.path.clone(), tokens: i.tokens });
    }

    ContextBudget { memory_dir: memdir.to_string_lossy().into_owned(), memory_dir_exists, items, totals, warnings }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("sf-budget-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(p: &Path, c: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, c).unwrap();
    }

    fn find<'a>(b: &'a ContextBudget, path: &str) -> &'a BudgetItem {
        b.items.iter().find(|i| i.path == path).unwrap_or_else(|| panic!("missing: {path}"))
    }

    #[test]
    fn encode_path_replaces_non_alnum() {
        assert_eq!(encode_path(Path::new("/Users/alex/Projects/engineerfactory")), "-Users-alex-Projects-engineerfactory");
        assert_eq!(encode_path(Path::new("/a/b.c_d")), "-a-b-c-d");
    }

    #[test]
    fn measures_all_sources() {
        let base = tmp();
        let root = base.join("proj");
        let home = base.join("home");
        write(&root.join("CLAUDE.md"), &"a".repeat(400));
        write(&home.join("CLAUDE.md"), "x\n");
        let mem = memory_dir(&home, &root);
        write(&mem.join("MEMORY.md"), "a\nb\nc\n");
        write(&mem.join("feedback-x.md"), "0123456789");
        let skill = format!("---\nname: rev\ndescription: Reviews code\n---\n{}", "b".repeat(5000));
        write(&root.join(".claude/skills/rev/SKILL.md"), &skill);
        write(&root.join(".claude/PROJECT.md"), "project notes");

        let b = measure(&root, &home);
        let c = find(&b, "CLAUDE.md");
        assert_eq!((c.load, c.source, c.bytes, c.tokens), (Load::Always, Source::Project, 400, 100));
        assert_eq!(find(&b, "~/.claude/CLAUDE.md").source, Source::Global);
        let m = find(&b, "memory/MEMORY.md");
        assert_eq!((m.load, m.source, m.lines), (Load::Always, Source::AutoMemory, 3));
        let f = find(&b, "memory/feedback-x.md");
        assert_eq!((f.load, f.source), (Load::OnDemand, Source::AutoMemory));
        let s = find(&b, ".claude/skills/rev/SKILL.md");
        assert_eq!(s.load, Load::Listing);
        assert_eq!(s.bytes, ("rev".len() + "Reviews code".len()) as u64);
        let p = find(&b, ".claude/PROJECT.md");
        assert_eq!((p.load, p.source), (Load::OnDemand, Source::Project));

        let sum = |l: Load| b.items.iter().filter(|i| i.load == l).map(|i| i.tokens).sum::<u64>();
        assert_eq!(b.totals.always, sum(Load::Always));
        assert_eq!(b.totals.listing, sum(Load::Listing));
        assert_eq!(b.totals.on_demand, sum(Load::OnDemand));
        assert!(b.memory_dir_exists);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn warns_on_long_memory_index() {
        let base = tmp();
        let root = base.join("proj");
        let home = base.join("home");
        fs::create_dir_all(&root).unwrap();
        write(&memory_dir(&home, &root).join("MEMORY.md"), &"lines\n".repeat(250));
        let b = measure(&root, &home);
        assert!(b.warnings.contains(&Warning::MemoryIndexLong { lines: 250 }));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn warns_on_large_always_file() {
        let base = tmp();
        let root = base.join("proj");
        let home = base.join("home");
        write(&root.join("CLAUDE.md"), &"a".repeat(24_000));
        let b = measure(&root, &home);
        assert!(b.warnings.contains(&Warning::LargeAlwaysFile { path: "CLAUDE.md".into(), tokens: 6000 }));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn missing_memory_dir_is_ok() {
        let base = tmp();
        let root = base.join("proj");
        let home = base.join("home");
        fs::create_dir_all(&root).unwrap();
        let b = measure(&root, &home);
        assert!(!b.memory_dir_exists);
        assert!(b.items.iter().all(|i| i.source != Source::AutoMemory));
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_is_skipped() {
        let base = tmp();
        let root = base.join("proj");
        let home = base.join("home");
        fs::create_dir_all(&root).unwrap();
        write(&base.join("outside.md"), "hidden");
        std::os::unix::fs::symlink(base.join("outside.md"), root.join("CLAUDE.md")).unwrap();
        let b = measure(&root, &home);
        assert!(b.items.iter().all(|i| i.path != "CLAUDE.md"));
        fs::remove_dir_all(&base).unwrap();
    }
}

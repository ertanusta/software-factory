//! Agentless check (no tokens spent) of spec and plan: traceability of numbered items and the
//! `file:line` references in the plan. The returned texts go to the agent and are in English.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path};

use super::model::Task;

/// Maximum problem lines in one response
const MAX_PROBLEMS: usize = 20;
/// Largest file whose lines are counted
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum references checked in one plan
const MAX_REFS: usize = 200;

/// Item kinds; `AC` is an acceptance criterion, the others must be mentioned by at least one criterion
const PREFIXES: [&str; 4] = ["AC", "B", "R", "E"];

/// Item id at the start of the text (`B-1`) and its length
fn id_at(s: &str) -> Option<(String, usize)> {
    PREFIXES.iter().find_map(|p| {
        let digits = s.strip_prefix(p)?.strip_prefix('-')?;
        let n = digits.bytes().take_while(u8::is_ascii_digit).count();
        let num: u32 = digits[..n].parse().ok()?;
        let mut rest = digits[n..].chars();
        let glued = match rest.next() {
            Some('-') => rest.next().is_some_and(|c| c.is_alphanumeric()),
            Some(c) => c.is_alphanumeric() || c == '_',
            None => false,
        };
        (!glued).then(|| (format!("{p}-{num}"), p.len() + 1 + n))
    })
}

/// All item ids that appear in the text
fn ids(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut prev = ' ';
    for (i, c) in text.char_indices() {
        if !(prev.is_alphanumeric() || prev == '-' || prev == '_')
            && let Some((id, _)) = id_at(&text[i..])
        {
            out.insert(id);
        }
        prev = c;
    }
    out
}

/// The id if the line defines an item: it starts with a list/heading/table/bold marker or as `B-1:`.
/// A mention at the start of a wrapped line (`B-1, R-2)`) does not count as a definition.
fn definition(line: &str) -> Option<String> {
    let line = line.trim_start();
    let body = line.trim_start_matches(|c: char| c.is_whitespace() || c.is_ascii_digit() || "-*+|#>`_.)[]".contains(c));
    let (id, len) = id_at(body)?;
    let marked = body.len() < line.len();
    (marked || body[len..].trim_start_matches(['*', '`', '_']).starts_with(':')).then_some(id)
}

fn capped(mut problems: Vec<String>) -> Vec<String> {
    if problems.len() > MAX_PROBLEMS {
        let more = problems.len() - MAX_PROBLEMS;
        problems.truncate(MAX_PROBLEMS);
        problems.push(format!("… and {more} more"));
    }
    problems
}

/// Traceability problems in the spec: every B/R/E item is mentioned in at least one acceptance
/// criterion, and every mentioned item is defined.
pub fn spec_problems(spec: &str) -> Vec<String> {
    let mut defined = BTreeSet::new();
    let mut cites: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in spec.lines() {
        if let Some(id) = definition(line) {
            current = id.starts_with("AC-").then(|| id.clone());
            defined.insert(id);
        } else if line.trim_start().starts_with('#') {
            current = None;
        }
        if let Some(ac) = &current {
            let entry = cites.entry(ac.clone()).or_default();
            entry.extend(ids(line).into_iter().filter(|i| !i.starts_with("AC-")));
        }
    }
    if cites.is_empty() {
        return vec!["no acceptance criterion found: write each one as a list item starting with its id, e.g. `- AC-1: … (B-1, R-1)`".into()];
    }
    let mut out = vec![];
    for (ac, cited) in &cites {
        if cited.is_empty() {
            out.push(format!("{ac} cites no item: end it with the ids it checks, e.g. (B-1, R-1)"));
        }
        for id in cited.iter().filter(|i| !defined.contains(*i)) {
            out.push(format!("{ac} cites {id}, which is not defined as a list item"));
        }
    }
    let all: BTreeSet<&String> = cites.values().flatten().collect();
    for id in defined.iter().filter(|i| !i.starts_with("AC-") && !all.contains(i)) {
        out.push(format!("{id} is not covered by any acceptance criterion (list every id separately, no ranges)"));
    }
    capped(out)
}

/// Acceptance criteria that no task mentions. No check for a spec without numbering (old or hand
/// written).
pub fn uncovered_criteria(spec: &str, tasks: &[Task]) -> Vec<String> {
    let covered: BTreeSet<String> = tasks.iter().flat_map(|t| ids(&t.plan)).collect();
    let defined: BTreeSet<String> = spec.lines().filter_map(definition).filter(|i| i.starts_with("AC-")).collect();
    defined.into_iter().filter(|i| !covered.contains(i)).collect()
}

/// A `path/file.ext:line` reference. Names without a folder (`example.com:80`) are checked only if the
/// file exists.
fn file_ref(token: &str) -> Option<(&str, usize)> {
    if token.contains("://") {
        return None;
    }
    let (path, rest) = token.split_once(':')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let line: usize = rest[..digits].parse().ok()?;
    let ext = Path::new(path).extension()?.to_str()?;
    let plain = Path::new(path).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    let named = path.chars().all(|c| c.is_alphanumeric() || "/._-@+$".contains(c)) && ext.chars().any(char::is_alphabetic);
    (plain && named).then_some((path, line))
}

fn line_count(path: &Path) -> Option<usize> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut buf = vec![];
    std::fs::File::open(path).ok()?.take(MAX_FILE_BYTES).read_to_end(&mut buf).ok()?;
    let newlines = buf.iter().filter(|b| **b == b'\n').count();
    Some(newlines + usize::from(buf.last().is_some_and(|b| *b != b'\n')))
}

/// `file:line` references in the plan that point to a file or line that does not exist.
/// `bases`: project root and repos (a path may be relative to any of them).
pub fn ref_problems(plan: &str, bases: &[std::path::PathBuf]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    let tokens = plan.split(|c: char| c.is_whitespace() || "`'\"()[]{}<>,;|*".contains(c));
    for (path, line) in tokens.filter_map(file_ref).filter(|r| seen.insert(*r)).take(MAX_REFS) {
        let found: Vec<_> = bases.iter().map(|b| b.join(path)).filter(|p| p.is_file()).collect();
        if found.is_empty() {
            if path.contains('/') {
                out.push(format!("{path}:{line}: no such file (for a new file write the path without a line number)"));
            }
            continue;
        }
        // A file that cannot be counted (large, unreadable) is not a problem
        let counts: Option<Vec<usize>> = found.iter().map(|p| line_count(p)).collect();
        if let Some(max) = counts.and_then(|c| c.into_iter().max())
            && (line == 0 || line > max)
        {
            out.push(format!("{path}:{line}: the file has only {max} lines"));
        }
    }
    capped(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::TaskState;

    const GOOD: &str = "\
## Scope
1. **B-1** Save → record is created
- R-1: at most 10
## Acceptance criteria
- **AC-1** empty form; save → error (B-1,
  R-1)
- AC-2: deleted record; open → warning (E-1)
## Risks
| E-1 | deleted record | warning |
";

    fn task(plan: &str) -> Task {
        Task {
            id: "t".into(),
            key: "SF-1-1".into(),
            title: "t".into(),
            plan: plan.into(),
            state: TaskState::Todo,
            depends_on: vec![],
            commit: None,
            note: None,
            summary: None,
            fix: false,
            tainted: false,
        }
    }

    #[test]
    fn good_spec_passes() {
        assert_eq!(spec_problems(GOOD), Vec::<String>::new());
    }

    #[test]
    fn spec_problems_are_listed() {
        assert!(spec_problems("## Scope\nlogin")[0].contains("no acceptance criterion"));
        let p = spec_problems("- B-1: x\n- B-2: y\n- R-1: z\n- AC-1: a (B-1, E-9)\n- AC-2: b\n");
        assert_eq!(p.len(), 4, "{p:?}");
        assert!(p[0].starts_with("AC-1 cites E-9"));
        assert!(p[1].starts_with("AC-2 cites no item"));
        assert!(p[2].starts_with("B-2 is not covered") && p[3].starts_with("R-1 is not covered"));
    }

    #[test]
    fn wrapped_citation_is_not_a_definition() {
        let p = spec_problems("- B-1: x\n- AC-1: long text\nE-1, B-1)\n");
        assert_eq!(p, ["AC-1 cites E-1, which is not defined as a list item"]);
    }

    #[test]
    fn job_keys_and_words_are_not_ids() {
        assert!(ids("SF-1-1 PREB-1 UB-2 B-1-2 B-1a E-x").is_empty());
        assert_eq!(ids("(B-1, R-02) AC-3'ü").into_iter().collect::<Vec<_>>(), ["AC-3", "B-1", "R-2"]);
    }

    #[test]
    fn uncovered_criteria_found() {
        assert_eq!(uncovered_criteria(GOOD, &[task("AC-1: x")]), ["AC-2"]);
        assert!(uncovered_criteria(GOOD, &[task("AC-1"), task("serves AC-2")]).is_empty());
        assert!(uncovered_criteria("## Scope\nlogin", &[task("")]).is_empty());
    }

    #[test]
    fn file_refs_are_checked() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("api/src")).unwrap();
        std::fs::write(d.path().join("api/src/a.rs"), "1\n2\n3").unwrap();
        let bases = [d.path().to_path_buf(), d.path().join("api")];
        let ok = "`api/src/a.rs:3` src/a.rs:1-3, src/new.rs http://localhost:5110/x example.com:80 10:30 ../x/y.rs:1 /etc/a.conf:1 localhost:80";
        assert_eq!(ref_problems(ok, &bases), Vec::<String>::new());
        let p = ref_problems("(src/a.rs:4) src/gone.rs:1. src/gone.rs:1", &bases);
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p[0].contains("only 3 lines") && p[1].contains("no such file"));
    }
}

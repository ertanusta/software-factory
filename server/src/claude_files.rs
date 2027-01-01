//! Claude Code files in the project's `.claude/` directory: general instructions
//! (CLAUDE.md), the project document (PROJECT.md) and subproject documents, commands,
//! skills (`SKILL.md` + helper files, as in Claude Code) and agents.
//! All are project-scoped; nothing is ever written to the user's global `~/.claude` directory.
//!
//! Only paths matching known patterns can be read and written, so this API does not
//! open up editing of arbitrary files inside the project. Symlinks are rejected
//! (to prevent writing outside the project).

use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context};
use chrono::{DateTime, Utc};
use serde::Serialize;

pub const DIR: &str = ".claude";
pub const PROJECT_DOC: &str = ".claude/PROJECT.md";
pub const SUBPROJECT_DIR: &str = ".claude/subprojects";
/// Max depth and count for files other than SKILL.md in a skill folder
const SKILL_MAX_DEPTH: usize = 3;
const SKILL_MAX_FILES: usize = 100;
const MAX_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// CLAUDE.md: general instructions loaded in every session
    Memory,
    /// PROJECT.md: project document produced by the analysis agent
    Doc,
    /// `.claude/subprojects/<name>.md`: subproject document
    SubDoc,
    Command,
    Skill,
    /// Helper file in a skill folder (scripts/, references/, templates …)
    SkillFile,
    Agent,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeFile {
    /// Path relative to the project root, e.g. `.claude/commands/test.md`
    pub path: String,
    pub kind: Kind,
    pub name: String,
    pub description: Option<String>,
    pub size: u64,
    pub modified_at: Option<DateTime<Utc>>,
    /// Not text (image, font …); cannot be edited in the UI
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with(['-', '.'])
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Path component in skill helper files: no hidden files and no `..`
fn valid_file_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with(['.', '-'])
        && !s.contains("..")
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Allowed path patterns. Returns: (kind, display name)
pub fn classify(rel: &str) -> Option<(Kind, String)> {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        ["CLAUDE.md"] => Some((Kind::Memory, "CLAUDE.md".into())),
        [".claude", "CLAUDE.md"] => Some((Kind::Memory, "CLAUDE.md".into())),
        ["CLAUDE.local.md"] => Some((Kind::Memory, "CLAUDE.local.md".into())),
        [".claude", "PROJECT.md"] => Some((Kind::Doc, "PROJECT.md".into())),
        [".claude", "commands", f] => f.strip_suffix(".md").filter(|s| valid_slug(s)).map(|s| (Kind::Command, s.into())),
        [".claude", "agents", f] => f.strip_suffix(".md").filter(|s| valid_slug(s)).map(|s| (Kind::Agent, s.into())),
        [".claude", "subprojects", f] => f.strip_suffix(".md").filter(|s| valid_slug(s)).map(|s| (Kind::SubDoc, s.into())),
        [".claude", "skills", d, "SKILL.md"] if valid_slug(d) => Some((Kind::Skill, (*d).into())),
        [".claude", "skills", d, rest @ ..]
            if valid_slug(d) && (1..=SKILL_MAX_DEPTH).contains(&rest.len()) && rest.iter().all(|c| valid_file_name(c)) =>
        {
            Some((Kind::SkillFile, format!("{d}/{}", rest.join("/"))))
        }
        _ => None,
    }
}

/// Validates the path and turns it into an absolute path. No component from the root down to the file
/// may be a symlink.
fn resolve(root: &Path, rel: &str) -> anyhow::Result<(PathBuf, Kind, String)> {
    let (kind, name) = classify(rel).with_context(|| tr!("Bu yol düzenlenebilir Claude dosyalarından biri değil", "This path is not an editable Claude file"))?;
    let rel_path = Path::new(rel);
    if rel_path.components().any(|c| !matches!(c, Component::Normal(_))) {
        bail!(tr!("Geçersiz yol", "Invalid path"));
    }
    let mut cur = root.to_path_buf();
    for c in rel_path.components() {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => bail!(tr!("Sembolik bağlantılar desteklenmiyor: {rel}", "Symbolic links are not supported: {rel}")),
            _ => {}
        }
    }
    Ok((cur, kind, name))
}

/// The `description:` line in the frontmatter (otherwise the first meaningful line)
fn description_of(content: &str) -> Option<String> {
    let clip = |s: &str| {
        let s = s.trim().trim_matches(['"', '\'']).trim();
        (!s.is_empty()).then(|| s.chars().take(200).collect::<String>())
    };
    if let Some(rest) = content.strip_prefix("---\n").or_else(|| content.strip_prefix("---\r\n")) {
        let end = rest.find("\n---").unwrap_or(rest.len());
        for line in rest[..end].lines() {
            if let Some(v) = line.strip_prefix("description:") {
                return clip(v);
            }
        }
        return None;
    }
    content.lines().map(|l| l.trim_start_matches('#')).find_map(clip)
}

fn entry(root: &Path, abs: &Path) -> Option<ClaudeFile> {
    let rel = abs.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
    let (kind, name) = classify(&rel)?;
    let meta = std::fs::symlink_metadata(abs).ok()?;
    if !meta.is_file() {
        return None;
    }
    let raw = std::fs::read(abs).ok()?;
    let binary = is_binary(&raw);
    let head = String::from_utf8_lossy(&raw[..raw.len().min(4096)]);
    Some(ClaudeFile {
        path: rel,
        kind,
        name,
        description: if matches!(kind, Kind::Doc | Kind::SkillFile) || binary { None } else { description_of(&head) },
        size: meta.len(),
        modified_at: meta.modified().ok().map(DateTime::<Utc>::from),
        binary,
    })
}

fn is_binary(b: &[u8]) -> bool {
    let head = &b[..b.len().min(8192)];
    head.contains(&0) || std::str::from_utf8(head).is_err_and(|e| e.error_len().is_some())
}

/// Helper files in a skill folder (hidden files and symlinks are skipped)
fn skill_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<ClaudeFile>, budget: &mut usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if *budget == 0 {
            return;
        }
        let Ok(ft) = e.file_type() else { continue };
        let path = e.path();
        if ft.is_dir() && depth < SKILL_MAX_DEPTH && valid_file_name(&e.file_name().to_string_lossy()) {
            skill_files(root, &path, depth + 1, out, budget);
        } else if ft.is_file()
            && let Some(f) = entry(root, &path).filter(|f| f.kind == Kind::SkillFile) {
                out.push(f);
                *budget -= 1;
            }
    }
}

/// Lists all Claude files in the project (blocking IO).
pub fn list(root: &Path) -> Vec<ClaudeFile> {
    let dir = root.join(DIR);
    let mut out: Vec<ClaudeFile> = ["CLAUDE.md", ".claude/CLAUDE.md", PROJECT_DOC]
        .iter()
        .filter_map(|r| entry(root, &root.join(r)))
        .collect();

    for sub in ["commands", "agents", "subprojects"] {
        if let Ok(rd) = std::fs::read_dir(dir.join(sub)) {
            out.extend(rd.flatten().filter_map(|e| entry(root, &e.path())));
        }
    }
    if let Ok(rd) = std::fs::read_dir(dir.join("skills")) {
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            out.extend(entry(root, &e.path().join("SKILL.md")));
            let mut budget = SKILL_MAX_FILES;
            skill_files(root, &e.path(), 1, &mut out, &mut budget);
        }
    }
    out.sort_by(|a, b| (a.kind as u8, &a.name).cmp(&(b.kind as u8, &b.name)));
    out
}

pub fn read(root: &Path, rel: &str) -> anyhow::Result<String> {
    let (abs, ..) = resolve(root, rel)?;
    let bytes = std::fs::read(&abs).with_context(|| tr!("{rel} okunamadı", "Could not read {rel}"))?;
    anyhow::ensure!(bytes.len() <= MAX_BYTES, "{}", tr!("Dosya düzenlenemeyecek kadar büyük", "File is too large to edit"));
    anyhow::ensure!(!is_binary(&bytes), "{}", tr!("Bu dosya metin değil; arayüzde düzenlenemez", "This file is not text and cannot be edited here"));
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub enum WriteMode {
    /// Error if the file already exists
    Create,
    Overwrite,
}

pub fn write(root: &Path, rel: &str, content: &str, mode: WriteMode) -> anyhow::Result<ClaudeFile> {
    write_bytes(root, rel, content.as_bytes(), mode)
}

pub fn write_bytes(root: &Path, rel: &str, content: &[u8], mode: WriteMode) -> anyhow::Result<ClaudeFile> {
    anyhow::ensure!(content.len() <= MAX_BYTES, "{}", tr!("İçerik çok büyük (en fazla 512 KB)", "Content is too large (max 512 KB)"));
    let (abs, ..) = resolve(root, rel)?;
    if matches!(mode, WriteMode::Create) && std::fs::symlink_metadata(&abs).is_ok() {
        bail!(AlreadyExists(rel.to_string()));
    }
    std::fs::create_dir_all(abs.parent().unwrap())?;
    // Leave no half-written file: temp file + rename. The temp file has a random name
    // and is opened with `create_new`; it never follows a pre-planted symlink.
    let file_name = abs.file_name().unwrap().to_string_lossy();
    let tmp = abs.with_file_name(format!(".{file_name}.{}.sf-tmp", uuid::Uuid::new_v4()));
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
    entry(root, &abs).with_context(|| tr!("Dosya yazıldı ama okunamadı", "File was written but could not be read"))
}

pub fn delete(root: &Path, rel: &str) -> anyhow::Result<()> {
    let (abs, kind, _) = resolve(root, rel)?;
    std::fs::remove_file(&abs).with_context(|| tr!("{rel} silinemedi", "Could not delete {rel}"))?;
    if matches!(kind, Kind::Skill | Kind::SkillFile) {
        // Remove emptied folders up to the skill root (remove_dir fails if not empty, which is fine)
        let skills = root.join(DIR).join("skills");
        let mut dir = abs.parent().map(Path::to_path_buf);
        while let Some(d) = dir.filter(|d| d.starts_with(&skills) && *d != skills) {
            if std::fs::remove_dir(&d).is_err() {
                break;
            }
            dir = d.parent().map(Path::to_path_buf);
        }
    }
    Ok(())
}

/// Deletes a skill with its whole folder (SKILL.md + helper files).
pub fn delete_skill(root: &Path, name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(valid_slug(name), "{}", tr!("Geçersiz skill adı", "Invalid skill name"));
    let (abs, ..) = resolve(root, &format!(".claude/skills/{name}/SKILL.md"))?;
    let dir = abs.parent().unwrap();
    std::fs::remove_dir_all(dir).with_context(|| tr!("{name} skill'i silinemedi", "Could not delete skill {name}"))?;
    Ok(())
}

#[derive(Debug)]
pub struct AlreadyExists(pub String);

impl std::fmt::Display for AlreadyExists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&tr!("{} zaten var", "{} already exists", self.0))
    }
}

impl std::error::Error for AlreadyExists {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_paths_are_allowed() {
        assert_eq!(classify(".claude/commands/test.md").map(|x| x.0), Some(Kind::Command));
        assert_eq!(classify(".claude/skills/deploy/SKILL.md").map(|x| x.1), Some("deploy".into()));
        assert_eq!(classify("CLAUDE.md").map(|x| x.0), Some(Kind::Memory));
        assert_eq!(classify("CLAUDE.local.md").map(|x| x.0), Some(Kind::Memory));
        assert_eq!(classify(".claude/skills/pdf/scripts/fill.py").map(|x| x.1), Some("pdf/scripts/fill.py".into()));
        assert_eq!(classify(".claude/subprojects/api.md").map(|x| x.0), Some(Kind::SubDoc));
        for bad in [
            ".claude/commands/../../etc.md", ".claude/commands/a/b.md", ".claude/settings.json",
            "src/main.rs", ".claude/commands/.hidden.md", "~/.claude/CLAUDE.md", "memory/a.md", "../CLAUDE.md", ".claude/skills/x/.env",
            ".claude/skills/x/a/b/c/d.md", ".claude/skills/x/../y.md", ".claude/subprojects/a/b.md",
        ] {
            assert!(classify(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn frontmatter_description() {
        assert_eq!(description_of("---\nname: x\ndescription: \"Run the tests\"\n---\nBody").as_deref(), Some("Run the tests"));
        assert_eq!(description_of("# Title\n\ntext").as_deref(), Some("Title"));
    }

    #[test]
    fn write_list_delete_roundtrip_and_symlink_rejected() {
        let root = std::env::temp_dir().join(format!("sf-claude-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        write(&root, ".claude/skills/review/SKILL.md", "---\ndescription: Review\n---\n", WriteMode::Create).unwrap();
        write(&root, ".claude/commands/test.md", "Run the tests", WriteMode::Create).unwrap();
        assert!(write(&root, ".claude/commands/test.md", "x", WriteMode::Create).unwrap_err().is::<AlreadyExists>());
        let files = list(&root);
        assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), [".claude/commands/test.md", ".claude/skills/review/SKILL.md"]);
        assert_eq!(files[1].description.as_deref(), Some("Review"));

        write(&root, ".claude/skills/review/scripts/run.sh", "echo ok", WriteMode::Create).unwrap();
        write_bytes(&root, ".claude/skills/review/logo.png", &[0x89, b'P', 0, 1], WriteMode::Create).unwrap();
        let files = list(&root);
        let logo = files.iter().find(|f| f.name == "review/logo.png").unwrap();
        assert!(logo.binary);
        assert!(read(&root, ".claude/skills/review/logo.png").is_err());
        assert!(files.iter().any(|f| f.kind == Kind::SkillFile && f.name == "review/scripts/run.sh"));

        delete(&root, ".claude/skills/review/scripts/run.sh").unwrap();
        assert!(!root.join(".claude/skills/review/scripts").exists());
        delete_skill(&root, "review").unwrap();
        assert!(!root.join(".claude/skills/review").exists());

        // .claude/agents → if linked to a folder outside the project, must not be written
        let outside = root.with_extension("outside");
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join(".claude/agents")).unwrap();
            assert!(write(&root, ".claude/agents/x.md", "x", WriteMode::Overwrite).is_err());
            assert!(!outside.join("x.md").exists());
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

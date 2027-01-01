//! Editing files one by one from the context budget card: the `.md` files in the project's Claude Code
//! auto-memory folder and the read-only global `~/.claude/CLAUDE.md`.
//!
//! Exception for writing to `~/.claude` (CLAUDE.md): writes go only to this project's memory folder,
//! only when the user explicitly presses Save for that file in the UI, and only after a backup is taken
//! under `~/.softwarefactory`. Global files are never written.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use chrono::{DateTime, Utc};

use crate::context_budget::{read_small, regular_meta};
use crate::memory_audit::{backup_files, write_atomic};

const MAX_BYTES: usize = 512 * 1024;
/// Displayed path of the global file in the budget card; the only global file that can be read
pub const GLOBAL_CLAUDE_MD: &str = "~/.claude/CLAUDE.md";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Conflict(pub String);

/// Plain file name in the memory folder: no subfolder, hidden file or `..`; only `.md`
fn valid_name(f: &str) -> bool {
    !f.is_empty()
        && f.len() <= 128
        && f.ends_with(".md")
        && !f.starts_with(['.', '-', '~'])
        && !f.contains(['/', '\\'])
        && !f.contains("..")
        && !f.chars().any(char::is_control)
}

/// Validates the name; the memory folder (and the project folder above it) must be a real folder, the
/// target a regular file (not a symlink). Returns the absolute path.
fn resolve(memdir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    if !valid_name(name) {
        bail!("{}", tr!("Geçersiz memory dosyası adı: {name}", "Invalid memory file name: {name}"));
    }
    for dir in [memdir.parent(), Some(memdir)].into_iter().flatten() {
        let ok = std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
        if !ok {
            bail!("{}", tr!("Memory klasörü bulunamadı ya da gerçek bir klasör değil", "The memory folder is missing or not a real folder"));
        }
    }
    let abs = memdir.join(name);
    if regular_meta(&abs).is_none() {
        bail!("{}", tr!("{name} düzenli bir dosya değil (yok ya da sembolik bağlantı)", "{name} is not a regular file (missing or a symbolic link)"));
    }
    Ok(abs)
}

fn read_text(abs: &Path, name: &str) -> anyhow::Result<String> {
    let meta = regular_meta(abs).with_context(|| tr!("{name} okunamadı", "Could not read {name}"))?;
    anyhow::ensure!(meta.len() as usize <= MAX_BYTES, "{}", tr!("Dosya düzenlenemeyecek kadar büyük", "File is too large to edit"));
    read_small(abs, &meta).with_context(|| tr!("{name} okunamadı", "Could not read {name}"))
}

pub fn read(memdir: &Path, name: &str) -> anyhow::Result<String> {
    let abs = resolve(memdir, name)?;
    read_text(&abs, name)
}

/// Writes the single file the user approved: backup first, then atomic write.
/// If `expected` is given, returns `Conflict` if the file changed since it was opened. Returns the
/// backup folder.
pub fn write(memdir: &Path, backup_root: &Path, name: &str, content: &str, expected: Option<&str>, now: DateTime<Utc>) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(content.len() <= MAX_BYTES, "{}", tr!("İçerik çok büyük (en fazla 512 KB)", "Content is too large (max 512 KB)"));
    let abs = resolve(memdir, name)?;
    if let Some(exp) = expected
        && read_text(&abs, name)? != exp
    {
        bail!(Conflict(tr!(
            "{name} siz düzenlerken değişti. Yeniden açıp tekrar deneyin.",
            "{name} changed while you were editing. Reopen it and try again."
        )));
    }
    let label = format!("edit-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let backup = backup_files(memdir, backup_root, &label, now, &[name])?;
    anyhow::ensure!(backup.join(name).is_file(), "{}", tr!("{name} yedeklenemedi", "Could not back up {name}"));
    write_atomic(memdir, name, content.as_bytes())?;
    Ok(backup)
}

/// Returns the global file read-only; only `~/.claude/CLAUDE.md` is accepted.
pub fn read_global(claude_home: &Path, display: &str) -> anyhow::Result<String> {
    if display != GLOBAL_CLAUDE_MD {
        bail!("{}", tr!("Bu global dosya okunamaz", "This global file cannot be read"));
    }
    read_text(&claude_home.join("CLAUDE.md"), display)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_budget::memory_dir;

    struct Env {
        _t: tempfile::TempDir,
        home: PathBuf,
        mem: PathBuf,
        backups: PathBuf,
    }

    fn env() -> Env {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("claude-home");
        let mem = memory_dir(&home, &t.path().join("proj"));
        std::fs::create_dir_all(&mem).unwrap();
        std::fs::write(mem.join("MEMORY.md"), "- [A](a.md) — a\n").unwrap();
        std::fs::write(mem.join("a.md"), "old\n").unwrap();
        std::fs::write(home.join("CLAUDE.md"), "global\n").unwrap();
        let backups = t.path().join("data/memory-backups/pid");
        Env { _t: t, home, mem, backups }
    }

    #[test]
    fn write_backs_up_then_writes() {
        let e = env();
        let now = Utc::now();
        let b = write(&e.mem, &e.backups, "a.md", "new\n", Some("old\n"), now).unwrap();
        assert!(b.starts_with(&e.backups));
        assert_eq!(std::fs::read_to_string(b.join("a.md")).unwrap(), "old\n");
        assert_eq!(std::fs::read_to_string(e.mem.join("a.md")).unwrap(), "new\n");
        assert_eq!(read(&e.mem, "a.md").unwrap(), "new\n");

        // MEMORY.md can be edited too; every save gets its own backup folder
        let b2 = write(&e.mem, &e.backups, "MEMORY.md", "- [A](a.md) — b\n", None, now).unwrap();
        assert_ne!(b, b2);
        assert_eq!(std::fs::read_to_string(b2.join("MEMORY.md")).unwrap(), "- [A](a.md) — a\n");
        // No temp file is left behind
        assert!(std::fs::read_dir(&e.mem).unwrap().flatten().all(|x| !x.file_name().to_string_lossy().ends_with(".sf-tmp")));
    }

    #[test]
    fn stale_edit_is_a_conflict_and_writes_nothing() {
        let e = env();
        let err = write(&e.mem, &e.backups, "a.md", "new", Some("other"), Utc::now()).unwrap_err();
        assert!(err.is::<Conflict>());
        assert_eq!(std::fs::read_to_string(e.mem.join("a.md")).unwrap(), "old\n");
        assert!(!e.backups.exists());
    }

    #[test]
    fn traversal_and_bad_names_rejected() {
        let e = env();
        std::fs::write(e.mem.parent().unwrap().join("x.md"), "outside").unwrap();
        for bad in [
            "../x.md", "..", "../../CLAUDE.md", "sub/a.md", "sub\\a.md", ".hidden.md", "a.txt", "a.md/", "",
            "/etc/passwd.md", "a..md", "~/.claude/CLAUDE.md", "a\n.md",
        ] {
            assert!(read(&e.mem, bad).is_err(), "read {bad:?}");
            assert!(write(&e.mem, &e.backups, bad, "x", None, Utc::now()).is_err(), "write {bad:?}");
        }
        assert_eq!(std::fs::read_to_string(e.mem.parent().unwrap().join("x.md")).unwrap(), "outside");
        // A file that does not exist is not created
        assert!(write(&e.mem, &e.backups, "new.md", "x", None, Utc::now()).is_err());
        assert!(!e.mem.join("new.md").exists());
        assert!(!e.backups.exists());
    }

    #[test]
    fn global_paths_rejected_for_write_and_only_claude_md_readable() {
        let e = env();
        // A global file cannot be written through the memory API (by name or absolute path)
        let abs = e.home.join("CLAUDE.md").to_string_lossy().into_owned();
        for g in [GLOBAL_CLAUDE_MD, abs.as_str(), "CLAUDE.md"] {
            assert!(write(&e.mem, &e.backups, g, "x", None, Utc::now()).is_err(), "{g}");
        }
        assert_eq!(std::fs::read_to_string(e.home.join("CLAUDE.md")).unwrap(), "global\n");
        assert_eq!(read_global(&e.home, GLOBAL_CLAUDE_MD).unwrap(), "global\n");
        for bad in ["~/.claude/settings.json", "~/.claude/../x", abs.as_str(), "memory/a.md"] {
            assert!(read_global(&e.home, bad).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_rejected() {
        use std::os::unix::fs::symlink;
        let e = env();
        let outside = e.home.join("outside.md");
        std::fs::write(&outside, "outside").unwrap();

        // File symlink
        symlink(&outside, e.mem.join("link.md")).unwrap();
        assert!(read(&e.mem, "link.md").is_err());
        assert!(write(&e.mem, &e.backups, "link.md", "x", None, Utc::now()).is_err());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");

        // The memory folder itself is a symlink
        let real = e.home.join("real-mem");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("b.md"), "b").unwrap();
        let mem2 = e.mem.parent().unwrap().join("memory2");
        symlink(&real, &mem2).unwrap();
        assert!(write(&mem2, &e.backups, "b.md", "x", None, Utc::now()).is_err());
        assert_eq!(std::fs::read_to_string(real.join("b.md")).unwrap(), "b");

        // Global CLAUDE.md is not read if it is a symlink
        std::fs::remove_file(e.home.join("CLAUDE.md")).unwrap();
        symlink(&outside, e.home.join("CLAUDE.md")).unwrap();
        assert!(read_global(&e.home, GLOBAL_CLAUDE_MD).is_err());
        assert!(!e.backups.exists());
    }
}

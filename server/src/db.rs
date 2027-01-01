//! General SQLite layer: opening the connection (WAL, foreign keys, busy wait, 0600 file) and ordered
//! migration with the schema version kept in the `meta` table. For now only the project job memory uses
//! it; SF's other data may move to the same layer later.

use std::path::Path;

use anyhow::{bail, Context};
use rusqlite::{Connection, OptionalExtension};

/// Opens the database: the parent folder is created 0700, the file is set to 0600.
pub fn open(path: &Path) -> anyhow::Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    // The file is created 0600 from the start (no short umask window); SQLite opens the -wal/-shm files
    // with the main file's permissions, so they are 0600 too
    #[cfg(unix)]
    if !path.exists() {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).with_context(|| format!("create {}", path.display()))?;
    }
    let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_millis(5000))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let p = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if p.exists() {
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
            }
        }
    }
    Ok(conn)
}

/// Applies the migration steps after `meta.schema_version` in order, each in its own transaction.
/// Returns the current version. A database newer than the code is not opened.
pub fn migrate(conn: &mut Connection, steps: &[&str]) -> anyhow::Result<u32> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)")?;
    let current: u32 = conn
        .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |r| r.get::<_, String>(0))
        .optional()?
        .map(|v| v.parse().unwrap_or(0))
        .unwrap_or(0);
    let n = steps.len() as u32;
    if current > n {
        bail!("database schema {current} is newer than this build ({n})");
    }
    for (i, step) in steps.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(step).with_context(|| format!("migration step {}", i + 1))?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [(i + 1).to_string()],
        )?;
        tx.commit()?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_applies_in_order_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open(&dir.path().join("x.db")).unwrap();
        let steps = ["CREATE TABLE a (x INTEGER)", "INSERT INTO a VALUES (1)"];
        assert_eq!(migrate(&mut c, &steps).unwrap(), 2);
        assert_eq!(migrate(&mut c, &steps).unwrap(), 2);
        let n: i64 = c.query_row("SELECT count(*) FROM a", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "second step ran once");
    }

    #[test]
    fn newer_schema_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = open(&dir.path().join("x.db")).unwrap();
        c.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL); INSERT INTO meta VALUES ('schema_version','5');").unwrap();
        let err = migrate(&mut c, &["CREATE TABLE a (x)"]).unwrap_err();
        assert!(err.to_string().contains("newer"), "{err}");
    }

    #[test]
    fn open_sets_wal_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/x.db");
        let c = open(&p).unwrap();
        let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(p.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn wal_and_shm_created_later_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.db");
        let c = open(&p).unwrap();
        c.execute_batch("CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1);").unwrap();
        for suffix in ["-wal", "-shm"] {
            let f = std::path::PathBuf::from(format!("{}{suffix}", p.display()));
            assert!(f.exists(), "{suffix}");
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600, "{suffix}");
        }
    }
}

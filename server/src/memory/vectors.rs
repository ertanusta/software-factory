//! Note vectors (`note_vectors`): output of the local embedding model, f32 little-endian. A note with
//! no row, or one produced by another model, is "missing". `store::reindex` deletes the row when the
//! note text changes.

use rusqlite::{params, Connection};

/// Version of the model that produces the vector + transform; if it changes all vectors are regenerated
pub const EMBED_MODEL: &str = "me5-small-q8-b6cac961";
pub const DIM: usize = 384;

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Option<Vec<f32>> {
    (b.len() == DIM * 4).then(|| b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

/// Notes with a missing vector (newest to oldest): (id, text)
pub fn pending(c: &Connection, limit: usize) -> anyhow::Result<Vec<(i64, String)>> {
    let mut st = c.prepare_cached(
        "SELECT n.id, n.text FROM notes n LEFT JOIN note_vectors v ON v.note_id = n.id AND v.model = ?1 WHERE v.note_id IS NULL ORDER BY n.id DESC LIMIT ?2",
    )?;
    Ok(st.query_map(params![EMBED_MODEL, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Writes the vectors. A row is not written if its text changed while the vector was being produced (or
/// the note was deleted). Returns the number of rows written.
pub fn save(c: &Connection, items: &[(i64, String, Vec<f32>)]) -> anyhow::Result<usize> {
    let mut st = c.prepare_cached("INSERT OR REPLACE INTO note_vectors (note_id, model, vec) SELECT id, ?2, ?3 FROM notes WHERE id = ?1 AND text = ?4")?;
    let mut n = 0;
    for (id, text, v) in items {
        if v.len() == DIM {
            n += st.execute(params![id, EMBED_MODEL, to_blob(v), text])?;
        }
    }
    Ok(n)
}

/// Similarity to `q` of the notes passing the `where_sql` filter (`n` = `notes`, `?1` = job id),
/// largest to smallest. Vectors are unit length, so a dot product is enough.
pub fn similar(c: &Connection, q: &[f32], where_sql: &str, job: &str) -> anyhow::Result<Vec<(i64, f32)>> {
    let mut st = c.prepare(&format!("SELECT n.id, v.vec FROM note_vectors v JOIN notes n ON n.id = v.note_id WHERE v.model = ?2 AND {where_sql}"))?;
    let rows = st.query_map(params![job, EMBED_MODEL], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
    let mut out = vec![];
    for row in rows {
        let (id, blob) = row?;
        if let Some(v) = from_blob(&blob) {
            out.push((id, v.iter().zip(q).map(|(a, b)| a * b).sum::<f32>()));
        }
    }
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::memory::store::tests::{conn, note};
    use crate::memory::store::{delete_note, insert_note, update_note, NotePatch, NoteKind, Origin};
    use chrono::Utc;

    /// `a` on axis `axis`, the rest on the next axis: unit vector
    pub fn unit(axis: usize, a: f32) -> Vec<f32> {
        let mut v = vec![0.0; DIM];
        v[axis] = a;
        v[axis + 1] = (1.0 - a * a).sqrt();
        v
    }

    fn add(c: &Connection, text: &str) -> i64 {
        insert_note(c, &note(NoteKind::Pitfall, text, &[], None, Origin::Auto), Utc::now()).unwrap()
    }

    #[test]
    fn vector_roundtrip() {
        let (_d, c) = conn();
        let (a, b) = (add(&c, "first note"), add(&c, "second note"));
        assert_eq!(pending(&c, 10).unwrap(), vec![(b, "second note".into()), (a, "first note".into())]);
        assert_eq!(save(&c, &[(a, "first note".into(), unit(0, 0.9)), (b, "second note".into(), unit(0, 1.0))]).unwrap(), 2);
        assert!(pending(&c, 10).unwrap().is_empty());
        let r = similar(&c, &unit(0, 1.0), "(?1 = '' OR n.job_id <> ?1)", "").unwrap();
        assert_eq!(r.iter().map(|x| x.0).collect::<Vec<_>>(), vec![b, a]);
        assert!((r[1].1 - 0.9).abs() < 1e-6);
    }

    #[test]
    fn edited_note_is_pending_again() {
        let (_d, c) = conn();
        let a = add(&c, "first note");
        save(&c, &[(a, "first note".into(), unit(0, 1.0))]).unwrap();
        update_note(&c, a, &NotePatch { text: Some("changed note".into()), ..Default::default() }, Utc::now()).unwrap();
        assert_eq!(pending(&c, 10).unwrap(), vec![(a, "changed note".into())]);
    }

    #[test]
    fn stale_text_is_not_saved() {
        let (_d, c) = conn();
        let a = add(&c, "first note");
        update_note(&c, a, &NotePatch { text: Some("changed note".into()), ..Default::default() }, Utc::now()).unwrap();
        assert_eq!(save(&c, &[(a, "first note".into(), unit(0, 1.0)), (99, "x".into(), unit(0, 1.0))]).unwrap(), 0);
        assert_eq!(save(&c, &[(a, "changed note".into(), vec![1.0; 3])]).unwrap(), 0, "wrong dimension");
        assert_eq!(pending(&c, 10).unwrap().len(), 1);
    }

    #[test]
    fn other_model_is_pending() {
        let (_d, c) = conn();
        let a = add(&c, "first note");
        save(&c, &[(a, "first note".into(), unit(0, 1.0))]).unwrap();
        c.execute("UPDATE note_vectors SET model = 'old'", []).unwrap();
        assert_eq!(pending(&c, 10).unwrap().len(), 1);
        assert!(similar(&c, &unit(0, 1.0), "?1 = ?1", "").unwrap().is_empty());
        assert_eq!(save(&c, &[(a, "first note".into(), unit(0, 1.0))]).unwrap(), 1, "replaces the old row");
    }

    #[test]
    fn deleted_note_drops_vector() {
        let (_d, c) = conn();
        let a = add(&c, "first note");
        save(&c, &[(a, "first note".into(), unit(0, 1.0))]).unwrap();
        delete_note(&c, a).unwrap();
        assert_eq!(c.query_row("SELECT count(*) FROM note_vectors", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
}

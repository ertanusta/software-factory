//! Search measurement with real models (run by hand; the models must be installed):
//! `cargo test --release real_models_eval -- --ignored --nocapture`
//! `SF_MEMORY_EVAL`: another set in the same format (e.g. real project notes). `SF_DATA_DIR`: the SF
//! data folder where the models are installed.

use chrono::Utc;
use serde::Deserialize;

use super::local_models::LocalModels;
use super::store::{self, NoteKind, Origin};
use super::{search, testutil, Memory};

#[derive(Deserialize)]
struct Set {
    notes: Vec<String>,
    questions: Vec<Question>,
}

#[derive(Deserialize)]
struct Question {
    q: String,
    /// Position of the correct note within `notes`
    note: i64,
}

#[tokio::test]
#[ignore = "needs the installed models"]
async fn real_models_eval() {
    let raw = std::env::var("SF_MEMORY_EVAL").map(|p| std::fs::read_to_string(p).unwrap()).unwrap_or_else(|_| include_str!("eval_set.json").into());
    let set: Set = serde_json::from_str(&raw).unwrap();
    let local = LocalModels::new(crate::agent::runner::server_data_dir().join("local-models"));
    assert!(local.ready(), "models are not installed");
    let d = tempfile::tempdir().unwrap();
    let on = Memory::with_local(d.path(), testutil::cfg("/nonexistent"), local);
    let off = testutil::mem(d.path());
    let notes = set.notes.clone();
    on.with("p", move |c| {
        for (i, t) in notes.iter().enumerate() {
            store::insert_note(c, &store::tests::note(NoteKind::Pitfall, t, &[], Some(&i.to_string()), Origin::Auto), Utc::now())?;
        }
        Ok(())
    })
    .await
    .unwrap();

    let mut top5 = vec![];
    for (name, m) in [("without models", &off), ("with models", &on)] {
        let (mut one, mut five) = (0, 0);
        let start = std::time::Instant::now();
        for x in &set.questions {
            let (_, r) = m.find("p", search::Query { text: x.q.clone(), ..Default::default() }).await.unwrap();
            let at = r.iter().position(|s| s.note.id == x.note + 1);
            one += (at == Some(0)) as usize;
            five += at.is_some_and(|i| i < 5) as usize;
            if at.is_none_or(|i| i >= 5) {
                println!("  {name}: not in top 5: {}", x.q);
            }
        }
        println!("{name}: top 1 {one}/{n}, top 5 {five}/{n}, {:?} per question", start.elapsed() / set.questions.len() as u32, n = set.questions.len());
        top5.push(five);
    }
    assert!(top5[1] >= top5[0], "the models made search worse");
}

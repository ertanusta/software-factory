# Local semantic search and reranking in memory: design

Date: 2026-12-29

Builds on: [project-memory.md](project-memory.md) §7 and §10/1.

## Purpose

Find the right note even when the note and the question use different words (or the question is in
Turkish). This pipeline was measured in an earlier project and found useful; the same two models move
to SF the same way (llama.cpp).

**Goals:** semantic search with `multilingual-e5-small`, reranking with `bge-reranker-v2-m3`; vectors
in the project's SQLite file; one-button install from General settings; measurement with and without
the models.

**Non-goals:** separate vector database, GPU tuning, model choice, automatic install, Intel Mac
package.

**Counts as failure:** search returning an error when the models are missing or crash; only
semantically close notes reaching the agent when Haiku does not answer; the archive fallback dying;
an unverified file being run.

## Approaches

1. **llama.cpp side process (chosen):** same as the earlier project; prebuilt packages; a crash does
   not affect SF.
2. Embedding the model in the Rust binary (ONNX/candle): no extra process; build and distribution get
   heavier, and it drifts from the measured pipeline.
3. Ollama: makes the user install a separate program; its reranker support does not suit this job.

## Trial results (Apple Silicon, 20 notes, 20 questions + 2 unrelated questions)

- Startup ~1 s; vectors for 20 notes 0.42 s; reranking 20 notes 0.7 s on average; memory 297 + 775 MB.
- Right note in the top 5: 20/20 with both models. In first place: e5 11, reranker 15.
- e5 similarities are packed into 0.78–0.87, 0.81–0.83 even for an unrelated question; the right note
  is at most 0.021 behind the top. The reranker score is a raw logit and overlaps with unrelated ones.
  **Neither absolute score can be a threshold**, they only give an order.
- Input over 2048 tokens returns 400; input is shortened beforehand.
- `cstr/multilingual-e5-small-GGUF` does not open in llama.cpp; the `TwinSunsLLC` conversion works.

## Search

```
file + word + meaning → ≤40 candidates → score → first 20 → reranker → 2 per job, at most 8 → Haiku ≤3
```

- **Semantic score:** `2.5 × (1 − (top − similarity) / 0.06)`; a note more than 0.06 from the top is
  not a candidate, at most 20 candidates.
- **Reranking** decides the order, it does not change `score`. The best 2 notes with an exact file
  match do not drop off the shortlist.
- **If Haiku fails,** only notes whose non-semantic score (file + word, with multipliers) passes
  `MIN_SCORE` are returned.
- **Archive:** if none of the active candidates passes the threshold on non-semantic score, at most 3
  notes that pass by file/word are added to the list from the archive (active ones drop to 5). There
  is no semantic search in the archive.
- Agent search, and the "similar notes" of distilling and seeding, use the same path. Panel search
  uses meaning but does not rerank.

## Storage

`note_vectors(note_id, model, vec)`: f32 little-endian, deleted when the note is deleted. When the
note text changes the row is dropped and regenerated; when the model id changes the old row counts as
missing. Missing ones are completed just before a search (at most 32) and in the memory scheduler;
since Claude is not used, this also runs while SF is busy.

## Install and process

- Location: `<SF_DATA_DIR>/local-models/`. llama.cpp `b13805`; models from a pinned revision. The size
  and SHA-256 of every file are in the code; a file that does not match is deleted and not run. A
  completed file is not downloaded again.
- Supported: macOS arm64, Linux x64/arm64. On others the card states why, and search continues without
  the models.
- Servers start on first need on a free port on 127.0.0.1 with a random API key; after 5 idle minutes
  the model is unloaded from memory. If SF crashes, the leftover process is stopped at the next start
  after checking pid + binary path.
- A server that cannot start is not retried for 60 s; search continues without the models meanwhile.

## Measurement

The repo has a 20-note trial set; a manually run test prints the top-1 and top-5 rates with and
without the models. A set prepared from real project notes can be given with `SF_MEMORY_EVAL`.

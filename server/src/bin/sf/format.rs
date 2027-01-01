//! Pure formatters and stdin parsers. Output is short, plain and English.

use serde_json::{Value, json};

use crate::client::CliError;

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn stage_phase(v: &Value) -> String {
    match v.get("phase").and_then(Value::as_str) {
        Some(p) => format!("{}/{}", s(v, "stage"), p),
        None => s(v, "stage").to_string(),
    }
}

pub fn format_status(v: &Value) -> String {
    let mut lines = vec![format!("{} {}", s(v, "key"), s(v, "title"))];
    let mut meta = format!("stage: {}   state: {}", stage_phase(v), s(v, "state"));
    if let Some(slot) = v.get("slot").and_then(Value::as_str) {
        meta.push_str(&format!("   slot: {slot}"));
    }
    if let Some(branch) = v.get("branch").and_then(Value::as_str) {
        meta.push_str(&format!("   branch: {branch}"));
    }
    lines.push(meta);
    let done = v.get("tasksDone").and_then(Value::as_u64).unwrap_or(0);
    let total = v.get("tasksTotal").and_then(Value::as_u64).unwrap_or(0);
    match v.get("activeTask").filter(|t| !t.is_null()) {
        Some(t) => lines.push(format!("task: {} {} ({done}/{total} done)", s(t, "key"), s(t, "title"))),
        None if total > 0 => lines.push(format!("tasks: {done}/{total} done")),
        None => {}
    }
    let unanswered = v.get("unanswered").and_then(Value::as_u64).unwrap_or(0);
    if unanswered > 0 {
        lines.push(format!("unanswered questions: {unanswered}"));
    }
    let note = s(v, "note");
    if !note.is_empty() {
        lines.push(format!("note: {note}"));
    }
    lines.join("\n")
}

pub fn format_tasks(v: &Value) -> String {
    let Some(list) = v.as_array().filter(|l| !l.is_empty()) else { return "no tasks".into() };
    list.iter()
        .map(|t| {
            let mark = match s(t, "state") {
                "done" => "[x]",
                "active" => "[>]",
                "failed" => "[!]",
                _ => "[ ]",
            };
            let deps: Vec<&str> = t.get("dependsOn").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let after = if deps.is_empty() { String::new() } else { format!(" (after {})", deps.join(", ")) };
            format!("{mark} {} {}{after}", s(t, "key"), s(t, "title"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// First line `KEY title`, blank line, then the plan as is.
pub fn format_task(v: &Value) -> String {
    if v.is_null() {
        return "no tasks left".into();
    }
    let mut out = format!("{} {}\n\n{}", s(v, "key"), s(v, "title"), s(v, "plan"));
    let pages: Vec<&str> = v.get("wiki").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if !pages.is_empty() {
        out.push_str("\n\n---\nProject wiki, pages from earlier jobs about the files of this task. They are hints to save you searching: the plan, the code and the project rules win.\n\n");
        out.push_str(&pages.join("\n"));
    }
    out
}

fn clip(text: &str, max: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    format!("{}…", t.chars().take(max).collect::<String>())
}

/// `sf job show`: request text, acceptance criteria and answered questions (shortened).
pub fn format_job(v: &Value) -> String {
    let mut lines = vec![format!("{} {}", s(v, "key"), s(v, "title")), format!("stage: {}   state: {}", stage_phase(v), s(v, "state"))];
    let req = v.get("requirement").cloned().unwrap_or(Value::Null);
    let text = s(&req, "text");
    if !text.is_empty() {
        lines.push(format!("requirement: {}", clip(text, 600)));
    }
    let criteria: Vec<&str> = req.get("criteria").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    for c in criteria.iter().take(5) {
        lines.push(format!("- {}", clip(c, 160)));
    }
    if criteria.len() > 5 {
        lines.push(format!("(+{} more criteria; use --json)", criteria.len() - 5));
    }
    let answered: Vec<&Value> = v.get("questions").and_then(Value::as_array).map(|a| a.iter().filter(|q| q.get("answer").is_some_and(|x| !x.is_null())).collect()).unwrap_or_default();
    for q in answered.iter().take(3) {
        let ans: Vec<&str> = q.get("answer").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        lines.push(format!("Q: {} -> {}", clip(s(q, "question"), 120), clip(&ans.join(", "), 120)));
    }
    if answered.len() > 3 {
        lines.push(format!("(+{} more answers; use --json)", answered.len() - 3));
    }
    if let Some(spec) = v.get("spec").and_then(Value::as_str).filter(|x| !x.is_empty()) {
        lines.push(format!("spec: {} chars (use --json to read)", spec.chars().count()));
    }
    lines.join("\n")
}

/// `KEY  stage/phase  state  slot:x  title`, one line per job.
pub fn format_jobs(v: &Value) -> String {
    let Some(list) = v.as_array().filter(|l| !l.is_empty()) else { return "no jobs".into() };
    list.iter()
        .map(|j| {
            let slot = j.get("slot").and_then(Value::as_str).unwrap_or("-");
            format!("{}  {}  {}  slot:{}  {}", s(j, "key"), stage_phase(j), s(j, "state"), slot, s(j, "title"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn secs(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}

/// `sf test` output. On failure (`ok` false) the caller makes the exit code 1.
pub fn format_test(v: &Value) -> String {
    let ms = v.get("durationMs").and_then(Value::as_u64).unwrap_or(0);
    let tail = s(v, "tail");
    let mut out = if v.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        format!("tests passed ({})", secs(ms))
    } else if v.get("timedOut").and_then(Value::as_bool).unwrap_or(false) {
        format!("tests TIMED OUT after {}s", (ms as f64 / 1000.0).round() as u64)
    } else {
        let code = v.get("exitCode").and_then(Value::as_i64).map_or("?".to_string(), |c| c.to_string());
        format!("tests FAILED (exit {code}, {})", secs(ms))
    };
    if !tail.is_empty() && !v.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        out.push_str("\n\n");
        out.push_str(tail);
    }
    out
}

/// `sf commit`: one line per repo.
pub fn format_commit(v: &Value) -> String {
    let Some(list) = v.as_array().filter(|l| !l.is_empty()) else { return "no repositories".into() };
    list.iter()
        .map(|r| match r.get("hash").and_then(Value::as_str) {
            Some(h) => format!("{}: {h}", s(r, "repo")),
            None => format!("{}: nothing to commit", s(r, "repo")),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `HTTP 200 (12 ms)`, headers, blank line, body; `[truncated]` if it was cut.
/// `memory_search` result: if there are no notes, says that this is a normal answer
pub fn format_memory(v: &Value) -> String {
    let notes = v["notes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let remaining = v["remaining"].as_u64().unwrap_or(0);
    if notes.is_empty() {
        return format!("No relevant past notes. That is a normal answer; continue without memory. Searches left: {remaining}.");
    }
    let mut out = String::new();
    for n in notes {
        let s = |k: &str| n[k].as_str().unwrap_or("");
        let from = n["job"].as_str().map(|j| format!(" (from {j})")).unwrap_or_default();
        let archive = if n["fromArchive"].as_bool() == Some(true) { " (from archive)" } else { "" };
        out.push_str(&format!("{} [{}]{from}{archive} {}\n", s("id"), s("kind"), s("text")));
        let files: Vec<&str> = n["files"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        if !files.is_empty() {
            out.push_str(&format!("  files: {}\n", files.join(", ")));
        }
        if let Some(w) = n["warning"].as_str() {
            out.push_str(&format!("  warning: {w}\n"));
        }
    }
    out.push_str(&format!("Mark each note with memory_feedback. Searches left: {remaining}."));
    out
}

pub fn format_http(v: &Value) -> String {
    let mut out = format!("HTTP {} ({} ms)", v.get("status").and_then(Value::as_u64).unwrap_or(0), v.get("ms").and_then(Value::as_u64).unwrap_or(0));
    for h in v.get("headers").and_then(Value::as_array).into_iter().flatten() {
        out.push_str(&format!("\n{}: {}", h[0].as_str().unwrap_or(""), h[1].as_str().unwrap_or("")));
    }
    out.push_str("\n\n");
    out.push_str(s(v, "body"));
    if v.get("truncated").and_then(Value::as_bool).unwrap_or(false) {
        out.push_str("\n[truncated]");
    }
    out
}

/// `sf app status|start|restart`
pub fn format_app(v: &Value, now: chrono::DateTime<chrono::Utc>) -> String {
    if v.is_null() {
        return "app not running".into();
    }
    let up = v
        .get("startedAt")
        .and_then(Value::as_str)
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| format!(", up {}", age(now - t.with_timezone(&chrono::Utc))))
        .unwrap_or_default();
    format!("app running at {} (pid {}{up})", s(v, "url"), v.get("pid").and_then(Value::as_u64).unwrap_or(0))
}

/// `14m`, `2h05m`, `30s`
fn age(d: chrono::Duration) -> String {
    let secs = d.num_seconds().max(0);
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        _ => format!("{}h{:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// `sf slots`: one line per slot.
pub fn format_slots(v: &Value, now: chrono::DateTime<chrono::Utc>) -> String {
    let Some(list) = v.as_array().filter(|l| !l.is_empty()) else { return "no slots".into() };
    list.iter()
        .map(|sl| {
            let head = format!("{}  {}", s(sl, "id"), s(sl, "name"));
            let Some(lease) = sl.get("lease").filter(|l| !l.is_null()) else { return format!("{head}  free") };
            let mut line = format!("{head}  {}  {}", s(lease, "status"), s(lease, "jobKey"));
            if let Some(t) = lease.get("acquiredAt").and_then(Value::as_str).and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()) {
                line.push_str(&format!("  {}", age(now - t.with_timezone(&chrono::Utc))));
            }
            if let Some(app) = sl.get("app").filter(|a| !a.is_null()) {
                line.push_str(&format!("  app:{}", s(app, "url")));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Questions from stdin: an array or `{questions:[…]}`. Returns the body to send to the server.
pub fn parse_questions(stdin: &str) -> Result<Value, CliError> {
    if stdin.trim().is_empty() {
        return Err(CliError::Usage("stdin is empty: pipe a JSON array of questions".into()));
    }
    let v: Value = serde_json::from_str(stdin).map_err(|e| CliError::Usage(format!("invalid JSON on stdin: {e}")))?;
    match v {
        Value::Array(_) => Ok(json!({ "questions": v })),
        Value::Object(ref o) if o.get("questions").is_some_and(Value::is_array) => Ok(v),
        _ => Err(CliError::Usage("invalid JSON on stdin: expected an array or {\"questions\": [...]}".into())),
    }
}

/// stdin for `sf answer`: `[{id, answer:[…]}]` → `{answers:[…]}`.
pub fn parse_answers(stdin: &str) -> Result<Value, CliError> {
    if stdin.trim().is_empty() {
        return Err(CliError::Usage("stdin is empty: pipe a JSON array of {id, answer}".into()));
    }
    let v: Value = serde_json::from_str(stdin).map_err(|e| CliError::Usage(format!("invalid JSON on stdin: {e}")))?;
    match v {
        Value::Array(_) => Ok(json!({ "answers": v })),
        Value::Object(ref o) if o.get("answers").is_some_and(Value::is_array) => Ok(v),
        _ => Err(CliError::Usage("invalid JSON on stdin: expected an array or {\"answers\": [...]}".into())),
    }
}

/// Rejects empty (whitespace only) stdin; returns the body as is.
pub fn require_body(stdin: &str, what: &str) -> Result<String, CliError> {
    if stdin.trim().is_empty() {
        return Err(CliError::Usage(format!("{what} is empty: pipe it on stdin")));
    }
    Ok(stdin.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_is_compact() {
        let v = json!({
            "key": "SF-12", "title": "Bulk invoice approval", "stage": "development", "state": "running",
            "phase": "review", "note": "Reviewing changes", "slot": "b", "branch": "sf/sf-12",
            "activeTask": { "key": "SF-12-2", "title": "ERP queue" },
            "tasksDone": 2, "tasksTotal": 3, "unanswered": 0
        });
        let out = format_status(&v);
        assert_eq!(
            out,
            "SF-12 Bulk invoice approval\nstage: development/review   state: running   slot: b   branch: sf/sf-12\ntask: SF-12-2 ERP queue (2/3 done)\nnote: Reviewing changes"
        );
        assert!(out.lines().count() <= 15);
    }

    #[test]
    fn task_list_markers() {
        let v = json!([
            { "key": "SF-12-1", "title": "Multi-select list", "state": "done", "dependsOn": [] },
            { "key": "SF-12-2", "title": "ERP queue", "state": "active", "dependsOn": [] },
            { "key": "SF-12-3", "title": "Permission check", "state": "todo", "dependsOn": ["SF-12-2"] }
        ]);
        assert_eq!(format_tasks(&v), "[x] SF-12-1 Multi-select list\n[>] SF-12-2 ERP queue\n[ ] SF-12-3 Permission check (after SF-12-2)");
    }

    #[test]
    fn task_detail_and_none() {
        let v = json!({ "key": "SF-12-2", "title": "ERP queue", "plan": "## Plan\n- a" });
        assert_eq!(format_task(&v), "SF-12-2 ERP queue\n\n## Plan\n- a");
        assert_eq!(format_task(&Value::Null), "no tasks left");
        let mut w = v.clone();
        w["wiki"] = json!(["# Refunds\n", "# Orders\n"]);
        let text = format_task(&w);
        assert!(text.starts_with(&format_task(&v)) && text.contains("code and the project rules win") && text.ends_with("# Refunds\n\n# Orders\n"), "{text}");
    }

    #[test]
    fn parse_questions_accepts_array_and_object() {
        let arr = parse_questions(r#"[{"question":"a?"}]"#).unwrap();
        assert_eq!(arr["questions"][0]["question"], "a?");
        let obj = parse_questions(r#"{"questions":[{"question":"b?"}]}"#).unwrap();
        assert_eq!(obj["questions"][0]["question"], "b?");
    }

    #[test]
    fn parse_questions_rejects_bad_json() {
        let e = parse_questions("{not json").unwrap_err();
        assert_eq!(e.exit_code(), 1);
        assert!(e.message().starts_with("invalid JSON on stdin: "), "{}", e.message());
        assert!(parse_questions("42").is_err());
    }

    #[test]
    fn empty_stdin_is_rejected() {
        assert!(require_body("  \n", "spec").is_err());
        assert!(parse_questions("").is_err());
        assert_eq!(require_body("# x\n", "spec").unwrap(), "# x\n");
    }

    #[test]
    fn test_summary_lines() {
        let ok = json!({ "ok": true, "exitCode": 0, "durationMs": 12_300, "timedOut": false, "tail": "" });
        assert_eq!(format_test(&ok), "tests passed (12.3s)");
        let bad = json!({ "ok": false, "exitCode": 1, "durationMs": 8_100, "timedOut": false, "tail": "FAIL a\nFAIL b" });
        assert_eq!(format_test(&bad), "tests FAILED (exit 1, 8.1s)\n\nFAIL a\nFAIL b");
        let slow = json!({ "ok": false, "exitCode": null, "durationMs": 900_020, "timedOut": true, "tail": "..." });
        assert_eq!(format_test(&slow), "tests TIMED OUT after 900s\n\n...");
    }

    #[test]
    fn commit_lines() {
        let v = json!([{ "repo": "web", "hash": "a1b2c3d" }, { "repo": "api", "hash": null }]);
        assert_eq!(format_commit(&v), "web: a1b2c3d\napi: nothing to commit");
    }

    #[test]
    fn slots_lines() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let v = json!([
            { "id": "a", "name": "Slot A", "maxMinutes": null, "lease": null, "app": null },
            { "id": "b", "name": "Slot B", "maxMinutes": 120,
              "lease": { "slotId": "b", "jobKey": "SF-12", "status": "busy", "acquiredAt": "2026-12-08T11:46:00Z" },
              "app": { "pid": 5, "url": "http://localhost:5110", "port": 5110, "startedAt": "2026-12-08T11:50:00Z" } }
        ]);
        assert_eq!(format_slots(&v, now), "a  Slot A  free\nb  Slot B  busy  SF-12  14m  app:http://localhost:5110");
        assert_eq!(format_app(&v[1]["app"], now), "app running at http://localhost:5110 (pid 5, up 10m)");
        assert_eq!(format_app(&Value::Null, now), "app not running");
    }

    #[test]
    fn http_output_is_compact() {
        let v = json!({ "status": 200, "ms": 12, "headers": [["content-type", "text/plain"]], "body": "hi", "truncated": true });
        assert_eq!(format_http(&v), "HTTP 200 (12 ms)\ncontent-type: text/plain\n\nhi\n[truncated]");
    }

    #[test]
    fn jobs_one_line_each() {
        let v = json!([
            { "key": "SF-12", "title": "Bulk invoice approval", "stage": "development", "phase": "review", "state": "running", "slot": "b" },
            { "key": "SF-13", "title": "Second", "stage": "analysis", "state": "waiting", "slot": null },
            { "key": "SF-14", "title": "Third", "stage": "done", "state": "done" }
        ]);
        let out = format_jobs(&v);
        assert_eq!(out.lines().count(), 3);
        assert_eq!(out.lines().next().unwrap(), "SF-12  development/review  running  slot:b  Bulk invoice approval");
        assert_eq!(format_jobs(&json!([])), "no jobs");
    }

    #[test]
    fn format_memory_empty_and_list() {
        let empty = format_memory(&json!({ "notes": [], "remaining": 1 }));
        assert!(empty.starts_with("No relevant past notes"), "{empty}");
        let v = json!({ "remaining": 0, "notes": [
            { "id": "M-12", "kind": "pitfall", "text": "Totals use minor units.", "files": ["a.rs", "web:src/x.ts"], "job": "SF-7", "warning": null, "fromArchive": false },
            { "id": "M-3", "kind": "decision", "text": "Old rule.", "files": [], "job": null, "warning": "Suspect: verify.", "fromArchive": true }
        ]});
        let t = format_memory(&v);
        assert!(t.contains("M-12 [pitfall] (from SF-7) Totals use minor units.\n  files: a.rs, web:src/x.ts\n"), "{t}");
        assert!(t.contains("M-3 [decision] (from archive) Old rule.\n  warning: Suspect: verify.\n"), "{t}");
        assert!(t.ends_with("Mark each note with memory_feedback. Searches left: 0."));
    }
}

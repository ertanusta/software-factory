//! `sf mcp`: stdio MCP server for agent sessions (JSON-RPC 2.0, one message per line).
//! Long content (questions, spec, plan) arrives as tool arguments without going through a Bash command
//! line, so shell parsing and the permission check are out of the picture. Tool definitions and results are
//! kept short: each stage sees only its own tools.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

use crate::client::{Client, CliError};
use crate::format;

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Stage {
    Analysis,
    Planning,
    Development,
    Test,
    Chain,
}

const A: u8 = 1;
const P: u8 = 2;
const D: u8 = 4;
const T: u8 = 8;
const C: u8 = 16;

impl Stage {
    fn bit(self) -> u8 {
        match self {
            Stage::Analysis => A,
            Stage::Planning => P,
            Stage::Development => D,
            Stage::Test => T,
            Stage::Chain => C,
        }
    }
}

struct Tool {
    name: &'static str,
    stages: u8,
    description: &'static str,
    schema: fn() -> Value,
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required, "additionalProperties": false })
}

fn none() -> Value {
    obj(json!({}), &[])
}

fn ask_schema() -> Value {
    let option = obj(
        json!({
            "label": { "type": "string", "description": "Short answer text" },
            "detail": { "type": "string", "description": "One sentence on what this choice implies" },
            "recommended": { "type": "boolean" }
        }),
        &["label"],
    );
    let question = obj(
        json!({
            "topic": { "type": "string", "description": "2-4 word heading" },
            "question": { "type": "string" },
            "why": { "type": "string", "description": "Why the answer matters, one sentence" },
            "options": { "type": "array", "items": option, "description": "2-4 options; mark at most one recommended" },
            "multi": { "type": "boolean", "description": "Allow several options" }
        }),
        &["question", "options"],
    );
    obj(
        json!({
            "questions": { "type": "array", "items": question, "minItems": 1, "maxItems": 5 },
            "handoff": { "type": "string", "description": "Handoff note, markdown, at most 40 lines: goal, decisions so far, current state, files touched, next step, open risks. A fresh session may resume from this note alone." }
        }),
        &["questions", "handoff"],
    )
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "job_show",
        stages: P | D | T | C,
        description: "Show the job: requirement, criteria, answered questions, tasks progress and the spec.",
        schema: none,
    },
    Tool {
        name: "ask",
        stages: A | P | D | T | C,
        description: "Ask the user all open questions at once and save a handoff note. End your turn right after; the answers arrive as the next message.",
        schema: ask_schema,
    },
    Tool {
        name: "spec_set",
        stages: A,
        description: "Save the analysis spec (replaces any previous one).",
        schema: || obj(json!({ "markdown": { "type": "string", "description": "Sections: Scope (behavior B-n, rules R-n), Out of scope, Acceptance criteria (AC-n, each citing the ids it checks), Risks (edge cases E-n), Affected areas" } }), &["markdown"]),
    },
    Tool {
        name: "task_add",
        stages: P,
        description: "Add a plan task. Returns its key.",
        schema: || {
            obj(
                json!({
                    "title": { "type": "string" },
                    "plan": { "type": "string", "description": "Markdown, self-contained: goal and acceptance criteria, files to touch and affected consumers, numbered steps (where, what, example, proving tests), tests and how to run them, not to do, check first" },
                    "depends": { "type": "array", "items": { "type": "string" }, "description": "Keys of the tasks this task depends on: every task whose code, schema or API it builds on, or that changes the same files. Leave independent tasks without dependencies; Software Factory offers to split independent groups into separate jobs." },
                    "after": { "type": "string", "description": "Insert after this task key" }
                }),
                &["title", "plan"],
            )
        },
    },
    Tool {
        name: "task_update",
        stages: P,
        description: "Replace the plan of a task you added.",
        schema: || {
            obj(
                json!({ "key": { "type": "string" }, "plan": { "type": "string", "description": "The complete new plan (same format as task_add)" } }),
                &["key", "plan"],
            )
        },
    },
    Tool {
        name: "task_list",
        stages: P | D | T | C,
        description: "List the plan tasks with their state.",
        schema: none,
    },
    Tool {
        name: "task_show",
        stages: D | T | C,
        description: "Show a task's plan (default: the active task).",
        schema: || obj(json!({ "key": { "type": "string" } }), &[]),
    },
    Tool {
        name: "task_done",
        stages: D,
        description: "Mark a task done (default: the active task).",
        schema: || {
            let list = |d: &str| json!({ "type": "array", "items": { "type": "string" }, "maxItems": 5, "description": d });
            let summary = json!({
                "type": "object",
                "description": "For the person who approves the work without reading code: plain short sentences, at most 300 characters each, screens and buttons as the user sees them, no file or function names, no spec ids",
                "properties": {
                    "changes": list("What is different now"),
                    "checks": list("Where to look, what to do and what should happen"),
                    "cautions": list("Deviations from the plan, what was not tested, required manual steps; empty if none")
                },
                "required": ["changes", "checks", "cautions"]
            });
            obj(
                json!({
                    "key": { "type": "string" },
                    "commit": { "type": "string" },
                    "note": { "type": "string", "description": "Short handoff for the next tasks: new files, changed interfaces, caveats (at most 2 KB)" },
                    "summary": summary
                }),
                &["summary"],
            )
        },
    },
    Tool {
        name: "phase",
        stages: D,
        description: "Report the development sub-step.",
        schema: || obj(json!({ "phase": { "type": "string", "enum": ["dev", "review", "test"] } }), &["phase"]),
    },
    Tool {
        name: "test",
        stages: D | T | C,
        description: "Run the project's tests in this slot. Returns a one-line result, plus the output tail on failure.",
        schema: || obj(json!({ "filter": { "type": "string", "description": "Appended to the test command, e.g. a test name" } }), &[]),
    },
    Tool {
        name: "app",
        stages: D | T | C,
        description: "Control this slot's app instance. status returns its URL.",
        schema: || {
            obj(
                json!({
                    "action": { "type": "string", "enum": ["start", "stop", "restart", "status", "logs"] },
                    "tail": { "type": "integer", "description": "logs: number of lines (default 40, max 400)" }
                }),
                &["action"],
            )
        },
    },
    Tool {
        name: "commit",
        stages: D | C,
        description: "Commit all changes in this slot (one commit per repository).",
        schema: || obj(json!({ "message": { "type": "string" } }), &["message"]),
    },
    Tool {
        name: "note",
        stages: A | P | D | T | C,
        description: "Set a short progress note shown to the user.",
        schema: || obj(json!({ "text": { "type": "string" } }), &["text"]),
    },
    Tool {
        name: "block",
        stages: A | P | D | T | C,
        description: "Stop the job because you cannot make progress, with the reason.",
        schema: || obj(json!({ "reason": { "type": "string" } }), &["reason"]),
    },
    Tool {
        name: "done",
        stages: A | P | D,
        description: "Finish the current stage.",
        schema: none,
    },
    Tool {
        name: "http",
        stages: T,
        description: "Send an HTTP request to one of this slot's app services. Pass a path such as /api/items?x=1, never a full URL; `service` picks a named service from the first message (default: app). Redirects are not followed.",
        schema: || {
            obj(
                json!({
                    "method": { "type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] },
                    "path": { "type": "string", "description": "Path with optional query, starting with /" },
                    "service": { "type": "string", "description": "Named service (default: app)" },
                    "headers": { "type": "object", "additionalProperties": { "type": "string" } },
                    "body": { "type": "string", "description": "Raw request body; set content-type in headers" }
                }),
                &["method", "path"],
            )
        },
    },
    Tool {
        name: "test_report",
        stages: T,
        description: "Report the acceptance test result. Call it exactly once, at the end; this finishes the test stage.",
        schema: || {
            obj(
                json!({
                    "passed": { "type": "boolean", "description": "True if every criterion you could try holds" },
                    "report": { "type": "string", "description": "Markdown: one line per acceptance criterion with pass/fail/not tested and evidence" },
                    "failures": { "type": "array", "items": { "type": "string" }, "description": "One self-contained item per problem: where, steps, expected, actual. Empty when passed." },
                    "untested": {
                        "type": "array",
                        "items": obj(json!({ "what": { "type": "string", "description": "The criterion, with its id" }, "why": { "type": "string", "description": "What is missing to try it" } }), &["what", "why"]),
                        "description": "Criteria you could not try with your tools. Neither a failure nor a pass; the user decides about them."
                    }
                }),
                &["passed", "report", "failures"],
            )
        },
    },
    Tool {
        name: "node_result",
        stages: C,
        description: "Report the result of this chain step. Call it exactly once, at the end.",
        schema: || {
            obj(
                json!({
                    "passed": { "type": "boolean", "description": "True only if the task of this step succeeded" },
                    "summary": { "type": "string", "description": "Markdown: what you did and the evidence" },
                    "failures": { "type": "array", "items": { "type": "string" }, "description": "One self-contained item per problem. Empty when passed." }
                }),
                &["passed", "summary", "failures"],
            )
        },
    },
    Tool {
        name: "permission",
        stages: D | C,
        description: "Internal permission prompt handler used by Claude Code. Never call it yourself.",
        schema: permission_schema,
    },
];

fn permission_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tool_name": { "type": "string" },
            "input": { "type": "object" },
            "tool_use_id": { "type": "string" }
        },
        "required": ["tool_name", "input"]
    })
}

/// Project memory tools: only in sessions opened with `--memory` (Analysis, Planning, fix task)
const MEMORY_TOOLS: &[Tool] = &[
    Tool {
        name: "memory_search",
        stages: A | P | D,
        description: "Search this project's memory of past jobs (pitfalls, decisions, reusable parts, review/test findings). At most 2 calls per session. Notes are hints: verify them against the code; code and project rules win.",
        schema: || {
            obj(
                json!({
                    "question": { "type": "string", "description": "1-2 English sentences: what you are doing and what kind of pitfall or earlier decision you look for" },
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Paths relative to the worktree root that the work touches" },
                    "kinds": { "type": "array", "items": { "type": "string", "enum": ["pitfall", "decision", "summary", "reuse", "review_finding", "test_finding"] }, "description": "Only these note kinds (default: all)" }
                }),
                &["question"],
            )
        },
    },
    Tool {
        name: "memory_feedback",
        stages: A | P | D,
        description: "Mark a note returned by memory_search as useful or irrelevant for this work.",
        schema: || {
            obj(
                json!({
                    "note": { "type": "string", "description": "Note id such as M-12" },
                    "verdict": { "type": "string", "enum": ["useful", "irrelevant"], "description": "useful only if the note actually changed what you did" }
                }),
                &["note", "verdict"],
            )
        },
    },
];

/// Only in Analysis and Planning sessions of a project that has current wiki pages (`--wiki`)
const WIKI_TOOLS: &[Tool] = &[Tool {
    name: "wiki_read",
    stages: A | P,
    description: "Read one page of the project wiki (ids are listed in the first message).",
    schema: || obj(json!({ "page": { "type": "string", "description": "Page id" } }), &["page"]),
}];

/// Optional tool groups of the session
#[derive(Clone, Copy, Default)]
pub struct Extra {
    pub memory: bool,
    pub wiki: bool,
}

/// Request timeout (s) for tests and long work
const SLOW_SECS: u64 = 3600;

/// The stage's tools and the optional groups
fn visible(stage: Stage, extra: Extra) -> impl Iterator<Item = &'static Tool> {
    let memory: &'static [Tool] = if extra.memory { MEMORY_TOOLS } else { &[] };
    let wiki: &'static [Tool] = if extra.wiki { WIKI_TOOLS } else { &[] };
    TOOLS.iter().chain(memory).chain(wiki).filter(move |t| t.stages & stage.bit() != 0)
}

pub fn tools_for(stage: Stage, extra: Extra) -> Vec<Value> {
    visible(stage, extra)
        .map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": (t.schema)() }))
        .collect()
}

fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

fn need<'a>(args: &'a Value, key: &str) -> Result<&'a str, CliError> {
    arg(args, key).ok_or_else(|| CliError::Usage(format!("`{key}` is required and must not be empty")))
}

/// Forwards the tool call to the server; returns the text result.
pub fn call(c: &Client, stage: Stage, extra: Extra, name: &str, args: &Value) -> Result<String, CliError> {
    if !visible(stage, extra).any(|t| t.name == name) {
        return Err(CliError::Usage(format!("unknown tool: {name}")));
    }
    let key_path = |k: Option<&str>| k.unwrap_or("current").to_string();
    match name {
        "job_show" => {
            let v = c.get("/api/agent/job")?;
            let mut text = format::format_job(&v);
            if let Some(spec) = v.get("spec").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                text = text.lines().filter(|l| !l.starts_with("spec: ")).collect::<Vec<_>>().join("\n");
                text.push_str("\n\nSpec:\n");
                text.push_str(spec.trim());
            }
            if let Ok(tasks) = c.get("/api/agent/tasks")
                && tasks.as_array().is_some_and(|a| !a.is_empty())
            {
                text.push_str("\n\nTasks:\n");
                text.push_str(&format::format_tasks(&tasks));
            }
            Ok(text)
        }
        "ask" => {
            let handoff = need(args, "handoff")?;
            let questions = args.get("questions").filter(|q| q.as_array().is_some_and(|a| !a.is_empty()));
            let Some(questions) = questions else { return Err(CliError::Usage("`questions` must be a non-empty array".into())) };
            let n = questions.as_array().map_or(0, Vec::len);
            c.post("/api/agent/handoff", Some(&json!({ "markdown": handoff })))?;
            c.post("/api/agent/ask", Some(&json!({ "questions": questions })))?;
            Ok(format!("ok: {n} question(s) asked; end your turn now"))
        }
        "spec_set" => {
            c.put("/api/agent/spec", &json!({ "markdown": need(args, "markdown")? }))?;
            Ok("ok: spec saved".into())
        }
        "task_add" => {
            let depends: Vec<&str> = args.get("depends").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let body = json!({ "title": need(args, "title")?, "plan": need(args, "plan")?, "after": arg(args, "after"), "dependsOn": depends });
            let v = c.post("/api/agent/tasks", Some(&body))?;
            Ok(format!("ok: {} added", v["key"].as_str().unwrap_or("?")))
        }
        "task_update" => {
            let key = need(args, "key")?;
            c.put(&format!("/api/agent/tasks/{key}"), &json!({ "plan": need(args, "plan")? }))?;
            Ok(format!("ok: {key} updated"))
        }
        "task_list" => Ok(format::format_tasks(&c.get("/api/agent/tasks")?)),
        "task_show" => Ok(format::format_task(&c.get(&format!("/api/agent/tasks/{}", key_path(arg(args, "key"))))?)),
        "task_done" => {
            let v = c.post(&format!("/api/agent/tasks/{}/done", key_path(arg(args, "key"))), Some(&json!({ "commit": arg(args, "commit"), "note": arg(args, "note"), "summary": args.get("summary") })))?;
            Ok(format!("ok: {} done", v["key"].as_str().unwrap_or("?")))
        }
        "phase" => {
            let phase = need(args, "phase")?;
            c.post("/api/agent/phase", Some(&json!({ "phase": phase })))?;
            Ok(format!("ok: phase={phase}"))
        }
        "test" => {
            let v = c.post_slow("/api/agent/test", Some(&json!({ "filter": arg(args, "filter") })), SLOW_SECS)?;
            let text = format::format_test(&v);
            if v["ok"].as_bool().unwrap_or(false) { Ok(text) } else { Err(CliError::Failed(text)) }
        }
        "app" => {
            let now = chrono::Utc::now();
            match need(args, "action")? {
                a @ ("start" | "restart") => Ok(format::format_app(&c.post(&format!("/api/agent/app/{a}"), None)?, now)),
                "stop" => {
                    c.post("/api/agent/app/stop", None)?;
                    Ok("ok: app stopped".into())
                }
                "status" => Ok(format::format_app(&c.get("/api/agent/app")?, now)),
                "logs" => {
                    let tail = args.get("tail").and_then(Value::as_u64).unwrap_or(40).min(400).to_string();
                    let v = c.get_query("/api/agent/app/logs", &[("tail", &tail)])?;
                    Ok(v["text"].as_str().unwrap_or("").to_string())
                }
                other => Err(CliError::Usage(format!("unknown action: {other}"))),
            }
        }
        "commit" => Ok(format::format_commit(&c.post("/api/agent/commit", Some(&json!({ "message": need(args, "message")? })))?)),
        "note" => {
            c.post("/api/agent/note", Some(&json!({ "text": need(args, "text")? })))?;
            Ok("ok".into())
        }
        "block" => {
            c.post("/api/agent/block", Some(&json!({ "reason": need(args, "reason")? })))?;
            Ok("ok: blocked; end your turn now".into())
        }
        "permission" => {
            // Claude Code reads this text as `{behavior, …}` JSON; an error also means deny
            let body = json!({ "tool_name": args.get("tool_name"), "input": args.get("input") });
            Ok(match c.post_slow("/api/agent/permission", Some(&body), SLOW_SECS) {
                Ok(v) => v.to_string(),
                Err(e) => json!({ "behavior": "deny", "message": format!("permission check failed: {}", e.message()) }).to_string(),
            })
        }
        "http" => Ok(format::format_http(&c.post_slow("/api/agent/http", Some(args), 60)?)),
        "node_result" => {
            let v = c.post("/api/agent/node-result", Some(args))?;
            let last = v["checks"].as_array().and_then(|a| a.last());
            let passed = last.and_then(|c| c["passed"].as_bool()).unwrap_or(false);
            let n = last.and_then(|c| c["failures"].as_array()).map_or(0, Vec::len);
            Ok(if passed { "recorded: passed".into() } else { format!("recorded: failed ({n})") })
        }
        "test_report" => {
            let v = c.post("/api/agent/test-report", Some(args))?;
            let last = v["checks"].as_array().and_then(|a| a.last());
            let passed = last.and_then(|c| c["passed"].as_bool()).unwrap_or(false);
            let n = last.and_then(|c| c["failures"].as_array()).map_or(0, Vec::len);
            let untested = last.and_then(|c| c["untested"].as_array()).map_or(0, Vec::len);
            let left = if untested > 0 { format!(", {untested} not tested") } else { String::new() };
            Ok(if passed { format!("recorded: passed{left}") } else { format!("recorded: failed ({n}){left}") })
        }
        "memory_search" => {
            // Local models (at most 10 s) + Haiku screen (at most 45 s)
            let body = json!({ "question": need(args, "question")?, "files": args.get("files").cloned().unwrap_or(json!([])), "kinds": args.get("kinds").cloned().unwrap_or(json!([])) });
            Ok(format::format_memory(&c.post_slow("/api/agent/memory/search", Some(&body), 90)?))
        }
        "wiki_read" => {
            let page = need(args, "page")?;
            if !page.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return Err(CliError::Usage(format!("invalid page id: {page}")));
            }
            Ok(c.get(&format!("/api/agent/wiki/{page}"))?["text"].as_str().unwrap_or_default().to_string())
        }
        "memory_feedback" => {
            let note = need(args, "note")?;
            c.post("/api/agent/memory/feedback", Some(&json!({ "note": note, "verdict": need(args, "verdict")? })))?;
            Ok(format!("ok: {note} marked"))
        }
        "done" => {
            let v = c.post("/api/agent/done", None)?;
            Ok(format!("ok: stage={} state={}; end your turn now", v["stage"].as_str().unwrap_or("?"), v["state"].as_str().unwrap_or("?")))
        }
        _ => Err(CliError::Usage(format!("unknown tool: {name}"))),
    }
}

const DEFAULT_PROTOCOL: &str = "2025-06-18";

/// Handles a single JSON-RPC message; `None` for notifications.
pub fn handle(c: &Client, stage: Stage, extra: Extra, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned().filter(|i| !i.is_null())?;
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(DEFAULT_PROTOCOL),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "sf", "version": env!("CARGO_PKG_VERSION") }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools_for(stage, extra) }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let (text, is_error) = match call(c, stage, extra, name, &args) {
                Ok(t) => (t, false),
                Err(CliError::Failed(t)) => (t, true),
                Err(e) => (format!("error: {}", e.message()), true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
        }
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("method not found: {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

pub fn serve(c: &Client, stage: Stage, extra: Extra) {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(c, stage, extra, &msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } })),
        };
        if let Some(r) = reply
            && (writeln!(stdout, "{r}").is_err() || stdout.flush().is_err())
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEM: Extra = Extra { memory: true, wiki: false };

    fn names(stage: Stage) -> Vec<String> {
        tools_for(stage, Extra::default()).iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn stages_see_only_their_tools() {
        assert_eq!(names(Stage::Analysis), ["ask", "spec_set", "note", "block", "done"]);
        assert_eq!(names(Stage::Planning), ["job_show", "ask", "task_add", "task_update", "task_list", "note", "block", "done"]);
        let dev = names(Stage::Development);
        assert!(dev.contains(&"test".to_string()) && dev.contains(&"commit".to_string()));
        assert!(!dev.contains(&"spec_set".to_string()) && !dev.contains(&"task_add".to_string()));
        // only Factory activates a task (each task in a fresh session)
        assert!(!dev.contains(&"task_next".to_string()));
        assert!(!dev.contains(&"test_report".to_string()) && !dev.contains(&"http".to_string()));
        assert!(names(Stage::Test).contains(&"http".to_string()));
        let test = names(Stage::Test);
        for n in ["job_show", "task_list", "task_show", "ask", "test", "app", "note", "block", "test_report"] {
            assert!(test.contains(&n.to_string()), "{n}");
        }
        for n in ["done", "task_done", "task_add", "spec_set", "commit", "phase", "permission"] {
            assert!(!test.contains(&n.to_string()), "{n}");
        }
    }

    #[test]
    fn chain_stage_tools() {
        let chain = names(Stage::Chain);
        assert_eq!(chain, ["job_show", "ask", "task_list", "task_show", "test", "app", "commit", "note", "block", "node_result", "permission"]);
        for s in [Stage::Analysis, Stage::Planning, Stage::Development, Stage::Test] {
            assert!(!names(s).contains(&"node_result".to_string()), "{s:?}");
        }
        let nr = tools_for(Stage::Chain, Extra::default()).into_iter().find(|t| t["name"] == "node_result").unwrap();
        assert_eq!(nr["inputSchema"]["required"], json!(["passed", "summary", "failures"]));
    }

    #[test]
    fn ask_requires_handoff_in_schema() {
        let ask = tools_for(Stage::Analysis, Extra::default()).into_iter().find(|t| t["name"] == "ask").unwrap();
        assert_eq!(ask["inputSchema"]["required"], json!(["questions", "handoff"]));
        assert_eq!(ask["inputSchema"]["properties"]["questions"]["maxItems"], 5);
    }

    #[test]
    fn tool_text_is_english() {
        let all = serde_json::to_string(&[tools_for(Stage::Analysis, Extra::default()), tools_for(Stage::Planning, Extra::default()), tools_for(Stage::Development, Extra::default()), tools_for(Stage::Test, Extra::default()), tools_for(Stage::Chain, Extra::default())]).unwrap();
        assert!(!all.chars().any(|c| "ğşıçöüĞŞİÇÖÜ".contains(c)));
    }

    #[test]
    fn memory_tools_only_with_flag() {
        let mem = |s: Stage, on: bool| tools_for(s, Extra { memory: on, wiki: false }).iter().map(|t| t["name"].as_str().unwrap().to_string()).filter(|n| n.starts_with("memory_")).collect::<Vec<_>>();
        assert!(mem(Stage::Planning, false).is_empty());
        assert_eq!(mem(Stage::Planning, true), ["memory_search", "memory_feedback"]);
        assert_eq!(mem(Stage::Analysis, true).len(), 2);
        assert_eq!(mem(Stage::Development, true).len(), 2);
        assert!(mem(Stage::Test, true).is_empty());
        assert!(mem(Stage::Chain, true).is_empty());
        let c = Client::new("http://127.0.0.1:1", Some("t".into()));
        let e = call(&c, Stage::Planning, Extra::default(), "memory_search", &json!({ "question": "x" })).unwrap_err();
        assert!(e.message().contains("unknown tool"), "{}", e.message());
        let all = serde_json::to_string(&tools_for(Stage::Planning, MEM)).unwrap();
        assert!(!all.chars().any(|c| "ğşıçöüĞŞİÇÖÜ".contains(c)));
    }

    #[test]
    fn wiki_tool_only_at_the_desk_and_with_flag() {
        let has = |s: Stage, wiki: bool| tools_for(s, Extra { memory: true, wiki }).iter().any(|t| t["name"] == "wiki_read");
        assert!(has(Stage::Analysis, true) && has(Stage::Planning, true));
        assert!(!has(Stage::Planning, false) && !has(Stage::Development, true) && !has(Stage::Test, true) && !has(Stage::Chain, true));
        let c = Client::new("http://127.0.0.1:1", Some("t".into()));
        let e = call(&c, Stage::Planning, Extra { memory: false, wiki: true }, "wiki_read", &json!({ "page": "../job" })).unwrap_err();
        assert!(e.message().contains("invalid page id"), "{}", e.message());
    }

    #[test]
    fn protocol_basics() {
        let c = Client::new("http://127.0.0.1:1", Some("t".into()));
        let init = handle(&c, Stage::Analysis, Extra::default(), &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } })).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(handle(&c, Stage::Analysis, Extra::default(), &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        let unknown = handle(&c, Stage::Analysis, Extra::default(), &json!({ "jsonrpc": "2.0", "id": 2, "method": "x" })).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn errors_are_tool_errors_not_crashes() {
        let c = Client::new("http://127.0.0.1:1", Some("t".into()));
        let call = |name: &str, args: Value| handle(&c, Stage::Analysis, Extra::default(), &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": name, "arguments": args } })).unwrap();
        // Another stage's tool is rejected
        let r = call("commit", json!({ "message": "x" }));
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("unknown tool: commit"));
        // A missing field is rejected before reaching the server
        let r = call("ask", json!({ "questions": [{ "question": "a?" }] }));
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("`handoff` is required"));
        // Without a server, returns the error text
        let r = call("done", json!({}));
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("not reachable"));
    }
}

//! Memory's `claude -p` call with no session, no tools and structured output (distiller and final
//! screening). Every call runs with `--no-session-persistence`; `--resume` is never used. The working
//! directory is an empty folder owned by SF (no project's CLAUDE.md or settings are loaded).

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use super::MemoryConfig;

pub struct Call<'a> {
    pub model: &'a str,
    pub prompt: &'a str,
    pub schema: &'a Value,
    pub timeout: Duration,
}

#[derive(Debug)]
pub struct Reply {
    pub value: Value,
    pub cost: Option<f64>,
}

/// Arguments of the call (fixed flags + model, prompt, schema)
pub fn args(call: &Call<'_>) -> Vec<String> {
    let mut a: Vec<String> = vec!["-p".into(), call.prompt.into(), "--model".into(), call.model.into()];
    for s in [
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
        "--setting-sources",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--tools",
        "",
    ] {
        a.push(s.into());
    }
    a.extend(crate::agent::runner::data_dir_deny_args());
    a.push("--json-schema".into());
    a.push(call.schema.to_string());
    a
}

pub async fn structured(cfg: &MemoryConfig, cwd: &Path, call: Call<'_>) -> anyhow::Result<Reply> {
    structured_bin(&cfg.claude_bin, cwd, call).await
}

/// `structured`, but only with the binary path (e.g. the guardrails' screen/check calls)
pub async fn structured_bin(bin: &str, cwd: &Path, call: Call<'_>) -> anyhow::Result<Reply> {
    let timeout = call.timeout;
    match tokio::time::timeout(timeout, run(bin, cwd, &call)).await {
        Ok(r) => r,
        Err(_) => {
            let secs = timeout.as_secs();
            bail!(tr!("Claude çağrısı {secs} sn içinde bitmedi ve durduruldu.", "The Claude call did not finish within {secs} s and was stopped."))
        }
    }
}

async fn run(bin: &str, cwd: &Path, call: &Call<'_>) -> anyhow::Result<Reply> {
    tokio::fs::create_dir_all(cwd).await.with_context(|| format!("create {}", cwd.display()))?;
    let mut child = Command::new(bin)
        .current_dir(cwd)
        .args(args(call))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| {
            let b = bin;
            tr!("'{b}' çalıştırılamadı. Claude Code kurulu ve PATH'te mi?", "Could not run '{b}'. Is Claude Code installed and on PATH?")
        })?;
    let stdout = child.stdout.take().context("stdout")?;
    let mut stderr = child.stderr.take().context("stderr")?;
    let stderr_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut final_result: Option<Value> = None;
    while let Some(line) = lines.next_line().await? {
        if let Ok(ev) = serde_json::from_str::<Value>(&line)
            && ev.get("type").and_then(Value::as_str) == Some("result")
        {
            final_result = Some(ev);
        }
    }
    let status = child.wait().await?;
    let stderr = stderr_task.await.unwrap_or_default();
    let result = final_result.ok_or_else(|| {
        let tail: String = stderr.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        anyhow::anyhow!(tr!("Ajan sonuç üretmeden kapandı (çıkış: {status}). {tail}", "Agent exited without a result (exit: {status}). {tail}"))
    })?;
    let cost = result.get("total_cost_usd").and_then(Value::as_f64);
    if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        let msg = result.get("result").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| tr!("bilinmeyen hata", "unknown error"));
        bail!(tr!("Ajan hata verdi: {msg}", "Agent reported an error: {msg}"));
    }
    let value = result.get("structured_output").cloned().with_context(|| tr!("Ajan yapılandırılmış çıktı döndürmedi", "Agent returned no structured output"))?;
    Ok(Reply { value, cost })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::testutil::{cfg, fake_calls, fake_claude};
    use serde_json::json;

    fn call<'a>(schema: &'a Value) -> Call<'a> {
        Call { model: "m", prompt: "hello\nworld", schema, timeout: Duration::from_secs(20) }
    }

    #[tokio::test]
    async fn structured_reads_result() {
        let d = tempfile::tempdir().unwrap();
        let bin = fake_claude(d.path(), &[r#"{"a":1}"#]);
        let schema = json!({"type": "object"});
        let r = structured(&cfg(&bin), &d.path().join("work"), call(&schema)).await.unwrap();
        assert_eq!(r.value, json!({"a": 1}));
        assert_eq!(r.cost, Some(0.01));
    }

    #[tokio::test]
    async fn structured_passes_flags() {
        let d = tempfile::tempdir().unwrap();
        let bin = fake_claude(d.path(), &[r#"{"a":1}"#]);
        let schema = json!({"type": "object"});
        structured(&cfg(&bin), &d.path().join("work"), call(&schema)).await.unwrap();
        let calls = fake_calls(d.path());
        assert_eq!(calls.len(), 1);
        let a = &calls[0];
        let i = a.iter().position(|x| x == "--tools").unwrap();
        assert_eq!(a[i + 1], "", "all tools disabled");
        let i = a.iter().position(|x| x == "--disallowedTools").unwrap();
        assert!(a[i + 1].starts_with("Read(/") && a[i + 1].contains(&format!("{}/**)", crate::agent::runner::server_data_dir().display())), "data dir denied");
        assert!(a.contains(&"--json-schema".to_string()));
        assert!(a.contains(&"--no-session-persistence".to_string()));
        assert!(!a.contains(&"--resume".to_string()));
        assert_eq!(a[1], "hello\nworld");
    }

    #[tokio::test]
    async fn structured_error_and_missing_output() {
        let d = tempfile::tempdir().unwrap();
        let bin = fake_claude(d.path(), &[r#"{"type":"result","is_error":true,"result":"boom"}"#]);
        let schema = json!({});
        let e = structured(&cfg(&bin), d.path(), call(&schema)).await.unwrap_err().to_string();
        assert!(e.contains("boom"), "{e}");
        let d = tempfile::tempdir().unwrap();
        let bin = fake_claude(d.path(), &["EXIT1"]);
        let e = structured(&cfg(&bin), d.path(), call(&schema)).await.unwrap_err().to_string();
        assert!(e.contains("without a result"), "{e}");
        let d = tempfile::tempdir().unwrap();
        let bin = fake_claude(d.path(), &[r#"{"type":"result","is_error":false}"#]);
        assert!(structured(&cfg(&bin), d.path(), call(&schema)).await.is_err(), "no structured output");
    }
}

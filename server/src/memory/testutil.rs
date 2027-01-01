//! Helpers for memory tests: fake `claude` binary and a ready `Memory`.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use super::{Memory, MemoryConfig};

pub fn cfg(bin: &str) -> MemoryConfig {
    MemoryConfig {
        claude_bin: bin.into(),
        distill_model: "claude-sonnet-test".into(),
        select_model: "claude-haiku-test".into(),
        distill_timeout: Duration::from_secs(20),
        select_timeout: Duration::from_secs(20),
    }
}

/// Memory without a fake binary (fails if Claude is called by mistake)
pub fn mem(dir: &Path) -> Memory {
    Memory::new(dir, cfg("/nonexistent/claude"))
}

/// Memory with the given fake binary
pub fn mem_with(dir: &Path, bin: &str) -> Memory {
    Memory::new(dir, cfg(bin))
}

/// A `result` line with the given `structured_output` value
pub fn result_line(structured: &str) -> String {
    format!(r#"{{"type":"result","is_error":false,"total_cost_usd":0.01,"structured_output":{structured}}}"#)
}

/// Fake `claude` script. Each call prints the next reply by the `<dir>/fake.n` counter (the last reply
/// repeats). Reply `EXIT1` gives `exit 1` with no output; one starting with `{"type"` is a line as is;
/// otherwise it counts as a structured output value and is wrapped in a `result` line. If
/// `<dir>/fake.sleep` exists it sleeps for the seconds in it. Arguments are appended to
/// `<dir>/fake.args` with the `--- end args ---` separator.
pub fn fake_claude(dir: &Path, replies: &[&str]) -> String {
    std::fs::create_dir_all(dir).unwrap();
    for (i, r) in replies.iter().enumerate() {
        let line = if *r == "EXIT1" || r.starts_with("{\"type\"") { r.to_string() } else { result_line(r) };
        std::fs::write(dir.join(format!("fake.reply.{}", i + 1)), line).unwrap();
    }
    let d = dir.display();
    let last = replies.len();
    let script = format!(
        r#"#!/bin/sh
for a in "$@"; do printf '%s\n<<arg>>\n' "$a" >> "{d}/fake.args"; done
echo '--- end args ---' >> "{d}/fake.args"
n=$(cat "{d}/fake.n" 2>/dev/null || echo 0)
n=$((n+1))
echo $n > "{d}/fake.n"
if [ -f "{d}/fake.sleep" ]; then sleep $(cat "{d}/fake.sleep"); fi
i=$n
if [ $i -gt {last} ]; then i={last}; fi
r=$(cat "{d}/fake.reply.$i")
if [ "$r" = "EXIT1" ]; then exit 1; fi
printf '%s\n' "$r"
"#
    );
    let bin = dir.join("fake-claude.sh");
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin.to_string_lossy().into_owned()
}

/// The calls in `fake.args` (each an argument list)
pub fn fake_calls(dir: &Path) -> Vec<Vec<String>> {
    let s = std::fs::read_to_string(dir.join("fake.args")).unwrap_or_default();
    s.split("--- end args ---\n")
        .filter(|c| !c.is_empty())
        .map(|c| c.split("\n<<arg>>\n").map(str::to_string).collect::<Vec<_>>())
        .map(|mut v| {
            v.pop(); // empty piece after the last separator
            v
        })
        .collect()
}

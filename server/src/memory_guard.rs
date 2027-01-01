//! Installs/removes the memory write gate hook in the project's `.claude/settings.local.json`.
//! Only our own entry is touched; the user's other settings are kept.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};

pub const SETTINGS_REL: &str = ".claude/settings.local.json";
const MATCHER: &str = "Write|Edit|MultiEdit";
const SUFFIX: &str = " memory check";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardStatus {
    pub installed: bool,
    pub settings_path: String,
    pub sf_path: Option<String>,
}

/// The `sf` binary sits next to the server (same `target/<profile>/` folder).
pub fn sf_path() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let sf = exe.parent().map(|d| d.join("sf")).filter(|p| p.is_file());
    sf.context("sf binary not found next to the server; build it with cargo build")
}

/// Command of our entry: `'<sf>' memory check`
fn is_ours(hook: &Value) -> bool {
    hook["command"].as_str().is_some_and(|c| c.ends_with(SUFFIX) && c.contains("sf"))
}

fn sf_of(command: &str) -> Option<String> {
    let rest = command.strip_suffix(SUFFIX)?;
    Some(rest.trim_matches('\'').to_string())
}

/// Reads the settings file; `None` if missing. A symlink or invalid JSON is an error.
fn read_settings(root: &Path) -> anyhow::Result<Option<Map<String, Value>>> {
    let claude = root.join(".claude");
    for p in [&claude, &root.join(SETTINGS_REL)] {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!(tr!("Sembolik bağlantılar desteklenmiyor: {}", "Symbolic links are not supported: {}", p.display()));
        }
    }
    let text = match std::fs::read_to_string(root.join(SETTINGS_REL)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => Ok(Some(m)),
        _ => bail!(tr!("{SETTINGS_REL} geçerli bir JSON nesnesi değil; elle düzeltin", "{SETTINGS_REL} is not a valid JSON object; fix it by hand")),
    }
}

/// Removes our hooks, cleans up entries/arrays/objects left empty. Returns the commands found.
fn strip_ours(settings: &mut Map<String, Value>) -> Vec<String> {
    let mut found = Vec::new();
    let Some(Value::Object(hooks)) = settings.get_mut("hooks") else { return found };
    if let Some(Value::Array(entries)) = hooks.get_mut("PostToolUse") {
        for entry in entries.iter_mut() {
            if let Some(Value::Array(inner)) = entry.get_mut("hooks") {
                let had = inner.len();
                inner.retain(|h| {
                    let ours = is_ours(h);
                    if ours {
                        found.extend(h["command"].as_str().map(str::to_string));
                    }
                    !ours
                });
                if inner.len() != had && inner.is_empty() {
                    *entry = Value::Null;
                }
            }
        }
        entries.retain(|e| !e.is_null());
        if entries.is_empty() {
            hooks.remove("PostToolUse");
        }
    }
    if hooks.is_empty() {
        settings.remove("hooks");
    }
    found
}

fn write_settings(root: &Path, settings: &Map<String, Value>) -> anyhow::Result<()> {
    let abs = root.join(SETTINGS_REL);
    let dir = abs.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let mut text = serde_json::to_string_pretty(&Value::Object(settings.clone()))?;
    text.push('\n');
    // No half-written file: temp file + rename (does not follow a symlink)
    let tmp = dir.join(format!(".settings.local.json.{}.sf-tmp", uuid::Uuid::new_v4()));
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        std::io::Write::write_all(&mut f, text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &abs)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub fn status(root: &Path) -> anyhow::Result<GuardStatus> {
    let mut settings = read_settings(root)?.unwrap_or_default();
    let found = strip_ours(&mut settings);
    Ok(GuardStatus {
        installed: !found.is_empty(),
        settings_path: root.join(SETTINGS_REL).to_string_lossy().into_owned(),
        sf_path: found.first().and_then(|c| sf_of(c)),
    })
}

pub fn install(root: &Path, sf: &Path) -> anyhow::Result<GuardStatus> {
    let sf = sf.to_string_lossy();
    if sf.contains('\'') {
        bail!(tr!("sf yolu tek tırnak içeremez", "The sf path must not contain a single quote"));
    }
    let mut settings = read_settings(root)?.unwrap_or_default();
    strip_ours(&mut settings);
    let entry = json!({ "matcher": MATCHER, "hooks": [{ "type": "command", "command": format!("'{sf}'{SUFFIX}"), "timeout": 10 }] });
    let hooks = settings.entry("hooks").or_insert_with(|| json!({}));
    let Some(hooks) = hooks.as_object_mut() else { bail!(tr!("`hooks` bir nesne değil", "`hooks` is not an object")) };
    let post = hooks.entry("PostToolUse").or_insert_with(|| json!([]));
    let Some(post) = post.as_array_mut() else { bail!(tr!("`hooks.PostToolUse` bir dizi değil", "`hooks.PostToolUse` is not an array")) };
    post.push(entry);
    write_settings(root, &settings)?;
    // machine specific (contains the absolute sf path): keep it out of the repo (local exclude,
    // .gitignore is not changed)
    crate::workspace::ensure_exclude_paths(root, &[SETTINGS_REL.to_string()])?;
    status(root)
}

pub fn uninstall(root: &Path) -> anyhow::Result<GuardStatus> {
    if let Some(mut settings) = read_settings(root)? {
        let found = strip_ours(&mut settings);
        if !found.is_empty() {
            if settings.is_empty() {
                std::fs::remove_file(root.join(SETTINGS_REL))?;
            } else {
                write_settings(root, &settings)?;
            }
        }
    }
    status(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sf() -> PathBuf {
        PathBuf::from("/opt/bin/sf")
    }

    fn read(root: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(root.join(SETTINGS_REL)).unwrap()).unwrap()
    }

    fn write(root: &Path, text: &str) {
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::write(root.join(SETTINGS_REL), text).unwrap();
    }

    fn ours_count(v: &Value) -> usize {
        v["hooks"]["PostToolUse"].as_array().map_or(0, |a| a.iter().flat_map(|e| e["hooks"].as_array().unwrap()).filter(|h| is_ours(h)).count())
    }

    #[test]
    fn install_into_empty_project() {
        let dir = tempfile::tempdir().unwrap();
        let st = install(dir.path(), &sf()).unwrap();
        assert!(st.installed);
        assert_eq!(st.sf_path.as_deref(), Some("/opt/bin/sf"));
        let v = read(dir.path());
        let e = &v["hooks"]["PostToolUse"][0];
        assert_eq!(e["matcher"], "Write|Edit|MultiEdit");
        assert!(e["hooks"][0]["command"].as_str().unwrap().ends_with("memory check"));
        assert!(!dir.path().join(".gitignore").exists());
        assert!(status(dir.path()).unwrap().installed);
    }

    #[test]
    fn install_preserves_user_settings() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            r#"{"permissions":{"allow":["Bash(ls)"]},"hooks":{"PostToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo hi"}]}],"Stop":[{"hooks":[{"type":"command","command":"echo bye"}]}]}}"#,
        );
        install(dir.path(), &sf()).unwrap();
        let v = read(dir.path());
        assert_eq!(v["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "echo bye");
        assert_eq!(v["hooks"]["PostToolUse"][0]["hooks"][0]["command"], "echo hi");
        assert_eq!(ours_count(&v), 1);
        assert_eq!(v["hooks"]["PostToolUse"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn install_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        install(dir.path(), &sf()).unwrap();
        install(dir.path(), &sf()).unwrap();
        assert_eq!(ours_count(&read(dir.path())), 1);
        assert_eq!(read(dir.path())["hooks"]["PostToolUse"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn install_updates_stale_sf_path() {
        let dir = tempfile::tempdir().unwrap();
        install(dir.path(), Path::new("/old/sf")).unwrap();
        let st = install(dir.path(), &sf()).unwrap();
        assert_eq!(st.sf_path.as_deref(), Some("/opt/bin/sf"));
        assert_eq!(ours_count(&read(dir.path())), 1);
    }

    #[test]
    fn uninstall_removes_only_ours() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), r#"{"hooks":{"PostToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo hi"}]}]},"model":"x"}"#);
        install(dir.path(), &sf()).unwrap();
        let st = uninstall(dir.path()).unwrap();
        assert!(!st.installed);
        let v = read(dir.path());
        assert_eq!(v["model"], "x");
        assert_eq!(v["hooks"]["PostToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(v["hooks"]["PostToolUse"][0]["hooks"][0]["command"], "echo hi");
    }

    #[test]
    fn uninstall_cleans_up_empty_containers_and_file() {
        let dir = tempfile::tempdir().unwrap();
        install(dir.path(), &sf()).unwrap();
        uninstall(dir.path()).unwrap();
        assert!(!dir.path().join(SETTINGS_REL).exists());
        // only if hooks becomes empty: other settings stay, the hooks key is deleted
        write(dir.path(), r#"{"model":"x"}"#);
        install(dir.path(), &sf()).unwrap();
        uninstall(dir.path()).unwrap();
        assert_eq!(read(dir.path()), json!({"model":"x"}));
        // uninstalling when not installed does not touch the file
        assert!(!uninstall(dir.path()).unwrap().installed);
    }

    #[test]
    fn invalid_json_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "{broken");
        assert!(install(dir.path(), &sf()).is_err());
        assert!(uninstall(dir.path()).is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join(SETTINGS_REL)).unwrap(), "{broken");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_settings_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.json");
        std::fs::write(&target, "{}").unwrap();
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(proj.join(".claude")).unwrap();
        std::os::unix::fs::symlink(&target, proj.join(SETTINGS_REL)).unwrap();
        assert!(install(&proj, &sf()).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}");
    }
}

//! Factory files installed into the project: the `software-factory` skill and the review/test subagents.
//! Only written under `.claude/` inside the project. If the marker line in the file body has been
//! deleted, the file belongs to the user and is never changed again.

use crate::claude_files::{self, WriteMode};
use crate::model::Project;
use crate::workspace::{agent_for, Step};

pub const MANAGED_VERSION: u32 = 5;
const MARKER_PREFIX: &str = "<!-- managed by Software Factory";

fn marker() -> String {
    format!("{MARKER_PREFIX} v{MANAGED_VERSION} -->")
}

const SKILL_BODY: &str = "\
This project is managed by Software Factory. Jobs, slots and stages are owned by Software Factory.

- Inside a Software Factory agent session, use its `mcp__sf__*` tools (task, test, app, commit, ask,
  done ...). Never run tests, the app or commits through plain bash, and never write outside the slot worktree.
- From a normal terminal, only the management commands work: `sf jobs`, `sf slots`, `sf move KEY STAGE`,
  `sf approve KEY`, `sf answer KEY` (JSON on stdin), `sf slot assign|release`.
";

const REVIEWER_BODY: &str = "\
You are a code reviewer with a fresh context. You have no knowledge of how the change was made.

1. Call `task_show` to read the plan and acceptance criteria of the current task.
2. Run `git diff` (and `git status`) to read the change.
3. Check: conformance to the plan (every step and test done, nothing added that the plan does not list), bugs, security problems,
   outside input used without validation, callers or consumers broken by the change, missing tests and tests that would pass without the change.
4. Before you report a finding, open the code and confirm it: name the input or state that leads to the wrong result. Drop what you cannot confirm, and drop matters of taste.

If the prompt says \"fix round\", check only the listed findings and the code their fixes changed; do not review the whole change again.

Output at most 10 findings, ordered by severity. Each finding is one line:
`file:line - problem - suggestion`.
Do not fix anything and do not edit files.
";

const TESTER_BODY: &str = "\
You are a tester with a fresh context. You have no knowledge of how the change was made.

1. Call `task_show` to read the acceptance criteria of the current task.
2. Call `test`. Check that every test the plan lists exists and asserts the exact expected result.
3. If needed, call `app` with action start, then status to read the URL, and check the behavior there.

Output a pass/fail list per acceptance criterion with a short evidence line for each failure.
Mark what you could not try as \"not tested\" with the reason; never report a guess as passed.
Do not fix code and do not edit files.
";

fn with_frontmatter(fields: &[(&str, String)], body: &str) -> String {
    let mut out = String::from("---\n");
    for (k, v) in fields {
        out.push_str(&format!("{k}: {v}\n"));
    }
    out.push_str("---\n");
    out.push_str(&marker());
    out.push_str("\n\n");
    out.push_str(body);
    out
}

/// Subagent models (`sf-reviewer`, `sf-tester`): shared by the file front matter and the info line in the
/// system prompt. The task-test subagent uses its own setting (separate from the Test stage agent).
pub fn subagent_models(project: &Project) -> (String, String) {
    (agent_for(project, Step::Review).model, agent_for(project, Step::TaskTest).model)
}

/// Factory files to install into the project: (path relative to the project root, content)
pub fn files(project: &Project) -> Vec<(&'static str, String)> {
    let (review_model, test_model) = subagent_models(project);
    vec![
        (
            ".claude/skills/software-factory/SKILL.md",
            with_frontmatter(
                &[
                    ("name", "software-factory".into()),
                    (
                        "description",
                        "Use whenever working in a project managed by Software Factory: tasks, slots, tests, app start/stop and commits go through the sf CLI.".into(),
                    ),
                ],
                SKILL_BODY,
            ),
        ),
        (
            ".claude/agents/sf-reviewer.md",
            with_frontmatter(
                &[
                    ("name", "sf-reviewer".into()),
                    ("description", "Fresh-context code reviewer for the current Software Factory task.".into()),
                    ("tools", "Read, Glob, Grep, Bash, mcp__sf__task_show".into()),
                    ("model", review_model),
                ],
                REVIEWER_BODY,
            ),
        ),
        (
            ".claude/agents/sf-tester.md",
            with_frontmatter(
                &[
                    ("name", "sf-tester".into()),
                    ("description", "Fresh-context per-task tester for the current Software Factory task (not the acceptance test stage).".into()),
                    ("tools", "Read, Glob, Grep, mcp__sf__task_show, mcp__sf__test, mcp__sf__app".into()),
                    ("model", test_model),
                ],
                TESTER_BODY,
            ),
        ),
    ]
}

/// Installs/updates the files. Returns: number of files written.
/// Writes a missing file; overwrites an existing one if it still has the marker line and the content
/// differs; without the marker it is left alone. Symlinks are rejected by `claude_files`.
pub fn sync(project: &Project) -> std::io::Result<usize> {
    let root = std::path::Path::new(&project.path);
    let mut written = 0;
    for (rel, content) in files(project) {
        let abs = root.join(rel);
        let exists = std::fs::symlink_metadata(&abs).is_ok();
        if exists {
            // Leave it alone if it cannot be read (symlink, binary file)
            let Ok(current) = claude_files::read(root, rel) else { continue };
            if !current.contains(MARKER_PREFIX) || current == content {
                continue;
            }
        }
        claude_files::write(root, rel, &content, WriteMode::Overwrite).map_err(|e| std::io::Error::other(format!("{e:#}")))?;
        written += 1;
    }
    Ok(written)
}

/// `sync`, but an error is only logged (does not break the project create/update flow).
pub async fn sync_logged(project: &Project) {
    let p = project.clone();
    match tokio::task::spawn_blocking(move || sync(&p)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!(project = %project.id, "could not install Factory files: {e}"),
        Err(e) => tracing::warn!(project = %project.id, "Factory files task panicked: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::env::tests::project;

    fn proj(dir: &std::path::Path) -> Project {
        project(&dir.to_string_lossy())
    }

    #[test]
    fn writes_all_files_on_fresh_project() {
        let d = tempfile::tempdir().unwrap();
        let p = proj(d.path());
        assert_eq!(sync(&p).unwrap(), 3);
        for (rel, _) in files(&p) {
            assert!(d.path().join(rel).is_file(), "{rel}");
        }
        // the second call changes nothing
        assert_eq!(sync(&p).unwrap(), 0);
    }

    #[test]
    fn rewrites_managed_when_model_changes() {
        let d = tempfile::tempdir().unwrap();
        let mut p = proj(d.path());
        sync(&p).unwrap();
        p.agents.iter_mut().find(|m| m.step == Step::Review).unwrap().model = "claude-haiku-5-5".into();
        assert_eq!(sync(&p).unwrap(), 1);
        let text = std::fs::read_to_string(d.path().join(".claude/agents/sf-reviewer.md")).unwrap();
        assert!(text.contains("model: claude-haiku-5-5"));
    }

    #[test]
    fn tester_uses_task_test_model() {
        let d = tempfile::tempdir().unwrap();
        let mut p = proj(d.path());
        p.agents.iter_mut().find(|m| m.step == Step::TaskTest).unwrap().model = "claude-haiku-5-5".into();
        sync(&p).unwrap();
        let path = d.path().join(".claude/agents/sf-tester.md");
        assert!(std::fs::read_to_string(&path).unwrap().contains("model: claude-haiku-5-5\n"));
        // Changing the Test stage model does not change sf-tester
        p.agents.iter_mut().find(|m| m.step == Step::Test).unwrap().model = "claude-opus-5-6".into();
        assert_eq!(sync(&p).unwrap(), 0);
        assert!(std::fs::read_to_string(&path).unwrap().contains("model: claude-haiku-5-5\n"));
        // the "Subagent models" line in the system prompt also comes from the same setting
        assert_eq!(subagent_models(&p).1, "claude-haiku-5-5");
    }

    #[test]
    fn user_owned_file_untouched() {
        let d = tempfile::tempdir().unwrap();
        let mut p = proj(d.path());
        sync(&p).unwrap();
        let path = d.path().join(".claude/agents/sf-reviewer.md");
        std::fs::write(&path, "---\nname: sf-reviewer\n---\nmy own reviewer\n").unwrap();
        p.agents.iter_mut().find(|m| m.step == Step::Review).unwrap().model = "claude-haiku-5-5".into();
        sync(&p).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "---\nname: sf-reviewer\n---\nmy own reviewer\n");
    }

    #[test]
    fn content_is_english_and_marked() {
        let d = tempfile::tempdir().unwrap();
        for (rel, content) in files(&proj(d.path())) {
            assert!(content.contains(&marker()), "{rel}");
            assert!(!content.chars().any(|c| "ğşıçöüĞŞİÇÖÜ".contains(c)), "{rel}");
        }
    }

    #[test]
    fn subagents_use_sf_tools() {
        let d = tempfile::tempdir().unwrap();
        let files = files(&proj(d.path()));
        let get = |rel: &str| files.iter().find(|(r, _)| *r == rel).unwrap().1.clone();
        assert!(get(".claude/agents/sf-reviewer.md").contains("tools: Read, Glob, Grep, Bash, mcp__sf__task_show\n"));
        assert!(get(".claude/agents/sf-tester.md").contains("mcp__sf__test, mcp__sf__app\n"));
        assert!(!REVIEWER_BODY.contains("`sf ") && !TESTER_BODY.contains("`sf "));
        assert_eq!(MANAGED_VERSION, 5);
        assert!(get(".claude/agents/sf-tester.md").contains("per-task"));
    }
}

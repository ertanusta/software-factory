//! A project with a real git repo, for tests.

use std::path::Path;

use crate::model::{Project, ProjectGit, RepoInfo};

fn git(dir: &Path, args: &[&str]) {
    let st = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?}");
}

/// Creates a git repo with 1 commit in `dir` and returns a project linked to it.
pub fn git_project(dir: &Path) -> Project {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("README.md"), "# t\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "init"]);
    let mut p = crate::slots::env::tests::project(&dir.to_string_lossy());
    p.git = ProjectGit {
        linked: true,
        source: None,
        repos: vec![RepoInfo {
            rel_path: ".".into(),
            name: "t".into(),
            root: dir.to_string_lossy().into_owned(),
            branch: Some("main".into()),
            remote_name: None,
            remote_url: None,
            last_commit: None,
            dirty: false,
        }],
        scanned_at: None,
    };
    p
}

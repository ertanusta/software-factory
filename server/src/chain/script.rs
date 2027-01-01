//! Script node: the user's command runs with the slot environment + job variables.

use std::path::Path;
use std::time::Duration;

use super::{NodeOutput, failed, passed};
use crate::jobs::model::Job;
use crate::model::Project;
use crate::slots::{runner, worktree};

/// Stop reason of a script not approved in a tainted round
pub fn script_approval_reason(name: &str) -> String {
    tr!(
        "Dış geri bildirimle açılan turda '{name}' betiği kullanıcı onayı olmadan çalışmaz",
        "In a round opened by external feedback, script '{name}' does not run without the user's approval"
    )
}

/// Reason for a script not run because the worktree changed (or could not be verified) after approval
pub fn script_changed_reason(name: &str) -> String {
    tr!(
        "'{name}' betiği onaylandıktan sonra slot değişti (ya da doğrulanamadı); çalıştırılmadı",
        "The slot changed after script '{name}' was approved (or could not be verified); it was not run"
    )
}

/// Reason for a script stopped without asking for approval because the tainted round state cannot be
/// computed (no baseline, git error)
pub fn script_state_unknown_reason(name: &str) -> String {
    tr!(
        "Dış geri bildirimle açılan turda slotun değişiklikleri hesaplanamadı; '{name}' betiği çalıştırılmadı",
        "Changes in the slot could not be computed in a round opened by external feedback; script '{name}' was not run"
    )
}

/// The full command that will run in the slot, shown to the user in a tainted round (placeholders expanded)
pub fn shown_command(project: &Project, slot_id: &str, command: &str) -> String {
    let expanded = crate::slots::env::slot_env(project, slot_id).map_or_else(|| command.to_string(), |e| crate::slots::env::expand_command(command, &e));
    format!("cd {}\n{expanded}", project.slots.slot_path(project, slot_id).display())
}

/// Runs the command in the slot worktree; exit code 0 = passed, timeout = failed.
/// `approved`: the permit from the user approving this run (required in a tainted round;
/// `script_needs_approval`).
pub async fn run(project: &Project, slot_id: &str, job: &Job, name: &str, command: &str, timeout: Duration, approved: Option<crate::guardrails::ScriptApproval>) -> NodeOutput {
    let branch = job.branch.clone().unwrap_or_else(|| worktree::branch_name(&job.key));
    let target = match project.git.repos.first() {
        Some(r) => worktree::default_branch(Path::new(&r.root), r).await.unwrap_or_default(),
        None => String::new(),
    };
    let mut env = vec![
        ("SF_JOB_KEY".to_string(), job.key.clone()),
        ("SF_BRANCH".to_string(), branch),
        ("SF_TARGET_BRANCH".to_string(), target),
    ];
    if !job.prs.is_empty() {
        env.push(("SF_PR_URL".to_string(), job.prs.iter().map(|p| p.url.as_str()).collect::<Vec<_>>().join(" ")));
    }
    // In a tainted round a script runs only with user approval; a run without approval or (in a normal round)
    // a gate rejection stops the job at this node. The fingerprint in the approval is verified after the
    // environment is prepared, right before running (no other `await` in between; the remaining race is left
    // to the sandbox).
    let permit = match approved {
        Some(a) => match crate::guardrails::verify_fingerprint(project, job, slot_id, &a.fingerprint).await {
            Some(v) => crate::guardrails::ExecPermit::user_approved(v),
            None => return super::blocked(script_changed_reason(name), vec![]),
        },
        None if crate::guardrails::script_needs_approval(project, job) => return super::blocked(script_approval_reason(name), vec![]),
        None => match crate::guardrails::exec_permit(project, job, slot_id).await {
            Some(p) => p,
            None => return super::blocked(crate::guardrails::exec_refused_reason(name), vec![]),
        },
    };
    let s = match runner::run_shell_env(project, slot_id, command, &env, timeout, permit).await {
        Ok(s) => s,
        Err(e) => return failed(tr!("'{name}' betiği başlatılamadı: {e:#}", "Script '{name}' could not start: {e:#}"), vec![]),
    };
    let secs = s.duration_ms as f64 / 1000.0;
    let code = s.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "?".into());
    let head = if s.timed_out {
        let m = timeout.as_secs().div_ceil(60);
        tr!("Zaman aşımı ({m} dk)", "Timed out ({m} min)")
    } else {
        tr!("Çıkış kodu {code} · {secs:.1} sn", "Exit code {code} · {secs:.1} s")
    };
    let report = format!("{head}\n\n```\n{}\n```", s.tail.trim_end());
    if s.ok {
        return passed(report, vec![]);
    }
    let last = s.tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
    let failure = if s.timed_out {
        let m = timeout.as_secs().div_ceil(60);
        tr!("'{name}' betiği zaman aşımına uğradı ({m} dk): {last}", "Script '{name}' timed out ({m} min): {last}")
    } else {
        tr!("'{name}' betiği {code} koduyla çıktı: {last}", "Script '{name}' exited with code {code}: {last}")
    };
    super::failed_with_report(report, vec![failure], vec![])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::model::Job;
    use crate::slots::testutil::git_project;
    use std::time::Duration;

    /// Approval with the current worktree fingerprint (as if the user said "once")
    async fn approval(p: &crate::model::Project, j: &Job) -> Option<crate::guardrails::ScriptApproval> {
        Some(crate::guardrails::ScriptApproval { fingerprint: crate::guardrails::slot_state(p, j, "a").await.unwrap().fingerprint })
    }

    async fn setup(d: &std::path::Path) -> (crate::model::Project, Job) {
        let p = git_project(d);
        crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let mut j = Job::new("p1", "SF-1".into());
        j.branch = Some("sf/sf-1".into());
        (p, j)
    }

    async fn go(cmd: &str, secs: u64) -> (tempfile::TempDir, crate::model::Project, NodeOutput) {
        let d = tempfile::tempdir().unwrap();
        let (p, j) = setup(d.path()).await;
        let out = run(&p, "a", &j, "Deploy", cmd, Duration::from_secs(secs), None).await;
        (d, p, out)
    }

    #[tokio::test]
    async fn script_pass_records_tail() {
        let (_d, _, out) = go("echo hello; exit 0", 10).await;
        assert!(out.input.passed);
        assert!(out.input.report.contains("hello"), "{}", out.input.report);
        assert!(out.input.failures.is_empty());
        assert!(crate::jobs::gate::validate(&out.input).is_ok());
    }

    #[tokio::test]
    async fn script_fail_has_one_failure() {
        let (_d, _, out) = go("echo boom; exit 3", 10).await;
        assert!(!out.input.passed);
        assert_eq!(out.input.failures.len(), 1);
        assert!(out.input.failures[0].contains('3') && out.input.failures[0].contains("boom"), "{:?}", out.input.failures);
        assert!(crate::jobs::gate::validate(&out.input).is_ok());
    }

    #[tokio::test]
    async fn huge_failing_line_is_clipped() {
        let (_d, _, out) = go("head -c 100000 /dev/zero | tr '\\0' x; echo; exit 1", 10).await;
        assert!(!out.input.passed);
        assert!(crate::jobs::gate::validate(&out.input).is_ok(), "{}", out.input.report.len());
    }

    #[tokio::test]
    async fn script_timeout_fails() {
        let (_d, _, out) = go("sleep 5", 1).await;
        assert!(!out.input.passed);
        let line = out.input.report.lines().next().unwrap();
        assert!(line.contains(&tr!("Zaman aşımı", "Timed out")), "{line}");
        assert!(crate::jobs::gate::validate(&out.input).is_ok());
    }

    #[tokio::test]
    async fn script_env_has_job_vars_and_no_token() {
        let (_d, p, out) = go(r#"printf '%s|%s|%s|%s|%s' "$SF_JOB_KEY" "$SF_BRANCH" "$SF_TARGET_BRANCH" "$SF_PATH" "${SF_TOKEN-none}""#, 10).await;
        let path = p.slots.slot_path(&p, "a").to_string_lossy().into_owned();
        assert!(out.input.report.contains(&format!("SF-1|sf/sf-1|main|{path}|none")), "{}", out.input.report);
    }

    #[tokio::test]
    async fn pr_url_env() {
        let d = tempfile::tempdir().unwrap();
        let (p, mut j) = setup(d.path()).await;
        let out = run(&p, "a", &j, "x", r#"printf '%s' "${SF_PR_URL-none}""#, Duration::from_secs(10), None).await;
        assert!(out.input.report.contains("\nnone\n"), "{}", out.input.report);
        let pr = |url: &str| crate::jobs::model::PrRef {
            repo: url.into(),
            integration_id: "i".into(),
            provider: crate::integrations::Provider::Github,
            scope: "o/r".into(),
            number: 1,
            url: url.into(),
            target_branch: "main".into(),
            head_sha: "x".into(),
            pushed_at: chrono::Utc::now(),
            approvers_at_push: None,
        };
        j.prs = vec![pr("u1"), pr("u2")];
        let out = run(&p, "a", &j, "x", r#"printf '%s' "$SF_PR_URL""#, Duration::from_secs(10), None).await;
        assert!(out.input.report.contains("\nu1 u2\n"), "{}", out.input.report);
    }

    #[tokio::test]
    async fn tainted_script_needs_approval_and_contain_off_uses_build_gate() {
        let d = tempfile::tempdir().unwrap();
        let (mut p, mut j) = setup(d.path()).await;
        let wt = p.slots.slot_path(&p, "a");
        let head = crate::git::git_out_blocking(&wt, &["rev-parse", "HEAD"]).unwrap();
        j.taint = Some(crate::guardrails::model::Taint { trusted_only: false,
            since: chrono::Utc::now(),
            wait_node: "w".into(),
            bases: vec![crate::jobs::model::BranchBase { repo: ".".into(), sha: head }],
            snapshot: None,
            reestablished: false,
            session_started: false,
        });
        // containment on: a script does not run without approval (even if build files are unchanged), runs once
        // with approval
        let out = run(&p, "a", &j, "Deploy", "touch ran0", Duration::from_secs(10), None).await;
        assert_eq!(out.blocked.as_deref(), Some(script_approval_reason("Deploy").as_str()));
        assert!(!wt.join("ran0").exists());
        let out = run(&p, "a", &j, "Deploy", "touch ran1", Duration::from_secs(10), approval(&p, &j).await).await;
        assert!(out.input.passed && wt.join("ran1").exists());
        // slot changed after approval: the check right before running stops it
        let stale = approval(&p, &j).await;
        std::fs::write(wt.join("later.txt"), "x").unwrap();
        let out = run(&p, "a", &j, "Deploy", "touch ran1b", Duration::from_secs(10), stale).await;
        assert_eq!(out.blocked.as_deref(), Some(script_changed_reason("Deploy").as_str()));
        assert!(!wt.join("ran1b").exists());
        // containment off: the build file gate applies
        p.pipeline.guardrails.contain_tainted = false;
        assert!(run(&p, "a", &j, "Deploy", "touch ran2", Duration::from_secs(10), None).await.input.passed);
        std::fs::write(wt.join("Gemfile"), "x").unwrap();
        // the normal round gate applies only with containment on; with it off the script runs
        assert!(run(&p, "a", &j, "Deploy", "touch ran3", Duration::from_secs(10), None).await.input.passed);
        assert!(wt.join("ran3").exists());
        let port = crate::slots::env::slot_env(&p, "a").unwrap().port;
        assert_eq!(shown_command(&p, "a", "deploy --port {port}"), format!("cd {}\ndeploy --port {port}", wt.display()));
    }

    #[tokio::test]
    async fn script_expands_placeholders_once() {
        let (_d, p, out) = go("echo port={port}", 10).await;
        let port = crate::slots::env::slot_env(&p, "a").unwrap().port;
        assert!(out.input.report.contains(&format!("port={port}")), "{}", out.input.report);
    }
}

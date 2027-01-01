//! Agent guardrails: external feedback screen, tainted round limits and audit

pub mod audit;
pub mod model;
pub mod paths;
pub mod quota;
pub mod routes;
pub mod screen;
pub mod snapshot;

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Settings for screen and audit calls (read from the environment)
#[derive(Clone, Debug)]
pub struct GuardConfig {
    pub claude_bin: String,
    pub screen_model: String,
    pub audit_model: String,
    pub screen_timeout: Duration,
    pub audit_timeout: Duration,
}

impl GuardConfig {
    pub fn from_env() -> Self {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        Self {
            claude_bin: env("SF_CLAUDE_BIN", "claude"),
            screen_model: env("SF_GUARD_SCREEN_MODEL", "claude-haiku-5-5"),
            audit_model: env("SF_GUARD_AUDIT_MODEL", "claude-sonnet-5-6"),
            screen_timeout: Duration::from_secs(60),
            audit_timeout: Duration::from_secs(300),
        }
    }
}

/// Does the job carry a taint mark: active taint, or a task opened in a tainted round and not audited
/// yet (`tasks[audited_tasks..]`; independent of stage)
pub fn job_tainted(job: &crate::jobs::model::Job) -> bool {
    job.taint.is_some() || unaudited_tainted(job)
}

/// Is there a tainted task opened after the last audit
pub fn unaudited_tainted(job: &crate::jobs::model::Job) -> bool {
    job.tasks[job.audited_tasks.min(job.tasks.len())..].iter().any(|t| t.tainted)
}

/// Audit/comparison base of a tainted round: in a round re-established on leaving Done, the branch's
/// fork point (tainted commits may predate the round start); with active taint the round start; with no
/// taint the branch's fork point. May be empty (round start not recorded yet). Audit, Revert,
/// `exec_allowed`, `slot_state` and the package manager check all use this.
pub fn effective_bases(job: &crate::jobs::model::Job) -> &[crate::jobs::model::BranchBase] {
    match &job.taint {
        Some(t) if t.reestablished => &job.branch_bases,
        Some(t) => &t.bases,
        None => &job.branch_bases,
    }
}

/// Regenerated folders that the ignored file comparison does not cover
pub fn regenerated_dirs() -> Vec<String> {
    snapshot::REGENERATED_DIRS.iter().map(|d| d.to_string()).collect()
}

/// Warning added to audit/revert events: regenerated folders were not verified
pub fn unverified_dirs_note(dirs: &[String]) -> String {
    let list = dirs.join(", ");
    tr!("Yeniden üretilen klasörler doğrulanmadı: {list}", "Regenerated folders were not verified: {list}")
}

/// Ends the tainted round (audit passed, approved or reverted; or there is nothing to audit):
/// the taint is lifted and tasks up to this point count as audited. `Task.tainted` stays for memory.
/// The push binding (`push_heads`) is cleared too; callers of Passed/Approve write it again afterward.
/// `checked`: the audit ran and passed, or the user approved the change. Otherwise text from an unverified
/// author stays unchecked in the task plans, and the job keeps a mark of it.
pub fn end_tainted_round(job: &mut crate::jobs::model::Job, checked: bool) {
    let trusted = match &job.taint {
        Some(t) => t.trusted_only && !t.reestablished,
        None => !unaudited_tainted(job),
    };
    if !checked && !trusted {
        job.unverified_text = Some(true);
    }
    job.taint = None;
    job.audited_tasks = job.tasks.len();
    job.push_heads = None;
}

/// Did a round with text from an unverified author end without a passed audit or the user's approval. A record
/// from before this was noted counts as such if it ever had a tainted round.
pub fn holds_unverified_text(job: &crate::jobs::model::Job) -> bool {
    job.unverified_text.unwrap_or_else(|| ever_tainted(job))
}

/// Did outside feedback ever reach the job, as far as the record tells
pub fn ever_tainted(job: &crate::jobs::model::Job) -> bool {
    job.taint.is_some() || job.feedback_rounds > 0 || job.guardrail.is_some() || job.tasks.iter().any(|t| t.tainted)
}

/// Is an agent session started in this stage tainted (Decision 2): the job is tainted and the stage is
/// Development, Chain or Test (the path ban is given to these sessions)
pub fn tainted_session(job: &crate::jobs::model::Job, stage: crate::agent::prompts::AgentStage) -> bool {
    use crate::agent::prompts::AgentStage;
    job_tainted(job) && matches!(stage, AgentStage::Development | AgentStage::Chain | AgentStage::Test)
}

/// Decision on running worktree code in a tainted round
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecGate {
    Allow,
    /// Build files changed (or could not be verified): user approval required
    NeedsHuman,
}

/// May code in the slot worktree run without asking (allowed Bash command, `test`, app start): if
/// limiting is on and the job is tainted, build files must match the base (the taint's, else the
/// branch's fork point) and the job start snapshot. No slot or base means `NeedsHuman` (fail-closed).
pub async fn exec_allowed(project: &crate::model::Project, job: &crate::jobs::model::Job, slot: Option<&str>) -> ExecGate {
    if !project.pipeline.guardrails.contain_tainted || !job_tainted(job) {
        return ExecGate::Allow;
    }
    let Some(slot) = slot else { return ExecGate::NeedsHuman };
    let bases = effective_bases(job);
    // There is taint but no round start record, and no tainted session has started yet with this taint
    // (Decision 2; the record is taken from the branch tips on firing, else before the agent starts): the
    // worktree is in its state from before the round. If a session has started (or the taint was
    // re-established), the round start is unknown, so ask.
    if bases.is_empty() && job.taint.as_ref().is_some_and(|t| !t.session_started && !t.reestablished) {
        return ExecGate::Allow;
    }
    if bases.is_empty() {
        return ExecGate::NeedsHuman;
    }
    let dirs = crate::slots::worktree::repo_dirs(project, slot);
    let baseline = job.taint.as_ref().and_then(|t| t.snapshot.as_ref());
    if snapshot::build_files_changed(project, &dirs, bases, baseline).await { ExecGate::NeedsHuman } else { ExecGate::Allow }
}

/// Proof that the tainted round gate was passed. Every path that runs code in a slot worktree
/// (`run_tests`, chain script `run_shell_env`, app `AppProcs::start`) requires it; produced by
/// `exec_permit` or user approval (`user_approved`).
pub struct ExecPermit(());

impl ExecPermit {
    #[cfg(test)]
    pub fn for_test() -> Self {
        ExecPermit(())
    }

    /// Permit for a run the user explicitly approved (chain script in a tainted round, one time); obtained
    /// only with a worktree fingerprint re-verified after the approval
    pub fn user_approved(_fp: VerifiedFingerprint) -> Self {
        ExecPermit(())
    }
}

/// Worktree fingerprint shown when the user approved running a Script in a tainted round.
/// It is not a permit: `script::run` checks it with `verify_fingerprint` right before running.
pub struct ScriptApproval {
    pub fingerprint: String,
}

/// Proof that the worktree fingerprint shown at approval was recomputed right before running and came
/// out the same (only `verify_fingerprint` produces it)
pub struct VerifiedFingerprint(());

/// Is the worktree state the same as the fingerprint at the time approval was requested
pub async fn verify_fingerprint(project: &crate::model::Project, job: &crate::jobs::model::Job, slot: &str, expected: &str) -> Option<VerifiedFingerprint> {
    let st = slot_state(project, job, slot).await.ok()?;
    (st.fingerprint == expected).then_some(VerifiedFingerprint(()))
}

/// State of the slot relative to the tainted round base (else the branch's fork point)
/// `Err` if there is no base (changes unknown).
pub async fn slot_state(project: &crate::model::Project, job: &crate::jobs::model::Job, slot: &str) -> anyhow::Result<snapshot::WorktreeState> {
    let bases = match effective_bases(job) {
        // Round start not recorded yet (no tainted session started): worktree is pre-round, use the fork point
        b if b.is_empty() && job.taint.as_ref().is_some_and(|t| !t.session_started) => &job.branch_bases[..],
        b => b,
    };
    anyhow::ensure!(!bases.is_empty(), "no base commit for the tainted round");
    let dirs = crate::slots::worktree::repo_dirs(project, slot);
    anyhow::ensure!(dirs.iter().all(|(r, _)| bases.iter().any(|b| &b.repo == r)), "no base commit for some repositories");
    // The round start snapshot is valid only together with the active taint's own base
    let baseline = job.taint.as_ref().filter(|t| !t.reestablished && !t.bases.is_empty() && t.bases.as_slice() == bases).and_then(|t| t.snapshot.as_ref());
    snapshot::worktree_state(project, &dirs, bases, baseline).await
}

/// Files not covered by the list and the fingerprint
fn ignored_note() -> String {
    tr!(
        "Not: node_modules (her derinlikte), yukarıda listelenen target/ klasörleri (bir target/ yalnız yanındaki Cargo.toml taban commit'inde izleniyor ve değişmemişse ve altında izlenen dosya yoksa atlanır) ve SF worktree klasöründeki izlenmeyen dosyalar listelenmez ve onay bunlara bağlanmaz. Yok sayılan diğer dosyalar dahildir; tur başında aynı hâliyle var olan dosyalar ve Software Factory'nin değiştirilmemiş kendi dosyaları listelenmez.",
        "Note: untracked files in node_modules (any depth), in the target/ folders listed above (a target/ is skipped only when the Cargo.toml next to it is tracked in the base commit and unchanged, and no tracked files live under it) and in the SF worktree folder are not listed, and the approval is not bound to them. Other ignored files are included; files that existed unchanged when the round started and Software Factory's own unmodified files are not listed."
    )
}

/// Limit on the number of changed files (in the approval description)
const MAX_LISTED_CHANGES: usize = 30;
/// Max characters of a file name shown in the description (longer ones are shortened in the middle)
const MAX_SHOWN_NAME: usize = 120;

/// Shows an untrusted file name on one line, quoted: invisible/control characters as `⟦U+XXXX⟧`, `"`
/// and `\` escaped; a long name is visibly shortened in the middle
pub(crate) fn shown_name(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let esc = |cs: &[char]| {
        cs.iter()
            .map(|&c| match c {
                '"' => "\\\"".to_string(),
                '\\' => "\\\\".to_string(),
                c if c.is_control() || crate::permissions::is_hidden_char(c) => format!("⟦U+{:04X}⟧", c as u32),
                c => c.to_string(),
            })
            .collect::<String>()
    };
    let body = if chars.len() > MAX_SHOWN_NAME {
        let (head, tail) = (&chars[..MAX_SHOWN_NAME * 2 / 3], &chars[chars.len() - MAX_SHOWN_NAME / 3..]);
        let cut = chars.len() - head.len() - tail.len();
        format!("{}…[+{cut}]…{}", esc(head), esc(tail))
    } else {
        esc(&chars)
    };
    format!("\"{body}\"")
}

/// User-facing path of a `<repo>:<path>` key: path only for the main repo (`.`), `<subproject>/<path>`
/// for a subproject; git folder entries (`git:…`) as they are
pub fn path_label(key: &str) -> String {
    if key.starts_with("git:") {
        return key.to_string();
    }
    match key.split_once(':') {
        Some((".", p)) | Some(("", p)) => p.to_string(),
        Some((r, p)) => format!("{r}/{p}"),
        None => key.to_string(),
    }
}

/// Display of ignored file changes: the first `MAX_LISTED_CHANGES` names (`path_label`, `shown_name`)
/// comma separated, and the number not shown
pub fn ignored_list(keys: &[String]) -> (String, usize) {
    let list = keys.iter().take(MAX_LISTED_CHANGES).map(|e| shown_name(&path_label(e))).collect::<Vec<_>>().join(", ");
    (list, keys.len().saturating_sub(MAX_LISTED_CHANGES))
}

/// Unscanned `target/` folders (a heading if any, then one folder per line)
fn skipped_lines(st: &snapshot::WorktreeState) -> Vec<String> {
    if st.skipped.is_empty() {
        return vec![];
    }
    let show = |e: &String| match e.split_once(':') {
        Some((".", p)) | Some(("", p)) => shown_name(&format!("{p}/")),
        Some((r, p)) => format!("{}: {}", shown_name(r), shown_name(&format!("{p}/"))),
        None => shown_name(e),
    };
    let mut out = vec![tr!("Taranmayan derleme çıktısı klasörleri:", "Build output folders not scanned:")];
    out.extend(st.skipped.iter().take(MAX_LISTED_CHANGES).map(|e| format!("  {}", show(e))));
    if st.skipped.len() > MAX_LISTED_CHANGES {
        let more = st.skipped.len() - MAX_LISTED_CHANGES;
        out.push(tr!("+{more} klasör daha", "+{more} more folders"));
    }
    out
}

/// Description of the Script approval request: files changed since the base, build/protected files
/// first; one file per line (quoted, invisible characters escaped), at most 30 files and "+N more".
/// Says so explicitly if it could not be computed.
pub fn changes_description(state: Option<&snapshot::WorktreeState>, extra: &[String]) -> String {
    let Some(st) = state else {
        return tr!(
            "Bu kirli turda değişen dosyalar hesaplanamadı (değişiklikler bilinmiyor).",
            "Files changed in this tainted round could not be computed (changes unknown)."
        );
    };
    if st.changed.is_empty() {
        let mut out = vec![tr!("Bu kirli turda değişen dosya yok.", "No files changed in this tainted round.")];
        out.extend(skipped_lines(st));
        out.push(ignored_note());
        return out.join("\n");
    }
    let show = |e: &String| match e.split_once(':') {
        Some((".", p)) | Some(("", p)) => shown_name(p),
        Some((r, p)) => format!("{}: {}", shown_name(r), shown_name(p)),
        None => shown_name(e),
    };
    let path_of = |e: &String| e.split_once(':').map_or(e.clone(), |(_, p)| p.to_string());
    let (build, other): (Vec<&String>, Vec<&String>) = st.changed.iter().partition(|e| {
        let p = path_of(e);
        paths::is_build_file(&p) || paths::is_protected(&p, extra)
    });
    let mut left = MAX_LISTED_CHANGES;
    let mut take = |v: &[&String]| {
        let n = v.len().min(left);
        left -= n;
        v[..n].iter().map(|e| format!("  {}", show(e))).collect::<Vec<_>>()
    };
    let (b, o) = (take(&build), take(&other));
    let mut out = vec![];
    if !b.is_empty() {
        out.push(tr!("Bu kirli turda değişen yapı/yapılandırma dosyaları:", "Build/config files changed in this tainted round:"));
        out.extend(b.iter().cloned());
    }
    if !o.is_empty() {
        out.push(tr!("Diğer değişen dosyalar:", "Other changed files:"));
        out.extend(o.iter().cloned());
    }
    let more = st.changed.len() - b.len() - o.len();
    if more > 0 {
        out.push(tr!("+{more} dosya daha", "+{more} more"));
    }
    out.extend(skipped_lines(st));
    out.push(ignored_note());
    out.join("\n")
}

/// Permit to run worktree code (if `exec_allowed` passes); `None` if build files changed in a tainted
/// round
pub async fn exec_permit(project: &crate::model::Project, job: &crate::jobs::model::Job, slot: &str) -> Option<ExecPermit> {
    (exec_allowed(project, job, Some(slot)).await == ExecGate::Allow).then_some(ExecPermit(()))
}

/// Cleanup permit for a slot with no job record (deleted job). The taint is lost with the job record,
/// so the lease's mark is checked: with limiting on, only an explicitly clean (`Some(false)`) and
/// unheld lease gets a permit; if tainted or unknown (old lease without a mark) no command runs. No
/// permit at all while the lease is held.
pub fn orphan_permit(project: &crate::model::Project, lease: &crate::slots::lease::SlotLease) -> Option<ExecPermit> {
    let clean = !project.pipeline.guardrails.contain_tainted || lease.tainted == Some(false);
    (lease.held.is_none() && clean).then_some(ExecPermit(()))
}

/// Syncs the tainted round mark on the job's lease with the job state (`job_tainted`): tainted when a
/// tainted round starts (rule actions, agent start), clean when the round ends clean (audit passed,
/// approval, revert)
pub async fn sync_lease_taint(state: &crate::api::AppState, project_id: &str, job: &crate::jobs::model::Job) {
    state.leases.mark_job(project_id, &job.id, job_tainted(job)).await;
}

/// In a tainted round (with limiting on) a chain script runs only with user approval
pub fn script_needs_approval(project: &crate::model::Project, job: &crate::jobs::model::Job) -> bool {
    project.pipeline.guardrails.contain_tainted && job_tainted(job)
}

/// Reason for work not run because build files changed in a tainted round (job event / stop reason)
pub fn exec_refused_reason(what: &str) -> String {
    tr!(
        "Dış geri bildirimle açılan turda yapı dosyaları değişti; '{what}' kullanıcı onayı olmadan çalıştırılmaz",
        "Build files changed in a round opened by external feedback; '{what}' does not run without the user's approval"
    )
}

/// Empty, SF-owned working folder for the screen/audit `claude` calls
pub fn work_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("guard").join("work")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tainted_session_in_dev_chain_and_test() {
        use crate::agent::prompts::AgentStage;
        let mut j = crate::jobs::model::Job::new("p1", "SF-1".into());
        assert!(!tainted_session(&j, AgentStage::Development));
        j.taint = Some(model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        for (stage, want) in [(AgentStage::Development, true), (AgentStage::Chain, true), (AgentStage::Test, true), (AgentStage::Planning, false), (AgentStage::Analysis, false)] {
            assert_eq!(tainted_session(&j, stage), want, "{stage:?}");
        }
    }

    #[test]
    fn changes_description_lists_build_files_first_and_caps() {
        let st = |v: Vec<String>| snapshot::WorktreeState { changed: v, fingerprint: String::new(), skipped: vec![] };
        let d = changes_description(Some(&st(vec![".:src/a.rs".into(), ".:package.json".into(), "api:Makefile".into(), ".:docs/secret/x".into()])), &["docs/secret/**".into()]);
        let lines: Vec<&str> = d.lines().collect();
        assert_eq!(lines[..6], [tr!("Bu kirli turda değişen yapı/yapılandırma dosyaları:", "Build/config files changed in this tainted round:").as_str(), "  \"package.json\"", "  \"api\": \"Makefile\"", "  \"docs/secret/x\"", tr!("Diğer değişen dosyalar:", "Other changed files:").as_str(), "  \"src/a.rs\""], "{d}");
        let many: Vec<String> = (0..40).map(|i| format!(".:f{i}.txt")).collect();
        let d = changes_description(Some(&st(many)), &[]);
        assert!(d.contains(&tr!("+10 dosya daha", "+10 more")) && d.contains("f29.txt") && !d.contains("f30.txt"), "{d}");
        assert!(d.ends_with(&ignored_note()) && changes_description(Some(&st(vec![])), &[]).ends_with(&ignored_note()), "{d}");
        assert!(changes_description(None, &[]).contains(&tr!("bilinmiyor", "unknown")));
    }

    #[test]
    fn changes_description_lists_skipped_target_dirs() {
        let st = snapshot::WorktreeState { changed: vec![], fingerprint: String::new(), skipped: vec![".:server/target".into(), "api:target".into()] };
        let d = changes_description(Some(&st), &[]);
        assert!(d.contains(&tr!("Taranmayan derleme çıktısı klasörleri:", "Build output folders not scanned:")) && d.contains("\n  \"server/target/\"\n  \"api\": \"target/\"\n"), "{d}");
        assert!(d.ends_with(&ignored_note()));
    }

    #[test]
    fn changes_description_escapes_untrusted_names() {
        let st = |v: Vec<String>| snapshot::WorktreeState { changed: v, fingerprint: String::new(), skipped: vec![] };
        let long = format!("{}{}", "a".repeat(200), "TAIL.sh");
        let d = changes_description(Some(&st(vec![".:x\u{202E}hs.exe".into(), ".:a\nb\u{2800}\u{E0041}\".txt".into(), format!(".:{long}")])), &[]);
        assert!(d.contains("  \"x⟦U+202E⟧hs.exe\""), "{d}");
        assert!(d.contains("  \"a⟦U+000A⟧b⟦U+2800⟧⟦U+E0041⟧\\\".txt\""), "{d}");
        assert!(d.contains("…[+") && d.contains("TAIL.sh\"") && !d.contains(&"a".repeat(100)), "{d}");
        assert!(!d.chars().any(|c| c != '\n' && (c.is_control() || crate::permissions::is_hidden_char(c))), "{d:?}");
        // each file on its own line (.sh counts as a build file): 2 headings + 3 files + note
        assert_eq!(d.lines().count(), 6, "{d}");
    }

    #[tokio::test]
    async fn slot_state_without_base_is_unknown_and_deny_targets_cover_slot() {
        let d = tempfile::tempdir().unwrap();
        let mut p = crate::slots::testutil::git_project(d.path());
        crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let mut j = crate::jobs::model::Job::new("p1", "SF-1".into());
        j.taint = Some(model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        assert!(slot_state(&p, &j, "a").await.is_err(), "no taint base and no branch base: changes unknown");
        // a slot folder configured outside the project also becomes an absolute forbidden root
        let (roots, _) = snapshot::deny_targets(&p, Some("a"));
        assert!(roots.contains(&p.slots.slot_path(&p, "a")), "{roots:?}");
        let mut sorted = roots.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(roots, sorted);
        p.path = d.path().join("x").to_string_lossy().into_owned();
        assert!(snapshot::deny_targets(&p, Some("a")).0.contains(&p.slots.slot_path(&p, "a")));
    }


    #[test]
    fn job_tainted_ignores_audited_tasks() {
        let mut j = crate::jobs::model::Job::new("p1", "SF-1".into());
        j.tasks.push(crate::jobs::model::Task { id: "t".into(), key: "SF-1-1".into(), title: "t".into(), plan: String::new(), state: crate::jobs::model::TaskState::Done, depends_on: vec![], commit: None, note: None, summary: None, fix: true, tainted: true });
        assert!(job_tainted(&j));
        j.audited_tasks = 1;
        assert!(!job_tainted(&j));
        j.audited_tasks = 5; // an old/broken count does not overflow
        assert!(!job_tainted(&j));
        let mut t = j.tasks[0].clone();
        t.id = "t2".into();
        j.audited_tasks = 1;
        j.tasks.push(t);
        assert!(job_tainted(&j), "a later tainted task re-taints");
        j.tasks[1].tainted = false;
        end_tainted_round(&mut j, true);
        assert_eq!(j.audited_tasks, 2);
    }

    #[tokio::test]
    async fn reestablished_taint_without_base_asks() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let mut j = crate::jobs::model::Job::new("p1", "SF-1".into());
        j.taint = Some(model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        assert_eq!(exec_allowed(&p, &j, Some("a")).await, ExecGate::Allow, "fresh round before any tainted session");
        j.taint.as_mut().unwrap().reestablished = true;
        assert_eq!(exec_allowed(&p, &j, Some("a")).await, ExecGate::NeedsHuman, "re-established taint: round start unknown");
    }

    #[test]
    fn effective_bases_follow_round_kind() {
        use crate::jobs::model::BranchBase;
        let mut j = crate::jobs::model::Job::new("p1", "SF-1".into());
        let fork = vec![BranchBase { repo: ".".into(), sha: "f".repeat(40) }];
        let round = vec![BranchBase { repo: ".".into(), sha: "r".repeat(40) }];
        j.branch_bases = fork.clone();
        assert_eq!(effective_bases(&j), &fork[..], "no taint: fork point");
        j.taint = Some(model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: round.clone(), snapshot: None, trusted_only: false, reestablished: false, session_started: true });
        assert_eq!(effective_bases(&j), &round[..]);
        j.taint.as_mut().unwrap().reestablished = true;
        assert_eq!(effective_bases(&j), &fork[..], "re-established: whole branch");
    }

    #[tokio::test]
    async fn started_session_without_base_asks() {
        let d = tempfile::tempdir().unwrap();
        let p = crate::slots::testutil::git_project(d.path());
        crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        let mut j = crate::jobs::model::Job::new("p1", "SF-1".into());
        j.taint = Some(model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: true });
        assert_eq!(exec_allowed(&p, &j, Some("a")).await, ExecGate::NeedsHuman);
    }

    #[test]
    fn work_dir_is_under_data_dir() {
        assert_eq!(work_dir(Path::new("/d")), PathBuf::from("/d/guard/work"));
    }

    #[test]
    fn defaults_when_env_unset() {
        // Verifies only the fixed durations, without touching environment variables
        let c = GuardConfig::from_env();
        assert_eq!(c.screen_timeout, Duration::from_secs(60));
        assert_eq!(c.audit_timeout, Duration::from_secs(300));
    }

    #[test]
    fn ignored_list_escapes_and_truncates() {
        let mut names: Vec<String> = (0..32).map(|i| format!(".:f{i}.log")).collect();
        names[0] = ".:a\u{202E}b".into();
        names[1] = "web:x.log".into();
        let (list, more) = ignored_list(&names);
        assert_eq!(more, 2);
        assert_eq!(list.matches(", ").count(), 29, "30 names shown");
        assert!(list.starts_with("\"a⟦U+202E⟧b\", \"web/x.log\", \"f2.log\""), "{list}");
        assert_eq!(ignored_list(&names[..2]), ("\"a⟦U+202E⟧b\", \"web/x.log\"".to_string(), 0));
        assert_eq!(path_label(".:.github/workflows/ci.yml"), ".github/workflows/ci.yml");
        assert_eq!(path_label("api:package.json"), "api/package.json");
        assert_eq!(path_label("git:hooks/pre-push"), "git:hooks/pre-push");
    }
}
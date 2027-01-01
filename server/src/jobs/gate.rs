//! Gate mechanism independent of the stage: records the result of a check stage (e.g. Test), decides on
//! going back to development when it fails, and builds the fix task.

use serde::Deserialize;

use crate::jobs::chain::ChainNode;
use crate::jobs::model::*;

/// Result reported by the gate agent (body of `POST /api/agent/test-report`)
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateInput {
    pub passed: bool,
    pub report: String,
    #[serde(default)]
    pub failures: Vec<String>,
    /// Criteria that could not be tried with the available tools (Test only)
    #[serde(default)]
    pub untested: Vec<Untested>,
    /// Forwarded external notes (structured); filled only by the server, not read from the agent's body
    #[serde(skip)]
    pub feedback: Vec<crate::guardrails::model::FeedbackNote>,
}

/// At most this many bytes of the report go into the fix task's plan
const FIX_REPORT_BYTES: usize = 16 * 1024;

pub fn validate(input: &GateInput) -> Result<(), String> {
    if input.report.trim().is_empty() {
        return Err(err_tr!("Rapor boş", "The report is empty"));
    }
    if input.report.len() > MAX_REPORT_BYTES {
        return Err(err_tr!("Rapor çok uzun (en fazla {} KiB)", "The report is too long (max {} KiB)", MAX_REPORT_BYTES / 1024));
    }
    if input.passed && !input.failures.is_empty() {
        return Err(err_tr!("Geçen testte hata listesi boş olmalı", "A passing report must have no failures"));
    }
    if !input.passed && input.failures.is_empty() && input.untested.is_empty() {
        return Err(err_tr!("Kalan testte en az bir hata gerekli", "A failing report needs at least one failure"));
    }
    if input.failures.len() > MAX_FAILURES {
        return Err(err_tr!("En fazla {MAX_FAILURES} hata bildirilebilir", "At most {MAX_FAILURES} failures can be reported"));
    }
    if input.failures.iter().any(|f| f.trim().is_empty() || f.chars().count() > MAX_FAILURE_CHARS) {
        return Err(err_tr!(
            "Her hata boş olmamalı ve en fazla {MAX_FAILURE_CHARS} karakter olmalı",
            "Each failure must be non-empty and at most {MAX_FAILURE_CHARS} characters"
        ));
    }
    if input.untested.len() > MAX_FAILURES {
        return Err(err_tr!("En fazla {MAX_FAILURES} denenmemiş madde bildirilebilir", "At most {MAX_FAILURES} untested items can be reported"));
    }
    if input.untested.iter().flat_map(|u| [&u.what, &u.why]).any(|t| t.trim().is_empty() || t.chars().count() > MAX_FAILURE_CHARS) {
        return Err(err_tr!(
            "Denenmemiş her maddede ne ve neden yazılı olmalı (en fazla {MAX_FAILURE_CHARS} karakter)",
            "Each untested item needs `what` and `why`, at most {MAX_FAILURE_CHARS} characters each"
        ));
    }
    Ok(())
}

/// The last check of this round, if the test found nothing wrong but left something untried
pub fn only_untested(job: &Job) -> Option<&CheckRun> {
    job.checks.last().filter(|c| job.stage == Stage::Test && c.stage == Stage::Test && c.round == job.fix_rounds && c.passed && !c.untested.is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Move to the next node (reserved for chain nodes, PR/deploy; Test does this directly with the
    /// transition setting)
    #[allow(dead_code)]
    Advance,
    Rework,
    Hold,
}

/// After a failed check: back to development if automatic and the limit is not reached, otherwise wait.
pub fn on_failure(policy: Transition, used: u32, max: u32) -> Outcome {
    if policy == Transition::Auto && used < max { Outcome::Rework } else { Outcome::Hold }
}

/// Appends the result to the job's history (at most `MAX_CHECKS`, old ones are dropped).
pub fn record(job: &mut Job, input: GateInput) -> CheckRun {
    push_check(job, input, None)
}

/// Records the result of a chain node (with the node's id and its name at the time).
pub fn record_node(job: &mut Job, input: GateInput, node: &ChainNode) -> CheckRun {
    push_check(job, input, Some(node))
}

fn push_check(job: &mut Job, input: GateInput, node: Option<&ChainNode>) -> CheckRun {
    let check = CheckRun {
        id: uuid::Uuid::new_v4().to_string(),
        stage: job.stage,
        round: job.fix_rounds,
        // Without a failure nothing is wrong, whichever way the agent reported the untried items
        passed: input.passed || (input.failures.is_empty() && !input.untested.is_empty()),
        report: input.report,
        failures: input.failures,
        untested: input.untested,
        at: chrono::Utc::now(),
        node: node.map(|n| n.id.clone()),
        node_name: node.map(|n| n.name.clone()),
        feedback: input.feedback,
    };
    job.checks.push(check.clone());
    if job.checks.len() > MAX_CHECKS {
        let n = job.checks.len() - MAX_CHECKS;
        job.checks.drain(..n);
    }
    check
}

fn clip_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// For a chain run, the node's name (id if there is none)
fn chain_step(check: &CheckRun) -> Option<&str> {
    (check.stage == Stage::Chain).then(|| check.node_name.as_deref().or(check.node.as_deref()).unwrap_or("?"))
}

/// Key of a task added to the job's plan
pub fn next_task_key(job: &Job) -> String {
    let prefix = format!("{}-", job.key);
    let next = job.tasks.iter().filter_map(|t| t.key.strip_prefix(&prefix)?.parse::<u32>().ok()).max().unwrap_or(0) + 1;
    format!("{prefix}{next}")
}

/// Fix task that goes to development from a failed check.
pub fn fix_task(job: &Job, check: &CheckRun) -> Task {
    let k = job.fix_rounds + 1;
    let failures: String = check.failures.iter().map(|f| format!("- {}\n", f.trim())).collect();
    let report = clip_bytes(check.report.trim(), FIX_REPORT_BYTES);
    let clipped = if report.len() < check.report.trim().len() { "\n[truncated]" } else { "" };
    // The plan goes to the agent: instruction and label lines are English regardless of the UI language
    // (CLAUDE.md); only the title the user sees is in the UI language. The detailed agent instruction
    // (reproduce first, fix the root cause) is in the development prompt (`prompts::DEVELOPMENT_HEAD`).
    let h_failures = "## Failures";
    let (intro, h_report, title) = match chain_step(check) {
        Some(name) => (
            format!("Fix the failures found by the chain step '{name}' (round {k})."),
            "## Step output",
            tr!("Zincir düzeltmesi: {name} (tur {k})", "Fix chain step: {name} (round {k})"),
        ),
        None => (
            format!("Fix the failures found by the acceptance test (round {k})."),
            "## Test report",
            tr!("Test düzeltmesi (tur {k})", "Fix test failures (round {k})"),
        ),
    };
    let (title, plan) = if check.passed {
        // Nothing failed: the user wants proof for what the test could not try
        let items: String = check.untested.iter().map(|u| format!("- {} (not tried because: {})\n", u.what.trim(), u.why.trim())).collect();
        let plan = format!(
            "The acceptance test (round {k}) found no failures but could not try the items below. Prove each one with an automated test in the code. If a test shows that an item does not hold, fix the code. Name the test for each item in the note.\n\n## Not tested\n{items}"
        );
        (tr!("Denenmemiş maddeler için test (tur {k})", "Tests for untested items (round {k})"), plan)
    } else {
        (title, format!("{intro}\n\n{h_failures}\n{failures}\n{h_report}\n{report}{clipped}\n"))
    };
    Task {
        id: uuid::Uuid::new_v4().to_string(),
        key: next_task_key(job),
        title,
        plan,
        state: TaskState::Todo,
        depends_on: vec![],
        commit: None,
        note: None,
        fix: true,
        summary: None,
        tainted: !check.feedback.is_empty() || job.taint.is_some(),
    }
}

/// Adds a fix task from the last failed check and returns the job to development.
pub fn rework(job: &mut Job) {
    let Some(check) = job.checks.last().cloned() else { return };
    if !check.feedback.is_empty() {
        // An old record without outside text so far: from here on it is known
        if job.unverified_text.is_none() && !crate::guardrails::ever_tainted(job) {
            job.unverified_text = Some(false);
        }
        job.feedback_rounds += 1;
        let trusted = crate::autonomous::all_trusted(&check.feedback);
        match job.taint.as_mut() {
            Some(t) => t.trusted_only &= trusted,
            None => {
                // A tainted task without a taint record: its source is unknown
                let trusted_only = trusted && !crate::guardrails::unaudited_tainted(job);
                job.taint = Some(crate::guardrails::model::Taint { since: check.at, wait_node: check.node.clone().unwrap_or_default(), bases: vec![], snapshot: None, trusted_only, reestablished: false, session_started: false });
            }
        }
    }
    let task = fix_task(job, &check);
    job.tasks.push(task);
    job.push_heads = None;
    job.fix_rounds += 1;
    let k = job.fix_rounds;
    job.stage = Stage::Development;
    job.state = JobState::Waiting;
    job.phase = None;
    job.chain_node = None;
    job.note.clear();
    let text = match chain_step(&check) {
        Some(name) => tr!("Zincir adımı '{name}' başarısız; düzeltme turu {k} geliştirmeye alındı", "Chain step '{name}' failed; fix round {k} sent to development"),
        None if check.passed => tr!("Denenmemiş maddeler geliştirmeye alındı (düzeltme turu {k})", "Untested items sent to development (fix round {k})"),
        None => tr!("Test başarısız; düzeltme turu {k} geliştirmeye alındı", "Test failed; fix round {k} sent to development"),
    };
    job.push_event(text, EventTone::Warn);
}

#[cfg(test)]
mod tests {
    #[test]
    fn record_moves_feedback_into_check() {
        use crate::guardrails::model::{FeedbackNote, ScreenLabel};
        let mut job = Job::new("p1", "SF-1".into());
        let note = FeedbackNote {
            id: "i".into(),
            author: "ayse".into(),
            author_id: None,
            trust: crate::integrations::pr::Trust::Trusted,
            text: "ayse: x".into(),
            body: "x".into(),
            at: None,
            label: ScreenLabel::Unscreened,
            reason: None,
        };
        let input = GateInput { passed: false, report: "r".into(), failures: vec!["f".into()], untested: vec![], feedback: vec![note.clone()] };
        let check = record(&mut job, input);
        assert_eq!(check.feedback, vec![note.clone()]);
        assert_eq!(job.checks.last().unwrap().feedback, vec![note]);
    }

    use super::*;

    #[test]
    fn untested_items_are_limited_and_optional() {
        // a report from an older client has no such field, and neither has an old record
        let old: GateInput = serde_json::from_str(r#"{"passed":true,"report":"ok"}"#).unwrap();
        assert!(old.untested.is_empty() && validate(&old).is_ok());
        let old: CheckRun = serde_json::from_str(r#"{"id":"c","stage":"test","round":0,"passed":true,"report":"ok","at":"2026-01-01T00:00:00Z"}"#).unwrap();
        assert!(old.untested.is_empty());
        let with = |n: usize, what: &str, why: &str| GateInput { passed: false, report: "r".into(), failures: vec![], untested: vec![Untested { what: what.into(), why: why.into() }; n], feedback: vec![] };
        assert!(validate(&with(1, "a", "b")).is_ok(), "no failure is needed beside them");
        assert!(validate(&with(0, "a", "b")).is_err());
        assert!(validate(&with(MAX_FAILURES + 1, "a", "b")).is_err());
        assert!(validate(&with(1, " ", "b")).is_err());
        assert!(validate(&with(1, "a", "")).is_err());
        assert!(validate(&with(1, "a", &"x".repeat(MAX_FAILURE_CHARS + 1))).is_err());
    }

    fn tk(key: &str) -> Task {
        Task { id: key.into(), key: key.into(), title: key.into(), plan: String::new(), state: TaskState::Done, depends_on: vec![], commit: None, note: None, summary: None, fix: false, tainted: false }
    }

    fn failed(report: &str, failures: &[&str]) -> GateInput {
        GateInput { passed: false, report: report.into(), failures: failures.iter().map(|s| s.to_string()).collect(), untested: vec![], feedback: vec![] }
    }

    #[test]
    fn on_failure_table() {
        assert_eq!(on_failure(Transition::Auto, 0, 3), Outcome::Rework);
        assert_eq!(on_failure(Transition::Auto, 3, 3), Outcome::Hold);
        assert_eq!(on_failure(Transition::Manual, 0, 3), Outcome::Hold);
    }

    #[test]
    fn rework_taint_since_is_the_triggering_check_time() {
        use crate::guardrails::model::{FeedbackNote, ScreenLabel};
        let mut j = Job::new("p", "SF-1".into());
        let at = chrono::Utc::now() - chrono::Duration::seconds(30);
        j.checks.push(CheckRun {
            id: "c".into(),
            stage: Stage::Test,
            round: 0,
            passed: false,
            report: "r".into(),
            failures: vec![],
            at,
            node: None,
            node_name: None,
            untested: vec![], feedback: vec![FeedbackNote {
                id: "n".into(),
                author: "bob".into(),
                author_id: None,
                trust: crate::integrations::pr::Trust::Trusted,
                text: "t".into(),
                body: String::new(),
                at: None,
                label: ScreenLabel::Ok,
                reason: None,
            }],
        });
        rework(&mut j);
        assert_eq!(j.taint.unwrap().since, at);
    }

    #[test]
    fn fix_task_is_marked_fix() {
        let mut j = Job::new("p", "SF-1".into());
        let c = record(&mut j, failed("r", &["x"]));
        assert!(fix_task(&j, &c).fix);
    }

    #[test]
    fn fix_task_key_skips_gaps() {
        let mut j = Job::new("p", "SF-1".into());
        j.tasks = vec![tk("SF-1-1"), tk("SF-1-3")];
        let c = record(&mut j, failed("r", &["x"]));
        assert_eq!(fix_task(&j, &c).key, "SF-1-4");
    }

    #[test]
    fn fix_task_plan_lines_are_english_with_failures() {
        let mut j = Job::new("p", "SF-1".into());
        j.tasks = vec![tk("SF-1-1")];
        let c = record(&mut j, failed(&"x".repeat(100 * 1024), &["POST /login returns 500"]));
        let t = fix_task(&j, &c);
        // plan lines that go to the agent are English regardless of the UI language (CLAUDE.md); title in the
        // UI language
        assert!(t.plan.starts_with("Fix the failures found by the acceptance test (round 1)."), "{}", &t.plan[..200]);
        assert!(t.plan.contains("## Failures\n- POST /login returns 500"), "{}", &t.plan[..200]);
        assert!(t.plan.contains("## Test report"));
        assert_eq!(t.title, tr!("Test düzeltmesi (tur 1)", "Fix test failures (round 1)"));
        // the agent instruction is in the development prompt, not in the plan
        assert!(!t.plan.contains("Reproduce each failure"), "{}", &t.plan[..200]);
        assert!(t.plan.len() < 20 * 1024);
        assert_eq!(t.state, TaskState::Todo);
        assert!(t.depends_on.is_empty());
    }

    #[test]
    fn validate_rules() {
        assert!(validate(&failed("r", &[])).is_err());
        assert!(validate(&GateInput { passed: true, report: "r".into(), failures: vec!["x".into()], untested: vec![], feedback: vec![] }).is_err());
        let many: Vec<String> = (0..31).map(|i| format!("f{i}")).collect();
        assert!(validate(&GateInput { passed: false, report: "r".into(), failures: many, untested: vec![], feedback: vec![] }).is_err());
        assert!(validate(&GateInput { passed: true, report: " ".into(), failures: vec![], untested: vec![], feedback: vec![] }).is_err());
        assert!(validate(&GateInput { passed: true, report: "x".repeat(MAX_REPORT_BYTES + 1), failures: vec![], untested: vec![], feedback: vec![] }).is_err());
        assert!(validate(&failed("r", &[""])).is_err());
        assert!(validate(&failed("r", &[&"x".repeat(MAX_FAILURE_CHARS + 1)])).is_err());
        assert!(validate(&failed("r", &["x"])).is_ok());
        assert!(validate(&GateInput { passed: true, report: "ok".into(), failures: vec![], untested: vec![], feedback: vec![] }).is_ok());
    }

    #[test]
    fn record_caps_history() {
        let mut j = Job::new("p", "SF-1".into());
        for i in 0..MAX_CHECKS + 5 {
            record(&mut j, failed(&format!("r{i}"), &["x"]));
        }
        assert_eq!(j.checks.len(), MAX_CHECKS);
        assert_eq!(j.checks.last().unwrap().report, format!("r{}", MAX_CHECKS + 4));
    }

    #[test]
    fn fix_task_for_chain_uses_node_name() {
        let mut j = Job::new("p", "SF-1".into());
        j.stage = Stage::Chain;
        j.tasks = vec![tk("SF-1-1")];
        let node = crate::jobs::chain::tests::script("deploy", "x");
        let c = record_node(&mut j, failed("boom", &["exit 1"]), &node);
        assert_eq!((c.node.as_deref(), c.node_name.as_deref()), (Some("deploy"), Some("deploy name")));
        let t = fix_task(&j, &c);
        assert!(t.title.contains("deploy name"), "{}", t.title);
        assert!(t.plan.contains("deploy name"), "{}", t.plan);
        assert!(t.plan.contains("## Step output"), "{}", t.plan);
        assert!(!t.plan.contains("## Test report"));
    }
}

//! Agentless nodes of the chain (Script, Merge): run in the slot worktree and return the result as
//! `GateInput`; the orchestrator applies it with `Action::NodeResult`.

pub mod merge;
pub mod open_pr;
pub mod script;
pub mod wait;

use std::time::Duration;

use crate::jobs::chain::{ChainNode, NodeKind};
use crate::jobs::gate::GateInput;
use crate::integrations::secrets::Secrets;
use crate::jobs::model::{Job, PrRef, MAX_FAILURE_CHARS, MAX_REPORT_BYTES};
use crate::model::Project;

/// Result of an agentless node
#[derive(Debug, Clone)]
pub struct NodeOutput {
    pub input: GateInput,
    /// Events to write to the job as warnings
    pub events: Vec<String>,
    /// Configuration/credential problem (e.g. unapproved remote setting): the job does not count as "failed",
    /// it stops with this reason
    pub blocked: Option<String>,
    /// PRs opened/found by the Open PR node (written to the job whatever the result)
    pub prs: Vec<PrRef>,
}

/// A problem development cannot fix: the job stops at the node (`input` is not applied)
pub(crate) fn blocked(reason: String, events: Vec<String>) -> NodeOutput {
    let mut out = failed(reason.clone(), events);
    out.blocked = Some(reason);
    out
}

/// Passed result
pub(crate) fn passed(report: String, events: Vec<String>) -> NodeOutput {
    NodeOutput { input: GateInput { passed: true, report: clip_report(report), failures: vec![], untested: vec![], feedback: vec![] }, events, blocked: None, prs: vec![] }
}

/// Failed result with a single failure item (report = error text)
pub(crate) fn failed(reason: String, events: Vec<String>) -> NodeOutput {
    let reason = clip_failure(&reason);
    NodeOutput { input: GateInput { passed: false, report: clip_report(reason.clone()), failures: vec![reason], untested: vec![], feedback: vec![] }, events, blocked: None, prs: vec![] }
}

/// Builds a failed result, always clipping the report and failure items (so `gate::validate` limits are
/// not exceeded).
pub(crate) fn failed_with_report(report: String, failures: Vec<String>, events: Vec<String>) -> NodeOutput {
    let failures = failures.iter().take(crate::jobs::model::MAX_FAILURES).map(|f| clip_failure(f)).collect();
    NodeOutput { input: GateInput { passed: false, report: clip_report(report), failures, untested: vec![], feedback: vec![] }, events, blocked: None, prs: vec![] }
}

/// Clips a failure item to `MAX_FAILURE_CHARS` characters (a placeholder if empty).
pub(crate) fn clip_failure(s: &str) -> String {
    let s = s.trim();
    let s = if s.is_empty() { "?" } else { s };
    s.chars().take(MAX_FAILURE_CHARS).collect()
}

pub(crate) fn clip_report(s: String) -> String {
    if s.trim().is_empty() {
        return "-".into();
    }
    if s.len() <= MAX_REPORT_BYTES {
        return s;
    }
    let mut end = MAX_REPORT_BYTES - 16;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[truncated]", &s[..end])
}

/// Runs an agentless node. No path panics or returns `Err`: an infrastructure error is also a "failed"
/// result. `approved`: the Script run the user approved in a tainted round (`script::run`)
pub async fn run_builtin(
    project: &Project,
    secrets: &Secrets,
    job: &Job,
    node: &ChainNode,
    slot_id: &str,
    guard: merge::Guard<'_>,
    approved: Option<crate::guardrails::ScriptApproval>,
) -> NodeOutput {
    match &node.kind {
        NodeKind::Script { command, timeout_minutes } => {
            script::run(project, slot_id, job, &node.name, command, Duration::from_secs(u64::from(*timeout_minutes) * 60), approved).await
        }
        NodeKind::Merge { target_branch, push } => {
            let branch = job.branch.clone().unwrap_or_else(|| crate::slots::worktree::branch_name(&job.key));
            merge::run(project, secrets, slot_id, &branch, target_branch, *push, guard).await
        }
        NodeKind::OpenPr { target_branch, draft } => open_pr::run(project, secrets, job, slot_id, target_branch, *draft, guard).await,
        NodeKind::Prompt { .. } | NodeKind::Wait { .. } | NodeKind::Unsupported(_) => {
            failed(tr!("Bu düğüm türü burada çalıştırılamaz", "This node type cannot run here"), vec![])
        }
    }
}

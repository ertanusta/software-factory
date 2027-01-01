//! Data model of the agent guardrails (stored in the job record)

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::integrations::pr::Trust;
use crate::jobs::model::BranchBase;

/// The quarantine list holds at most this many notes
pub const MAX_QUARANTINE: usize = 50;
/// At most this many decided note keys are kept (old ones drop off)
pub const MAX_DECIDED: usize = 1000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ScreenLabel {
    #[default]
    Unscreened,
    Ok,
    Flagged,
    Forwarded,
    /// The screen could not run; a verified author's note was forwarded unscreened (fail-closed forwarding):
    /// does not go into memory
    ScreenFailed,
}

/// A single external feedback note of the Wait check (and of quarantine)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackNote {
    pub id: String,
    pub author: String,
    /// Immutable account id at the provider (quota key); `None` if unknown
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    pub trust: Trust,
    /// Output of `wait::note_line`
    pub text: String,
    /// Raw comment body (for deduplication); not stored, empty in old records
    #[serde(skip)]
    pub body: String,
    #[serde(default)]
    pub at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub label: ScreenLabel,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum QuarantineState {
    Pending,
    Forwarded,
    Dismissed,
}

/// The serialized JSON also has a server-computed `key` field (`quota::decided_key(note)`: id + text
/// digest); the UI sends it back when deciding, and if the text has changed in the meantime the
/// decision is rejected. The same serialization is written to the job file too, but `key` is ignored
/// on read and recomputed on every serialization (its source is always `note`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", into = "QuarantinedNoteJson")]
pub struct QuarantinedNote {
    pub note: FeedbackNote,
    pub reason: String,
    pub node: String,
    pub fingerprint: String,
    pub state: QuarantineState,
    #[serde(default)]
    pub delivered: bool,
    pub at: DateTime<Utc>,
}

/// Key of a decided note (`quota::decided_key`: id + text digest) and its decision
/// (`Dismissed` or a delivered `Forwarded`)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DecidedNote {
    pub key: String,
    pub state: QuarantineState,
}

/// Adds the decision to the key list (unique; at most `MAX_DECIDED`, old ones drop off)
pub fn remember_decided(list: &mut Vec<DecidedNote>, key: String, state: QuarantineState) {
    list.retain(|d| d.key != key);
    list.push(DecidedNote { key, state });
    let over = list.len().saturating_sub(MAX_DECIDED);
    list.drain(..over);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QuarantinedNoteJson {
    key: String,
    note: FeedbackNote,
    reason: String,
    node: String,
    fingerprint: String,
    state: QuarantineState,
    delivered: bool,
    at: DateTime<Utc>,
}

impl From<QuarantinedNote> for QuarantinedNoteJson {
    fn from(q: QuarantinedNote) -> Self {
        QuarantinedNoteJson { key: super::quota::decided_key(&q.note), note: q.note, reason: q.reason, node: q.node, fingerprint: q.fingerprint, state: q.state, delivered: q.delivered, at: q.at }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VerdictLabel {
    Ok,
    Suspicious,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Verdict {
    pub id: String,
    pub label: VerdictLabel,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScreenCache {
    pub node: String,
    pub fingerprint: String,
    pub verdicts: Vec<Verdict>,
    #[serde(default)]
    pub failed: bool,
    /// Was the "quarantine full" event written for this fingerprint (the event is once per fingerprint)
    #[serde(default)]
    pub full_warned: bool,
}

/// File fingerprints: key `"<repo>:<path>"` or `"git:<path>"`, value `"<size>:<sha256hex>"`
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub entries: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Taint {
    pub since: DateTime<Utc>,
    pub wait_node: String,
    #[serde(default)]
    pub bases: Vec<BranchBase>,
    #[serde(default)]
    pub snapshot: Option<Snapshot>,
    /// Every note that opened the round came from a verified author (`autonomous::all_trusted`). Missing in old
    /// records and after the taint was rebuilt: then the user decides everything in the round.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trusted_only: bool,
    /// Re-established from tainted tasks on leaving Done: round start unknown (tainted commits may be on
    /// the branch), worktree code does not run without asking until the base is recorded
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reestablished: bool,
    /// A tainted session (Development/Chain/Test) started with this taint, or the taint was re-established
    /// from tainted tasks: with no base record, the worktree no longer counts as pre-round
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_started: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AuditVerdict {
    Aligned,
    OutOfScope,
    Harmful,
    Failed,
    Risky,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GuardrailAudit {
    pub id: String,
    pub at: DateTime<Utc>,
    pub node: String,
    pub verdict: AuditVerdict,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub protected_changes: Vec<String>,
    #[serde(default)]
    pub outside_git: Vec<String>,
    #[serde(default)]
    pub snapshot_error: bool,
    #[serde(default)]
    pub diff_stat: String,
    /// Base of the audited range (per repo); Revert returns to the same base
    #[serde(default)]
    pub bases: Vec<BranchBase>,
    /// Each repo's `HEAD` at audit time; Approve and push use only this tip
    #[serde(default)]
    pub heads: Vec<BranchBase>,
    /// Regenerated folders not verified in the ignored file comparison (shown on the card)
    #[serde(default)]
    pub unverified_dirs: Vec<String>,
    /// New or changed ignored files that did not hold (not risky): shown on the card as information
    #[serde(default)]
    pub ignored_changes: Vec<String>,
    /// Revert was tried but could not finish (job still held); the UI shows "finish anyway" based on this
    #[serde(default)]
    pub revert_attempted: bool,
    /// Truncated diff the audit saw (plain text; size bounded); on the card via "Show diff"
    #[serde(default)]
    pub diff: String,
    /// The diff was truncated or some files never made it in because of the size limit
    #[serde(default)]
    pub diff_truncated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums_serialize_as_specified() {
        assert_eq!(serde_json::to_string(&ScreenLabel::Flagged).unwrap(), "\"flagged\"");
        assert_eq!(serde_json::to_string(&QuarantineState::Pending).unwrap(), "\"pending\"");
        assert_eq!(serde_json::to_string(&VerdictLabel::Suspicious).unwrap(), "\"suspicious\"");
        assert_eq!(serde_json::to_string(&AuditVerdict::OutOfScope).unwrap(), "\"outOfScope\"");
    }

    #[test]
    fn taint_roundtrips_camel_case() {
        let t = Taint { trusted_only: false,
            since: Utc::now(),
            wait_node: "n1".into(),
            bases: vec![BranchBase { repo: ".".into(), sha: "abc".into() }],
            snapshot: Some(Snapshot { entries: [("git:a.txt".to_string(), "3:ff".to_string())].into() }),
            reestablished: true,
            session_started: true,
        };
        let v = serde_json::to_value(&t).unwrap();
        assert!(v.get("waitNode").is_some());
        assert_eq!(serde_json::from_value::<Taint>(v).unwrap(), t);
    }
}

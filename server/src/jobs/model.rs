//! Job model. JSON fields are camelCase, enum values lowercase.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::chain::{self, ChainNode};
use crate::error::ApiError;
use crate::guardrails::model::{DecidedNote, FeedbackNote, GuardrailAudit, QuarantinedNote, ScreenCache, Taint};
use crate::model::{RunStatus, TokenUsage};

/// Maximum number of events kept on a job
pub const MAX_EVENTS: usize = 200;
/// Maximum number of automatic approvals among the events of a job; they have a limit of their own so that
/// hundreds of them do not push out the history. The full list is in `approvals`.
pub const MAX_AUTO_EVENTS: usize = 30;
/// Maximum number of gate runs kept on a job
pub const MAX_CHECKS: usize = 60;
/// Maximum bytes in a gate report
pub const MAX_REPORT_BYTES: usize = 64 * 1024;
/// Maximum number of failures in one report
pub const MAX_FAILURES: usize = 30;
/// Maximum characters in a single failure item
pub const MAX_FAILURE_CHARS: usize = 1000;
/// Maximum number of labels on a job and characters in one label
pub const MAX_LABELS: usize = 10;
pub const MAX_LABEL_CHARS: usize = 30;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Waits for the user: no agent, no slot, no cost
    Backlog,
    Analysis,
    Planning,
    Development,
    Test,
    /// User defined chain (nodes after Development/Test)
    Chain,
    Done,
}

impl Stage {
    pub fn next(self) -> Option<Stage> {
        match self {
            Stage::Backlog => Some(Stage::Analysis),
            Stage::Analysis => Some(Stage::Planning),
            Stage::Planning => Some(Stage::Development),
            Stage::Development => Some(Stage::Test),
            Stage::Test => Some(Stage::Done),
            Stage::Chain => Some(Stage::Done),
            Stage::Done => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Waiting,
    Running,
    Question,
    Approval,
    Blocked,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Dev,
    Review,
    Test,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    #[default]
    Feature,
    Bug,
    Improvement,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Todo,
    Active,
    Done,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Requirement {
    pub text: String,
    pub criteria: Vec<String>,
    pub repos: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub topic: String,
    pub question: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi: bool,
    #[serde(default)]
    pub answer: Option<Vec<String>>,
    /// Answered by autonomous mode with the recommended options
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// Stage in which the question was asked (missing in old records → treated as analysis)
    #[serde(default)]
    pub stage: Option<Stage>,
}

impl Question {
    pub fn stage(&self) -> Stage {
        self.stage.unwrap_or(Stage::Analysis)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub plan: String,
    pub state: TaskState,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub commit: Option<String>,
    /// Short handoff note the agent left with `task_done` (goes into the first message of later tasks)
    #[serde(default)]
    pub note: Option<String>,
    /// Plain summary the agent left with `task_done`, meant for the person who approves
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<TaskSummary>,
    /// Fix task opened from a gate/chain/Wait failure (its session can search memory)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fix: bool,
    /// Task opened in a tainted round (while external feedback was being handled)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tainted: bool,
}

/// Plain summary of a finished task (so you can decide without reading code): what changed, where to
/// look, what to watch out for
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TaskSummary {
    pub changes: Vec<String>,
    pub checks: Vec<String>,
    pub cautions: Vec<String>,
}

/// Maximum items in each list of the summary and maximum characters per item
pub const MAX_SUMMARY_ITEMS: usize = 5;
pub const MAX_SUMMARY_CHARS: usize = 300;

impl TaskSummary {
    /// Drops empty items; `None` if all are empty. Error (`Err`) if a limit is exceeded.
    pub fn normalized(self) -> Result<Option<Self>, ()> {
        let clean = |v: Vec<String>| -> Result<Vec<String>, ()> {
            let v: Vec<String> = v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            let fits = v.len() <= MAX_SUMMARY_ITEMS && v.iter().all(|s| s.chars().count() <= MAX_SUMMARY_CHARS);
            fits.then_some(v).ok_or(())
        };
        let s = Self { changes: clean(self.changes)?, checks: clean(self.checks)?, cautions: clean(self.cautions)? };
        Ok((s != Self::default()).then_some(s))
    }
}

/// `Task.note` can be at most this many bytes
pub const MAX_TASK_NOTE_BYTES: usize = 2048;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSession {
    pub id: String,
    pub stage: Stage,
    pub session_id: Option<String>,
    pub status: RunStatus,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub cost_usd: Option<f64>,
    pub usage: Option<TokenUsage>,
    pub error: Option<String>,
    /// Context size in the last assistant message (input + cache read + cache creation)
    #[serde(default)]
    pub context_tokens: Option<u64>,
    /// Task done by the development session (missing in old records)
    #[serde(default)]
    pub task_key: Option<String>,
    /// Fix round the test session belongs to (Test only; missing in old records)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
    /// Node of a chain Prompt node session (Chain only)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Model replies of the main agent (missing in old records)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u32>,
    /// Read/Grep/Glob calls, subagents included (missing in old records)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub searches: Option<u32>,
    /// Wiki pages given to the session
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wiki_pages: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EventTone {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvent {
    pub at: DateTime<Utc>,
    pub text: String,
    pub tone: EventTone,
    /// A command or edit allowed by autonomous mode
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

/// Handoff note the agent left before `sf ask` (goes into the first message of the fresh session)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Handoff {
    pub stage: Stage,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub project_id: String,
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub kind: JobKind,
    #[serde(default)]
    pub priority: Priority,
    pub stage: Stage,
    pub state: JobState,
    /// Deletion in progress (slot being released): no rule action is applied, no slot is given, no
    /// agent/node starts
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleting: bool,
    /// Non-risky ignored files changed in the last tainted round check that passed (full list,
    /// `<repo>:<path>`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored_changes: Vec<String>,
    #[serde(default)]
    pub phase: Option<Phase>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub requirement: Requirement,
    #[serde(default)]
    pub labels: Vec<String>,
    /// The user's own notes. Never serialized with the job, so no response or event carries them: the job
    /// file adds them itself (`store::StoredJob`) and the UI reads them from `…/user-notes`.
    #[serde(default, skip_serializing)]
    pub user_notes: String,
    /// Off: the request itself is the spec, no analysis agent
    #[serde(default = "yes")]
    pub run_analysis: bool,
    /// Off: the spec is the plan of a single task, no planning agent
    #[serde(default = "yes")]
    pub run_planning: bool,
    /// Closed from the Backlog without an agent: not distilled into memory
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_hand: bool,
    #[serde(default)]
    pub spec: Option<String>,
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub sessions: Vec<AgentSession>,
    #[serde(default)]
    pub events: Vec<JobEvent>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub handoff: Option<Handoff>,
    /// Pending permission requests for commands not on the agent's allow list
    #[serde(default)]
    pub permissions: Vec<PermissionRequest>,
    /// Independent groups of the plan (task keys); filled while a split decision is pending
    #[serde(default)]
    pub split_proposal: Option<Vec<Vec<String>>>,
    /// If this job was created by a split, the key of the source job
    #[serde(default)]
    pub split_from: Option<String>,
    /// Keys of the jobs split off from this job
    #[serde(default)]
    pub split_into: Vec<String>,
    /// Run history of gate stages such as the acceptance test (newest last)
    #[serde(default)]
    pub checks: Vec<CheckRun>,
    /// Number of fix rounds sent from the gate back to development
    #[serde(default)]
    pub fix_rounds: u32,
    /// Current node in the chain (`Stage::Chain` only)
    #[serde(default)]
    pub chain_node: Option<String>,
    /// PRs opened / found by the Open PR node (one per repo)
    #[serde(default)]
    pub prs: Vec<PrRef>,
    /// External record the job is linked to (Jira issue, GitHub issue …)
    #[serde(default)]
    pub external: Option<ExternalRef>,
    /// Was linked to an external item at some point, so its text may come from there; stays after unlinking
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
    /// Stages in which autonomous mode answered a round of questions, one entry per round
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_answers: Vec<Stage>,
    /// How many commands and edits autonomous mode allowed (`approvals` has the list)
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_approvals: u32,
    /// Questions of this stage are answered but the answers have not reached the agent yet. On disk, so that
    /// they are not lost in a restart; cleared after the message with them was sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answers_pending: bool,
    /// State of the Wait node (while the job is on a Wait node)
    #[serde(default)]
    pub wait: Option<WaitStatus>,
    /// How many times Wait nodes have fired for this job (waited and went to a target); past the limit the
    /// job stops (so a Wait → Node → Wait loop does not run agents forever)
    #[serde(default)]
    pub wait_fires: u32,
    /// When the job last moved to `Done` (every `Done` writes a new value; memory distillation follows this)
    #[serde(default)]
    pub done_at: Option<DateTime<Utc>>,
    /// Changed files recorded at `Done` time (for memory distillation)
    #[serde(default)]
    pub changed_files: Option<ChangedFiles>,
    /// Fork points from when the branch was first created (per repo; so a diff can still be taken after a
    /// merge)
    #[serde(default)]
    pub branch_bases: Vec<BranchBase>,
    /// Round tainted by external feedback (restricted command permission)
    #[serde(default)]
    pub taint: Option<Taint>,
    /// Text from an unverified author is in the task plans and no audit passed for it: autonomous mode no longer
    /// covers the job. `None` in records from before this was noted (`guardrails::holds_unverified_text`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified_text: Option<bool>,
    #[serde(default)]
    pub feedback_rounds: u32,
    #[serde(default)]
    pub quarantine: Vec<QuarantinedNote>,
    /// Compact keys of decided quarantine notes (not subject to the snapshot list's limit):
    /// an ignored or delivered note does not count as a new note even if it drops off the list
    #[serde(default)]
    pub quarantine_decided: Vec<DecidedNote>,
    #[serde(default)]
    pub guardrail: Option<GuardrailAudit>,
    #[serde(default)]
    pub screen_cache: Option<ScreenCache>,
    /// Number of tasks covered by the last check (passed/approval/revert): tainted tasks inside
    /// `tasks[..audited_tasks]` no longer make the job tainted (`Task.tainted` is kept for memory).
    /// Invariant: it is a prefix length; tasks are only appended, and the path that removes tasks (split)
    /// lowers the number by as many as were removed from the prefix.
    #[serde(default)]
    pub audited_tasks: usize,
    /// Tips at which the check passed or was approved: the next push/merge happens only while the slot is at
    /// these tips (used once)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_heads: Option<Vec<BranchBase>>,
    /// State the job was in when the previous server run ended (`Running` / `Question`); only in memory
    #[serde(skip)]
    pub interrupted: Option<JobState>,
    /// The next start continues the last session instead of opening a new one
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resume_session: bool,
    /// Continued by itself after a restart and has not finished a turn since: not done twice in a row
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_resumed: bool,
}

/// Fork point of the job's branch in one repo
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BranchBase {
    /// `RepoInfo.rel_path`
    pub repo: String,
    pub sha: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChangedSource {
    Git,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RepoChanges {
    pub repo: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub stat: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFiles {
    pub at: DateTime<Utc>,
    pub source: ChangedSource,
    #[serde(default)]
    pub repos: Vec<RepoChanges>,
}

/// The job's PR in one repo
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PrRef {
    /// `RepoInfo.rel_path`
    pub repo: String,
    pub integration_id: String,
    pub provider: crate::integrations::Provider,
    pub scope: String,
    pub number: u64,
    pub url: String,
    pub target_branch: String,
    /// Last tip SF pushed
    pub head_sha: String,
    /// When SF last pushed to this PR (reviews before this do not count)
    pub pushed_at: DateTime<Utc>,
    /// Those who had approved the PR right after the push (immutable identity). An approval without a
    /// timestamp (GitLab/Azure) counts only if it comes from an approver not in this set; `None` (could not
    /// be read / old record) → approvals without a timestamp do not count.
    #[serde(default)]
    pub approvers_at_push: Option<Vec<String>>,
}

/// External record the job is linked to
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalRef {
    pub integration_id: String,
    pub provider: crate::integrations::Provider,
    pub scope: String,
    pub item_id: String,
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub url: Option<String>,
}

/// Value a Wait node sent to Development: ignored if read again with the same fingerprint
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Consumed {
    pub value: String,
    pub fingerprint: String,
}

/// Watch state of a Wait node
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WaitStatus {
    pub node: String,
    /// Fix round at entry (`Job.fix_rounds`)
    pub round: u32,
    /// When the waiting started (the timeout counts from here)
    pub since: DateTime<Utc>,
    #[serde(default)]
    pub checked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    /// Number of consecutive read errors
    #[serde(default)]
    pub errors: u32,
    #[serde(default)]
    pub consumed: Option<Consumed>,
    /// Which entry into this Wait node this is (goes up on each new entry; a stale read result is not
    /// applied)
    #[serde(default)]
    pub entry: u32,
    /// Wait fired and the node was left: the next time it is seen counts as a new entry
    #[serde(default)]
    pub left: bool,
}

/// Something the acceptance test could not try with its tools
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Untested {
    pub what: String,
    pub why: String,
}

/// Result of a single run of a gate stage (e.g. Test)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRun {
    pub id: String,
    pub stage: Stage,
    /// Fix round count at the time of the run (first test is 0)
    pub round: u32,
    pub passed: bool,
    pub report: String,
    #[serde(default)]
    pub failures: Vec<String>,
    /// What the test agent could not try (Test only). Without failures the check counts as passed, but the
    /// user decides what to do about these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untested: Vec<Untested>,
    pub at: DateTime<Utc>,
    /// Id of the chain node (Chain only)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Node name at the time of the run (still visible if the node is deleted later)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    /// External feedback notes on the Wait check
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feedback: Vec<FeedbackNote>,
}

/// Command permission the agent asked the user for (shown as a card in the chat)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub id: String,
    pub tool: String,
    pub command: String,
    #[serde(default)]
    pub description: String,
    /// Prefix to add to the project with "Always allow"; none for compound commands
    #[serde(default)]
    pub prefix: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Permission requested in a tainted round
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tainted: bool,
    /// The edit request's target is outside the slot worktree (or there is no slot)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outside_slot: bool,
}

impl Job {
    /// Was the job started from the text of an external item
    pub fn is_imported(&self) -> bool {
        self.imported || self.external.is_some()
    }

    /// A new, empty job in Analysis/Waiting state.
    pub fn new(project_id: &str, key: String) -> Self {
        let now = Utc::now();
        Job {
            id: uuid::Uuid::new_v4().to_string(),
            project_id: project_id.to_string(),
            key,
            title: String::new(),
            kind: JobKind::default(),
            priority: Priority::default(),
            deleting: false,
            ignored_changes: Vec::new(),
            stage: Stage::Analysis,
            state: JobState::Waiting,
            phase: None,
            note: String::new(),
            requirement: Requirement::default(),
            labels: vec![],
            user_notes: String::new(),
            run_analysis: true,
            run_planning: true,
            by_hand: false,
            spec: None,
            questions: vec![],
            tasks: vec![],
            slot: None,
            branch: None,
            sessions: vec![],
            events: vec![],
            created_at: now,
            updated_at: now,
            cost_usd: None,
            handoff: None,
            permissions: vec![],
            split_proposal: None,
            split_from: None,
            split_into: vec![],
            checks: vec![],
            fix_rounds: 0,
            chain_node: None,
            prs: vec![],
            external: None,
            imported: false,
            auto_answers: vec![],
            auto_approvals: 0,
            answers_pending: false,
            wait: None,
            wait_fires: 0,
            done_at: None,
            changed_files: None,
            branch_bases: vec![],
            taint: None,
            unverified_text: Some(false),
            feedback_rounds: 0,
            quarantine: vec![],
            quarantine_decided: vec![],
            guardrail: None,
            screen_cache: None,
            audited_tasks: 0,
            push_heads: None,
            interrupted: None,
            resume_session: false,
            auto_resumed: false,
        }
    }

    /// Stage the job starts in, following its analysis/planning choices
    pub fn first_stage(&self) -> Stage {
        match (self.run_analysis, self.run_planning) {
            (true, _) => Stage::Analysis,
            (false, true) => Stage::Planning,
            (false, false) => Stage::Development,
        }
    }

    /// No agent, check or slot was ever used for this job and it carries no work of another job
    pub fn untouched(&self) -> bool {
        self.sessions.is_empty()
            && self.checks.is_empty()
            && self.questions.is_empty()
            && self.prs.is_empty()
            && self.slot.is_none()
            && self.branch.is_none()
            && self.split_from.is_none()
            && self.split_into.is_empty()
    }

    /// Adds an event (at most `MAX_EVENTS`, old ones are dropped) and updates `updated_at`.
    pub fn push_event(&mut self, text: impl Into<String>, tone: EventTone) {
        self.add_event(JobEvent { at: Utc::now(), text: text.into(), tone, auto: false }, MAX_EVENTS);
    }

    /// An approval given by autonomous mode: at most `MAX_AUTO_EVENTS`, apart from the other events.
    pub fn push_approval(&mut self, text: impl Into<String>) {
        self.auto_approvals += 1;
        self.add_event(JobEvent { at: Utc::now(), text: text.into(), tone: EventTone::Info, auto: true }, MAX_AUTO_EVENTS);
    }

    fn add_event(&mut self, event: JobEvent, max: usize) {
        let auto = event.auto;
        self.updated_at = event.at;
        self.events.push(event);
        let mut extra = self.events.iter().filter(|e| e.auto == auto).count().saturating_sub(max);
        self.events.retain(|e| {
            let drop = extra > 0 && e.auto == auto;
            extra -= drop as usize;
            !drop
        });
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Transition {
    Auto,
    #[default]
    Manual,
}

/// The project's pipeline settings
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", from = "PipelineSettingsWire")]
pub struct PipelineSettings {
    /// Defaults of the same choices on a new job
    pub run_analysis: bool,
    pub run_planning: bool,
    pub analysis_to_planning: Transition,
    pub planning_to_development: Transition,
    /// Development → Test (when the Test stage is on)
    pub development_to_test: Transition,
    /// Entry into Done: Test → Done, or Development → Done when Test is off (formerly `developmentToDone`)
    pub test_to_done: Transition,
    /// Automatic return to development when Test fails
    pub test_failure_to_development: Transition,
    /// Limit on automatic fix rounds
    pub test_fix_rounds: u32,
    /// Whether the API and UI test stage is on
    pub test_stage_enabled: bool,
    pub question_wait_minutes: u32,
    pub key_prefix: String,
    /// Code review stage inside Development
    pub review_enabled: bool,
    /// Browser test stage inside Development
    pub test_enabled: bool,
    /// If the session context exceeds this after answers, a fresh session is opened with a handoff note
    /// (0 = off)
    pub handoff_context_tokens: u32,
    /// Jobs interrupted by a server restart continue by themselves
    pub resume_after_restart: bool,
    /// User defined chain (empty = no chain)
    pub chain: Vec<ChainNode>,
    /// Whether external comments whose author cannot be verified (e.g. Jira, Bitbucket/Azure PR comments)
    /// are passed into Wait's fix task (inside a data block); when off, only verified comments
    pub forward_unverified_feedback: bool,
    /// Project job memory
    pub memory: MemorySettings,
    /// Agent guardrails
    pub guardrails: GuardrailSettings,
    /// Automatic refresh of the project documents
    pub doc_refresh: DocRefresh,
    /// Autonomous mode (`crate::autonomous`): SF answers for the user after Planning
    pub autonomous: bool,
    /// Computed by the server (not read): restricted-permission commands of Prompt nodes: those with
    /// banned programs (not auto-approved in a tainted round) and those outside the package manager allow
    /// list (always asked); the UI shows a warning badge
    pub ask_node_commands: Vec<String>,
}

/// Automatic refresh of PROJECT.md and the subproject documents (`crate::doc_refresh`)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct DocRefresh {
    pub enabled: bool,
    /// Runs after this many finished jobs
    pub jobs: u32,
}

impl Default for DocRefresh {
    fn default() -> Self {
        Self { enabled: false, jobs: 5 }
    }
}

/// When memory distillation may run
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum DistillWindow {
    #[default]
    Always,
    /// Weekdays 18:00–08:00 and weekends (local time)
    OffHours,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct MemorySettings {
    pub enabled: bool,
    pub window: DistillWindow,
    /// Project wiki (`memory::wiki`): written after jobs, given to agents
    pub wiki: bool,
}

/// Guardrail settings against external feedback
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct GuardrailSettings {
    pub screen_input: bool,
    pub contain_tainted: bool,
    pub max_feedback_rounds: u32,
    pub max_notes_per_author: u32,
    pub extra_protected: Vec<String>,
}

impl Default for GuardrailSettings {
    fn default() -> Self {
        Self { screen_input: true, contain_tainted: true, max_feedback_rounds: 5, max_notes_per_author: 3, extra_protected: vec![] }
    }
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self { enabled: true, window: DistillWindow::Always, wiki: true }
    }
}

impl Default for PipelineSettings {
    fn default() -> Self {
        Self {
            run_analysis: true,
            run_planning: true,
            analysis_to_planning: Transition::Manual,
            planning_to_development: Transition::Manual,
            development_to_test: Transition::Auto,
            test_to_done: Transition::Auto,
            test_failure_to_development: Transition::Auto,
            test_fix_rounds: 3,
            test_stage_enabled: false,
            question_wait_minutes: 30,
            key_prefix: "SF".into(),
            review_enabled: true,
            test_enabled: true,
            handoff_context_tokens: 120_000,
            resume_after_restart: false,
            chain: vec![],
            forward_unverified_feedback: false,
            memory: MemorySettings::default(),
            guardrails: GuardrailSettings::default(),
            doc_refresh: DocRefresh::default(),
            autonomous: false,
            ask_node_commands: vec![],
        }
    }
}

/// Read format: also accepts the old `developmentToDone` field (never written).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PipelineSettingsWire {
    run_analysis: Option<bool>,
    run_planning: Option<bool>,
    analysis_to_planning: Option<Transition>,
    planning_to_development: Option<Transition>,
    development_to_done: Option<Transition>,
    development_to_test: Option<Transition>,
    test_to_done: Option<Transition>,
    test_failure_to_development: Option<Transition>,
    test_fix_rounds: Option<u32>,
    test_stage_enabled: Option<bool>,
    question_wait_minutes: Option<u32>,
    key_prefix: Option<String>,
    review_enabled: Option<bool>,
    test_enabled: Option<bool>,
    handoff_context_tokens: Option<u32>,
    resume_after_restart: Option<bool>,
    chain: Option<Vec<ChainNode>>,
    forward_unverified_feedback: Option<bool>,
    memory: Option<MemorySettings>,
    guardrails: Option<GuardrailSettings>,
    doc_refresh: Option<DocRefresh>,
    autonomous: Option<bool>,
}

impl From<PipelineSettingsWire> for PipelineSettings {
    fn from(w: PipelineSettingsWire) -> Self {
        let d = PipelineSettings::default();
        PipelineSettings {
            run_analysis: w.run_analysis.unwrap_or(d.run_analysis),
            run_planning: w.run_planning.unwrap_or(d.run_planning),
            analysis_to_planning: w.analysis_to_planning.unwrap_or(d.analysis_to_planning),
            planning_to_development: w.planning_to_development.unwrap_or(d.planning_to_development),
            development_to_test: w.development_to_test.unwrap_or(d.development_to_test),
            // If the old and new fields conflict, the stricter one (Manual) wins, so an approval does not silently
            // disappear
            test_to_done: match (w.test_to_done, w.development_to_done) {
                (Some(Transition::Manual), _) | (_, Some(Transition::Manual)) => Transition::Manual,
                (a, b) => a.or(b).unwrap_or(Transition::Auto),
            },
            test_failure_to_development: w.test_failure_to_development.unwrap_or(d.test_failure_to_development),
            test_fix_rounds: w.test_fix_rounds.unwrap_or(d.test_fix_rounds),
            test_stage_enabled: w.test_stage_enabled.unwrap_or(d.test_stage_enabled),
            question_wait_minutes: w.question_wait_minutes.unwrap_or(d.question_wait_minutes),
            key_prefix: w.key_prefix.unwrap_or(d.key_prefix),
            review_enabled: w.review_enabled.unwrap_or(d.review_enabled),
            test_enabled: w.test_enabled.unwrap_or(d.test_enabled),
            handoff_context_tokens: w.handoff_context_tokens.unwrap_or(d.handoff_context_tokens),
            resume_after_restart: w.resume_after_restart.unwrap_or(d.resume_after_restart),
            chain: w.chain.unwrap_or_default(),
            forward_unverified_feedback: w.forward_unverified_feedback.unwrap_or(d.forward_unverified_feedback),
            memory: w.memory.unwrap_or_default(),
            guardrails: w.guardrails.unwrap_or_default(),
            doc_refresh: w.doc_refresh.unwrap_or_default(),
            autonomous: w.autonomous.unwrap_or(false),
            ask_node_commands: vec![],
        }
        .with_ask_node_commands()
    }
}

impl PipelineSettings {
    pub fn validate(mut self) -> Result<Self, ApiError> {
        if !(1..=10).contains(&self.test_fix_rounds) {
            return Err(ApiError::invalid(tr!("Düzeltme turu sınırı 1–10 olmalı", "Fix round limit must be 1–10")));
        }
        // 0: waits with no time limit
        if self.question_wait_minutes > 240 {
            return Err(ApiError::invalid(tr!(
                "Soru bekleme süresi 0–240 dakika olmalı (0: süresiz)",
                "Question wait time must be 0–240 minutes (0: indefinitely)"
            )));
        }
        if self.handoff_context_tokens != 0 && !(20_000..=1_000_000).contains(&self.handoff_context_tokens) {
            return Err(ApiError::invalid(tr!(
                "Devir eşiği 0 (kapalı) ya da 20000–1000000 olmalı",
                "Handoff threshold must be 0 (off) or 20000–1000000"
            )));
        }
        let prefix = self.key_prefix.trim().to_uppercase();
        if prefix.is_empty() || prefix.len() > 8 || !prefix.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            return Err(ApiError::invalid(tr!(
                "Anahtar öneki 1–8 karakter olmalı (A-Z, 0-9)",
                "Key prefix must be 1–8 characters (A-Z, 0-9)"
            )));
        }
        self.key_prefix = prefix;
        if !(1..=50).contains(&self.doc_refresh.jobs) {
            return Err(ApiError::invalid(tr!("Belge yenileme için iş sayısı 1–50 olmalı", "The number of jobs before a document refresh must be 1–50")));
        }
        let g = &self.guardrails;
        if !(1..=20).contains(&g.max_feedback_rounds) {
            return Err(ApiError::invalid(tr!("Dış geri bildirim tur sınırı 1–20 olmalı", "Feedback round limit must be 1–20")));
        }
        if !(1..=20).contains(&g.max_notes_per_author) {
            return Err(ApiError::invalid(tr!("Yazar başına not sınırı 1–20 olmalı", "Notes per author limit must be 1–20")));
        }
        let bad = |p: &String| p.is_empty() || p.chars().count() > 200 || p.starts_with('/') || p.contains("..") || p.chars().any(char::is_whitespace);
        if g.extra_protected.len() > 20 {
            return Err(ApiError::invalid(tr!("En çok 20 ek korunan yol girilebilir", "At most 20 extra protected paths")));
        }
        if let Some(p) = g.extra_protected.iter().find(|p| bad(p)) {
            return Err(ApiError::invalid(tr!("Ek korunan yol geçersiz: {p}", "Invalid extra protected path: {p}")));
        }
        chain::validate(&mut self.chain).map_err(ApiError::invalid)?;
        Ok(self.with_ask_node_commands())
    }

    /// Recomputes `ask_node_commands`
    fn with_ask_node_commands(mut self) -> Self {
        let mut out: Vec<String> = vec![];
        for n in &self.chain {
            if let chain::NodeKind::Prompt { allowed_commands, .. } = &n.kind {
                for c in allowed_commands.iter().map(|c| c.trim()) {
                    let never = crate::permissions::never_allowed(c) || crate::permissions::never_auto_entry(c);
                    if never && !out.iter().any(|o| o == c) {
                        out.push(c.to_string());
                    }
                }
            }
        }
        self.ask_node_commands = out;
        self
    }

    /// Stage that follows a stage: Development → Test (if on) → Chain (if not empty) → Done
    pub fn next_stage(&self, stage: Stage) -> Option<Stage> {
        let after_test = if self.chain.is_empty() { Stage::Done } else { Stage::Chain };
        match stage {
            Stage::Development if !self.test_stage_enabled => Some(after_test),
            Stage::Test => Some(after_test),
            s => s.next(),
        }
    }

    /// `next_stage` of this job: Analysis → Development if its planning is off
    pub fn next_stage_of(&self, job: &Job) -> Option<Stage> {
        if job.stage == Stage::Analysis && !job.run_planning { Some(Stage::Development) } else { self.next_stage(job.stage) }
    }

    /// `transition_for` of this job. Skipping Planning joins two transitions; the stricter one (Manual) wins,
    /// so an approval before development does not silently disappear.
    pub fn transition_of(&self, job: &Job) -> Transition {
        if job.stage == Stage::Analysis && !job.run_planning && self.planning_to_development == Transition::Manual {
            return Transition::Manual;
        }
        self.transition_for(job.stage)
    }

    /// Setting of the given transition (stage → next)
    pub fn transition_for(&self, stage: Stage) -> Transition {
        match stage {
            // Only the user starts a job from the Backlog
            Stage::Backlog => Transition::Manual,
            Stage::Analysis => self.analysis_to_planning,
            Stage::Planning => self.planning_to_development,
            Stage::Development if self.test_stage_enabled => self.development_to_test,
            Stage::Development | Stage::Test => self.test_to_done,
            // Transitions inside the chain follow the targets the user picked
            Stage::Chain => Transition::Auto,
            Stage::Done => Transition::Manual,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_development_to_done_maps_to_test_to_done() {
        let p = serde_json::from_str::<PipelineSettings>(r#"{"developmentToDone":"manual","keyPrefix":"SF"}"#).unwrap();
        assert_eq!(p.test_to_done, Transition::Manual);
        assert_eq!(p.development_to_test, Transition::Auto);
        assert_eq!(p.test_failure_to_development, Transition::Auto);
        assert_eq!(p.test_fix_rounds, 3);
        assert!(!p.test_stage_enabled);
        assert_eq!(p.next_stage(Stage::Development), Some(Stage::Done));
        assert_eq!(p.transition_for(Stage::Development), Transition::Manual);
    }

    #[test]
    fn stricter_of_legacy_and_new_wins() {
        let mut v = serde_json::to_value(PipelineSettings::default()).unwrap();
        assert_eq!(v["testToDone"], "auto");
        v["developmentToDone"] = "manual".into();
        let p: PipelineSettings = serde_json::from_value(v).unwrap();
        assert_eq!(p.test_to_done, Transition::Manual);
        let p = serde_json::from_str::<PipelineSettings>(r#"{"developmentToDone":"auto","testToDone":"manual"}"#).unwrap();
        assert_eq!(p.test_to_done, Transition::Manual);
        let p = serde_json::from_str::<PipelineSettings>(r#"{"developmentToDone":"auto","testToDone":"auto"}"#).unwrap();
        assert_eq!(p.test_to_done, Transition::Auto);
    }

    #[test]
    fn serialized_settings_drop_legacy_field() {
        let s = serde_json::to_string(&PipelineSettings::default()).unwrap();
        assert!(!s.contains("developmentToDone"));
        assert!(s.contains("\"testFixRounds\":3"));
    }

    #[test]
    fn legacy_job_loads_without_checks() {
        let mut j = Job::new("p", "SF-1".into());
        j.stage = Stage::Test;
        let mut v = serde_json::to_value(&j).unwrap();
        assert_eq!(v["stage"], "test");
        let o = v.as_object_mut().unwrap();
        o.remove("checks");
        o.remove("fixRounds");
        let back: Job = serde_json::from_value(v).unwrap();
        assert!(back.checks.is_empty());
        assert_eq!(back.fix_rounds, 0);
        assert_eq!(back.stage, Stage::Test);
    }

    #[test]
    fn test_stage_off_by_default() {
        assert!(!PipelineSettings::default().test_stage_enabled);
        assert!(!serde_json::from_str::<PipelineSettings>("{}").unwrap().test_stage_enabled);
    }

    #[test]
    fn next_stage_follows_test_toggle() {
        let mut p = PipelineSettings { development_to_test: Transition::Manual, test_to_done: Transition::Auto, ..Default::default() };
        assert_eq!(p.next_stage(Stage::Development), Some(Stage::Done));
        assert_eq!(p.transition_for(Stage::Development), p.test_to_done);
        p.test_stage_enabled = true;
        assert_eq!(p.next_stage(Stage::Development), Some(Stage::Test));
        assert_eq!(p.transition_for(Stage::Development), p.development_to_test);
        assert_eq!(p.next_stage(Stage::Test), Some(Stage::Done));
        assert_eq!(p.transition_for(Stage::Test), p.test_to_done);
        assert_eq!(p.next_stage(Stage::Done), None);
    }

    #[test]
    fn validate_rejects_fix_rounds_out_of_range() {
        for n in [0, 11] {
            assert!(PipelineSettings { test_fix_rounds: n, ..Default::default() }.validate().is_err());
        }
        for n in [1, 10] {
            assert!(PipelineSettings { test_fix_rounds: n, ..Default::default() }.validate().is_ok());
        }
    }

    #[test]
    fn doc_refresh_is_off_by_default_and_limited() {
        let p = serde_json::from_str::<PipelineSettings>("{}").unwrap();
        assert_eq!(p.doc_refresh, DocRefresh { enabled: false, jobs: 5 });
        for (jobs, ok) in [(0, false), (1, true), (50, true), (51, false)] {
            let p = PipelineSettings { doc_refresh: DocRefresh { enabled: true, jobs }, ..Default::default() };
            assert_eq!(p.validate().is_ok(), ok, "{jobs}");
        }
    }

    fn chain1() -> Vec<ChainNode> {
        vec![super::chain::tests::script("a", "true")]
    }

    #[test]
    fn legacy_settings_have_empty_chain() {
        assert!(serde_json::from_str::<PipelineSettings>("{}").unwrap().chain.is_empty());
        let mut v = serde_json::to_value(Job::new("p", "SF-1".into())).unwrap();
        v.as_object_mut().unwrap().remove("chainNode");
        let j: Job = serde_json::from_value(v).unwrap();
        assert_eq!(j.chain_node, None);
        let c: CheckRun = serde_json::from_str(r#"{"id":"c","stage":"test","round":0,"passed":true,"report":"r","at":"2026-01-01T00:00:00Z"}"#).unwrap();
        assert_eq!(c.node, None);
        assert_eq!(serde_json::to_value(Stage::Chain).unwrap(), "chain");
        assert_eq!(serde_json::from_str::<Stage>("\"chain\"").unwrap(), Stage::Chain);
        let s = serde_json::to_value(&c).unwrap();
        assert!(s.get("node").is_none() && s.get("nodeName").is_none());
    }

    #[test]
    fn next_stage_with_chain() {
        let mut p = PipelineSettings { chain: chain1(), test_to_done: Transition::Manual, ..Default::default() };
        assert_eq!(p.next_stage(Stage::Development), Some(Stage::Chain));
        assert_eq!(p.transition_for(Stage::Development), p.test_to_done);
        p.test_stage_enabled = true;
        assert_eq!(p.next_stage(Stage::Development), Some(Stage::Test));
        assert_eq!(p.next_stage(Stage::Test), Some(Stage::Chain));
        assert_eq!(p.next_stage(Stage::Chain), Some(Stage::Done));
        assert_eq!(p.transition_for(Stage::Chain), Transition::Auto);
        p.chain.clear();
        assert_eq!(p.next_stage(Stage::Test), Some(Stage::Done));
    }

    #[test]
    fn validate_reports_chain_errors() {
        let mut n = super::chain::tests::script("a", "true");
        n.kind = super::chain::NodeKind::Unsupported(serde_json::json!({"type": "future"}));
        assert!(PipelineSettings { chain: vec![n], ..Default::default() }.validate().is_err());
        assert!(PipelineSettings { chain: chain1(), ..Default::default() }.validate().is_ok());
    }

    #[test]
    fn pipeline_settings_ignore_legacy_parts_mode() {
        let p = serde_json::from_str::<PipelineSettings>(r#"{"partsMode":"parallel","keyPrefix":"SF"}"#).unwrap();
        assert_eq!(p.key_prefix, "SF");
    }

    #[test]
    fn legacy_job_has_no_prs_external_wait() {
        let mut v = serde_json::to_value(Job::new("p", "SF-1".into())).unwrap();
        for k in ["prs", "external", "wait"] {
            v.as_object_mut().unwrap().remove(k);
        }
        let j: Job = serde_json::from_value(v).unwrap();
        assert!(j.prs.is_empty() && j.external.is_none() && j.wait.is_none());
    }

    #[test]
    fn pr_ref_roundtrip() {
        let r = PrRef {
            repo: ".".into(),
            integration_id: "i".into(),
            provider: crate::integrations::Provider::Github,
            scope: "o/r".into(),
            number: 7,
            url: "u".into(),
            target_branch: "main".into(),
            head_sha: "abc".into(),
            pushed_at: Utc::now(),
            approvers_at_push: None,
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["provider"], "github");
        assert!(v["pushedAt"].is_string());
        assert_eq!(serde_json::from_value::<PrRef>(v).unwrap(), r);
    }

    #[test]
    fn legacy_job_has_no_memory_fields() {
        let mut j = Job::new("p", "SF-1".into());
        j.tasks.push(Task { id: "t".into(), key: "SF-1-1".into(), title: "t".into(), plan: String::new(), state: TaskState::Todo, depends_on: vec![], commit: None, note: None, summary: None, fix: false, tainted: false });
        let mut v = serde_json::to_value(&j).unwrap();
        assert!(v["tasks"][0].get("fix").is_none(), "fix=false is not written");
        for k in ["doneAt", "changedFiles", "branchBases"] {
            v.as_object_mut().unwrap().remove(k);
        }
        let back: Job = serde_json::from_value(v).unwrap();
        assert!(back.done_at.is_none() && back.changed_files.is_none() && back.branch_bases.is_empty());
        assert!(!back.tasks[0].fix);
    }

    #[test]
    fn legacy_pipeline_has_memory_defaults() {
        let p = serde_json::from_str::<PipelineSettings>("{}").unwrap();
        assert!(p.memory.enabled && p.memory.wiki);
        assert_eq!(p.memory.window, DistillWindow::Always);
        let p = serde_json::from_str::<PipelineSettings>(r#"{"memory":{}}"#).unwrap();
        assert!(p.memory.enabled && p.memory.wiki);
    }

    #[test]
    fn pipeline_memory_roundtrip() {
        let p = serde_json::from_str::<PipelineSettings>(r#"{"memory":{"enabled":false,"window":"offHours"}}"#).unwrap();
        assert!(!p.memory.enabled);
        assert_eq!(p.memory.window, DistillWindow::OffHours);
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["memory"], serde_json::json!({"enabled": false, "window": "offHours", "wiki": true}));
    }

    #[test]
    fn node_commands_that_always_ask_are_flagged() {
        let json = r#"{"chain":[{"id":"n1","name":"n","kind":{"type":"prompt","prompt":"x","allowedCommands":["make deploy","npm publish","git push","uv run pytest","npm run build"]},"onPass":{"kind":"next"},"onFail":{"kind":"stop"}}],"askNodeCommands":["ignored"]}"#;
        let p = serde_json::from_str::<PipelineSettings>(json).unwrap();
        assert_eq!(p.ask_node_commands, vec!["npm publish", "git push", "uv run pytest"], "computed on read, stored value ignored");
        let v = serde_json::to_value(p.clone().validate().unwrap()).unwrap();
        assert_eq!(v["askNodeCommands"], serde_json::json!(["npm publish", "git push", "uv run pytest"]));
    }

    #[test]
    fn missing_guardrails_uses_defaults() {
        let p = serde_json::from_str::<PipelineSettings>(r#"{"keyPrefix":"SF"}"#).unwrap();
        assert_eq!(
            p.guardrails,
            GuardrailSettings { screen_input: true, contain_tainted: true, max_feedback_rounds: 5, max_notes_per_author: 3, extra_protected: vec![] }
        );
    }

    #[test]
    fn guardrail_bounds_validate() {
        let with = |g: GuardrailSettings| PipelineSettings { guardrails: g, ..Default::default() }.validate();
        for (r, n) in [(0, 3), (21, 3), (5, 0), (5, 21)] {
            let g = GuardrailSettings { max_feedback_rounds: r, max_notes_per_author: n, ..Default::default() };
            assert!(with(g).is_err(), "{r} {n}");
        }
        for (r, n) in [(1, 1), (20, 20)] {
            let g = GuardrailSettings { max_feedback_rounds: r, max_notes_per_author: n, ..Default::default() };
            assert!(with(g).is_ok(), "{r} {n}");
        }
        let bad: Vec<Vec<String>> = vec![
            vec!["/abs".into()],
            vec!["a/../b".into()],
            vec!["".into()],
            vec!["a b/**".into()],
            vec!["a\tb".into()],
            vec!["x".repeat(201)],
            (0..21).map(|i| format!("p{i}")).collect(),
        ];
        for ep in bad {
            assert!(with(GuardrailSettings { extra_protected: ep, ..Default::default() }).is_err());
        }
        assert!(with(GuardrailSettings { extra_protected: vec!["docs/secret/**".into()], ..Default::default() }).is_ok());
        assert!(with(GuardrailSettings { extra_protected: vec!["x".repeat(200)], ..Default::default() }).is_ok());
    }

    #[test]
    fn legacy_job_json_loads() {
        let mut j = Job::new("p1", "SF-1".into());
        j.tasks.push(Task { id: "t".into(), key: "SF-1-1".into(), title: "t".into(), plan: String::new(), state: TaskState::Todo, depends_on: vec![], commit: None, note: None, summary: None, fix: false, tainted: false });
        j.checks.push(CheckRun { id: "c".into(), stage: Stage::Test, round: 0, passed: true, report: String::new(), failures: vec![], at: Utc::now(), node: None, node_name: None, untested: vec![], feedback: vec![] });
        let mut v = serde_json::to_value(&j).unwrap();
        let o = v.as_object_mut().unwrap();
        for k in ["taint", "feedbackRounds", "quarantine", "guardrail", "screenCache"] {
            assert!(o.remove(k).is_some(), "{k}");
        }
        assert!(v["tasks"][0].get("tainted").is_none() && v["checks"][0].get("feedback").is_none());
        let back: Job = serde_json::from_value(v).unwrap();
        assert!(back.taint.is_none() && back.guardrail.is_none() && back.screen_cache.is_none());
        assert_eq!(back.feedback_rounds, 0);
        assert!(back.quarantine.is_empty() && !back.tasks[0].tainted && back.checks[0].feedback.is_empty());
    }

    #[test]
    fn old_jobs_and_settings_run_both_stages() {
        let mut v = serde_json::to_value(Job::new("p", "SF-1".into())).unwrap();
        assert!(v.get("byHand").is_none());
        for k in ["labels", "runAnalysis", "runPlanning"] {
            assert!(v.as_object_mut().unwrap().remove(k).is_some(), "{k}");
        }
        let j: Job = serde_json::from_value(v).unwrap();
        assert!(j.run_analysis && j.run_planning && !j.by_hand && j.labels.is_empty());
        assert_eq!(j.first_stage(), Stage::Analysis);
        let p = serde_json::from_str::<PipelineSettings>("{}").unwrap();
        assert!(p.run_analysis && p.run_planning);
        let p = serde_json::from_str::<PipelineSettings>(r#"{"runAnalysis":false,"runPlanning":false}"#).unwrap();
        assert!(!p.run_analysis && !p.run_planning);
        assert_eq!(serde_json::to_value(&p).unwrap()["runAnalysis"], false);
        assert_eq!(serde_json::from_str::<Stage>("\"backlog\"").unwrap(), Stage::Backlog);
    }

    #[test]
    fn trust_serializes_lowercase() {
        use crate::integrations::pr::Trust;
        assert_eq!(serde_json::to_string(&Trust::Unknown).unwrap(), "\"unknown\"");
        assert_eq!(serde_json::from_str::<Trust>("\"trusted\"").unwrap(), Trust::Trusted);
    }
}

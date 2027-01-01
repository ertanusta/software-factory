//! Stage transition rules: a job's state changes only through `apply`.

use crate::error::ApiError;
use crate::jobs::{chain, gate};
use crate::jobs::model::*;

/// Some actions are used only by the orchestrator/CLI of later plans.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum Action {
    StageDone,
    Approve,
    Ask(Vec<Question>),
    Answer(Vec<(String, Vec<String>)>),
    Start,
    /// The user starts a Backlog card: it moves to its first stage
    LeaveBacklog,
    /// The user changes the analysis/planning choices. `busy`: an agent is attached to the job
    Choose { analysis: Option<bool>, planning: Option<bool>, busy: bool },
    /// The user wrote from the chat: with no agent, the job runs again by resuming the session
    Resume,
    SetPhase(Phase),
    Block(String),
    Fail(String),
    Unblock,
    Move(Stage),
    /// Agent report of the gate stage (Test)
    GateReport(crate::jobs::gate::GateInput),
    /// The user starts the fix round after a failed test / chain step
    Rework,
    /// Run the acceptance test again after a report with untested items
    Retest,
    /// The user's notes on the diff: a new task, and back to development
    ReviewNotes { count: usize, plan: String },
    /// Result of a chain node (Prompt agent or Script/Merge executor)
    NodeResult { node: String, input: gate::GateInput },
    /// Decision of a Wait node: the value read matched a rule (or timeout / no source → `on_fail`)
    /// `round`/`entry`: wait state of the read the decision is based on (not applied if stale)
    WaitResult { node: String, round: u32, entry: u32, target: chain::Target, value: String, fingerprint: String, input: gate::GateInput },
    GuardrailHold { node: String, audit: crate::guardrails::model::GuardrailAudit },
    /// `tips_match`: the slot's tips equal the checked tips (if not, the round goes on and the check runs
    /// again)
    GuardrailApprove { id: String, tips_match: bool },
    /// `unverified`: protected state outside git could not be verified because there is no snapshot from the
    /// start of the round (the user approved)
    GuardrailReverted { id: String, unverified: bool },
    /// At a push node the slot is not at the checked/approved tips: no push, the round is set up again (the
    /// check runs on retry), the job stops
    GuardrailBindingLost { node: String, reason: String },
    /// Protected/build files still differ after Revert: the job keeps waiting for approval
    /// `error`: verification error (shown to the user)
    GuardrailRevertIncomplete { id: String, remaining: Vec<String>, snapshot_error: bool, error: Option<String> },
}

/// Maximum number of times Wait nodes can fire for one job: twice the fix round limit (one rejection +
/// one approval per round) + margin, at least 10
pub fn max_wait_fires(pipeline: &PipelineSettings) -> u32 {
    (pipeline.test_fix_rounds.saturating_mul(2) + 2).max(10)
}

#[derive(Debug, Clone)]
pub enum RuleError {
    Invalid(String),
    Conflict(String),
}

impl From<RuleError> for ApiError {
    fn from(e: RuleError) -> Self {
        match e {
            RuleError::Invalid(m) => ApiError::invalid(m),
            RuleError::Conflict(m) => ApiError::conflict(m),
        }
    }
}

fn stage_name(s: Stage) -> String {
    match s {
        Stage::Backlog => "Backlog".to_string(),
        Stage::Analysis => tr!("Analiz", "Analysis"),
        Stage::Planning => tr!("Planlama", "Planning"),
        Stage::Development => tr!("Geliştirme", "Development"),
        Stage::Test => tr!("Test", "Test"),
        Stage::Chain => tr!("Zincir", "Chain"),
        Stage::Done => tr!("Tamamlandı", "Done"),
    }
}

/// Moves to the next stage: state `Done` if it is Done, otherwise `Waiting`.
/// Entering the chain always starts at the first node; the node is cleared on moving to another stage.
fn advance(job: &mut Job, to: Stage, pipeline: &PipelineSettings) {
    // Approved/checked tips are valid only for that push node
    job.push_heads = None;
    // Answers belong to the stage that asked
    job.answers_pending = false;
    job.chain_node = if to == Stage::Chain { pipeline.chain.first().map(|n| n.id.clone()) } else { None };
    job.stage = to;
    job.state = if to == Stage::Done { JobState::Done } else { JobState::Waiting };
    job.phase = None;
    if to == Stage::Done {
        job.done_at = Some(chrono::Utc::now());
    }
    let tone = if to == Stage::Done { EventTone::Ok } else { EventTone::Info };
    job.push_event(tr!("{} aşamasına geçti", "Moved to {}", stage_name(to)), tone);
}

/// The request text is needed before any stage can start
pub fn check_request(r: &Requirement) -> Result<(), RuleError> {
    if r.text.trim().is_empty() {
        return Err(RuleError::Invalid(err_tr!("Başlatmadan önce isteri yaz", "Write the requirement before starting the job")));
    }
    Ok(())
}

/// Spec of a job without analysis. It goes to agents, so the labels are English.
fn spec_from_request(r: &Requirement) -> String {
    let mut s = r.text.trim().to_string();
    let criteria: Vec<&str> = r.criteria.iter().map(|c| c.trim()).filter(|c| !c.is_empty()).collect();
    if !criteria.is_empty() {
        s.push_str("\n\n## Acceptance criteria\n");
        for c in criteria {
            s.push_str(&format!("\n- {c}"));
        }
    }
    if !r.repos.is_empty() {
        s.push_str(&format!("\n\nRepositories: {}", r.repos.join(", ")));
    }
    s
}

/// Planning is off: a single task with the spec as its plan, then Development. A job that comes back with the
/// spec it was developed from keeps the task it has.
fn skip_planning(job: &mut Job, pipeline: &PipelineSettings) {
    let spec = job.spec.as_deref().unwrap_or_default().trim();
    if job.tasks.iter().any(|t| !t.fix && t.plan.trim() == spec) {
        job.push_event(tr!("Planlama atlandı; ister değişmediği için yeni parça eklenmedi", "Planning skipped; no new task, the requirement has not changed"), EventTone::Info);
        return advance(job, Stage::Development, pipeline);
    }
    let task = Task {
        id: uuid::Uuid::new_v4().to_string(),
        key: gate::next_task_key(job),
        title: job.title.clone(),
        plan: job.spec.clone().unwrap_or_default(),
        state: TaskState::Todo,
        depends_on: vec![],
        commit: None,
        note: None,
        fix: false,
        summary: None,
        tainted: job.taint.is_some(),
    };
    job.tasks.push(task);
    job.push_event(tr!("Planlama atlandı; iş tek parça olarak geliştirilecek", "Planning skipped; the job is developed as a single task"), EventTone::Info);
    advance(job, Stage::Development, pipeline);
}

/// Puts a job that has not started yet into its first stage, following its analysis/planning choices.
pub fn begin(job: &mut Job, pipeline: &PipelineSettings) -> Result<(), RuleError> {
    check_request(&job.requirement)?;
    job.note.clear();
    let first = job.first_stage();
    if first == Stage::Analysis {
        advance(job, first, pipeline);
        return Ok(());
    }
    job.spec = Some(spec_from_request(&job.requirement));
    job.push_event(tr!("Analiz atlandı; ister olduğu gibi kullanılacak", "Analysis skipped; the requirement is used as it is"), EventTone::Info);
    if first == Stage::Development {
        skip_planning(job, pipeline);
    } else {
        advance(job, first, pipeline);
    }
    Ok(())
}

/// Moves a job past the stage it is leaving: to `next_stage_of`, with the single task if Planning is off.
fn leave_stage(job: &mut Job, pipeline: &PipelineSettings) {
    if job.stage == Stage::Analysis && !job.run_planning {
        skip_planning(job, pipeline);
    } else {
        let next = pipeline.next_stage_of(job).expect("every stage except Done has a next stage");
        advance(job, next, pipeline);
    }
}

/// Actions that get past the lock: Block/Fail and the check decisions (Approve / Revert)
fn guardrail_exempt(action: &Action) -> bool {
    matches!(action, Action::Block(_) | Action::Fail(_) | Action::GuardrailApprove { .. } | Action::GuardrailReverted { .. } | Action::GuardrailRevertIncomplete { .. })
}

/// Is the check to decide on the one with this id, and is the job waiting for approval. A job stopped
/// while a check was pending (Block/Fail get past the lock) can also be decided on: otherwise it would
/// stay locked.
fn pending_guardrail(job: &Job, id: &str) -> Result<(), RuleError> {
    if matches!(job.state, JobState::Approval | JobState::Blocked | JobState::Failed) && job.guardrail.as_ref().is_some_and(|g| g.id == id) {
        Ok(())
    } else {
        Err(RuleError::Conflict(err_tr!("Bu korkuluk denetimi onay beklemiyor", "This guardrail check is not awaiting a decision")))
    }
}

fn guardrail_locked() -> RuleError {
    RuleError::Conflict(err_tr!("Önce korkuluk denetimine karar verin", "Decide on the guardrail check first"))
}

fn all_tasks_done(job: &Job) -> bool {
    job.tasks.iter().all(|t| t.state == TaskState::Done)
}

pub fn apply(job: &mut Job, action: Action, pipeline: &PipelineSettings) -> Result<(), RuleError> {
    use JobState as S;
    // Job being deleted: no transitions at all (so delete and start do not race)
    if job.deleting {
        return Err(RuleError::Conflict(err_tr!("İş siliniyor", "The job is being deleted")));
    }
    // A guardrail check pending approval locks every transition; only Block/Fail and the check decision
    // actions get through
    if job.guardrail.is_some() && !guardrail_exempt(&action) {
        return Err(guardrail_locked());
    }
    // Nothing runs in the Backlog and nothing can stop there
    if job.stage == Stage::Backlog && !matches!(action, Action::LeaveBacklog | Action::Move(_) | Action::Choose { .. }) {
        return Err(RuleError::Conflict(err_tr!("İş Backlog'da; önce başlatın", "The job is in the Backlog; start it first")));
    }
    match action {
        Action::LeaveBacklog => {
            if job.stage != Stage::Backlog {
                return Err(RuleError::Conflict(err_tr!("İş Backlog'da değil", "The job is not in the Backlog")));
            }
            begin(job, pipeline)?;
        }
        Action::Choose { analysis, planning, busy } => {
            let analysis = analysis.filter(|v| *v != job.run_analysis);
            let planning = planning.filter(|v| *v != job.run_planning);
            if analysis.is_none() && planning.is_none() {
                return Ok(());
            }
            let started = job.state != S::Waiting || busy || job.sessions.iter().any(|s| s.stage == job.stage);
            if analysis.is_some() && !(job.stage == Stage::Backlog || (job.stage == Stage::Analysis && !started)) {
                return Err(RuleError::Conflict(err_tr!("Analiz başladı ya da geçildi; seçim değiştirilemez", "Analysis has started or is over; the choice cannot be changed")));
            }
            if planning.is_some() && !(matches!(job.stage, Stage::Backlog | Stage::Analysis) || (job.stage == Stage::Planning && !started)) {
                return Err(RuleError::Conflict(err_tr!("Planlama başladı ya da geçildi; seçim değiştirilemez", "Planning has started or is over; the choice cannot be changed")));
            }
            if planning == Some(false) && !job.tasks.is_empty() {
                return Err(RuleError::Conflict(err_tr!("İşin zaten bir planı var; planlama kapatılamaz", "The job already has a plan; planning cannot be turned off")));
            }
            job.run_analysis = analysis.unwrap_or(job.run_analysis);
            job.run_planning = planning.unwrap_or(job.run_planning);
            // The job already waits in a stage that is now off
            if job.stage == Stage::Analysis && !job.run_analysis {
                begin(job, pipeline)?;
            } else if job.stage == Stage::Planning && !job.run_planning {
                skip_planning(job, pipeline);
            }
        }
        Action::Start => {
            if job.state != S::Waiting || job.stage == Stage::Done {
                return Err(RuleError::Conflict(err_tr!("İş başlatılamaz: bekleyen bir iş değil", "Cannot start: the job is not waiting")));
            }
            if job.stage == Stage::Chain
                && job.chain_node.as_deref().and_then(|id| chain::node(&pipeline.chain, id)).is_some_and(|n| n.kind.pauses())
            {
                return Err(RuleError::Conflict(err_tr!("Bekle adımı slotla başlatılmaz", "A wait step does not run in a slot")));
            }
            job.state = S::Running;
            job.note.clear();
            if std::mem::take(&mut job.resume_session) {
                job.push_event(tr!("Sunucu yeniden başladıktan sonra sürdürüldü", "Continued after the server restart"), EventTone::Info);
                return Ok(());
            }
            job.phase = (job.stage == Stage::Development).then_some(Phase::Dev);
            // Every node in the chain begins with Start: "Chain started" only on the first node (on entry)
            let later_node = job.stage == Stage::Chain && pipeline.chain.first().map(|n| n.id.as_str()) != job.chain_node.as_deref();
            if !later_node {
                job.push_event(tr!("{} başladı", "{} started", stage_name(job.stage)), EventTone::Info);
            }
        }
        Action::Resume => {
            if job.stage == Stage::Done {
                return Err(RuleError::Conflict(err_tr!("Tamamlanan işe mesaj gönderilemez", "Cannot message a finished job")));
            }
            if job.state == S::Question {
                return Err(RuleError::Conflict(err_tr!("Ajan soru bekliyor; mesaj cevap olarak gönderilmeli", "The agent is waiting for answers")));
            }
            job.state = S::Running;
            job.split_proposal = None;
            if job.stage == Stage::Development && job.phase.is_none() {
                job.phase = Some(Phase::Dev);
            }
            job.note.clear();
            job.push_event(tr!("Kullanıcı mesajıyla sürdürüldü", "Resumed by a user message"), EventTone::Info);
        }
        Action::StageDone => {
            if job.state != S::Running {
                return Err(RuleError::Conflict(err_tr!("Aşama yalnızca çalışırken tamamlanabilir", "A stage can only be completed while running")));
            }
            match job.stage {
                Stage::Backlog => unreachable!("refused above"),
                Stage::Analysis => {
                    if job.spec.as_deref().map(str::trim).unwrap_or("").is_empty() {
                        return Err(RuleError::Invalid(err_tr!("Analiz çıktısı (spec) boş", "The analysis output (spec) is empty")));
                    }
                }
                Stage::Planning => {
                    if job.tasks.is_empty() {
                        return Err(RuleError::Invalid(err_tr!("Plan en az bir parça içermeli", "The plan must contain at least one task")));
                    }
                }
                Stage::Development => {
                    if !all_tasks_done(job) {
                        return Err(RuleError::Invalid(err_tr!("Tüm parçalar tamamlanmadı", "Not all tasks are done")));
                    }
                }
                Stage::Test => {
                    return Err(RuleError::Invalid(err_tr!("Test aşaması test_report ile biter", "The test stage finishes with test_report")));
                }
                Stage::Chain => {
                    return Err(RuleError::Invalid(err_tr!("Zincir adımları node_result ile biter", "Chain steps finish with node_result")));
                }
                Stage::Done => return Err(RuleError::Conflict(err_tr!("İş zaten tamamlandı", "The job is already done"))),
            }
            job.phase = None;
            if job.stage == Stage::Planning {
                let groups = crate::jobs::split::groups(&job.tasks);
                if groups.len() > 1 {
                    // The split proposal is always put to the user, regardless of the transition setting
                    let n = groups.len();
                    job.split_proposal = Some(groups);
                    job.state = S::Approval;
                    job.push_event(
                        tr!("Plan bağımsız {n} gruba ayrılıyor, bölme onayı bekleniyor", "The plan has {n} independent groups; awaiting a split decision"),
                        EventTone::Info,
                    );
                    return Ok(());
                }
            }
            match pipeline.transition_of(job) {
                Transition::Auto => leave_stage(job, pipeline),
                Transition::Manual => {
                    job.state = S::Approval;
                    job.push_event(tr!("{} tamamlandı, onay bekliyor", "{} finished, awaiting approval", stage_name(job.stage)), EventTone::Info);
                }
            }
        }
        Action::Approve => {
            if job.state != S::Approval {
                return Err(RuleError::Conflict(err_tr!("İş onay beklemiyor", "The job is not awaiting approval")));
            }
            // Test can be approved only after a passing report from this round (except a manual Move)
            if job.stage == Stage::Test && !job.checks.last().is_some_and(|c| c.stage == Stage::Test && c.passed && c.round == job.fix_rounds) {
                return Err(RuleError::Conflict(err_tr!(
                    "Test geçmeden onaylanamaz; bilerek kabul için işi Bitti'ye taşıyın",
                    "Cannot approve before the test passes; move the job to Done to accept it anyway"
                )));
            }
            if gate::only_untested(job).is_some() {
                job.note.clear();
            }
            job.split_proposal = None;
            leave_stage(job, pipeline);
        }
        Action::Retest => {
            if job.state != S::Approval || gate::only_untested(job).is_none() {
                return Err(RuleError::Conflict(err_tr!("Yeniden denenecek bir test yok", "There is no test to run again")));
            }
            job.state = S::Waiting;
            job.note.clear();
            job.push_event(tr!("Test yeniden çalıştırılacak", "The test will run again"), EventTone::Info);
        }
        Action::Ask(mut qs) => {
            if job.state != S::Running {
                return Err(RuleError::Conflict(err_tr!("Soru yalnızca çalışan işte sorulabilir", "Questions can only be asked while running")));
            }
            if qs.is_empty() {
                return Err(RuleError::Invalid(err_tr!("Soru listesi boş", "The question list is empty")));
            }
            for q in &mut qs {
                if q.id.trim().is_empty() {
                    q.id = format!("q{}", job.questions.len() + 1);
                }
                q.answer = None;
                q.auto = false;
                q.stage = Some(job.stage);
                job.questions.push(q.clone());
            }
            job.state = S::Question;
            job.push_event(tr!("{} soru soruldu", "{} question(s) asked", qs.len()), EventTone::Warn);
        }
        Action::Answer(list) => {
            if job.state != S::Question {
                return Err(RuleError::Conflict(err_tr!("İş soru beklemiyor", "The job is not waiting for answers")));
            }
            if let Some((id, _)) = list.iter().find(|(id, _)| !job.questions.iter().any(|q| &q.id == id)) {
                return Err(RuleError::Invalid(err_tr!("Bilinmeyen soru: {id}", "Unknown question: {id}")));
            }
            for (id, answer) in list {
                if let Some(q) = job.questions.iter_mut().find(|q| q.id == id) {
                    q.answer = Some(answer);
                }
            }
            if job.questions.iter().all(|q| q.answer.is_some()) {
                job.state = S::Running;
                job.answers_pending = true;
                job.push_event(tr!("Sorular cevaplandı", "Questions answered"), EventTone::Info);
            }
        }
        Action::SetPhase(p) => {
            if job.stage != Stage::Development || job.state != S::Running {
                return Err(RuleError::Conflict(err_tr!("Faz yalnızca çalışan geliştirme aşamasında değişir", "The phase can only change while development is running")));
            }
            job.phase = Some(p);
            job.updated_at = chrono::Utc::now();
        }
        Action::Block(reason) => {
            if job.state == S::Done {
                return Err(RuleError::Conflict(err_tr!("Tamamlanan iş durdurulamaz", "A finished job cannot be blocked")));
            }
            job.state = S::Blocked;
            job.resume_session = false;
            job.push_event(tr!("Durdu: {reason}", "Blocked: {reason}"), EventTone::Warn);
            job.note = reason;
        }
        Action::Fail(reason) => {
            job.state = S::Failed;
            job.push_event(tr!("Başarısız: {reason}", "Failed: {reason}"), EventTone::Error);
            job.note = reason;
        }
        Action::Unblock => {
            if !matches!(job.state, S::Blocked | S::Failed) {
                return Err(RuleError::Conflict(err_tr!("İş durmuş veya başarısız değil", "The job is not blocked or failed")));
            }
            if job.feedback_rounds >= pipeline.guardrails.max_feedback_rounds {
                job.feedback_rounds = 0;
                job.push_event(tr!("Dış geri bildirim turu sayacı sıfırlandı", "Feedback round counter reset"), EventTone::Info);
            }
            job.state = S::Waiting;
            job.note.clear();
            job.push_event(tr!("Yeniden beklemeye alındı", "Put back in the queue"), EventTone::Info);
            if job.stage == Stage::Chain && pipeline.chain.is_empty() {
                // The chain was emptied: the job must not stay in a loop
                job.push_event(tr!("Zincir boş, iş tamamlandı", "The chain is empty; the job is complete"), EventTone::Info);
                advance(job, Stage::Done, pipeline);
            } else if job.stage == Stage::Chain && !job.chain_node.as_deref().is_some_and(|id| chain::node(&pipeline.chain, id).is_some()) {
                job.chain_node = pipeline.chain.first().map(|n| n.id.clone());
                job.push_event(tr!("Zincir değişmiş; ilk adımdan başlanacak", "The chain changed; restarting from the first step"), EventTone::Info);
            } else if job.stage == Stage::Chain
                && job.chain_node.as_deref().and_then(|id| chain::node(&pipeline.chain, id)).is_some_and(|n| n.kind.pauses())
                && let Some(w) = job.wait.as_mut()
            {
                // Retry: the wait starts from zero (the consumed value is kept; if it stopped at the fire limit, the
                // counter and consumed value are cleared, since the user chose to continue)
                w.since = chrono::Utc::now();
                w.checked_at = None;
                w.error = None;
                w.errors = 0;
                if job.wait_fires > max_wait_fires(pipeline) {
                    w.consumed = None;
                    job.wait_fires = 0;
                }
                job.push_event(tr!("Bekleme yeniden başladı", "Waiting restarted"), EventTone::Info);
            }
        }
        Action::Move(to) => {
            if job.stage == to {
                return Err(RuleError::Conflict(err_tr!("İş zaten bu aşamada", "The job is already in this stage")));
            }
            if job.stage == Stage::Backlog {
                if to == Stage::Done {
                    job.by_hand = true;
                    job.note.clear();
                    job.push_event(tr!("Elle yapıldı olarak kapatıldı", "Closed as done by hand"), EventTone::Info);
                    advance(job, to, pipeline);
                    return Ok(());
                }
                if to == job.first_stage() {
                    return begin(job, pipeline);
                }
                return Err(RuleError::Conflict(err_tr!(
                    "Backlog'daki iş yalnızca ilk aşamasında başlatılabilir ya da elle bitirilebilir",
                    "A job in the Backlog can only start in its first stage or be closed as done by hand"
                )));
            }
            if to == Stage::Backlog {
                if matches!(job.state, S::Running | S::Question) || !job.untouched() {
                    return Err(RuleError::Conflict(err_tr!("Çalışmaya başlamış iş Backlog'a alınamaz", "A job that work has started on cannot go back to the Backlog")));
                }
                // Without a session these can only come from skipped stages; Start writes them again
                job.spec = None;
                job.tasks.clear();
                job.audited_tasks = 0;
                job.split_proposal = None;
                job.by_hand = false;
                job.done_at = None;
                job.changed_files = None;
                job.resume_session = false;
                job.auto_resumed = false;
                job.note.clear();
                advance(job, to, pipeline);
                return Ok(());
            }
            if job.by_hand {
                return Err(RuleError::Conflict(err_tr!("Elle bitirilen iş yalnızca Backlog'a alınabilir", "A job done by hand can only go back to the Backlog")));
            }
            // Planning is off but the analysis left a spec: same as approving it
            if to == Stage::Development && job.stage == Stage::Analysis && !job.run_planning && job.tasks.is_empty() && job.spec.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                skip_planning(job, pipeline);
                return Ok(());
            }
            match to {
                Stage::Development if job.tasks.is_empty() => {
                    return Err(RuleError::Invalid(err_tr!("Geliştirmeye geçmek için en az bir parça gerekli", "At least one task is required to move to development")));
                }
                Stage::Done if !all_tasks_done(job) => {
                    return Err(RuleError::Invalid(err_tr!("Tüm parçalar tamamlanmadan bitirilemez", "Cannot finish before all tasks are done")));
                }
                Stage::Test if job.tasks.is_empty() || !all_tasks_done(job) => {
                    return Err(RuleError::Invalid(err_tr!(
                        "Teste geçmek için en az bir parça olmalı ve tüm parçalar tamamlanmalı",
                        "Moving to test requires at least one task and all tasks done"
                    )));
                }
                Stage::Chain if job.tasks.is_empty() || !all_tasks_done(job) || pipeline.chain.is_empty() => {
                    return Err(RuleError::Invalid(err_tr!(
                        "Zincire geçmek için zincir tanımlı olmalı ve tüm parçalar tamamlanmalı",
                        "Moving to the chain requires a defined chain and all tasks done"
                    )));
                }
                _ => {}
            }
            job.split_proposal = None;
            // The user sends the job to this stage, whatever was chosen before. The single task of a skipped
            // Planning goes away if it has not started: the stage produces a new plan.
            if matches!(to, Stage::Analysis | Stage::Planning) {
                if !job.run_planning && job.tasks.iter().all(|t| t.state == TaskState::Todo && !t.fix) {
                    job.tasks.clear();
                    job.audited_tasks = 0;
                }
                if to == Stage::Analysis {
                    job.run_analysis = true;
                } else {
                    job.run_planning = true;
                }
            }
            // Manual move: wait state and fire counter start from zero
            job.wait = None;
            job.wait_fires = 0;
            advance(job, to, pipeline);
            // Leaving Done: if there is an unchecked tainted task, the taint is set up again (Done does not clear
            // taint, this is still a guard against old records). `since` is the time of the check with notes that
            // triggered it (so the audit sees those notes); marked "rebuilt" because the start of the round is
            // unknown
            if to != Stage::Done && job.taint.is_none() && crate::guardrails::unaudited_tainted(job) {
                let last_fb = job.checks.iter().rev().find(|c| !c.feedback.is_empty());
                let since = last_fb.map_or_else(chrono::Utc::now, |c| c.at);
                let wait_node = last_fb.and_then(|c| c.node.clone()).or_else(|| job.checks.iter().rev().find_map(|c| c.node.clone())).unwrap_or_default();
                job.taint = Some(crate::guardrails::model::Taint { since, wait_node, bases: vec![], snapshot: None, trusted_only: false, reestablished: true, session_started: true });
            }
        }
        Action::GateReport(input) => {
            if job.stage != Stage::Test || job.state != S::Running {
                return Err(RuleError::Conflict(err_tr!("Test raporu yalnızca çalışan Test aşamasında verilebilir", "A test report is only accepted while the test stage is running")));
            }
            gate::validate(&input).map_err(RuleError::Invalid)?;
            let check = gate::record(job, input);
            job.phase = None;
            if check.passed && !check.untested.is_empty() {
                // Whether that is good enough is the user's decision, also with an automatic transition
                let n = check.untested.len();
                job.state = S::Approval;
                job.note = tr!("Testte hata yok, {n} madde denenemedi", "No test failures, {n} not tested");
                job.push_event(job.note.clone(), EventTone::Warn);
                return Ok(());
            }
            if check.passed {
                job.push_event(tr!("Test geçti", "Test passed"), EventTone::Ok);
                let next = pipeline.next_stage(job.stage).expect("Done follows Test");
                match pipeline.transition_for(job.stage) {
                    Transition::Auto => advance(job, next, pipeline),
                    Transition::Manual => {
                        job.state = S::Approval;
                        job.push_event(tr!("{} tamamlandı, onay bekliyor", "{} finished, awaiting approval", stage_name(job.stage)), EventTone::Info);
                    }
                }
                return Ok(());
            }
            let (used, max) = (job.fix_rounds, pipeline.test_fix_rounds);
            match gate::on_failure(pipeline.test_failure_to_development, used, max) {
                gate::Outcome::Rework => gate::rework(job),
                gate::Outcome::Hold | gate::Outcome::Advance => {
                    let n = check.failures.len();
                    job.state = S::Blocked;
                    job.note = tr!("Test başarısız: {n} hata (tur {used}/{max})", "Test failed: {n} failure(s) (round {used}/{max})");
                    job.push_event(job.note.clone(), EventTone::Warn);
                    if used >= max {
                        job.push_event(tr!("Düzeltme turu sınırı doldu", "Fix round limit reached"), EventTone::Warn);
                    }
                }
            }
        }
        Action::Rework => {
            // only a failed report from this round (an old round's report does not open a new round)
            let failed = job.checks.last().is_some_and(|c| c.stage == job.stage && c.round == job.fix_rounds && !c.passed) || gate::only_untested(job).is_some();
            if !matches!(job.stage, Stage::Test | Stage::Chain) || !matches!(job.state, S::Blocked | S::Waiting | S::Approval) || !failed {
                return Err(RuleError::Conflict(err_tr!(
                    "Yalnızca kalan ve bekleyen bir test ya da zincir adımı geliştirmeye alınabilir",
                    "Only a failed test or chain step that is not running can be sent to development"
                )));
            }
            job.split_proposal = None;
            gate::rework(job);
        }
        Action::ReviewNotes { count, plan } => {
            if matches!(job.state, S::Running | S::Question) || matches!(job.stage, Stage::Backlog | Stage::Analysis | Stage::Planning) || job.by_hand {
                return Err(RuleError::Conflict(err_tr!("İş bu durumdayken diff notu gönderilemez", "Diff notes cannot be sent while the job is in this state")));
            }
            let task = Task {
                id: uuid::Uuid::new_v4().to_string(),
                key: gate::next_task_key(job),
                title: tr!("İnceleme notları ({count})", "Review notes ({count})"),
                plan,
                state: TaskState::Todo,
                depends_on: vec![],
                commit: None,
                note: None,
                fix: false,
                summary: None,
                tainted: job.taint.is_some(),
            };
            job.tasks.push(task);
            job.push_event(tr!("Kullanıcı diff üzerine {count} not gönderdi", "The user sent {count} note(s) on the diff"), EventTone::Info);
            job.note.clear();
            if job.stage == Stage::Development {
                job.state = S::Waiting;
            } else {
                return apply(job, Action::Move(Stage::Development), pipeline);
            }
        }
        Action::NodeResult { node, input } => {
            let not_running = || RuleError::Conflict(err_tr!("Bu zincir adımı şu an çalışmıyor", "This chain step is not running"));
            if job.stage != Stage::Chain || job.state != S::Running || job.chain_node.as_deref() != Some(node.as_str()) {
                return Err(not_running());
            }
            let Some(n) = chain::node(&pipeline.chain, &node).cloned() else { return Err(not_running()) };
            gate::validate(&input).map_err(RuleError::Invalid)?;
            let check = gate::record_node(job, input, &n);
            job.phase = None;
            // The push binding was only for this node run
            job.push_heads = None;
            let target = if check.passed { n.on_pass.clone() } else { n.on_fail.clone() };
            route(job, &n, &target, check.passed, pipeline);
        }
        Action::WaitResult { node, round, entry, target, value, fingerprint, input } => {
            let not_waiting = || RuleError::Conflict(err_tr!("Bu iş bu bekleme adımında değil", "This job is not at this wait step"));
            if job.stage != Stage::Chain || job.state != S::Waiting || job.chain_node.as_deref() != Some(node.as_str()) {
                return Err(not_waiting());
            }
            let Some(n) = chain::node(&pipeline.chain, &node).cloned() else { return Err(not_waiting()) };
            if !n.kind.pauses() {
                return Err(not_waiting());
            }
            // The read must belong to this entry (stale if the node was left and re-entered meanwhile, or the round
            // changed)
            let current = job.wait.as_ref().is_some_and(|w| w.node == node && w.round == round && w.entry == entry && !w.left && round == job.fix_rounds);
            if !current {
                return Err(not_waiting());
            }
            gate::validate(&input).map_err(RuleError::Invalid)?;
            if let Some(w) = job.wait.as_mut() {
                w.value = Some(value.clone());
                w.fingerprint = Some(fingerprint.clone());
            }
            // External feedback round quota: stop if a fire with notes would go to development and the quota is
            // full. The value is not consumed and the fire is not counted: after Retry the same feedback is
            // delivered (going through the screen again)
            let max_fb = pipeline.guardrails.max_feedback_rounds;
            if !input.feedback.is_empty() && matches!(chain::resolve(&pipeline.chain, &n.id, &target), chain::Resolved::Development) && job.feedback_rounds >= max_fb {
                job.state = S::Blocked;
                job.note = tr!("Dış geri bildirim tur sınırı doldu ({max_fb})", "Feedback round limit reached ({max_fb})");
                job.push_event(job.note.clone(), EventTone::Warn);
                return Ok(());
            }
            if let Some(w) = job.wait.as_mut() {
                // Every fire consumes the value: if the same value is read again with the same fingerprint (even on a
                // new entry), the rule does not fire again
                w.consumed = Some(Consumed { value, fingerprint });
            }
            let max = max_wait_fires(pipeline);
            job.wait_fires += 1;
            if job.wait_fires > max {
                let a = &n.name;
                job.state = S::Blocked;
                job.note = tr!("'{a}' bekleme adımı sınırı doldu ({max} kez ateşlendi)", "Wait step '{a}' limit reached (fired {max} times)");
                job.push_event(job.note.clone(), EventTone::Warn);
                return Ok(());
            }
            // Delivered quarantine notes have now gone to the agent: they are not added again on the next read
            for q in job.quarantine.iter_mut() {
                if !q.delivered && q.state == crate::guardrails::model::QuarantineState::Forwarded && input.feedback.iter().any(|f| f.id == q.note.id && f.text == q.note.text) {
                    q.delivered = true;
                    let key = crate::guardrails::quota::decided_key(&q.note);
                    crate::guardrails::model::remember_decided(&mut job.quarantine_decided, key, q.state);
                }
            }
            let check = gate::record_node(job, input, &n);
            if let Some(w) = job.wait.as_mut() {
                w.left = true;
            }
            // The "Waiting for: …" note only means something while waiting
            job.note.clear();
            let rounds = job.fix_rounds;
            route(job, &n, &target, check.passed, pipeline);
            // Without a fix round no taint and no audit covers the text, but it stays in the record of the check
            if job.fix_rounds == rounds && !crate::autonomous::all_trusted(&check.feedback) {
                job.unverified_text = Some(true);
            }
        }
        Action::GuardrailHold { node, audit } => {
            if job.stage != Stage::Chain || job.state != S::Running || job.chain_node.as_deref() != Some(node.as_str()) || job.guardrail.is_some() {
                return Err(RuleError::Conflict(err_tr!("Bu zincir adımı şu an çalışmıyor", "This chain step is not running")));
            }
            let unverified = audit.unverified_dirs.clone();
            job.guardrail = Some(audit);
            job.state = S::Approval;
            job.phase = None;
            job.note = tr!("Dış geri bildirimle yapılan değişiklik denetimden geçmedi", "The change made from external feedback failed the guardrail check");
            job.push_event(job.note.clone(), EventTone::Warn);
            if !unverified.is_empty() {
                job.push_event(crate::guardrails::unverified_dirs_note(&unverified), EventTone::Info);
            }
        }
        Action::GuardrailApprove { id, tips_match } => {
            pending_guardrail(job, &id)?;
            let audit = job.guardrail.take().expect("pending_guardrail");
            job.state = S::Waiting;
            job.note.clear();
            if tips_match {
                crate::guardrails::end_tainted_round(job, true);
                // The same push node runs again (without a check), only with the approved tips
                job.push_heads = (!audit.heads.is_empty()).then_some(audit.heads);
                job.push_event(tr!("Korkuluk denetimi onaylandı", "Guardrail check approved"), EventTone::Info);
            } else {
                // The slot changed after the check: the approval does not cover unseen commits, the push node checks
                // again
                job.push_event(
                    tr!("Slot denetimden sonra değişti; değişiklik yeniden denetlenecek", "The slot changed after the audit; the change will be checked again"),
                    EventTone::Warn,
                );
            }
        }
        Action::GuardrailBindingLost { node, reason } => {
            if job.stage != Stage::Chain || job.state != S::Running || job.chain_node.as_deref() != Some(node.as_str()) {
                return Err(RuleError::Conflict(err_tr!("Bu zincir adımı şu an çalışmıyor", "This chain step is not running")));
            }
            // There may be an unchecked commit on the branch: the start of the round is unknown, the whole branch is
            // checked
            if job.taint.is_none() {
                let last_fb = job.checks.iter().rev().find(|c| !c.feedback.is_empty());
                let since = last_fb.map_or_else(chrono::Utc::now, |c| c.at);
                let wait_node = last_fb.and_then(|c| c.node.clone()).unwrap_or_default();
                job.taint = Some(crate::guardrails::model::Taint { since, wait_node, bases: vec![], snapshot: None, trusted_only: false, reestablished: true, session_started: true });
            } else if let Some(t) = job.taint.as_mut() {
                t.reestablished = true;
                t.session_started = true;
            }
            job.audited_tasks = 0;
            job.push_heads = None;
            job.state = S::Blocked;
            job.phase = None;
            job.note = reason;
            job.push_event(job.note.clone(), EventTone::Warn);
        }
        Action::GuardrailRevertIncomplete { id, remaining, snapshot_error, error } => {
            pending_guardrail(job, &id)?;
            let g = job.guardrail.as_mut().expect("pending_guardrail");
            const REVERT_REASON: &str = "Revert reset the commits, but protected, build or ignored files still differ from the round start (or could not be verified).";
            g.protected_changes = remaining.iter().map(|k| crate::guardrails::snapshot::display_key(k)).collect();
            g.snapshot_error |= snapshot_error;
            g.revert_attempted = true;
            g.reasons.retain(|r| r != REVERT_REASON);
            g.reasons.push(REVERT_REASON.into());
            let list = match (&error, remaining.is_empty()) {
                (Some(e), _) => tr!("doğrulanamadı: {e}", "could not be verified: {e}"),
                (None, true) => "?".to_string(),
                (None, false) => remaining.iter().map(|k| crate::guardrails::shown_name(&crate::guardrails::path_label(&crate::guardrails::snapshot::display_key(k)))).collect::<Vec<_>>().join(", "),
            };
            job.push_event(
                tr!(
                    "Geri alma tamamlanamadı; korunan/yapı dosyaları tur başından farklı, elle kontrol edin: {list}",
                    "Revert incomplete: protected/build files still differ from the round start; check them manually: {list}"
                ),
                EventTone::Warn,
            );
        }
        Action::GuardrailReverted { id, unverified } => {
            pending_guardrail(job, &id)?;
            let outside = job.guardrail.as_ref().map(|g| g.outside_git.clone()).unwrap_or_default();
            let unverified_dirs = job.guardrail.as_ref().map(|g| g.unverified_dirs.clone()).unwrap_or_default();
            let wait_node = job.taint.as_ref().map(|t| t.wait_node.clone()).filter(|w| chain::node(&pipeline.chain, w).is_some_and(|n| n.kind.pauses()));
            let Some(wait_node) = wait_node else {
                return Err(RuleError::Conflict(err_tr!("Kirli turu açan Bekle adımı bulunamadı", "The wait step that opened the tainted round was not found")));
            };
            job.chain_node = Some(wait_node);
            job.state = S::Waiting;
            job.phase = None;
            job.guardrail = None;
            crate::guardrails::end_tainted_round(job, false);
            job.note.clear();
            // Wait's consumed value is kept (§14.6): the same review does not open a new round
            job.push_event(tr!("Değişiklik korkuluk tarafından geri alındı; Bekle'ye dönüldü", "Change rejected by guardrail and reverted; back to Wait"), EventTone::Warn);
            if !unverified_dirs.is_empty() {
                job.push_event(crate::guardrails::unverified_dirs_note(&unverified_dirs), EventTone::Info);
            }
            if unverified {
                job.push_event(
                    tr!(
                        "Tur başı görüntüsü olmadığından git dışı korunan dosyaların durumu doğrulanamadı; elle kontrol edin",
                        "The state of protected files outside git could not be verified (no round-start snapshot); check them manually"
                    ),
                    EventTone::Warn,
                );
            }
            if !outside.is_empty() {
                let list = outside.join(", ");
                job.push_event(
                    tr!("Git dışı korunan dosyalar geri alınamadı, elle kontrol edin: {list}", "Protected files outside git could not be reverted; check them manually: {list}"),
                    EventTone::Warn,
                );
            }
        }
    }
    Ok(())
}

/// Applies the node result according to `target` (next node, Done, Stop, or Development + gate rule).
fn route(job: &mut Job, n: &chain::ChainNode, target: &chain::Target, passed: bool, pipeline: &PipelineSettings) {
    use JobState as S;
    job.phase = None;
    let a = &n.name;
    let (verdict, tone) = if passed { (tr!("geçti", "passed"), EventTone::Ok) } else { (tr!("başarısız", "failed"), EventTone::Warn) };

    if let chain::Target::Unsupported(_) = target {
        job.push_event(
            tr!("'{a}' düğümünün hedefi bu sürümde desteklenmiyor; zincir durduruldu", "The target of node '{a}' is not supported in this version; the chain stopped"),
            EventTone::Warn,
        );
    }
    match chain::resolve(&pipeline.chain, &n.id, target) {
        chain::Resolved::Node(id) => {
            let b = chain::node(&pipeline.chain, &id).map(|m| m.name.clone()).unwrap_or_else(|| id.clone());
            job.chain_node = Some(id);
            job.state = S::Waiting;
            job.push_event(tr!("Zincir: '{a}' {verdict} → '{b}'", "Chain: '{a}' {verdict} → '{b}'"), tone);
        }
        chain::Resolved::Done => {
            job.push_event(tr!("Zincir: '{a}' {verdict}", "Chain: '{a}' {verdict}"), tone);
            advance(job, Stage::Done, pipeline);
        }
        chain::Resolved::Stop => {
            job.state = S::Blocked;
            job.note = tr!("Zincir durdu: '{a}' {verdict}", "Chain stopped: '{a}' {verdict}");
            job.push_event(job.note.clone(), EventTone::Warn);
        }
        chain::Resolved::Development => {
            let (used, max) = (job.fix_rounds, pipeline.test_fix_rounds);
            match gate::on_failure(pipeline.test_failure_to_development, used, max) {
                gate::Outcome::Rework => gate::rework(job),
                gate::Outcome::Hold | gate::Outcome::Advance => {
                    job.state = S::Blocked;
                    job.note = tr!("Zincir adımı başarısız: '{a}' (tur {used}/{max})", "Chain step failed: '{a}' (round {used}/{max})");
                    job.push_event(job.note.clone(), EventTone::Warn);
                    if used >= max {
                        job.push_event(tr!("Düzeltme turu sınırı doldu", "Fix round limit reached"), EventTone::Warn);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        Job::new("p1", "SF-1".into())
    }

    fn running(stage: Stage) -> Job {
        let mut j = job();
        j.stage = stage;
        j.state = JobState::Running;
        j
    }

    fn task(state: TaskState) -> Task {
        Task { id: "t1".into(), key: "SF-1-1".into(), title: "t".into(), plan: String::new(), state, depends_on: vec![], commit: None, note: None, summary: None, fix: false, tainted: false }
    }

    fn q(id: &str) -> Question {
        Question { id: id.into(), topic: "t".into(), question: "?".into(), why: String::new(), options: vec![], multi: false, auto: false, answer: None, stage: None }
    }

    fn auto() -> PipelineSettings {
        PipelineSettings {
            analysis_to_planning: Transition::Auto,
            planning_to_development: Transition::Auto,
            development_to_test: Transition::Auto,
            test_to_done: Transition::Auto,
            test_failure_to_development: Transition::Auto,
            ..Default::default()
        }
    }

    fn auto_test() -> PipelineSettings {
        PipelineSettings { test_stage_enabled: true, ..auto() }
    }

    fn fail_input() -> crate::jobs::gate::GateInput {
        crate::jobs::gate::GateInput { passed: false, report: "login broken".into(), failures: vec!["POST /login returns 500".into()], untested: vec![], feedback: vec![] }
    }

    fn pass_input() -> crate::jobs::gate::GateInput {
        crate::jobs::gate::GateInput { passed: true, report: "ok".into(), failures: vec![], untested: vec![], feedback: vec![] }
    }

    fn testing() -> Job {
        let mut j = running(Stage::Test);
        j.tasks.push(task(TaskState::Done));
        j
    }

    #[test]
    fn dev_done_goes_to_test() {
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Done));
        apply(&mut j, Action::StageDone, &auto_test()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Test, JobState::Waiting));
    }

    #[test]
    fn dev_done_skips_test_by_default() {
        let p = PipelineSettings { test_to_done: Transition::Manual, ..Default::default() };
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Done));
        apply(&mut j, Action::StageDone, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Development, JobState::Approval));
        apply(&mut j, Action::Approve, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
    }

    #[test]
    fn test_pass_auto_and_manual() {
        let mut j = testing();
        apply(&mut j, Action::GateReport(pass_input()), &auto_test()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
        let p = PipelineSettings { test_to_done: Transition::Manual, ..auto_test() };
        let mut j = testing();
        apply(&mut j, Action::GateReport(pass_input()), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Test, JobState::Approval));
        apply(&mut j, Action::Approve, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
    }

    fn untested_input(passed: bool) -> crate::jobs::gate::GateInput {
        let untested = vec![Untested { what: "AC-7 Escape closes the dialog".into(), why: "no key tool".into() }];
        crate::jobs::gate::GateInput { passed, report: "20 passed".into(), failures: vec![], untested, feedback: vec![] }
    }

    #[test]
    fn untested_items_wait_for_the_user() {
        // automatic transition, and whichever way the agent sets `passed`
        for passed in [true, false] {
            let mut j = testing();
            apply(&mut j, Action::GateReport(untested_input(passed)), &auto_test()).unwrap();
            assert_eq!((j.stage, j.state, j.fix_rounds), (Stage::Test, JobState::Approval, 0));
            assert!(j.note.contains('1') && j.checks[0].passed && j.checks[0].untested.len() == 1);
            // approved: goes on as a passed test
            let mut a = j.clone();
            apply(&mut a, Action::Approve, &auto_test()).unwrap();
            assert_eq!((a.stage, a.state, a.fix_rounds, a.note.as_str()), (Stage::Done, JobState::Done, 0, ""));
            // tested again: same round
            let mut r = j.clone();
            apply(&mut r, Action::Retest, &auto_test()).unwrap();
            assert_eq!((r.stage, r.state, r.fix_rounds, r.tasks.len()), (Stage::Test, JobState::Waiting, 0, 1));
            // sent to development: one task, one round
            apply(&mut j, Action::Rework, &auto_test()).unwrap();
            assert_eq!((j.stage, j.state, j.fix_rounds, j.tasks.len()), (Stage::Development, JobState::Waiting, 1, 2));
            let plan = &j.tasks[1].plan;
            assert!(plan.contains("AC-7 Escape closes the dialog") && plan.contains("no key tool") && plan.contains("automated test") && !plan.contains("## Failures"), "{plan}");
        }
        // not after a plain pass, or from another state
        let mut j = testing();
        apply(&mut j, Action::GateReport(pass_input()), &PipelineSettings { test_to_done: Transition::Manual, ..auto_test() }).unwrap();
        assert!(matches!(apply(&mut j, Action::Retest, &auto_test()), Err(RuleError::Conflict(_))));
        assert!(matches!(apply(&mut j, Action::Rework, &auto_test()), Err(RuleError::Conflict(_))));
        assert!(matches!(apply(&mut testing(), Action::Retest, &auto_test()), Err(RuleError::Conflict(_))));
    }

    #[test]
    fn untested_items_beside_failures_are_no_fix_work() {
        let mut j = testing();
        let input = crate::jobs::gate::GateInput { untested: untested_input(false).untested, ..fail_input() };
        apply(&mut j, Action::GateReport(input), &auto_test()).unwrap();
        assert_eq!((j.stage, j.fix_rounds), (Stage::Development, 1));
        let plan = &j.tasks.last().unwrap().plan;
        assert!(plan.contains("POST /login returns 500") && !plan.contains("AC-7"), "{plan}");
        assert_eq!(j.checks[0].untested.len(), 1);
    }

    #[test]
    fn test_fail_auto_reworks() {
        let mut j = testing();
        let before = j.tasks.len();
        apply(&mut j, Action::GateReport(fail_input()), &auto_test()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Development, JobState::Waiting));
        assert_eq!(j.tasks.len(), before + 1);
        assert_eq!(j.tasks.last().unwrap().state, TaskState::Todo);
        assert_eq!(j.fix_rounds, 1);
        assert!(!j.checks[0].passed);
        assert_eq!(j.checks[0].round, 0);
    }

    #[test]
    fn test_fail_at_limit_holds() {
        let mut j = testing();
        j.fix_rounds = 3;
        let before = j.tasks.len();
        apply(&mut j, Action::GateReport(fail_input()), &auto_test()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Test, JobState::Blocked));
        assert!(j.note.contains("3/3"), "{}", j.note);
        assert_eq!(j.tasks.len(), before);
    }

    #[test]
    fn test_fail_manual_holds_then_rework() {
        let p = PipelineSettings { test_failure_to_development: Transition::Manual, ..auto_test() };
        let mut j = testing();
        apply(&mut j, Action::GateReport(fail_input()), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Test, JobState::Blocked));
        apply(&mut j, Action::Rework, &p).unwrap();
        assert_eq!((j.stage, j.state, j.fix_rounds), (Stage::Development, JobState::Waiting, 1));
        // the user can still send it back on purpose even when the limit is full
        let mut j = testing();
        j.fix_rounds = 3;
        apply(&mut j, Action::GateReport(fail_input()), &auto_test()).unwrap();
        apply(&mut j, Action::Rework, &auto_test()).unwrap();
        assert_eq!(j.fix_rounds, 4);
    }

    #[test]
    fn late_report_is_conflict() {
        let mut j = testing();
        apply(&mut j, Action::GateReport(fail_input()), &auto_test()).unwrap();
        let (tasks, rounds) = (j.tasks.len(), j.fix_rounds);
        assert!(matches!(apply(&mut j, Action::GateReport(fail_input()), &auto_test()), Err(RuleError::Conflict(_))));
        assert_eq!((j.tasks.len(), j.fix_rounds), (tasks, rounds));
    }

    #[test]
    fn rework_requires_failed_check() {
        let p = auto_test();
        let mut j = testing();
        j.state = JobState::Blocked;
        assert!(matches!(apply(&mut j, Action::Rework, &p), Err(RuleError::Conflict(_))), "no check");
        let mut j = testing();
        apply(&mut j, Action::GateReport(pass_input()), &PipelineSettings { test_to_done: Transition::Manual, ..p.clone() }).unwrap();
        assert!(matches!(apply(&mut j, Action::Rework, &p), Err(RuleError::Conflict(_))), "last check passed");
        let hold = PipelineSettings { test_failure_to_development: Transition::Manual, ..p.clone() };
        let mut j = testing();
        apply(&mut j, Action::GateReport(fail_input()), &hold).unwrap();
        let mut r = j.clone();
        r.state = JobState::Running;
        assert!(matches!(apply(&mut r, Action::Rework, &p), Err(RuleError::Conflict(_))), "running");
        let mut d = j.clone();
        d.stage = Stage::Development;
        assert!(matches!(apply(&mut d, Action::Rework, &p), Err(RuleError::Conflict(_))), "development");
    }

    #[test]
    fn rework_ignores_failed_check_from_old_round() {
        let p = auto_test();
        // an old round's failed report does not open a new round during the new one (while it has no report yet)
        let mut j = testing();
        crate::jobs::gate::record(&mut j, fail_input());
        j.fix_rounds = 1;
        j.state = JobState::Waiting;
        assert!(matches!(apply(&mut j, Action::Rework, &p), Err(RuleError::Conflict(_))));
        assert_eq!(j.stage, Stage::Test);
    }

    #[test]
    fn move_to_test_requires_done_tasks() {
        let p = auto_test();
        let mut j = job();
        j.stage = Stage::Development;
        j.state = JobState::Waiting;
        assert!(matches!(apply(&mut j, Action::Move(Stage::Test), &p), Err(RuleError::Invalid(_))), "no tasks");
        j.tasks.push(task(TaskState::Todo));
        assert!(matches!(apply(&mut j, Action::Move(Stage::Test), &p), Err(RuleError::Invalid(_))), "unfinished task");
        j.tasks[0].state = TaskState::Done;
        apply(&mut j, Action::Move(Stage::Test), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Test, JobState::Waiting));
    }

    #[test]
    fn invalid_report_is_rejected() {
        let mut j = testing();
        let bad = crate::jobs::gate::GateInput { passed: false, report: "r".into(), failures: vec![], untested: vec![], feedback: vec![] };
        assert!(matches!(apply(&mut j, Action::GateReport(bad), &auto_test()), Err(RuleError::Invalid(_))));
        assert!(j.checks.is_empty());
    }

    #[test]
    fn approve_in_test_requires_passing_check() {
        let p = auto_test();
        // waiting for approval but the last report failed (or there is no report): cannot go to Done
        let mut j = testing();
        j.state = JobState::Approval;
        assert!(matches!(apply(&mut j, Action::Approve, &p), Err(RuleError::Conflict(_))));
        crate::jobs::gate::record(&mut j, fail_input());
        assert!(matches!(apply(&mut j, Action::Approve, &p), Err(RuleError::Conflict(_))));
        // a passing report from an old round does not count either
        let mut j = testing();
        j.state = JobState::Approval;
        crate::jobs::gate::record(&mut j, pass_input());
        j.fix_rounds = 1;
        assert!(matches!(apply(&mut j, Action::Approve, &p), Err(RuleError::Conflict(_))));
        j.fix_rounds = 0;
        apply(&mut j, Action::Approve, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
    }

    #[test]
    fn stage_done_rejected_in_test() {
        let mut j = testing();
        assert!(matches!(apply(&mut j, Action::StageDone, &auto_test()), Err(RuleError::Invalid(_))));
    }

    #[test]
    fn done_sets_done_at() {
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Done));
        apply(&mut j, Action::StageDone, &auto_test()).unwrap();
        assert_eq!(j.stage, Stage::Test);
        assert!(j.done_at.is_none(), "not Done yet");
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Done));
        apply(&mut j, Action::StageDone, &auto()).unwrap();
        assert_eq!(j.stage, Stage::Done);
        assert!(j.done_at.is_some());
        let mut j = running(Stage::Analysis);
        j.state = JobState::Waiting;
        apply(&mut j, Action::Move(Stage::Done), &auto()).unwrap();
        assert!(j.done_at.is_some());
    }

    #[test]
    fn move_to_done_from_failed_test_allowed() {
        let hold = PipelineSettings { test_failure_to_development: Transition::Manual, ..auto_test() };
        let mut j = testing();
        apply(&mut j, Action::GateReport(fail_input()), &hold).unwrap();
        apply(&mut j, Action::Move(Stage::Done), &hold).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
    }

    fn tk(key: &str, deps: &[&str]) -> Task {
        Task { id: key.into(), key: key.into(), title: key.into(), plan: String::new(), state: TaskState::Todo, depends_on: deps.iter().map(|d| d.to_string()).collect(), commit: None, note: None, summary: None, fix: false, tainted: false }
    }

    #[test]
    fn planning_with_two_groups_waits_for_split_even_when_auto() {
        let mut j = running(Stage::Planning);
        j.tasks = vec![tk("SF-1-1", &[]), tk("SF-1-2", &[])];
        apply(&mut j, Action::StageDone, &auto()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Planning, JobState::Approval));
        assert_eq!(j.split_proposal, Some(vec![vec!["SF-1-1".to_string()], vec!["SF-1-2".to_string()]]));
    }

    #[test]
    fn planning_with_one_group_follows_transition() {
        let mut j = running(Stage::Planning);
        j.tasks = vec![tk("SF-1-1", &[]), tk("SF-1-2", &["SF-1-1"])];
        apply(&mut j, Action::StageDone, &auto()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Development, JobState::Waiting));
        assert_eq!(j.split_proposal, None);
    }

    fn proposed() -> Job {
        let mut j = running(Stage::Planning);
        j.tasks = vec![tk("SF-1-1", &[]), tk("SF-1-2", &[])];
        apply(&mut j, Action::StageDone, &Default::default()).unwrap();
        assert!(j.split_proposal.is_some());
        j
    }

    #[test]
    fn approve_and_move_clear_proposal() {
        let mut j = proposed();
        apply(&mut j, Action::Approve, &Default::default()).unwrap();
        assert_eq!((j.stage, j.split_proposal.is_none()), (Stage::Development, true));
        let mut j = proposed();
        apply(&mut j, Action::Move(Stage::Development), &Default::default()).unwrap();
        assert_eq!((j.stage, j.split_proposal.is_none()), (Stage::Development, true));
    }

    #[test]
    fn resume_clears_proposal() {
        let mut j = proposed();
        apply(&mut j, Action::Resume, &Default::default()).unwrap();
        assert_eq!(j.split_proposal, None);
    }

    #[test]
    fn analysis_done_requires_spec() {
        let mut j = running(Stage::Analysis);
        assert!(matches!(apply(&mut j, Action::StageDone, &Default::default()), Err(RuleError::Invalid(_))));
    }

    #[test]
    fn analysis_done_manual_goes_to_approval() {
        let mut j = running(Stage::Analysis);
        j.spec = Some("spec".into());
        apply(&mut j, Action::StageDone, &Default::default()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Analysis, JobState::Approval));
    }

    #[test]
    fn analysis_done_auto_moves_to_planning() {
        let mut j = running(Stage::Analysis);
        j.spec = Some("spec".into());
        apply(&mut j, Action::StageDone, &auto()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Planning, JobState::Waiting));
    }

    #[test]
    fn approve_moves_to_next_stage() {
        let mut j = running(Stage::Analysis);
        j.spec = Some("spec".into());
        apply(&mut j, Action::StageDone, &Default::default()).unwrap();
        apply(&mut j, Action::Approve, &Default::default()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Planning, JobState::Waiting));
    }

    #[test]
    fn planning_done_requires_tasks() {
        let mut j = running(Stage::Planning);
        assert!(matches!(apply(&mut j, Action::StageDone, &Default::default()), Err(RuleError::Invalid(_))));
        j.tasks.push(task(TaskState::Todo));
        apply(&mut j, Action::StageDone, &Default::default()).unwrap();
        assert_eq!(j.state, JobState::Approval);
    }

    #[test]
    fn development_done_requires_all_tasks_done() {
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Active));
        assert!(matches!(apply(&mut j, Action::StageDone, &auto()), Err(RuleError::Invalid(_))));
    }

    #[test]
    fn development_done_auto_finishes() {
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Done));
        apply(&mut j, Action::StageDone, &Default::default()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
    }

    #[test]
    fn ask_then_answer_returns_to_running() {
        let mut j = running(Stage::Analysis);
        apply(&mut j, Action::Ask(vec![q("a"), q("")]), &Default::default()).unwrap();
        assert_eq!(j.state, JobState::Question);
        assert_eq!(j.questions[1].id, "q2");
        apply(&mut j, Action::Answer(vec![("a".into(), vec!["x".into()])]), &Default::default()).unwrap();
        assert_eq!(j.state, JobState::Question);
        apply(&mut j, Action::Answer(vec![("q2".into(), vec!["y".into()])]), &Default::default()).unwrap();
        assert_eq!(j.state, JobState::Running);
    }

    #[test]
    fn resume_from_blocked_and_approval() {
        for st in [JobState::Blocked, JobState::Failed, JobState::Approval] {
            let mut j = running(Stage::Development);
            j.state = st;
            j.note = "x".into();
            apply(&mut j, Action::Resume, &Default::default()).unwrap();
            assert_eq!((j.state, j.note.as_str()), (JobState::Running, ""));
        }
        let mut j = running(Stage::Analysis);
        j.state = JobState::Question;
        assert!(apply(&mut j, Action::Resume, &Default::default()).is_err());
    }

    #[test]
    fn ask_records_current_stage() {
        let mut j = running(Stage::Development);
        apply(&mut j, Action::Ask(vec![q("a")]), &Default::default()).unwrap();
        assert_eq!(j.questions[0].stage, Some(Stage::Development));
    }

    #[test]
    fn answer_unknown_question_is_invalid() {
        let mut j = running(Stage::Analysis);
        apply(&mut j, Action::Ask(vec![q("a")]), &Default::default()).unwrap();
        let r = apply(&mut j, Action::Answer(vec![("zzz".into(), vec![])]), &Default::default());
        assert!(matches!(r, Err(RuleError::Invalid(_))));
        assert_eq!(j.state, JobState::Question);
    }

    #[test]
    fn approve_only_from_approval() {
        let mut j = running(Stage::Analysis);
        assert!(matches!(apply(&mut j, Action::Approve, &Default::default()), Err(RuleError::Conflict(_))));
    }

    #[test]
    fn set_phase_only_in_development() {
        let mut j = running(Stage::Analysis);
        assert!(apply(&mut j, Action::SetPhase(Phase::Review), &Default::default()).is_err());
        let mut j = running(Stage::Development);
        apply(&mut j, Action::SetPhase(Phase::Review), &Default::default()).unwrap();
        assert_eq!(j.phase, Some(Phase::Review));
    }

    #[test]
    fn start_sets_dev_phase() {
        let mut j = job();
        j.stage = Stage::Development;
        apply(&mut j, Action::Start, &Default::default()).unwrap();
        assert_eq!((j.state, j.phase), (JobState::Running, Some(Phase::Dev)));
    }

    #[test]
    fn block_fail_unblock() {
        let mut j = running(Stage::Analysis);
        apply(&mut j, Action::Block("r".into()), &Default::default()).unwrap();
        assert_eq!((j.state, j.note.as_str()), (JobState::Blocked, "r"));
        apply(&mut j, Action::Unblock, &Default::default()).unwrap();
        assert_eq!(j.state, JobState::Waiting);
        apply(&mut j, Action::Fail("f".into()), &Default::default()).unwrap();
        assert_eq!(j.state, JobState::Failed);
        apply(&mut j, Action::Unblock, &Default::default()).unwrap();
    }

    #[test]
    fn move_to_development_without_tasks_is_invalid() {
        let mut j = job();
        assert!(matches!(apply(&mut j, Action::Move(Stage::Development), &Default::default()), Err(RuleError::Invalid(_))));
        j.tasks.push(task(TaskState::Todo));
        apply(&mut j, Action::Move(Stage::Development), &Default::default()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Development, JobState::Waiting));
    }

    #[test]
    fn events_are_capped() {
        let mut j = job();
        for i in 0..250 {
            j.push_event(format!("e{i}"), EventTone::Info);
        }
        assert_eq!(j.events.len(), 200);
        assert_eq!(j.events.last().unwrap().text, "e249");
    }

    #[test]
    fn pipeline_validate() {
        // Question wait: 0 (no limit) and 1–240 are valid, 241 is rejected
        for ok in [0, 1, 30, 240] {
            assert!(PipelineSettings { question_wait_minutes: ok, ..Default::default() }.validate().is_ok(), "{ok}");
        }
        let bad = PipelineSettings { question_wait_minutes: 241, ..Default::default() };
        assert!(bad.validate().is_err());
        let ok = PipelineSettings { key_prefix: "ab".into(), ..Default::default() }.validate().unwrap();
        assert_eq!(ok.key_prefix, "AB");
        assert!(PipelineSettings { key_prefix: "a-b".into(), ..Default::default() }.validate().is_err());
    }

    // ---- Chain ----

    fn chain2() -> Vec<crate::jobs::chain::ChainNode> {
        use crate::jobs::chain::{ChainNode, NodeKind, Target};
        vec![
            ChainNode {
                id: "a".into(),
                name: "a name".into(),
                kind: NodeKind::Script { command: "true".into(), timeout_minutes: 10 },
                on_pass: Target::Next,
                on_fail: Target::Development,
            },
            ChainNode {
                id: "b".into(),
                name: "b name".into(),
                kind: NodeKind::Merge { target_branch: String::new(), push: true },
                on_pass: Target::Next,
                on_fail: Target::Stop,
            },
        ]
    }

    fn auto_chain() -> PipelineSettings {
        PipelineSettings { chain: chain2(), ..auto() }
    }

    fn res(passed: bool) -> crate::jobs::gate::GateInput {
        if passed { pass_input() } else { fail_input() }
    }

    fn node_result(node: &str, passed: bool) -> Action {
        Action::NodeResult { node: node.into(), input: res(passed) }
    }

    fn in_chain(node: &str) -> Job {
        let mut j = running(Stage::Chain);
        j.tasks.push(task(TaskState::Done));
        j.chain_node = Some(node.into());
        j
    }

    #[test]
    fn dev_done_enters_chain_at_first_node() {
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Done));
        apply(&mut j, Action::StageDone, &auto_chain()).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Waiting));
        assert_eq!(j.chain_node.as_deref(), Some("a"));
        let p = PipelineSettings { test_to_done: Transition::Manual, ..auto_chain() };
        let mut j = running(Stage::Development);
        j.tasks.push(task(TaskState::Done));
        apply(&mut j, Action::StageDone, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Development, JobState::Approval));
        apply(&mut j, Action::Approve, &p).unwrap();
        assert_eq!((j.stage, j.chain_node.as_deref()), (Stage::Chain, Some("a")));
    }

    #[test]
    fn test_pass_enters_chain() {
        let p = PipelineSettings { test_stage_enabled: true, ..auto_chain() };
        let mut j = testing();
        apply(&mut j, Action::GateReport(pass_input()), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Waiting));
        assert_eq!(j.chain_node.as_deref(), Some("a"));
    }

    #[test]
    fn node_pass_moves_next_then_done() {
        let p = auto_chain();
        let mut j = in_chain("a");
        apply(&mut j, node_result("a", true), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Waiting));
        assert_eq!(j.chain_node.as_deref(), Some("b"));
        let c = j.checks.last().unwrap();
        assert_eq!((c.stage, c.node.as_deref(), c.node_name.as_deref()), (Stage::Chain, Some("a"), Some("a name")));
        apply(&mut j, Action::Start, &p).unwrap();
        apply(&mut j, node_result("b", true), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
        assert_eq!(j.chain_node, None);
    }

    #[test]
    fn node_fail_reworks_and_resets() {
        let p = auto_chain();
        let mut j = in_chain("a");
        apply(&mut j, node_result("a", false), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Development, JobState::Waiting));
        assert_eq!(j.fix_rounds, 1);
        let t = j.tasks.last().unwrap();
        assert!(t.title.contains("a name"), "{}", t.title);
        assert_eq!(t.state, TaskState::Todo);
        assert_eq!(j.chain_node, None);
        for t in &mut j.tasks {
            t.state = TaskState::Done;
        }
        apply(&mut j, Action::Start, &p).unwrap();
        apply(&mut j, Action::StageDone, &p).unwrap();
        assert_eq!((j.stage, j.chain_node.as_deref()), (Stage::Chain, Some("a")));
    }

    #[test]
    fn node_fail_at_limit_holds() {
        let p = auto_chain();
        let mut j = in_chain("a");
        j.fix_rounds = 3;
        let before = j.tasks.len();
        apply(&mut j, node_result("a", false), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Blocked));
        assert!(j.note.contains("3/3"), "{}", j.note);
        assert_eq!(j.tasks.len(), before);
        apply(&mut j, Action::Rework, &p).unwrap();
        assert_eq!((j.stage, j.fix_rounds), (Stage::Development, 4));
        assert_eq!(j.chain_node, None);
    }

    #[test]
    fn node_fail_to_stop_blocks_and_unblock_retries_same_node() {
        let p = auto_chain();
        let mut j = in_chain("b");
        apply(&mut j, node_result("b", false), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Blocked));
        assert_eq!(j.chain_node.as_deref(), Some("b"));
        apply(&mut j, Action::Unblock, &p).unwrap();
        assert_eq!(j.state, JobState::Waiting);
        assert_eq!(j.chain_node.as_deref(), Some("b"));
    }

    #[test]
    fn unknown_target_stops_with_event() {
        let mut p = auto_chain();
        p.chain[0].on_pass = chain::Target::Unsupported(serde_json::json!({"kind": "approval"}));
        let mut j = in_chain("a");
        apply(&mut j, node_result("a", true), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Blocked));
        assert!(j.events.iter().any(|e| e.text.contains("not supported")), "{:?}", j.events);
    }

    #[test]
    fn unblock_with_emptied_chain_finishes_job() {
        let p = auto();
        let mut j = in_chain("a");
        j.state = JobState::Blocked;
        apply(&mut j, Action::Unblock, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Done, JobState::Done));
        assert_eq!(j.chain_node, None);
        assert!(j.events.iter().any(|e| e.text.contains("chain is empty")), "{:?}", j.events);
    }

    #[test]
    fn unblock_resets_missing_node() {
        let p = auto_chain();
        let mut j = in_chain("deleted");
        j.state = JobState::Blocked;
        apply(&mut j, Action::Unblock, &p).unwrap();
        assert_eq!(j.chain_node.as_deref(), Some("a"));
    }

    #[test]
    fn late_or_wrong_node_result_is_conflict() {
        let p = auto_chain();
        let mut j = in_chain("a");
        j.state = JobState::Waiting;
        assert!(matches!(apply(&mut j, node_result("a", true), &p), Err(RuleError::Conflict(_))));
        let mut j = in_chain("a");
        assert!(matches!(apply(&mut j, node_result("b", true), &p), Err(RuleError::Conflict(_))));
        let mut j = testing();
        assert!(matches!(apply(&mut j, node_result("a", true), &p), Err(RuleError::Conflict(_))));
        let mut j = in_chain("zzz");
        assert!(matches!(apply(&mut j, node_result("zzz", true), &p), Err(RuleError::Conflict(_))));
        assert!(j.checks.is_empty());
        let mut j = in_chain("a");
        let bad = crate::jobs::gate::GateInput { passed: false, report: "r".into(), failures: vec![], untested: vec![], feedback: vec![] };
        assert!(matches!(apply(&mut j, Action::NodeResult { node: "a".into(), input: bad }, &p), Err(RuleError::Invalid(_))));
        assert!(j.checks.is_empty());
    }

    #[test]
    fn stage_done_rejected_in_chain() {
        let mut j = in_chain("a");
        assert!(matches!(apply(&mut j, Action::StageDone, &auto_chain()), Err(RuleError::Invalid(_))));
    }

    #[test]
    fn move_to_chain_requires_chain_and_done_tasks() {
        let mut j = running(Stage::Development);
        j.state = JobState::Blocked;
        j.tasks.push(task(TaskState::Done));
        assert!(matches!(apply(&mut j, Action::Move(Stage::Chain), &auto()), Err(RuleError::Invalid(_))));
        j.tasks[0].state = TaskState::Todo;
        assert!(matches!(apply(&mut j, Action::Move(Stage::Chain), &auto_chain()), Err(RuleError::Invalid(_))));
        j.tasks[0].state = TaskState::Done;
        apply(&mut j, Action::Move(Stage::Chain), &auto_chain()).unwrap();
        assert_eq!((j.stage, j.state, j.chain_node.as_deref()), (Stage::Chain, JobState::Waiting, Some("a")));
    }

    #[test]
    fn move_out_of_chain_clears_node() {
        let mut j = in_chain("b");
        j.state = JobState::Blocked;
        apply(&mut j, Action::Move(Stage::Development), &auto_chain()).unwrap();
        assert_eq!(j.chain_node, None);
    }

    // ---- Wait ----

    fn pr_chain() -> PipelineSettings {
        use crate::jobs::chain::{ChainNode, NodeKind, Target, WaitRule, WaitSource};
        let rule = |v: &str, t: Target| WaitRule { value: v.into(), target: t };
        let chain = vec![
            ChainNode { id: "pr".into(), name: "PR".into(), kind: NodeKind::OpenPr { target_branch: String::new(), draft: false }, on_pass: Target::Next, on_fail: Target::Development },
            ChainNode {
                id: "w".into(),
                name: "Approval".into(),
                kind: NodeKind::Wait {
                    source: WaitSource::PrState,
                    rules: vec![rule("approved", Target::Next), rule("changes_requested", Target::Development), rule("closed", Target::Stop)],
                    timeout_hours: None,
                },
                on_pass: Target::Next,
                on_fail: Target::Stop,
            },
            ChainNode { id: "m".into(), name: "Merge".into(), kind: NodeKind::Merge { target_branch: String::new(), push: true }, on_pass: Target::Next, on_fail: Target::Stop },
        ];
        PipelineSettings { chain, ..auto() }
    }

    fn at_wait() -> Job {
        let mut j = in_chain("w");
        j.state = JobState::Waiting;
        j.wait = Some(WaitStatus {
            node: "w".into(),
            round: 0,
            since: chrono::Utc::now() - chrono::Duration::hours(1),
            checked_at: Some(chrono::Utc::now()),
            value: None,
            fingerprint: None,
            error: Some("x".into()),
            errors: 2,
            consumed: None,
            entry: 0,
            left: false,
        });
        j
    }

    fn wait_result(node: &str, target: chain::Target, value: &str, fp: &str, input: crate::jobs::gate::GateInput) -> Action {
        Action::WaitResult { node: node.into(), round: 0, entry: 0, target, value: value.into(), fingerprint: fp.into(), input }
    }

    #[test]
    fn wait_result_consumes_marks_left_and_rejects_stale() {
        let p = pr_chain();
        // a stale read (another entry / round) is not applied
        let mut j = at_wait();
        let stale = Action::WaitResult { node: "w".into(), round: 0, entry: 7, target: chain::Target::Next, value: "approved".into(), fingerprint: "f".into(), input: pass_input() };
        assert!(matches!(apply(&mut j, stale, &p), Err(RuleError::Conflict(_))));
        j.wait.as_mut().unwrap().left = true;
        assert!(matches!(apply(&mut j, wait_result("w", chain::Target::Next, "approved", "f", pass_input()), &p), Err(RuleError::Conflict(_))));
        // even if the target is a Node, the value is consumed and the node is left
        let mut j = at_wait();
        apply(&mut j, wait_result("w", chain::Target::Node { id: "pr".into() }, "closed", "f1", fail_input()), &p).unwrap();
        let w = j.wait.as_ref().unwrap();
        assert_eq!(w.consumed, Some(Consumed { value: "closed".into(), fingerprint: "f1".into() }));
        assert!(w.left);
        assert_eq!(j.chain_node.as_deref(), Some("pr"));
        assert_eq!(j.wait_fires, 1);
    }

    #[test]
    fn wait_fire_limit_blocks_and_retry_resets() {
        let p = pr_chain();
        let max = max_wait_fires(&p);
        let mut j = at_wait();
        j.wait_fires = max;
        apply(&mut j, wait_result("w", chain::Target::Node { id: "pr".into() }, "closed", "f1", fail_input()), &p).unwrap();
        assert_eq!(j.state, JobState::Blocked);
        assert_eq!(j.chain_node.as_deref(), Some("w"), "does not leave the node at the limit");
        assert!(j.note.contains(&max.to_string()), "{}", j.note);
        apply(&mut j, Action::Unblock, &p).unwrap();
        assert_eq!(j.wait_fires, 0);
        assert!(j.wait.as_ref().unwrap().consumed.is_none());
    }

    #[test]
    fn manual_move_resets_wait() {
        let p = pr_chain();
        let mut j = at_wait();
        j.wait_fires = 3;
        j.state = JobState::Blocked;
        apply(&mut j, Action::Move(Stage::Done), &p).unwrap();
        assert!(j.wait.is_none());
        assert_eq!(j.wait_fires, 0);
    }

    #[test]
    fn wait_result_routes_to_rule_target() {
        let p = pr_chain();
        let mut j = at_wait();
        j.note = "Waiting: PR status (last value: open)".into();
        apply(&mut j, wait_result("w", chain::Target::Next, "approved", "fp1", pass_input()), &p).unwrap();
        assert_eq!((j.stage, j.state, j.chain_node.as_deref()), (Stage::Chain, JobState::Waiting, Some("m")));
        // no wait note remains after leaving Wait
        assert!(j.note.is_empty(), "{}", j.note);
        let c = j.checks.last().unwrap();
        assert!(c.passed);
        assert_eq!(c.node.as_deref(), Some("w"));
        assert_eq!(j.wait.as_ref().unwrap().value.as_deref(), Some("approved"));
    }

    #[test]
    fn wait_to_development_reworks_and_consumes() {
        let p = pr_chain();
        let mut j = at_wait();
        let input = crate::jobs::gate::GateInput { passed: false, report: "PR state: changes_requested".into(), failures: vec!["api #7 · ayse (src/a.rs:3): rename foo".into()], untested: vec![], feedback: vec![] };
        apply(&mut j, wait_result("w", chain::Target::Development, "changes_requested", "fp2", input.clone()), &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Development, JobState::Waiting));
        assert_eq!(j.fix_rounds, 1);
        let plan = &j.tasks.last().unwrap().plan;
        let after = plan.split("## Failures").nth(1).unwrap_or("");
        assert!(after.contains("- api #7 · ayse (src/a.rs:3): rename foo"), "{plan}");
        assert_eq!(j.wait.as_ref().unwrap().consumed, Some(Consumed { value: "changes_requested".into(), fingerprint: "fp2".into() }));
        // when the round limit is full
        let mut j = at_wait();
        j.fix_rounds = 3;
        j.wait.as_mut().unwrap().round = 3;
        let a = Action::WaitResult { node: "w".into(), round: 3, entry: 0, target: chain::Target::Development, value: "changes_requested".into(), fingerprint: "fp2".into(), input };
        apply(&mut j, a, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Blocked));
        assert!(j.note.contains("3/3"), "{}", j.note);
    }

    #[test]
    fn wait_result_marks_unverified_text_that_opens_no_fix_round() {
        use crate::integrations::Trust;
        let run = |target: chain::Target, trust: Trust| {
            let mut j = at_wait();
            let mut n = note("n1");
            n.trust = trust;
            n.label = crate::guardrails::model::ScreenLabel::Ok;
            let input = crate::jobs::gate::GateInput { passed: false, report: "PR state: closed".into(), failures: vec!["x".into()], untested: vec![], feedback: vec![n] };
            apply(&mut j, wait_result("w", target, "closed", "fp", input), &pr_chain()).unwrap();
            (j.state, j.unverified_text)
        };
        assert_eq!(run(chain::Target::Stop, Trust::Unknown), (JobState::Blocked, Some(true)));
        assert_eq!(run(chain::Target::Next, Trust::Unknown).1, Some(true));
        assert_ne!(run(chain::Target::Stop, Trust::Trusted).1, Some(true));
    }

    #[test]
    fn wait_result_marks_delivered_only_on_exact_text() {
        use crate::guardrails::model::{FeedbackNote, QuarantineState, QuarantinedNote, ScreenLabel};
        let note = |text: &str| FeedbackNote { id: "n1".into(), author: "m".into(), author_id: None, trust: crate::integrations::Trust::Unknown, text: text.into(), body: String::new(), at: None, label: ScreenLabel::Forwarded, reason: None };
        let entry = QuarantinedNote { note: note("approved text"), reason: "r".into(), node: "w".into(), fingerprint: "f".into(), state: QuarantineState::Forwarded, delivered: false, at: chrono::Utc::now() };
        let run = |sent: &str| {
            let mut j = at_wait();
            j.quarantine = vec![entry.clone()];
            let input = crate::jobs::gate::GateInput { passed: false, report: "PR state: changes_requested".into(), failures: vec!["x".into()], untested: vec![], feedback: vec![note(sent)] };
            apply(&mut j, wait_result("w", chain::Target::Development, "changes_requested", "fp", input), &pr_chain()).unwrap();
            j
        };
        let j = run("approved text, edited");
        assert!(!j.quarantine[0].delivered, "same id, different text");
        assert!(j.quarantine_decided.is_empty());
        let j = run("approved text");
        assert!(j.quarantine[0].delivered);
        assert_eq!(j.quarantine_decided.len(), 1);
    }

    #[test]
    fn wait_result_requires_waiting_at_wait_node() {
        let p = pr_chain();
        let mut j = at_wait();
        j.state = JobState::Running;
        assert!(matches!(apply(&mut j, wait_result("w", chain::Target::Next, "approved", "f", pass_input()), &p), Err(RuleError::Conflict(_))));
        let mut j = at_wait();
        j.chain_node = Some("m".into());
        assert!(matches!(apply(&mut j, wait_result("w", chain::Target::Next, "approved", "f", pass_input()), &p), Err(RuleError::Conflict(_))));
        assert!(matches!(apply(&mut j, wait_result("m", chain::Target::Next, "approved", "f", pass_input()), &p), Err(RuleError::Conflict(_))));
        assert!(j.checks.is_empty());
    }

    #[test]
    fn start_on_wait_node_conflicts() {
        let mut j = at_wait();
        assert!(matches!(apply(&mut j, Action::Start, &pr_chain()), Err(RuleError::Conflict(_))));
        assert_eq!(j.state, JobState::Waiting);
    }

    #[test]
    fn unblock_at_wait_restarts_timer() {
        let p = pr_chain();
        let mut j = at_wait();
        j.state = JobState::Blocked;
        j.wait.as_mut().unwrap().consumed = Some(Consumed { value: "changes_requested".into(), fingerprint: "f".into() });
        let old = j.wait.as_ref().unwrap().since;
        apply(&mut j, Action::Unblock, &p).unwrap();
        let w = j.wait.as_ref().unwrap();
        assert_eq!(j.state, JobState::Waiting);
        assert!(w.since > old);
        assert!(w.checked_at.is_none() && w.error.is_none() && w.errors == 0);
        assert!(w.consumed.is_some());
    }
    fn note(id: &str) -> crate::guardrails::model::FeedbackNote {
        use crate::guardrails::model::{FeedbackNote, ScreenLabel};
        FeedbackNote { id: id.into(), author: "ayse".into(), author_id: None, trust: crate::integrations::pr::Trust::Trusted, text: format!("ayse: {id}"), body: id.into(), at: None, label: ScreenLabel::Unscreened, reason: None }
    }

    fn fail_with_notes(n: usize) -> crate::jobs::gate::GateInput {
        let mut i = fail_input();
        i.feedback = (0..n).map(|k| note(&format!("n{k}"))).collect();
        i
    }

    #[test]
    fn feedback_fire_starts_taint_and_marks_task() {
        let p = pr_chain();
        let mut j = at_wait();
        apply(&mut j, wait_result("w", chain::Target::Development, "changes_requested", "f1", fail_with_notes(1)), &p).unwrap();
        assert_eq!(j.taint.as_ref().map(|t| t.wait_node.as_str()), Some("w"));
        assert_eq!(j.feedback_rounds, 1);
        let t = j.tasks.last().unwrap();
        assert!(t.tainted && t.fix);
    }

    #[test]
    fn fire_without_notes_is_not_tainted() {
        let p = pr_chain();
        let mut j = at_wait();
        apply(&mut j, wait_result("w", chain::Target::Development, "changes_requested", "f1", fail_input()), &p).unwrap();
        assert!(j.taint.is_none());
        assert_eq!(j.feedback_rounds, 0);
        assert!(!j.tasks.last().unwrap().tainted);
    }

    #[test]
    fn chain_fail_during_taint_inherits() {
        let p = pr_chain();
        let mut j = in_chain("pr");
        j.taint = Some(crate::guardrails::model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        apply(&mut j, Action::NodeResult { node: "pr".into(), input: fail_input() }, &p).unwrap();
        assert_eq!(j.stage, Stage::Development);
        assert!(j.tasks.last().unwrap().tainted);
        assert_eq!(j.feedback_rounds, 0);
        assert!(j.taint.is_some());
    }

    #[test]
    fn feedback_round_limit_blocks() {
        let mut p = pr_chain();
        p.guardrails.max_feedback_rounds = 2;
        let mut j = at_wait();
        j.feedback_rounds = 2;
        let tasks = j.tasks.len();
        apply(&mut j, wait_result("w", chain::Target::Development, "changes_requested", "f1", fail_with_notes(1)), &p).unwrap();
        assert_eq!(j.state, JobState::Blocked);
        assert!(j.note.ends_with("(2)") && (j.note.starts_with("Feedback round limit reached")), "{}", j.note);
        assert_eq!(j.tasks.len(), tasks);
        assert_eq!(j.stage, Stage::Chain);
        // feedback refused by the quota is not consumed and does not count as a fire
        assert!(j.wait.as_ref().unwrap().consumed.is_none(), "refused feedback must not be consumed");
        let fires = j.wait_fires;
        // Retry: the counter is reset, the same feedback goes to the agent when it is read again
        apply(&mut j, Action::Unblock, &p).unwrap();
        assert_eq!((j.state, j.feedback_rounds, j.wait_fires), (JobState::Waiting, 0, fires));
        apply(&mut j, wait_result("w", chain::Target::Development, "changes_requested", "f1", fail_with_notes(1)), &p).unwrap();
        assert_eq!(j.stage, Stage::Development, "retried feedback reaches the agent");
        assert_eq!(j.tasks.len(), tasks + 1);
        assert!(j.wait.as_ref().unwrap().consumed.is_some());
    }

    #[test]
    fn unblock_resets_feedback_rounds_at_limit() {
        let mut p = pr_chain();
        p.guardrails.max_feedback_rounds = 2;
        let mut j = at_wait();
        j.state = JobState::Blocked;
        j.feedback_rounds = 2;
        apply(&mut j, Action::Unblock, &p).unwrap();
        assert_eq!(j.feedback_rounds, 0);
        let mut j = at_wait();
        j.state = JobState::Blocked;
        j.feedback_rounds = 1;
        apply(&mut j, Action::Unblock, &p).unwrap();
        assert_eq!(j.feedback_rounds, 1);
    }

    #[test]
    fn done_keeps_taint_and_move_out_reestablishes() {
        let p: PipelineSettings = Default::default();
        let mut j = job();
        j.stage = Stage::Development;
        j.state = JobState::Running;
        let mut t = task(TaskState::Done);
        t.tainted = true;
        j.tasks.push(t);
        j.taint = Some(crate::guardrails::model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        apply(&mut j, Action::Move(Stage::Done), &p).unwrap();
        assert!(j.taint.is_some());
        apply(&mut j, Action::Move(Stage::Development), &p).unwrap();
        assert!(j.taint.is_some());
        // if the taint was lost (old record), it is rebuilt from the tainted task
        let mut j2 = j.clone();
        j2.taint = None;
        j2.stage = Stage::Done;
        j2.state = JobState::Done;
        apply(&mut j2, Action::Move(Stage::Development), &p).unwrap();
        assert!(j2.taint.is_some());
    }


    fn audit(id: &str, node: &str) -> crate::guardrails::model::GuardrailAudit {
        use crate::guardrails::model::{AuditVerdict, GuardrailAudit};
        GuardrailAudit { id: id.into(), at: chrono::Utc::now(), node: node.into(), verdict: AuditVerdict::Risky, reasons: vec![], protected_changes: vec![], outside_git: vec![], snapshot_error: false, diff_stat: String::new(), bases: vec![], heads: vec![], unverified_dirs: vec![], ignored_changes: vec![], revert_attempted: false, diff: String::new(), diff_truncated: false }
    }

    /// A job back from a tainted round, running on the PR node (with Wait's consumed value)
    fn tainted_at_push() -> Job {
        let mut j = in_chain("pr");
        let mut t = task(TaskState::Done);
        t.tainted = true;
        t.fix = true;
        j.tasks.push(t);
        j.taint = Some(crate::guardrails::model::Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        j.wait = Some(WaitStatus {
            node: "w".into(),
            round: 0,
            since: chrono::Utc::now(),
            checked_at: None,
            value: Some("changes_requested".into()),
            fingerprint: Some("f1".into()),
            error: None,
            errors: 0,
            consumed: Some(Consumed { value: "changes_requested".into(), fingerprint: "f1".into() }),
            entry: 1,
            left: true,
        });
        j
    }

    #[test]
    fn guardrail_hold_requires_running_push_node() {
        let p = pr_chain();
        let mut j = tainted_at_push();
        j.state = JobState::Waiting;
        assert!(matches!(apply(&mut j, Action::GuardrailHold { node: "pr".into(), audit: audit("a", "pr") }, &p), Err(RuleError::Conflict(_))));
        let mut j = tainted_at_push();
        assert!(matches!(apply(&mut j, Action::GuardrailHold { node: "m".into(), audit: audit("a", "m") }, &p), Err(RuleError::Conflict(_))));
        apply(&mut j, Action::GuardrailHold { node: "pr".into(), audit: audit("a", "pr") }, &p).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Chain, JobState::Approval));
        assert_eq!(j.guardrail.as_ref().map(|g| g.id.as_str()), Some("a"));
        assert!(j.note.contains("guardrail check"), "{}", j.note);
        assert_eq!(j.events.last().unwrap().tone, EventTone::Warn);
        // a second check is not written over the first
        j.state = JobState::Running;
        assert!(matches!(apply(&mut j, Action::GuardrailHold { node: "pr".into(), audit: audit("b", "pr") }, &p), Err(RuleError::Conflict(_))));
        assert_eq!(j.guardrail.as_ref().unwrap().id, "a");
    }

    #[test]
    fn guardrail_actions_require_matching_id() {
        let p = pr_chain();
        let mut j = tainted_at_push();
        apply(&mut j, Action::GuardrailHold { node: "pr".into(), audit: audit("a", "pr") }, &p).unwrap();
        for action in [Action::GuardrailApprove { id: "b".into(), tips_match: true }, Action::GuardrailReverted { id: "b".into(), unverified: false }, Action::Approve] {
            let mut x = j.clone();
            assert!(matches!(apply(&mut x, action.clone(), &p), Err(RuleError::Conflict(_))), "{action:?}");
            assert!(x.guardrail.is_some());
        }
        // no decision can be made when no check is pending approval
        let mut x = tainted_at_push();
        x.state = JobState::Approval;
        assert!(matches!(apply(&mut x, Action::GuardrailApprove { id: "a".into(), tips_match: true }, &p), Err(RuleError::Conflict(_))));
        // a job stopped while a check was pending does not stay locked: it can still be decided on
        let mut x = j.clone();
        apply(&mut x, Action::Block("slot released".into()), &p).unwrap();
        assert!(matches!(apply(&mut x, Action::Unblock, &p), Err(RuleError::Conflict(_))));
        apply(&mut x, Action::GuardrailApprove { id: "a".into(), tips_match: true }, &p).unwrap();
        assert_eq!(x.state, JobState::Waiting);
        // Approve: the same push node runs again, the round ends
        let mut x = j.clone();
        apply(&mut x, Action::GuardrailApprove { id: "a".into(), tips_match: true }, &p).unwrap();
        assert_eq!((x.stage, x.state, x.chain_node.as_deref()), (Stage::Chain, JobState::Waiting, Some("pr")));
        assert!(x.guardrail.is_none() && x.taint.is_none());
        assert_eq!(x.audited_tasks, x.tasks.len());
        assert!(x.tasks.last().unwrap().tainted, "Task.tainted stays for memory");
        assert!(!crate::guardrails::job_tainted(&x) && !crate::guardrails::holds_unverified_text(&x));
        assert!(x.events.last().unwrap().text.contains("approved"));
    }

    #[test]
    fn approve_binds_push_to_audited_heads_or_reaudits() {
        let p = pr_chain();
        let mut j = tainted_at_push();
        let mut a = audit("a", "pr");
        a.heads = vec![BranchBase { repo: ".".into(), sha: "1".repeat(40) }];
        apply(&mut j, Action::GuardrailHold { node: "pr".into(), audit: a.clone() }, &p).unwrap();
        let mut x = j.clone();
        apply(&mut x, Action::GuardrailApprove { id: "a".into(), tips_match: true }, &p).unwrap();
        assert_eq!(x.push_heads, Some(a.heads.clone()));
        assert!(x.taint.is_none());
        // the slot changed after the check: the round goes on, the push node checks again
        let mut x = j.clone();
        apply(&mut x, Action::GuardrailApprove { id: "a".into(), tips_match: false }, &p).unwrap();
        assert_eq!((x.state, x.chain_node.as_deref()), (JobState::Waiting, Some("pr")));
        assert!(x.guardrail.is_none() && x.taint.is_some() && x.push_heads.is_none());
        assert!(crate::guardrails::job_tainted(&x));
    }

    #[test]
    fn push_heads_cleared_on_stage_move_and_rework() {
        let p = pr_chain();
        let heads = Some(vec![BranchBase { repo: ".".into(), sha: "1".repeat(40) }]);
        let mut j = at_wait();
        j.push_heads = heads.clone();
        apply(&mut j, wait_result("w", chain::Target::Development, "changes_requested", "f1", fail_input()), &p).unwrap();
        assert!(j.push_heads.is_none(), "rework");
        let mut j = in_chain("pr");
        j.state = JobState::Waiting;
        j.push_heads = heads;
        apply(&mut j, Action::Move(Stage::Done), &p).unwrap();
        assert!(j.push_heads.is_none(), "stage move");
    }

    #[test]
    fn revert_incomplete_keeps_job_held_with_remaining_paths() {
        let p = pr_chain();
        let mut j = tainted_at_push();
        apply(&mut j, Action::GuardrailHold { node: "pr".into(), audit: audit("a", "pr") }, &p).unwrap();
        assert!(!j.guardrail.as_ref().unwrap().revert_attempted, "fresh audit");
        assert!(matches!(apply(&mut j.clone(), Action::GuardrailRevertIncomplete { id: "b".into(), remaining: vec![], snapshot_error: false, error: None }, &p), Err(RuleError::Conflict(_))));
        apply(&mut j, Action::GuardrailRevertIncomplete { id: "a".into(), remaining: vec!["ignored:.:x.local".into()], snapshot_error: false, error: None }, &p).unwrap();
        apply(&mut j, Action::GuardrailRevertIncomplete { id: "a".into(), remaining: vec!["git:hooks/pre-push".into()], snapshot_error: false, error: None }, &p).unwrap();
        assert_eq!(j.guardrail.as_ref().unwrap().reasons.len(), 1, "reason replaced, not appended");
        assert_eq!(j.state, JobState::Approval);
        let g = j.guardrail.as_ref().unwrap();
        assert_eq!(g.protected_changes, vec!["git:hooks/pre-push".to_string()]);
        assert!(g.revert_attempted, "revert attempt is flagged for the UI");
        assert_eq!(serde_json::to_value(g).unwrap()["revertAttempted"], true);
        assert!(j.taint.is_some());
        assert!(j.events.last().unwrap().text.contains("git:hooks/pre-push"));
    }

    #[test]
    fn guardrail_reverted_returns_to_wait_and_keeps_consumed() {
        let p = pr_chain();
        let mut j = tainted_at_push();
        let mut a = audit("a", "pr");
        a.outside_git = vec!["git:hooks/pre-commit".into()];
        apply(&mut j, Action::GuardrailHold { node: "pr".into(), audit: a }, &p).unwrap();
        apply(&mut j, Action::GuardrailReverted { id: "a".into(), unverified: false }, &p).unwrap();
        assert_eq!((j.stage, j.state, j.chain_node.as_deref()), (Stage::Chain, JobState::Waiting, Some("w")));
        assert!(j.guardrail.is_none() && j.taint.is_none());
        assert_eq!(j.audited_tasks, j.tasks.len());
        assert!(j.wait.as_ref().unwrap().consumed.is_some(), "consumed value kept (§14.6)");
        let texts: Vec<&str> = j.events.iter().map(|e| e.text.as_str()).collect();
        assert!(texts.iter().any(|t| t.contains("reverted")), "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("git:hooks/pre-commit")), "{texts:?}");
        assert!(crate::guardrails::holds_unverified_text(&j), "the text is still in the task plan");
    }

    #[test]
    fn move_out_of_done_reestablishes_only_for_unaudited_tasks() {
        let p: PipelineSettings = Default::default();
        let mut j = job();
        j.stage = Stage::Done;
        j.state = JobState::Done;
        let mut t = task(TaskState::Done);
        t.tainted = true;
        j.tasks.push(t);
        j.audited_tasks = 1;
        let mut x = j.clone();
        apply(&mut x, Action::Move(Stage::Development), &p).unwrap();
        assert!(x.taint.is_none(), "audited tainted task does not re-taint");
        // unchecked tainted task: taint dated from the last check with notes, with the "rebuilt" mark
        let fb_at = chrono::Utc::now() - chrono::Duration::hours(2);
        j.audited_tasks = 0;
        j.checks.push(CheckRun { id: "c1".into(), stage: Stage::Chain, round: 0, passed: false, report: "r".into(), failures: vec!["f".into()], at: fb_at, node: Some("w".into()), node_name: None, untested: vec![], feedback: vec![note("n1")] });
        j.checks.push(CheckRun { id: "c2".into(), stage: Stage::Chain, round: 1, passed: true, report: "r".into(), failures: vec![], at: chrono::Utc::now(), node: Some("pr".into()), node_name: None, untested: vec![], feedback: vec![] });
        apply(&mut j, Action::Move(Stage::Development), &p).unwrap();
        let t = j.taint.as_ref().unwrap();
        assert_eq!((t.since, t.wait_node.as_str(), t.reestablished), (fb_at, "w", true));
    }

    #[test]
    fn pending_guardrail_locks_transitions() {
        use crate::guardrails::model::{AuditVerdict, GuardrailAudit};
        let audit = GuardrailAudit { id: "a".into(), at: chrono::Utc::now(), node: "w".into(), verdict: AuditVerdict::Risky, reasons: vec![], protected_changes: vec![], outside_git: vec![], snapshot_error: false, diff_stat: String::new(), bases: vec![], heads: vec![], unverified_dirs: vec![], ignored_changes: vec![], revert_attempted: false, diff: String::new(), diff_truncated: false };
        let p = Default::default();
        let cases = [
            (JobState::Approval, Action::Approve),
            (JobState::Waiting, Action::Start),
            (JobState::Blocked, Action::Unblock),
            (JobState::Waiting, Action::Resume),
            (JobState::Waiting, Action::Move(Stage::Done)),
            (JobState::Blocked, Action::Rework),
            (JobState::Running, Action::StageDone),
        ];
        for (state, action) in cases {
            let mut j = job();
            j.state = state;
            j.guardrail = Some(audit.clone());
            assert!(matches!(apply(&mut j, action, &p), Err(RuleError::Conflict(_))));
        }
    }

    // ---- Backlog and the analysis/planning choices ----

    fn card(run_analysis: bool, run_planning: bool) -> Job {
        let mut j = job();
        j.stage = Stage::Backlog;
        j.title = "CSV export".into();
        j.requirement = Requirement { text: "Export orders as CSV.".into(), criteria: vec!["UTF-8".into(), " ".into()], repos: vec!["api".into()] };
        j.run_analysis = run_analysis;
        j.run_planning = run_planning;
        j
    }

    const REQUEST_SPEC: &str = "Export orders as CSV.\n\n## Acceptance criteria\n\n- UTF-8\n\nRepositories: api";

    #[test]
    fn leaving_the_backlog_follows_the_choices() {
        for p in [PipelineSettings::default(), auto()] {
            let mut j = card(true, true);
            apply(&mut j, Action::LeaveBacklog, &p).unwrap();
            assert_eq!((j.stage, j.state, j.spec.as_deref(), j.tasks.len()), (Stage::Analysis, JobState::Waiting, None, 0));

            let mut j = card(true, false);
            apply(&mut j, Action::LeaveBacklog, &p).unwrap();
            assert_eq!((j.stage, j.state, j.spec.as_deref(), j.tasks.len()), (Stage::Analysis, JobState::Waiting, None, 0));

            let mut j = card(false, true);
            apply(&mut j, Action::LeaveBacklog, &p).unwrap();
            assert_eq!((j.stage, j.state, j.spec.as_deref(), j.tasks.len()), (Stage::Planning, JobState::Waiting, Some(REQUEST_SPEC), 0));

            let mut j = card(false, false);
            apply(&mut j, Action::LeaveBacklog, &p).unwrap();
            assert_eq!((j.stage, j.state, j.spec.as_deref(), j.tasks.len()), (Stage::Development, JobState::Waiting, Some(REQUEST_SPEC), 1));
            let t = &j.tasks[0];
            assert_eq!((t.key.as_str(), t.title.as_str(), t.plan.as_str(), t.state), ("SF-1-1", "CSV export", REQUEST_SPEC, TaskState::Todo));
        }
    }

    #[test]
    fn analysis_that_ran_can_skip_planning() {
        let done = || {
            let mut j = card(true, false);
            j.stage = Stage::Analysis;
            j.state = JobState::Running;
            j.spec = Some("refined spec".into());
            j
        };
        let manual = |a, b| PipelineSettings { analysis_to_planning: a, planning_to_development: b, ..Default::default() };
        let mut j = done();
        apply(&mut j, Action::StageDone, &auto()).unwrap();
        assert_eq!((j.stage, j.state, j.tasks.len(), j.tasks[0].plan.as_str()), (Stage::Development, JobState::Waiting, 1, "refined spec"));
        // either of the two joined transitions asks for approval
        for p in [manual(Transition::Manual, Transition::Auto), manual(Transition::Auto, Transition::Manual), manual(Transition::Manual, Transition::Manual)] {
            let mut j = done();
            apply(&mut j, Action::StageDone, &p).unwrap();
            assert_eq!((j.stage, j.state, j.tasks.len()), (Stage::Analysis, JobState::Approval, 0));
            apply(&mut j, Action::Approve, &p).unwrap();
            assert_eq!((j.stage, j.state, j.tasks.len(), j.tasks[0].plan.as_str()), (Stage::Development, JobState::Waiting, 1, "refined spec"));
        }
        // with planning on, only its own transition counts
        let mut j = done();
        j.run_planning = true;
        apply(&mut j, Action::StageDone, &manual(Transition::Auto, Transition::Manual)).unwrap();
        assert_eq!((j.stage, j.state), (Stage::Planning, JobState::Waiting));
        // moving by hand is the same as approving
        let mut j = done();
        j.state = JobState::Blocked;
        apply(&mut j, Action::Move(Stage::Development), &Default::default()).unwrap();
        assert_eq!((j.stage, j.tasks.len()), (Stage::Development, 1));
    }

    #[test]
    fn start_needs_a_request_and_leaves_the_card_alone_without_one() {
        for (a, b) in [(true, true), (false, false)] {
            let mut j = card(a, b);
            j.requirement.text = "  ".into();
            assert!(matches!(apply(&mut j, Action::LeaveBacklog, &auto()), Err(RuleError::Invalid(_))));
            let first = j.first_stage();
            assert!(matches!(apply(&mut j, Action::Move(first), &auto()), Err(RuleError::Invalid(_))));
            assert_eq!((j.stage, j.spec.is_none(), j.tasks.len()), (Stage::Backlog, true, 0));
        }
        let mut j = running(Stage::Analysis);
        assert!(matches!(apply(&mut j, Action::LeaveBacklog, &auto()), Err(RuleError::Conflict(_))));
    }

    #[test]
    fn nothing_else_happens_in_the_backlog() {
        let p = auto_chain();
        let actions = [
            Action::Start,
            Action::Resume,
            Action::StageDone,
            Action::Approve,
            Action::Ask(vec![q("a")]),
            Action::Answer(vec![]),
            Action::SetPhase(Phase::Dev),
            Action::Block("x".into()),
            Action::Fail("x".into()),
            Action::Unblock,
            Action::Rework,
            Action::ReviewNotes { count: 1, plan: "x".into() },
            Action::GateReport(pass_input()),
            node_result("a", true),
            Action::Move(Stage::Planning),
            Action::Move(Stage::Development),
            Action::Move(Stage::Test),
            Action::Move(Stage::Chain),
            Action::Move(Stage::Backlog),
        ];
        for a in actions {
            let mut j = card(true, true);
            assert!(matches!(apply(&mut j, a.clone(), &p), Err(RuleError::Conflict(_))), "{a:?}");
            assert_eq!((j.stage, j.state), (Stage::Backlog, JobState::Waiting), "{a:?}");
        }
        let mut j = card(false, true);
        apply(&mut j, Action::Move(Stage::Planning), &p).unwrap();
        assert_eq!(j.stage, Stage::Planning, "a move to the first stage is a start");
    }

    #[test]
    fn done_by_hand_only_goes_back_to_the_backlog() {
        let p = auto();
        let mut j = card(true, true);
        j.requirement.text.clear();
        apply(&mut j, Action::Move(Stage::Done), &p).unwrap();
        assert_eq!((j.stage, j.state, j.by_hand, j.done_at.is_some()), (Stage::Done, JobState::Done, true, true));
        for to in [Stage::Analysis, Stage::Planning, Stage::Development, Stage::Test] {
            assert!(apply(&mut j, Action::Move(to), &p).is_err(), "{to:?}");
        }
        assert!(apply(&mut j, Action::ReviewNotes { count: 1, plan: "x".into() }, &p).is_err());
        assert!(j.tasks.is_empty());
        apply(&mut j, Action::Move(Stage::Backlog), &p).unwrap();
        assert_eq!((j.stage, j.state, j.by_hand, j.done_at), (Stage::Backlog, JobState::Waiting, false, None));
    }

    #[test]
    fn back_to_the_backlog_only_before_any_work() {
        let p = auto();
        let mut j = card(false, false);
        apply(&mut j, Action::LeaveBacklog, &p).unwrap();
        j.note = "Waiting for a free slot".into();
        apply(&mut j, Action::Move(Stage::Backlog), &p).unwrap();
        assert_eq!((j.stage, j.state, j.note.as_str(), j.spec.is_none(), j.tasks.len()), (Stage::Backlog, JobState::Waiting, "", true, 0));
        // edited and started again: the spec and the task are new, not doubled
        j.requirement = Requirement { text: "Other".into(), ..Default::default() };
        apply(&mut j, Action::LeaveBacklog, &p).unwrap();
        assert_eq!((j.spec.as_deref(), j.tasks.len(), j.tasks[0].plan.as_str()), (Some("Other"), 1, "Other"));

        fn session() -> AgentSession {
            AgentSession { id: "s".into(), stage: Stage::Analysis, session_id: None, status: crate::model::RunStatus::Done, model: None, effort: None, started_at: chrono::Utc::now(), finished_at: None, cost_usd: None, usage: None, error: None, context_tokens: None, task_key: None, round: None, node: None, turns: None, searches: None, wiki_pages: vec![] }
        }
        type Case = (&'static str, fn(&mut Job));
        let cases: [Case; 6] = [
            ("running", |j| j.state = JobState::Running),
            ("question", |j| j.state = JobState::Question),
            ("slot", |j| j.slot = Some("a".into())),
            ("branch", |j| j.branch = Some("sf/sf-1".into())),
            ("split", |j| j.split_from = Some("SF-9".into())),
            ("session", |j| j.sessions.push(session())),
        ];
        for (name, change) in cases {
            let mut j = card(true, true);
            apply(&mut j, Action::LeaveBacklog, &p).unwrap();
            change(&mut j);
            assert!(matches!(apply(&mut j, Action::Move(Stage::Backlog), &p), Err(RuleError::Conflict(_))), "{name}");
        }
    }

    fn choose(analysis: Option<bool>, planning: Option<bool>) -> Action {
        Action::Choose { analysis, planning, busy: false }
    }

    #[test]
    fn choices_change_until_the_stage_starts() {
        let p = PipelineSettings::default();
        let mut j = card(true, true);
        apply(&mut j, choose(Some(false), Some(false)), &p).unwrap();
        assert_eq!((j.stage, j.run_analysis, j.run_planning), (Stage::Backlog, false, false));

        // queued for analysis: turning it off moves the job on
        let mut j = card(true, true);
        apply(&mut j, Action::LeaveBacklog, &p).unwrap();
        let mut busy = j.clone();
        assert!(apply(&mut busy, Action::Choose { analysis: Some(false), planning: None, busy: true }, &p).is_err());
        apply(&mut j, choose(Some(false), None), &p).unwrap();
        assert_eq!((j.stage, j.spec.as_deref()), (Stage::Planning, Some(REQUEST_SPEC)));
        assert!(apply(&mut j, choose(Some(true), None), &p).is_err(), "analysis is over");
        apply(&mut j, choose(None, Some(false)), &p).unwrap();
        assert_eq!((j.stage, j.tasks.len()), (Stage::Development, 1));
        assert!(apply(&mut j, choose(None, Some(true)), &p).is_err(), "planning is over");
        // unchanged values are not an error
        apply(&mut j, choose(Some(false), Some(false)), &p).unwrap();

        // during analysis only planning can still change
        let mut j = card(true, true);
        j.stage = Stage::Analysis;
        j.state = JobState::Running;
        assert!(apply(&mut j, choose(Some(false), None), &p).is_err());
        apply(&mut j, choose(None, Some(false)), &p).unwrap();
        assert_eq!((j.stage, j.state, j.run_planning), (Stage::Analysis, JobState::Running, false));
        // and not while planning runs
        let mut j = running(Stage::Planning);
        assert!(apply(&mut j, choose(None, Some(false)), &p).is_err());
        // a plan that exists is not thrown away
        let mut j = job();
        j.tasks.push(task(TaskState::Todo));
        assert!(apply(&mut j, choose(None, Some(false)), &p).is_err());
    }

    #[test]
    fn a_skipped_plan_is_not_added_twice() {
        let p = PipelineSettings::default();
        let back_in_analysis = || {
            let mut j = card(false, false);
            apply(&mut j, Action::LeaveBacklog, &p).unwrap();
            j.tasks[0].state = TaskState::Done;
            apply(&mut j, Action::Move(Stage::Done), &p).unwrap();
            apply(&mut j, Action::Move(Stage::Analysis), &p).unwrap();
            assert_eq!((j.stage, j.run_analysis, j.tasks.len()), (Stage::Analysis, true, 1));
            j
        };
        let mut j = back_in_analysis();
        apply(&mut j, choose(Some(false), None), &p).unwrap();
        assert_eq!((j.stage, j.state, j.tasks.len(), j.tasks[0].state), (Stage::Development, JobState::Waiting, 1, TaskState::Done));
        // a changed requirement is new work
        let mut j = back_in_analysis();
        j.requirement.text = "Export orders as XML.".into();
        apply(&mut j, choose(Some(false), None), &p).unwrap();
        assert_eq!((j.stage, j.tasks.len(), j.tasks[1].state), (Stage::Development, 2, TaskState::Todo));
        assert!(j.tasks[1].plan.contains("XML") && j.tasks[1].key != j.tasks[0].key);
    }

    #[test]
    fn moving_into_a_skipped_stage_runs_it() {
        let p = PipelineSettings::default();
        let mut j = card(false, false);
        apply(&mut j, Action::LeaveBacklog, &p).unwrap();
        apply(&mut j, Action::Move(Stage::Planning), &p).unwrap();
        assert_eq!((j.stage, j.run_planning, j.tasks.len()), (Stage::Planning, true, 0), "the planner starts without the single task");
        apply(&mut j, Action::Move(Stage::Analysis), &p).unwrap();
        assert!(j.run_analysis);
    }
}

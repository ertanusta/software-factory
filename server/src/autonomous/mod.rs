//! Autonomous mode: while the project setting is on, Software Factory answers for the user in the stages after
//! Planning. It approves a permission request once (never "always") and picks the recommended options of a
//! question. What it leaves to the user is listed here and in `command`; approvals between stages, guardrail and
//! quarantine decisions, limits, Wait nodes and script approvals do not pass through here at all.

pub mod command;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use serde::Deserialize;
use serde_json::Value;

use crate::api::AppState;
use crate::error::ApiResult;
use crate::guardrails::model::{FeedbackNote, ScreenLabel};
use crate::integrations::pr::Trust;
use crate::jobs::model::{EventTone, Job, JobState, Stage};
use crate::jobs::rules::{self, Action};
use crate::model::Project;

/// Rounds of questions answered automatically per job and stage; then the user is asked, so that an agent
/// cannot loop on questions
pub const MAX_ANSWER_ROUNDS: u32 = 5;

/// Did every note come from a verified author, and was none judged suspicious, left unscreened by a failure or
/// released from quarantine by the user
pub fn all_trusted(notes: &[FeedbackNote]) -> bool {
    notes.iter().all(|n| n.trust == Trust::Trusted && matches!(n.label, ScreenLabel::Ok | ScreenLabel::Unscreened))
}

/// May SF answer for the user in this job right now
pub fn covers(project: &Project, job: &Job) -> bool {
    let round = match &job.taint {
        Some(t) => t.trusted_only && !t.reestablished,
        None => !crate::guardrails::job_tainted(job),
    } && !crate::guardrails::holds_unverified_text(job);
    project.pipeline.autonomous && matches!(job.stage, Stage::Development | Stage::Test | Stage::Chain) && !job.is_imported() && round
}

/// Files that steer builds, git or the agents themselves: an edit is shown to the user. `rel` is relative to
/// the slot. File systems differ in which other letters they take for the same (`ſ` and `s`), so a name that is
/// not plain ASCII counts as one of them.
pub fn is_steering_file(rel: &str) -> bool {
    if !rel.is_ascii() {
        return true;
    }
    let l = rel.to_ascii_lowercase();
    crate::guardrails::paths::is_control_file(&l) || l.split('/').any(|c| matches!(c, ".git" | ".claude" | ".mcp.json" | ".gitmodules" | ".gitattributes" | ".husky"))
}

/// A permission request as `permissions::prompt` sees it
pub struct Request<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    /// Resolved target of an edit tool
    pub edit: Option<&'a std::path::Path>,
    pub slot: Option<&'a str>,
}

/// An approval given without the user
pub enum Approval {
    /// The edit as it was asked for
    Edit,
    /// The command to run in place of the one asked for: the same, but in a known folder
    Command(String),
}

/// Is the request approved without the user. Reads the setting and the job anew: both may have changed since
/// the request came in.
pub async fn approves(s: &AppState, scope: &crate::agent_api::TokenScope, req: &Request<'_>) -> Option<Approval> {
    let (project, job) = (s.store.get(&scope.project_id).await?, s.jobs.get(&scope.project_id, &scope.job_id).await?);
    if !covers(&project, &job) || !crate::permissions::scope_current(scope, &job) {
        return None;
    }
    let dir = std::fs::canonicalize(project.slots.slot_path(&project, req.slot?)).ok()?;
    if let Some(path) = req.edit {
        return path.strip_prefix(&dir).is_ok_and(|rel| !is_steering_file(&rel.to_string_lossy())).then_some(Approval::Edit);
    }
    // Other tools (fetching pages, MCP servers) are not understood here
    if req.tool != "Bash" || req.input.get("dangerouslyDisableSandbox").is_some_and(|v| v != &Value::Bool(false)) {
        return None;
    }
    let cmd = req.input.get("command").and_then(Value::as_str)?;
    let repos = if cmd.contains("git") { repos(&project, req.slot.unwrap_or_default(), cmd).await } else { vec![] };
    let slot = command::Slot { dir, push_branch: job.branch.clone().filter(|_| !crate::guardrails::job_tainted(&job)), repos, active_env: std::env::var_os("VIRTUAL_ENV").is_some() };
    match command::check(cmd, &slot) {
        Ok(run) => Some(Approval::Command(run)),
        Err(why) => {
            tracing::info!(job = %job.key, "autonomous mode leaves a command to the user: {why}");
            None
        }
    }
}

async fn repos(project: &Project, slot: &str, cmd: &str) -> Vec<command::Repo> {
    let mut out = vec![];
    for t in crate::permissions::verified_repos(project, slot).await {
        let Ok(dir) = std::fs::canonicalize(&t.dir) else { continue };
        let branch = crate::permissions::read_small(&t.git_dir.join("HEAD"), crate::permissions::GIT_META_CAP).ok().and_then(|h| h.trim().strip_prefix("ref: refs/heads/").map(str::to_string));
        // The agent's own git reads the user's global configuration too, so it is not hidden here
        let list = crate::git::git_out(&t.dir, &["config", "--list", "-z"]).await.unwrap_or_default();
        let config: Vec<(String, String)> = list.split('\0').filter(|e| !e.is_empty()).map(|e| e.split_once('\n').unwrap_or((e, "true"))).map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let mut protected = vec!["main".to_string(), "master".to_string()];
        protected.extend(project.git.repos.iter().filter_map(|r| r.branch.clone()));
        let heads = crate::git::git_out(&t.dir, &["for-each-ref", "--format=%(symref:lstrip=3)", "refs/remotes/*/HEAD"]).await.unwrap_or_default();
        protected.extend(heads.lines().filter(|l| !l.is_empty()).map(str::to_string));
        // Only a command with `git stash` needs to know these
        let files = if cmd.contains("stash") { crate::git::git_out(&t.dir, &["ls-tree", "-r", "-z", "--name-only", "--full-tree", "HEAD"]).await.unwrap_or_default() } else { String::new() };
        let committed = files.split('\0').filter(|f| command::PROJECT_FILES.contains(&f.rsplit('/').next().unwrap_or_default())).map(|f| dir.join(f)).collect();
        out.push(command::Repo { dir, branch, protected, config, committed });
    }
    out
}

/// Text of the event and the chat note for an approval
pub fn approved_text(command: &str) -> String {
    let shown: String = command.chars().take(1000).collect();
    let cut = if shown.len() < command.len() { "…" } else { "" };
    tr!("Otomatik izin verildi (tam otonom mod): {shown}{cut}", "Allowed automatically (autonomous mode): {shown}{cut}")
}

/// Answers the open questions with the recommended options, if there is one for each. Returns the notes for the
/// chat (`note`), none if the user has to answer.
pub fn answer(project: &Project, job: &mut Job) -> Result<Vec<String>, rules::RuleError> {
    if job.state != JobState::Question || !covers(project, job) {
        return Ok(vec![]);
    }
    let open: Vec<_> = job.questions.iter().filter(|q| q.answer.is_none()).cloned().collect();
    let used = job.auto_answers.iter().filter(|s| **s == job.stage).count() as u32;
    if open.is_empty() || used >= MAX_ANSWER_ROUNDS {
        return Ok(vec![]);
    }
    let mut list = vec![];
    for q in &open {
        let take = if q.multi { usize::MAX } else { 1 };
        let picked: Vec<String> = q.options.iter().filter(|o| o.recommended && !o.label.trim().is_empty()).take(take).map(|o| o.label.clone()).collect();
        // Two recommendations for a single choice are no recommendation
        if picked.is_empty() || q.stage() != job.stage || (!q.multi && q.options.iter().filter(|o| o.recommended).count() > 1) {
            return Ok(vec![]);
        }
        list.push((q.id.clone(), picked));
    }
    let mut notes = vec![];
    for (q, (_, picked)) in open.iter().zip(&list) {
        let (question, answer) = (q.question.chars().take(300).collect::<String>(), picked.join(", "));
        let text = tr!("Otomatik cevaplandı (tam otonom mod): {question} → {answer}", "Answered automatically (autonomous mode): {question} → {answer}");
        job.push_event(text.clone(), EventTone::Info);
        notes.push(text);
    }
    let ids: Vec<String> = list.iter().map(|(id, _)| id.clone()).collect();
    rules::apply(job, Action::Answer(list), &project.pipeline)?;
    job.questions.iter_mut().filter(|q| ids.contains(&q.id)).for_each(|q| q.auto = true);
    job.auto_answers.push(job.stage);
    Ok(notes)
}

/// Shows in the chat what was done for the user
pub async fn note(s: &AppState, job_id: &str, texts: Vec<String>) {
    for text in texts {
        s.transcripts.append(job_id, crate::agent::transcript::TranscriptItem::User { text, at: chrono::Utc::now(), system: true }).await;
    }
}

#[derive(Deserialize)]
pub struct Switch {
    enabled: bool,
}

/// `PUT /api/projects/{id}/autonomous`: the only way to change the setting; saving the other process settings
/// keeps it as it is. Requests that already wait look at the setting themselves (`permissions::prompt`).
pub async fn switch(_human: crate::human::HumanOnly, State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<Switch>) -> ApiResult<Json<Project>> {
    let project = s.store.update(&id, |p| p.pipeline.autonomous = input.enabled).await?.ok_or_else(crate::jobs::routes::project_not_found)?;
    if input.enabled {
        for j in s.jobs.list(&id).await.into_iter().filter(|j| j.state == JobState::Question) {
            let done = s.jobs.try_update(&id, &j.id, |j| answer(&project, j)).await?;
            if let Some(Ok((_, notes))) = done
                && !notes.is_empty()
            {
                note(&s, &j.id, notes).await;
                let (orch, pid) = (s.orch.clone(), id.clone());
                tokio::spawn(async move { orch.deliver_answers(&pid, &j.id).await });
            }
        }
    }
    Ok(Json(project))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_api::tests::{agent, setup};
    use crate::guardrails::model::Taint;
    use crate::jobs::model::PipelineSettings;
    use crate::jobs::routes::tests::{call, test_app};
    use axum::http::StatusCode;
    use serde_json::json;

    fn taint(trusted_only: bool, reestablished: bool) -> Taint {
        Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![], snapshot: None, trusted_only, reestablished, session_started: false }
    }

    async fn project(s: &AppState, autonomous: bool) -> Project {
        s.store.update("p1", |p| p.pipeline = PipelineSettings { autonomous, ..Default::default() }).await.unwrap();
        s.store.get("p1").await.unwrap()
    }

    #[test]
    fn off_for_new_and_old_projects() {
        assert!(!PipelineSettings::default().autonomous);
        let old: PipelineSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.autonomous);
    }

    #[tokio::test]
    async fn covers_only_the_later_stages_of_own_jobs() {
        let (_app, s, _d) = test_app().await;
        let p = project(&s, true).await;
        let mut j = Job::new("p1", "SF-1".into());
        for (stage, yes) in [(Stage::Backlog, false), (Stage::Analysis, false), (Stage::Planning, false), (Stage::Development, true), (Stage::Test, true), (Stage::Chain, true), (Stage::Done, false)] {
            j.stage = stage;
            assert_eq!(covers(&p, &j), yes, "{stage:?}");
        }
        j.stage = Stage::Development;
        assert!(!covers(&project(&s, false).await, &j));
        // a round opened by outside feedback: only if every author was verified, and not after the record was rebuilt
        for (t, yes) in [(taint(true, false), true), (taint(false, false), false), (taint(true, true), false)] {
            j.taint = Some(t);
            assert_eq!(covers(&p, &j), yes, "{:?}", j.taint);
        }
        // an old record does not say who wrote the feedback
        let mut old = serde_json::to_value(taint(true, false)).unwrap();
        old.as_object_mut().unwrap().remove("trustedOnly");
        j.taint = Some(serde_json::from_value(old).unwrap());
        assert!(!covers(&p, &j));
        j.taint = None;
        j.imported = true;
        assert!(!covers(&p, &j), "text from an external item");
    }

    /// Text from an unverified author stays in the task plans when the round is over
    #[tokio::test]
    async fn unverified_text_keeps_the_job_with_the_user() {
        use crate::guardrails::end_tainted_round;
        let (_app, s, _d) = test_app().await;
        let p = project(&s, true).await;
        let job = |t: Option<Taint>| {
            let mut j = Job::new("p1", "SF-1".into());
            (j.stage, j.taint) = (Stage::Development, t);
            j
        };
        for (t, checked, yes) in [
            (taint(true, false), false, true),
            (taint(true, false), true, true),
            (taint(false, false), false, false),
            (taint(false, false), true, true),
            (taint(true, true), false, false),
            (taint(true, true), true, true),
        ] {
            let mut j = job(Some(t));
            end_tainted_round(&mut j, checked);
            assert_eq!(covers(&p, &j), yes, "{checked}");
            // it survives saving, and a later round that passes does not answer for this one
            let mut j: Job = serde_json::from_value(serde_json::to_value(&j).unwrap()).unwrap();
            j.taint = Some(taint(true, false));
            end_tainted_round(&mut j, true);
            assert_eq!(covers(&p, &j), yes);
        }
        // records from before this was noted
        let old = |j: &Job| -> Job {
            let mut v = serde_json::to_value(j).unwrap();
            v.as_object_mut().unwrap().remove("unverifiedText");
            serde_json::from_value(v).unwrap()
        };
        let mut j = job(None);
        assert!(covers(&p, &old(&j)));
        j.feedback_rounds = 1;
        assert!(!covers(&p, &old(&j)));
        let mut j = old(&job(Some(taint(false, false))));
        end_tainted_round(&mut j, true);
        j.feedback_rounds = 1;
        assert!(!covers(&p, &j), "an old record stays with the user");
    }

    #[test]
    fn steering_files_in_any_spelling() {
        for f in ["package.json", "web/PACKAGE.json", "pac\u{212A}age.json", ".hu\u{17F}ky/pre-push", ".Git/config", "src/\u{e7}.rs"] {
            assert!(is_steering_file(f), "{f}");
        }
        assert!(!is_steering_file("src/a.rs") && !is_steering_file("web/packages.json"));
        assert!(crate::guardrails::paths::is_control_file("pac\u{212A}age.json"));
    }

    #[test]
    fn verified_authors_only() {
        let note = |trust: &str, label: &str| -> FeedbackNote { serde_json::from_value(json!({ "id": "1", "author": "a", "trust": trust, "text": "t", "label": label })).unwrap() };
        assert!(all_trusted(&[note("trusted", "ok"), note("trusted", "unscreened")]));
        for (trust, label) in [("untrusted", "ok"), ("unknown", "ok"), ("trusted", "flagged"), ("trusted", "forwarded"), ("trusted", "screenfailed")] {
            assert!(!all_trusted(&[note("trusted", "ok"), note(trust, label)]), "{trust} {label}");
        }
    }

    fn q(text: &str, multi: bool, recommended: &[bool]) -> Value {
        let options: Vec<Value> = recommended.iter().enumerate().map(|(i, r)| json!({ "label": format!("o{i}"), "recommended": r })).collect();
        json!({ "topic": "t", "question": text, "multi": multi, "options": options })
    }

    #[tokio::test]
    async fn questions_with_recommendations_are_answered() {
        let (app, s, _d) = test_app().await;
        project(&s, true).await;
        let running = |j: &mut Job| {
            j.stage = Stage::Development;
            j.state = JobState::Running;
        };
        let (id, t) = setup(&s, running).await;
        let ask = async |questions: Value| agent(&app, &t, "POST", "/api/agent/ask", Some(json!({ "questions": questions }))).await;
        let (st, v) = ask(json!([q("Which one?", false, &[false, true]), q("Which ones?", true, &[true, false, true])])).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let j = s.jobs.get("p1", &id).await.unwrap();
        assert_eq!(j.state, JobState::Running);
        assert_eq!(j.questions.iter().map(|q| (q.answer.clone().unwrap(), q.auto)).collect::<Vec<_>>(), [(vec!["o1".to_string()], true), (vec!["o0".into(), "o2".into()], true)]);
        // both are on the record
        assert_eq!(j.events.iter().filter(|e| e.text.contains("(tam otonom mod)") || e.text.contains("(autonomous mode)")).count(), 2);
        let chat = serde_json::to_string(&s.transcripts.read(&id, 50).await).unwrap();
        assert!(chat.contains("Which one? → o1") && chat.contains("Which ones? → o0, o2"), "{chat}");
        assert!(crate::agent::prompts::answers_message(&j).contains("without asking the user"));
        // one question without a clear recommendation: the whole round waits for the user
        for bad in [q("No recommendation", false, &[false, false]), q("Free text", false, &[]), q("Two for one", false, &[true, true])] {
            s.jobs.update("p1", &id, |j| (j.questions, j.state) = (vec![], JobState::Running)).await.unwrap();
            ask(json!([q("Fine", false, &[true, false]), bad])).await;
            let j = s.jobs.get("p1", &id).await.unwrap();
            assert!(j.state == JobState::Question && j.questions.iter().all(|q| q.answer.is_none() && !q.auto), "{:?}", j.questions);
        }
    }

    #[tokio::test]
    async fn answering_ends_after_some_rounds_and_outside_the_stages() {
        let (app, s, _d) = test_app().await;
        project(&s, true).await;
        let (id, t) = setup(&s, |j| (j.stage, j.state) = (Stage::Development, JobState::Running)).await;
        for n in 0..=MAX_ANSWER_ROUNDS {
            agent(&app, &t, "POST", "/api/agent/ask", Some(json!({ "questions": [q("?", false, &[true])] }))).await;
            let state = s.jobs.get("p1", &id).await.unwrap().state;
            assert_eq!(state, if n < MAX_ANSWER_ROUNDS { JobState::Running } else { JobState::Question }, "round {n}");
        }
        // another stage has its own count; a tainted or earlier stage waits
        for (stage, t, yes) in [(Stage::Test, None, true), (Stage::Planning, None, false), (Stage::Test, Some(taint(false, false)), false), (Stage::Test, Some(taint(true, false)), true)] {
            let (id, token) = setup(&s, |j| {
                (j.stage, j.state, j.taint) = (stage, JobState::Running, t);
                j.auto_answers = vec![Stage::Development; 5];
            })
            .await;
            let (st, v) = agent(&app, &token, "POST", "/api/agent/ask", Some(json!({ "questions": [q("?", false, &[true])] }))).await;
            assert_eq!(st, StatusCode::OK, "{v}");
            assert_eq!(s.jobs.get("p1", &id).await.unwrap().state == JobState::Running, yes, "{stage:?}");
        }
    }

    #[tokio::test]
    async fn only_the_user_switches_it() {
        let (app, s, _d) = test_app().await;
        project(&s, false).await;
        let (id, t) = setup(&s, |j| (j.stage, j.state) = (Stage::Development, JobState::Running)).await;
        let uri = "/api/projects/p1/autonomous";
        let (st, _) = agent(&app, &t, "PUT", uri, Some(json!({ "enabled": true }))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        // the general settings neither turn it on nor off
        let on = |p: Project| p.pipeline.autonomous;
        let mut body = serde_json::to_value(&s.store.get("p1").await.unwrap().pipeline).unwrap();
        body["autonomous"] = json!(true);
        let (st, v) = call(&app, "PATCH", "/api/projects/p1", Some(json!({ "pipeline": body }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert!(!on(s.store.get("p1").await.unwrap()));
        // turned on while a question waits: answered now
        agent(&app, &t, "POST", "/api/agent/ask", Some(json!({ "questions": [q("?", false, &[true])] }))).await;
        assert_eq!(s.jobs.get("p1", &id).await.unwrap().state, JobState::Question);
        let (st, v) = call(&app, "PUT", uri, Some(json!({ "enabled": true }))).await;
        assert!(st == StatusCode::OK && v["pipeline"]["autonomous"] == true, "{v}");
        assert_eq!(s.jobs.get("p1", &id).await.unwrap().state, JobState::Running);
        body["autonomous"] = json!(false);
        call(&app, "PATCH", "/api/projects/p1", Some(json!({ "pipeline": body }))).await;
        assert!(on(s.store.get("p1").await.unwrap()));
        // turned off: the next question waits
        call(&app, "PUT", uri, Some(json!({ "enabled": false }))).await;
        agent(&app, &t, "POST", "/api/agent/ask", Some(json!({ "questions": [q("?", false, &[true])] }))).await;
        assert_eq!(s.jobs.get("p1", &id).await.unwrap().state, JobState::Question);
    }

    /// Untested items are a decision between stages
    #[tokio::test]
    async fn untested_items_still_wait_for_the_user() {
        let (app, s, _d) = test_app().await;
        s.store.update("p1", |p| p.pipeline = PipelineSettings { autonomous: true, test_stage_enabled: true, test_to_done: crate::jobs::model::Transition::Auto, ..Default::default() }).await.unwrap();
        let (id, t) = setup(&s, |j| (j.stage, j.state) = (Stage::Test, JobState::Running)).await;
        let (st, v) = agent(&app, &t, "POST", "/api/agent/test-report", Some(json!({ "passed": true, "report": "r", "failures": [], "untested": [{ "what": "a", "why": "b" }] }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let j = s.jobs.get("p1", &id).await.unwrap();
        assert_eq!((j.stage, j.state), (Stage::Test, JobState::Approval));
    }
}

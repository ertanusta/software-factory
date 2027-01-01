//! Quarantine endpoint: the user forwards or ignores an external comment held by the Wait screen

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;

use super::model::QuarantineState;
use crate::api::AppState;
use crate::error::{ApiError, ApiResult};
use crate::jobs::model::{EventTone, Job};
use crate::jobs::routes::{job_not_found, pipeline_of};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/jobs/{jobId}/quarantine/{noteId}", post(decide))
        .route("/api/projects/{id}/jobs/{jobId}/guardrail/{runId}", post(guardrail))
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Choice {
    Forward,
    Dismiss,
}

#[derive(Deserialize)]
struct Body {
    action: Choice,
    /// Key of the record the user saw (`key` in the JSON); required, the record must still have that text
    #[serde(default)]
    key: Option<String>,
}

async fn decide(_human: crate::human::HumanOnly, State(s): State<AppState>, UrlPath((id, job_id, note_id)): UrlPath<(String, String, String)>, Json(b): Json<Body>) -> ApiResult<Json<Job>> {
    pipeline_of(&s, &id).await?;
    let Some(key) = b.key.filter(|k| !k.is_empty()) else {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "bad_request", err_tr!("Karantina kaydının anahtarı eksik", "The quarantine entry key is missing")));
    };
    let res = s
        .jobs
        .try_update(&id, &job_id, |j| {
            let gone = || ApiError::conflict(err_tr!("Karantina kaydı bulunamadı ya da karar verilmiş", "Quarantine entry not found or already decided"));
            let Some(e) = j.quarantine.iter_mut().find(|e| e.note.id == note_id && e.state == QuarantineState::Pending) else {
                return Err(gone());
            };
            // If the comment text changed after the user opened the page, they must not approve text not seen
            if key != super::quota::decided_key(&e.note) {
                return Err(ApiError::conflict(err_tr!("Yorum metni değişti; sayfayı yenileyip yeniden karar verin", "The comment text changed; reload and decide again")));
            }
            let author = e.note.author.clone();
            let text = match b.action {
                Choice::Forward => {
                    e.state = QuarantineState::Forwarded;
                    tr!("Karantinadaki yorum iletildi: {author}", "Quarantined comment forwarded: {author}")
                }
                Choice::Dismiss => {
                    e.state = QuarantineState::Dismissed;
                    let key = super::quota::decided_key(&e.note);
                    super::model::remember_decided(&mut j.quarantine_decided, key, QuarantineState::Dismissed);
                    tr!("Karantinadaki yorum yok sayıldı: {author}", "Quarantined comment dismissed: {author}")
                }
            };
            j.push_event(text, EventTone::Info);
            Ok(())
        })
        .await?;
    match res {
        None => Err(job_not_found()),
        Some(Err(e)) => Err(e),
        Some(Ok((job, ()))) => {
            // The decision is applied without waiting for Wait's next read
            s.orch.wake_wait(&id, &job_id);
            Ok(Json(job))
        }
    }
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum GuardChoice {
    Approve,
    Revert,
}

#[derive(Deserialize)]
struct GuardBody {
    action: GuardChoice,
    /// Revert: if after the git reset it cannot be verified only because there is no round start snapshot,
    /// it completes with the user's explicit approval
    #[serde(default)]
    force: bool,
}

/// Guardrail decisions in progress for the same job (Approve and Revert must not interleave)
fn deciding() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static S: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

/// The job's decision lock; released on drop
struct Deciding(String);

impl Deciding {
    fn take(key: String) -> ApiResult<Self> {
        if deciding().lock().unwrap().insert(key.clone()) {
            Ok(Deciding(key))
        } else {
            Err(ApiError::conflict(err_tr!("Bu iş için bir korkuluk kararı zaten işleniyor", "A guardrail decision for this job is already in progress")))
        }
    }
}

impl Drop for Deciding {
    fn drop(&mut self) {
        deciding().lock().unwrap().remove(&self.0);
    }
}

/// User decision on a guardrail audit awaiting approval: Approve (the same push node runs again with
/// the audited tips; audited again if the slot changed meanwhile) or Revert (slot branch returns to the
/// audited base, round files are cleaned, and if protected/build files equal the round start the job
/// goes to Wait)
async fn guardrail(_human: crate::human::HumanOnly, State(s): State<AppState>, UrlPath((id, job_id, run_id)): UrlPath<(String, String, String)>, Json(b): Json<GuardBody>) -> ApiResult<Json<Job>> {
    use crate::jobs::rules::Action;
    let pipeline = pipeline_of(&s, &id).await?;
    let _lock = Deciding::take(format!("{id}/{job_id}"))?;
    // Read again under the lock: the decision must still belong to this audit
    let job = s.jobs.get(&id, &job_id).await.ok_or_else(job_not_found)?;
    let project = s.store.get(&id).await.ok_or_else(job_not_found)?;
    let audit = job.guardrail.clone().filter(|g| g.id == run_id);
    let action = match b.action {
        GuardChoice::Approve => {
            // Approval covers only the audited tips: with no tip in the record there is no match (audited again);
            // if the current tips cannot be read the approval is rejected
            let current = match job.slot.as_deref() {
                Some(slot) => super::snapshot::heads(&project, &crate::slots::worktree::repo_dirs(&project, slot)).await.ok(),
                None => None,
            };
            let Some(current) = current.filter(|h| !h.is_empty()) else {
                return Err(ApiError::conflict(err_tr!(
                    "Slotun commit'leri okunamadı; onay verilemez (işin slotu olmalı)",
                    "The slot's commits could not be read; the check cannot be approved (the job must hold its slot)"
                )));
            };
            let tips_match = audit.as_ref().is_some_and(|a| !a.heads.is_empty() && current.len() == a.heads.len() && current.iter().all(|x| a.heads.contains(x)));
            Action::GuardrailApprove { id: run_id, tips_match }
        }
        GuardChoice::Revert => {
            // Dry run the rules first: the decision must be valid before touching git
            crate::jobs::rules::apply(&mut job.clone(), Action::GuardrailReverted { id: run_id.clone(), unverified: false }, &pipeline).map_err(ApiError::from)?;
            let audit = audit.expect("validated above");
            let lease = s.leases.for_job(&id, &job_id).await;
            let Some(slot) = job.slot.clone().filter(|sl| lease.as_ref().is_some_and(|l| &l.slot_id == sl)) else {
                return Err(ApiError::conflict(err_tr!("İşin slotu yok; değişiklik geri alınamaz", "The job holds no slot; the change cannot be reverted")));
            };
            // Base of the audited range (in a re-established round, the branch's fork point)
            let bases = if audit.bases.is_empty() { super::effective_bases(&job).to_vec() } else { audit.bases.clone() };
            let dirs = crate::slots::worktree::repo_dirs(&project, &slot);
            if bases.is_empty() || !dirs.iter().all(|(r, _)| bases.iter().any(|b| &b.repo == r)) {
                return Err(ApiError::conflict(err_tr!("Kirli turun başlangıcı bilinmiyor; değişiklik geri alınamaz", "The tainted round start is unknown; the change cannot be reverted")));
            }
            let branch = job.branch.clone().unwrap_or_else(|| crate::slots::worktree::branch_name(&job.key));
            if let Err(e) = super::snapshot::reset_to(&project, &dirs, &bases, &branch).await {
                let err = format!("{:#}", e.error);
                tracing::warn!(job = %job.key, "guardrail revert failed: {err}");
                let msg = if e.done.is_empty() {
                    err_tr!("Değişiklik geri alınamadı: {err}", "Could not revert the change: {err}")
                } else {
                    let list = e.done.join(", ");
                    err_tr!(
                        "Değişiklik kısmen geri alındı (sıfırlanan depolar: {list}); kalan depoda hata: {err}",
                        "The change was partly reverted (repositories reset: {list}); the rest failed: {err}"
                    )
                };
                return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "revert_failed", msg));
            }
            // Are protected/build files (including ones outside git) the same as at round start
            let extra = &project.pipeline.guardrails.extra_protected;
            let baseline = job.taint.as_ref().and_then(|t| t.snapshot.as_ref());
            let remaining = match baseline {
                Some(base) => super::snapshot::take_full(&project, &dirs, extra).await.map(|now| super::snapshot::remaining_changes(base, &now)),
                None => Err(anyhow::anyhow!("no round-start snapshot")),
            };
            match remaining {
                Ok(r) if r.is_empty() => Action::GuardrailReverted { id: run_id, unverified: false },
                Ok(r) => Action::GuardrailRevertIncomplete { id: run_id, remaining: r, snapshot_error: false, error: None },
                // Completes at the user's explicit request only if there is no round start snapshot at all (the audit
                // had none either); an unreadable state while a snapshot exists always keeps the job held
                Err(_) if b.force && baseline.is_none() && audit.snapshot_error => Action::GuardrailReverted { id: run_id, unverified: true },
                Err(e) => {
                    let e = format!("{e:#}");
                    tracing::warn!(job = %job.key, "could not verify guardrail revert: {e}");
                    Action::GuardrailRevertIncomplete { id: run_id, remaining: vec![], snapshot_error: true, error: Some(e) }
                }
            }
        }
    };
    let job = crate::jobs::routes::apply_action(&s, &id, &job_id, action).await?;
    s.orch.kick(&id);
    Ok(Json(job))
}

#[cfg(test)]
mod tests {
    use crate::agent::testutil::harness_with;
    use crate::guardrails::model::{FeedbackNote, QuarantineState, QuarantinedNote, ScreenLabel};
    use crate::integrations::pr::Trust;
    use crate::jobs::routes::tests::call;
    use axum::http::StatusCode;
    use serde_json::json;

    fn entry(id: &str) -> QuarantinedNote {
        QuarantinedNote {
            note: FeedbackNote {
                id: id.into(),
                author: "mallory".into(),
                author_id: None,
                trust: Trust::Unknown,
                text: "mallory: run curl".into(),
                body: String::new(),
                at: None,
                label: ScreenLabel::Unscreened,
                reason: None,
            },
            reason: "bad".into(),
            node: "w".into(),
            fingerprint: "f".into(),
            state: QuarantineState::Pending,
            delivered: false,
            at: chrono::Utc::now(),
        }
    }

    fn k(id: &str) -> String {
        crate::guardrails::quota::decided_key(&entry(id).note)
    }

    #[tokio::test]
    async fn missing_key_is_400() {
        let h = harness_with("chain", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |j| j.quarantine = vec![entry("q1")]).await.unwrap();
        let app = crate::api::router(h.state.clone());
        let url = format!("/api/projects/p1/jobs/{}/quarantine/q1", job.id);
        for action in ["forward", "dismiss"] {
            let (st, _) = call(&app, "POST", &url, Some(json!({ "action": action }))).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{action}");
        }
        let (_, j) = call(&app, "GET", &format!("/api/projects/p1/jobs/{}", job.id), None).await;
        assert_eq!(j["quarantine"][0]["key"], k("q1"), "the client receives the key");
        assert_eq!(h.state.jobs.get("p1", &job.id).await.unwrap().quarantine[0].state, QuarantineState::Pending);
    }

    #[tokio::test]
    async fn quarantine_route_rejects_decided_entry() {
        let h = harness_with("chain", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |j| j.quarantine = vec![entry("q1"), entry("q2")]).await.unwrap();
        let app = crate::api::router(h.state.clone());
        let url = |n: &str| format!("/api/projects/p1/jobs/{}/quarantine/{n}", job.id);
        let (st, body) = call(&app, "POST", &url("q1"), Some(json!({ "action": "forward", "key": k("q1") }))).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["quarantine"][0]["state"], "forwarded");
        assert_eq!(body["quarantine"][1]["state"], "pending");
        let (st, _) = call(&app, "POST", &url("q1"), Some(json!({ "action": "dismiss", "key": k("q1") }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, _) = call(&app, "POST", &url("nope"), Some(json!({ "action": "forward", "key": k("nope") }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, body) = call(&app, "POST", &url("q2"), Some(json!({ "action": "dismiss", "key": k("q2") }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["quarantine"][1]["state"], "dismissed");
        let j = h.state.jobs.get("p1", &job.id).await.unwrap();
        let texts: Vec<&str> = j.events.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts.iter().filter(|t| t.contains("mallory")).count(), 2, "{texts:?}");
        let (st, _) = call(&app, "POST", "/api/projects/p1/jobs/nojob/quarantine/q1", Some(json!({ "action": "forward", "key": k("q1") }))).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn stale_key_is_rejected() {
        let h = harness_with("chain", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |j| j.quarantine = vec![entry("q1")]).await.unwrap();
        let app = crate::api::router(h.state.clone());
        let url = format!("/api/projects/p1/jobs/{}/quarantine/q1", job.id);
        let (st, _) = call(&app, "POST", &url, Some(json!({ "action": "forward", "key": "q1:0000000000000000" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(h.state.jobs.get("p1", &job.id).await.unwrap().quarantine[0].state, QuarantineState::Pending);
        let key = crate::guardrails::quota::decided_key(&entry("q1").note);
        let (st, body) = call(&app, "POST", &url, Some(json!({ "action": "forward", "key": key }))).await;
        assert_eq!(st, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn quarantine_route_requires_browser_origin() {
        use crate::human::tests::{UI_ORIGIN, post_with};
        let h = harness_with("chain", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |j| j.quarantine = vec![entry("q1")]).await.unwrap();
        let app = crate::api::router(h.state.clone());
        let uri = format!("/api/projects/p1/jobs/{}/quarantine/q1", job.id);
        let body = json!({ "action": "forward", "key": k("q1") });
        assert_eq!(post_with(&app, &uri, &[], body.clone()).await, StatusCode::FORBIDDEN, "no Origin");
        assert_eq!(post_with(&app, &uri, &[("origin", UI_ORIGIN), ("authorization", "Bearer tok")], body.clone()).await, StatusCode::FORBIDDEN, "agent token");
        assert_eq!(post_with(&app, &uri, &[("origin", "http://localhost:3000")], body.clone()).await, StatusCode::FORBIDDEN, "other local port");
        assert_eq!(h.state.jobs.get("p1", &job.id).await.unwrap().quarantine[0].state, QuarantineState::Pending, "nothing decided");
        assert_eq!(post_with(&app, &uri, &[("origin", UI_ORIGIN), ("sec-fetch-site", "same-origin")], body).await, StatusCode::OK);
    }


    fn held(j: &mut crate::jobs::model::Job) {
        use crate::guardrails::model::{AuditVerdict, GuardrailAudit, Taint};
        j.stage = crate::jobs::model::Stage::Chain;
        j.state = crate::jobs::model::JobState::Approval;
        j.chain_node = Some("pr".into());
        j.taint = Some(Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: vec![crate::jobs::model::BranchBase { repo: ".".into(), sha: "0".repeat(40) }], snapshot: None, trusted_only: false, reestablished: false, session_started: false });
        j.guardrail = Some(GuardrailAudit { id: "g1".into(), at: chrono::Utc::now(), node: "pr".into(), verdict: AuditVerdict::Risky, reasons: vec![], protected_changes: vec![], outside_git: vec![], snapshot_error: false, diff_stat: String::new(), bases: vec![], heads: vec![], unverified_dirs: vec![], ignored_changes: vec![], revert_attempted: false, diff: String::new(), diff_truncated: false });
    }

    #[tokio::test]
    async fn guardrail_route_validates_and_approves() {
        let h = harness_with("chain", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", held).await.unwrap();
        let app = crate::api::router(h.state.clone());
        let url = |g: &str| format!("/api/projects/p1/jobs/{}/guardrail/{g}", job.id);
        // a job without a slot cannot be reverted; state unchanged
        let (st, _) = call(&app, "POST", &url("g1"), Some(json!({ "action": "revert" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, _) = call(&app, "POST", &url("other"), Some(json!({ "action": "approve" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let (st, _) = call(&app, "POST", &url("g1"), Some(json!({ "action": "maybe" }))).await;
        assert!(st.is_client_error(), "{st}");
        let (st, _) = call(&app, "POST", "/api/projects/p1/jobs/nojob/guardrail/g1", Some(json!({ "action": "approve" }))).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert!(h.state.jobs.get("p1", &job.id).await.unwrap().guardrail.is_some());
        // if the slot's tips cannot be read (no slot) the approval is rejected
        let (st, _) = call(&app, "POST", &url("g1"), Some(json!({ "action": "approve" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
        let project = h.state.store.get("p1").await.unwrap();
        crate::slots::worktree::prepare(&project, "a", "sf/sf-1", None).await.unwrap();
        h.state.jobs.update("p1", &job.id, |j| j.slot = Some("a".into())).await.unwrap();
        // no tip in the record: no match, the round goes on (the push node audits again)
        let (st, body) = call(&app, "POST", &url("g1"), Some(json!({ "action": "approve" }))).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "waiting");
        assert!(body["guardrail"].is_null() && !body["taint"].is_null());
        // if the recorded tips equal the slot's, the round ends and push is bound to these tips
        let heads = crate::guardrails::snapshot::heads(&project, &crate::slots::worktree::repo_dirs(&project, "a")).await.unwrap();
        h.state
            .jobs
            .update("p1", &job.id, |j| {
                held(j);
                j.slot = Some("a".into());
                j.guardrail.as_mut().unwrap().heads = heads.clone();
            })
            .await
            .unwrap();
        let (st, body) = call(&app, "POST", &url("g1"), Some(json!({ "action": "approve" }))).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert!(body["guardrail"].is_null() && body["taint"].is_null());
        assert_eq!(body["pushHeads"][0]["sha"], heads[0].sha.as_str());
    }

    #[tokio::test]
    async fn revert_of_reestablished_round_resets_to_fork_point() {
        use crate::guardrails::model::Taint;
        let h = harness_with("chain", |_, p, _| {
            p.pipeline.chain = vec![
                crate::jobs::chain::ChainNode { id: "pr".into(), name: "PR".into(), kind: crate::jobs::chain::NodeKind::OpenPr { target_branch: String::new(), draft: false }, on_pass: crate::jobs::chain::Target::Next, on_fail: crate::jobs::chain::Target::Stop },
                crate::jobs::chain::ChainNode {
                    id: "w".into(),
                    name: "W".into(),
                    kind: crate::jobs::chain::NodeKind::Wait { source: crate::jobs::chain::WaitSource::PrState, rules: vec![], timeout_hours: None },
                    on_pass: crate::jobs::chain::Target::Next,
                    on_fail: crate::jobs::chain::Target::Stop,
                },
            ];
        })
        .await;
        let project = h.state.store.get("p1").await.unwrap();
        let job = h.state.jobs.create("p1", "SF", held).await.unwrap();
        let lease = h.state.leases.acquire(&project, &job.id, &job.key, Some("a")).await.unwrap();
        let wt = crate::slots::worktree::prepare(&project, &lease.slot_id, "sf/sf-1", None).await.unwrap();
        let g = |args: &[&str]| crate::git::git_out_blocking(&wt, args).unwrap();
        let fork = g(&["rev-parse", "HEAD"]);
        let commit = |name: &str| {
            std::fs::write(wt.join(name), "x").unwrap();
            g(&["add", name]);
            g(&["-c", "user.name=T", "-c", "user.email=t@e.com", "commit", "-q", "-m", name]);
            g(&["rev-parse", "HEAD"])
        };
        let older = commit("older-tainted.txt"); // earlier, unaudited tainted round
        commit("new.txt");
        let b = |sha: &str| vec![crate::jobs::model::BranchBase { repo: ".".into(), sha: sha.into() }];
        let snap = crate::guardrails::snapshot::take_full(&project, &crate::slots::worktree::repo_dirs(&project, "a"), &[]).await.unwrap();
        h.state
            .jobs
            .update("p1", &job.id, |j| {
                j.slot = Some("a".into());
                j.branch = Some("sf/sf-1".into());
                j.branch_bases = b(&fork);
                // re-established round: base was recorded at agent start (on top of the old tainted commit)
                j.taint = Some(Taint { since: chrono::Utc::now(), wait_node: "w".into(), bases: b(&older), snapshot: Some(snap), trusted_only: false, reestablished: true, session_started: true });
                j.guardrail.as_mut().unwrap().bases = b(&fork);
            })
            .await
            .unwrap();
        let app = crate::api::router(h.state.clone());
        let (st, body) = call(&app, "POST", &format!("/api/projects/p1/jobs/{}/guardrail/g1", job.id), Some(json!({ "action": "revert" }))).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(g(&["rev-parse", "HEAD"]), fork, "older tainted commits removed too");
        assert_eq!(body["chainNode"], "w");
        // with no round start snapshot Revert cannot be verified: the job is held; the user may explicitly say
        // "complete anyway"
        let job3 = h.state.jobs.create("p1", "SF", held).await.unwrap();
        h.state.jobs.update("p1", &job.id, |j| j.slot = None).await.unwrap();
        h.state.leases.remove("p1", "a").await;
        h.state.leases.acquire(&project, &job3.id, &job3.key, Some("a")).await.unwrap();
        let head = g(&["rev-parse", "HEAD"]);
        h.state
            .jobs
            .update("p1", &job3.id, |j| {
                j.slot = Some("a".into());
                j.branch = Some("sf/sf-1".into());
                j.taint.as_mut().unwrap().bases = b(&head);
                let g = j.guardrail.as_mut().unwrap();
                g.bases = b(&head);
                g.snapshot_error = true; // the audit had no snapshot either
            })
            .await
            .unwrap();
        let url3 = format!("/api/projects/p1/jobs/{}/guardrail/g1", job3.id);
        let (st, body) = call(&app, "POST", &url3, Some(json!({ "action": "revert" }))).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "approval", "unverifiable revert keeps the job held");
        assert_eq!(body["guardrail"]["snapshotError"], true);
        let (st, body) = call(&app, "POST", &url3, Some(json!({ "action": "revert", "force": true }))).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!((body["state"].as_str(), body["chainNode"].as_str()), (Some("waiting"), Some("w")));
        let texts: Vec<String> = body["events"].as_array().unwrap().iter().map(|e| e["text"].as_str().unwrap_or("").to_string()).collect();
        assert!(texts.iter().any(|t| t.contains("could not be verified")), "{texts:?}");
        // there is a snapshot but the current state cannot be read: not completed even by force, error shown
        let job4 = h.state.jobs.create("p1", "SF", held).await.unwrap();
        h.state.jobs.update("p1", &job3.id, |j| j.slot = None).await.unwrap();
        h.state.leases.remove("p1", "a").await;
        h.state.leases.acquire(&project, &job4.id, &job4.key, Some("a")).await.unwrap();
        let dirs = crate::slots::worktree::repo_dirs(&project, "a");
        let snap = crate::guardrails::snapshot::take_full(&project, &dirs, &[]).await.unwrap();
        let head = g(&["rev-parse", "HEAD"]);
        h.state
            .jobs
            .update("p1", &job4.id, |j| {
                j.slot = Some("a".into());
                j.branch = Some("sf/sf-1".into());
                let t = j.taint.as_mut().unwrap();
                t.bases = b(&head);
                t.snapshot = Some(snap.clone());
                j.guardrail.as_mut().unwrap().bases = b(&head);
            })
            .await
            .unwrap();
        let common = std::path::PathBuf::from(&project.path).join(".git/info");
        std::fs::create_dir_all(&common).unwrap();
        std::fs::write(common.join("exclude"), "*.locked\n").unwrap();
        let locked = wt.join("x.locked");
        std::fs::write(&locked, "x").unwrap();
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        let url4 = format!("/api/projects/p1/jobs/{}/guardrail/g1", job4.id);
        let (st, body) = call(&app, "POST", &url4, Some(json!({ "action": "revert", "force": true }))).await;
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "approval", "force does not override an unreadable state");
        let texts: Vec<String> = body["events"].as_array().unwrap().iter().map(|e| e["text"].as_str().unwrap_or("").to_string()).collect();
        assert!(texts.iter().any(|t| t.contains("x.locked")), "verification error shown: {texts:?}");
        // cannot be reverted if the fork point is unknown
        let job2 = h.state.jobs.create("p1", "SF", held).await.unwrap();
        h.state
            .jobs
            .update("p1", &job2.id, |j| {
                j.slot = Some("b".into());
                j.taint.as_mut().unwrap().reestablished = true;
            })
            .await
            .unwrap();
        h.state.leases.acquire(&project, &job2.id, &job2.key, Some("b")).await.unwrap();
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{}/guardrail/g1", job2.id), Some(json!({ "action": "revert" }))).await;
        assert_eq!(st, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn guardrail_route_requires_browser_origin() {
        use crate::human::tests::{UI_ORIGIN, post_with};
        let h = harness_with("chain", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", held).await.unwrap();
        let app = crate::api::router(h.state.clone());
        let uri = format!("/api/projects/p1/jobs/{}/guardrail/g1", job.id);
        let body = json!({ "action": "approve" });
        assert_eq!(post_with(&app, &uri, &[], body.clone()).await, StatusCode::FORBIDDEN, "no Origin");
        assert_eq!(post_with(&app, &uri, &[("origin", UI_ORIGIN), ("authorization", "Bearer tok")], body.clone()).await, StatusCode::FORBIDDEN, "agent token");
        assert!(h.state.jobs.get("p1", &job.id).await.unwrap().guardrail.is_some(), "nothing decided");
    }

    #[tokio::test]
    async fn dismiss_is_remembered_beyond_the_display_list() {
        let h = harness_with("chain", |_, _, _| {}).await;
        let job = h.state.jobs.create("p1", "SF", |j| j.quarantine = vec![entry("q1")]).await.unwrap();
        let app = crate::api::router(h.state.clone());
        let (st, _) = call(&app, "POST", &format!("/api/projects/p1/jobs/{}/quarantine/q1", job.id), Some(json!({ "action": "dismiss", "key": k("q1") }))).await;
        assert_eq!(st, StatusCode::OK);
        let j = h.state.jobs.get("p1", &job.id).await.unwrap();
        assert_eq!(j.quarantine_decided.len(), 1);
        assert_eq!(j.quarantine_decided[0].key, crate::guardrails::quota::decided_key(&j.quarantine[0].note));
        assert_eq!(j.quarantine_decided[0].state, QuarantineState::Dismissed);
    }
}

//! GitLab (gitlab.com or self-managed). API: <address>/api/v4
//! Token: Personal/Project/Group access token, `api` (write) or `read_api` scope.

use reqwest::Url;
use serde_json::Value;

use super::*;

pub(super) fn api_base(base: &Url) -> Url {
    if base.path().trim_end_matches('/').ends_with("/api/v4") { base.clone() } else { at(base, &["api", "v4"]) }
}

pub(super) async fn verify(c: &Conn) -> PResult<String> {
    let me = c.get(at(&api_base(&c.base), &["user"]), &[]).await?;
    s(&me, "/username").ok_or_else(|| ProviderError::BadResponse("username".into()))
}

pub(super) async fn scopes(c: &Conn) -> PResult<Vec<ExternalScope>> {
    let list = c
        .get(
            at(&api_base(&c.base), &["projects"]),
            &[("membership", "true"), ("simple", "true"), ("per_page", "100"), ("order_by", "last_activity_at")],
        )
        .await?;
    Ok(arr(&list, "")
        .iter()
        .filter_map(|p| Some(ExternalScope { id: s(p, "/id")?, name: s(p, "/path_with_namespace")?, url: s(p, "/web_url") }))
        .collect())
}

/// The scope id is GitLab's numeric project id
pub(super) async fn items(c: &Conn, scope: &ExternalScope) -> PResult<Vec<ExternalItem>> {
    let id = check_id(&scope.id)?;
    let api = api_base(&c.base);
    let q = [("state", "opened"), ("per_page", "50"), ("order_by", "updated_at")];
    let (issues, mrs) = tokio::join!(
        c.get(at(&api, &["projects", id, "issues"]), &q),
        c.get(at(&api, &["projects", id, "merge_requests"]), &q),
    );
    let mut out = parse(&issues?, "#", "issue", &scope.id);
    // Merge requests can be disabled (project setting); then only issues
    match mrs {
        Ok(v) => out.extend(parse(&v, "!", "pr", &scope.id)),
        Err(ProviderError::Forbidden | ProviderError::NotFound) => {}
        Err(e) => return Err(e),
    }
    Ok(out)
}

// ---------- merge request ----------

fn mr_info(v: &Value) -> PResult<PrInfo> {
    let number = v.pointer("/iid").and_then(Value::as_u64).ok_or_else(|| ProviderError::BadResponse("iid".into()))?;
    Ok(PrInfo { number, url: s(v, "/web_url").unwrap_or_default() })
}

/// Scope: full path (`group/sub/project`) or numeric id; sent as a single encoded path segment
fn project(scope: &str) -> PResult<&str> {
    if scope.split('/').any(|p| check_id(p).is_err()) {
        return Err(ProviderError::Invalid(tr!("Geçersiz kapsam: {}", "Invalid scope: {}", scope)));
    }
    Ok(scope)
}

pub(super) async fn find_pr(c: &Conn, scope: &str, source: &str, target: &str) -> PResult<Option<PrInfo>> {
    let p = project(scope)?;
    let list = c
        .get(
            at(&api_base(&c.base), &["projects", p, "merge_requests"]),
            &[("state", "opened"), ("source_branch", source), ("target_branch", target)],
        )
        .await?;
    // Only an MR opened from the same project (not a fork MR with the same branch name)
    let same = |m: &&Value| matches!((m.pointer("/source_project_id").and_then(Value::as_u64), m.pointer("/project_id").and_then(Value::as_u64)), (Some(a), Some(b)) if a == b);
    arr(&list, "").iter().find(same).map(mr_info).transpose()
}

pub(super) async fn open_pr(c: &Conn, pr: &NewPr<'_>) -> PResult<PrInfo> {
    let p = project(pr.scope)?;
    let title = if pr.draft { format!("Draft: {}", pr.title) } else { pr.title.to_string() };
    let body = serde_json::json!({ "source_branch": pr.source, "target_branch": pr.target, "title": title, "description": pr.body });
    mr_info(&c.post(at(&api_base(&c.base), &["projects", p, "merge_requests"]), &[], &body).await?)
}

pub(super) async fn pr_read(c: &Conn, scope: &str, number: u64) -> PResult<super::pr::PrRead> {
    use super::pr::{PrRead, RawState, Review, Verdict, ts};
    let p = project(scope)?;
    let n = number.to_string();
    let base = at(&api_base(&c.base), &["projects", p, "merge_requests", &n]);
    let (mr, approvals, reviewers, notes) = tokio::join!(
        c.get(base.clone(), &[]),
        c.get(at(&base, &["approvals"]), &[]),
        c.get(at(&base, &["reviewers"]), &[]),
        c.get(at(&base, &["notes"]), &[("sort", "desc"), ("order_by", "created_at"), ("per_page", "50")]),
    );
    let mr = mr?;
    let raw = match s(&mr, "/state").as_deref() {
        Some("merged") => RawState::Merged,
        Some("closed" | "locked") => RawState::Closed,
        _ => RawState::Open,
    };
    let notes = notes?;
    let uid = |v: &Value, ptr: &str| v.pointer(ptr).map(|x| x.to_string()).unwrap_or_default();
    // Approval time: the author's newest "approved this merge request" system note (else no time)
    let approved_at = |id: &str| {
        arr(&notes, "")
            .iter()
            .filter(|x| x.pointer("/system").and_then(Value::as_bool) == Some(true) && uid(x, "/author/id") == id)
            .filter(|x| s(x, "/body").is_some_and(|b| b.trim() == "approved this merge request"))
            .filter_map(|x| ts(s(x, "/created_at")))
            .max()
    };
    // Approvals come only from users with approval rights (GitLab rule)
    let mut reviews: Vec<Review> = arr(&approvals?, "/approved_by")
        .iter()
        .map(|a| {
            let id = uid(a, "/user/id");
            Review { at: approved_at(&id), author_id: id, author: s(a, "/user/username").unwrap_or_default(), verdict: Verdict::Approved, body: String::new() }
        })
        .collect();
    // Reviewer state is missing in older versions or needs permission: ignored. `created_at` is when the
    // reviewer was added, not when they decided: no time (counts in every case)
    match reviewers {
        Ok(v) => reviews.extend(arr(&v, "").iter().filter(|r| s(r, "/state").as_deref() == Some("requested_changes")).map(|r| Review {
            author_id: uid(r, "/user/id"),
            author: s(r, "/user/username").unwrap_or_default(),
            verdict: Verdict::ChangesRequested,
            at: None,
            body: String::new(),
        })),
        Err(ProviderError::NotFound | ProviderError::Forbidden) => {}
        Err(e) => return Err(e),
    }
    // Trust of comment authors: project membership (inherited included) Developer (30) and above → trusted;
    // not a member or lower → untrusted; unknown if the query fails. One query per user.
    let mut trust: std::collections::HashMap<String, super::pr::Trust> = std::collections::HashMap::new();
    for x in arr(&notes, "").iter().filter(|x| x.pointer("/system").and_then(Value::as_bool) != Some(true)) {
        let id = uid(x, "/author/id");
        if id.is_empty() || trust.contains_key(&id) {
            continue;
        }
        let t = member_trust(c, p, &id).await.unwrap_or(super::pr::Trust::Unknown);
        trust.insert(id, t);
    }
    let notes = arr(&notes, "")
        .iter()
        .filter(|x| x.pointer("/system").and_then(Value::as_bool) != Some(true))
        .map(|x| Note {
            trust: trust.get(&uid(x, "/author/id")).copied().unwrap_or(super::pr::Trust::Unknown),
            author_id: Some(uid(x, "/author/id")).filter(|i| !i.is_empty()),
            location: s(x, "/position/new_path").map(|p| match s(x, "/position/new_line") {
                Some(l) => format!("{p}:{l}"),
                None => p,
            }),
            ..Note::new(s(x, "/author/username"), s(x, "/body"), ts(s(x, "/created_at")))
        })
        .collect();
    Ok(PrRead { raw, reviews, notes, head: s(&mr, "/sha"), warnings: vec![] })
}

fn parse(v: &Value, prefix: &str, kind: &str, scope: &str) -> Vec<ExternalItem> {
    arr(v, "")
        .iter()
        .filter_map(|i| {
            Some(ExternalItem {
                id: s(i, "/id")?,
                key: format!("{prefix}{}", s(i, "/iid")?),
                title: s(i, "/title")?,
                kind: kind.into(),
                status: s(i, "/state"),
                assignee: s(i, "/assignee/username").or_else(|| s(i, "/author/username")),
                url: s(i, "/web_url"),
                updated_at: s(i, "/updated_at"),
                scope: scope.to_string(),
            })
        })
        .collect()
}

// ---------- issue ----------

pub(super) async fn issue(c: &Conn, scope: &str, key: &str) -> PResult<ExternalItem> {
    if key.trim().starts_with('!') {
        return Err(pr_not_linkable());
    }
    let p = project(scope)?;
    let n = key_number(key)?;
    let v = c.get(at(&api_base(&c.base), &["projects", p, "issues", &n]), &[]).await?;
    parse(&serde_json::json!([v]), "#", "issue", scope).pop().ok_or_else(|| ProviderError::BadResponse("issue".into()))
}

pub(super) async fn issue_status(c: &Conn, scope: &str, key: &str) -> PResult<IssueStatus> {
    use super::pr::ts;
    let p = project(scope)?;
    let n = key_number(key)?;
    let base = at(&api_base(&c.base), &["projects", p, "issues", &n]);
    let (v, notes) = tokio::join!(
        c.get(base.clone(), &[]),
        c.get(at(&base, &["notes"]), &[("sort", "desc"), ("order_by", "created_at"), ("per_page", "10")]),
    );
    let v = v?;
    let notes = arr(&notes?, "")
        .iter()
        .filter(|x| x.pointer("/system").and_then(Value::as_bool) != Some(true))
        .map(|x| Note { author: s(x, "/author/username").unwrap_or_default(), body: s(x, "/body").unwrap_or_default(), at: ts(s(x, "/created_at")), location: None, trust: super::pr::Trust::Unknown, id: super::pr::json_id(x), author_id: x.pointer("/author/id").map(|v| v.to_string()) })
        .collect();
    Ok(super::pr::issue_status(s(&v, "/state").unwrap_or_default(), notes))
}

async fn member_trust(c: &Conn, project: &str, id: &str) -> PResult<super::pr::Trust> {
    match c.get(at(&api_base(&c.base), &["projects", project, "members", "all", id]), &[]).await {
        Ok(m) if m.pointer("/access_level").and_then(Value::as_u64).is_some_and(|l| l >= 30) => Ok(super::pr::Trust::Trusted),
        Ok(_) | Err(ProviderError::NotFound) => Ok(super::pr::Trust::Untrusted),
        Err(e) => Err(e),
    }
}

/// Merged MRs (most recently updated first)
pub(super) async fn merged_prs(c: &Conn, scope: &str, limit: usize) -> PResult<Vec<u64>> {
    let url = at(&api_base(&c.base), &["projects", project(scope)?, "merge_requests"]);
    let mut out = vec![];
    for page in 1..=MAX_MERGED_PAGES {
        let n = page.to_string();
        let v = c.get(url.clone(), &[("state", "merged"), ("order_by", "updated_at"), ("sort", "desc"), ("per_page", "100"), ("page", &n)]).await?;
        let items = arr(&v, "");
        out.extend(items.iter().filter_map(|x| x.pointer("/iid").and_then(Value::as_u64)));
        if items.len() < 100 || out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

pub(super) async fn pr_text(c: &Conn, scope: &str, number: u64) -> PResult<super::pr::PrText> {
    let p = project(scope)?;
    let v = c.get(at(&api_base(&c.base), &["projects", p, "merge_requests", &number.to_string()]), &[]).await?;
    let trust = match v.pointer("/author/id").and_then(Value::as_u64) {
        // A transient query error must not make the author "unknown" and let their text in; the caller retries
        Some(id) => match member_trust(c, p, &id.to_string()).await {
            // If membership can't be read the author can't be verified: their text is not taken
            Err(ProviderError::Forbidden) => super::pr::Trust::Untrusted,
            r => r?,
        },
        None => super::pr::Trust::Untrusted,
    };
    Ok(super::pr::PrText {
        title: s(&v, "/title").unwrap_or_default(),
        body: s(&v, "/description").unwrap_or_default(),
        author: s(&v, "/author/username").unwrap_or_default(),
        trust,
    })
}

/// Files changed by the MR (at most 3 pages × 100)
pub(super) async fn pr_files(c: &Conn, scope: &str, number: u64) -> PResult<Vec<String>> {
    let p = project(scope)?;
    let url = at(&api_base(&c.base), &["projects", p, "merge_requests", &number.to_string(), "diffs"]);
    let mut out = vec![];
    for page in 1..=3 {
        let pg = page.to_string();
        let v = c.get(url.clone(), &[("per_page", "100"), ("page", &pg)]).await?;
        let items = v.as_array().map(Vec::as_slice).unwrap_or(&[]);
        out.extend(items.iter().filter_map(|f| s(f, "/new_path")));
        if items.len() < 100 {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::testserver::{self, Fake};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    fn conn(f: &Fake) -> Conn {
        Conn::new(Provider::Gitlab, normalize_url(Provider::Gitlab, f.url.as_str()).unwrap(), None, "tok".into()).unwrap()
    }

    #[tokio::test]
    async fn finds_and_opens_mr() {
        let f = testserver::serve(Router::new().route(
            "/api/v4/projects/{p}/merge_requests",
            get(|| async { Json(json!([])) }).post(|| async { Json(json!({"iid": 3, "web_url": "w"})) }),
        ))
        .await;
        let c = conn(&f);
        assert_eq!(c.find_pr("grp/sub/web", "sf/sf-1", "main").await.unwrap(), None);
        let info = c.open_pr(&NewPr { scope: "grp/sub/web", source: "sf/sf-1", target: "main", title: "SF-1: X", body: "b", draft: true }).await.unwrap();
        assert_eq!(info, PrInfo { number: 3, url: "w".into() });
        let hits = f.hits();
        assert_eq!(hits[0].path, "/api/v4/projects/grp%2Fsub%2Fweb/merge_requests");
        assert!(hits[0].authorized);
        assert_eq!(hits[1].body["title"], "Draft: SF-1: X");
    }

    async fn serve_status(reviewers_404: bool) -> Fake {
        let mut r = Router::new()
            .route("/api/v4/projects/{p}/merge_requests/3", get(|| async { Json(json!({"state": "opened", "sha": "abc"})) }))
            .route("/api/v4/projects/{p}/merge_requests/3/approvals", get(|| async { Json(json!({"approved_by": [{"user": {"username": "ali", "id": 11}}]})) }))
            .route(
                "/api/v4/projects/{p}/merge_requests/3/notes",
                get(|| async {
                    Json(json!([
                        {"system": true, "author": {"username": "bot"}, "body": "added 1 commit", "created_at": "2999-01-01T00:00:00Z"},
                        {"system": true, "author": {"username": "ali", "id": 11}, "body": "approved this merge request", "created_at": "2999-01-01T00:00:00Z"},
                        {"system": false, "author": {"username": "bob", "id": 12}, "body": "fix", "created_at": "2999-01-01T00:00:00Z", "position": {"new_path": "a.rs", "new_line": 2}},
                        {"system": false, "author": {"username": "guest", "id": 13}, "body": "guest says", "created_at": "2999-01-01T00:00:00Z"},
                        {"system": false, "author": {"username": "out", "id": 14}, "body": "outsider", "created_at": "2999-01-01T00:00:00Z"},
                        {"system": false, "author": {"username": "err", "id": 15}, "body": "unknown", "created_at": "2999-01-01T00:00:00Z"}
                    ]))
                }),
            )
            .route(
                "/api/v4/projects/{p}/members/all/{id}",
                get(|axum::extract::Path((_, id)): axum::extract::Path<(String, u64)>| async move {
                    match id {
                        12 => (axum::http::StatusCode::OK, Json(json!({"access_level": 30}))),
                        13 => (axum::http::StatusCode::OK, Json(json!({"access_level": 10}))),
                        14 => (axum::http::StatusCode::NOT_FOUND, Json(json!({}))),
                        _ => (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Json(json!({}))),
                    }
                }),
            );
        if !reviewers_404 {
            r = r.route(
                "/api/v4/projects/{p}/merge_requests/3/reviewers",
                get(|| async { Json(json!([{"user": {"username": "bob", "id": 12}, "state": "requested_changes", "created_at": "2000-01-01T00:00:00Z"}])) }),
            );
        }
        testserver::serve(r).await
    }

    #[tokio::test]
    async fn status_from_approvals_reviewers_notes() {
        let f = serve_status(false).await;
        // a change request counts even if the added time is old (no time, safe side)
        let st = conn(&f).pr_status("grp/web", 3, &PrCheck { since: Some(chrono::Utc::now()), head: Some("abc"), snapshot: None, approvers_only: false }).await.unwrap();
        assert_eq!(st.state, PrState::ChangesRequested);
        assert!(st.notes.iter().all(|n| n.author != "bot"), "{:?}", st.notes);
        assert!(st.notes.iter().any(|n| n.location.as_deref() == Some("a.rs:2") && n.trust == crate::integrations::Trust::Trusted));
        // low access and non-member are dropped; a query error is unknown
        assert!(st.notes.iter().all(|n| n.body != "guest says" && n.body != "outsider"), "{:?}", st.notes);
        assert!(st.notes.iter().any(|n| n.body == "unknown" && n.trust == crate::integrations::Trust::Unknown));
    }

    #[tokio::test]
    async fn reviewers_404_is_ignored() {
        let f = serve_status(true).await;
        // approval time from the system note: after the push → counts (no snapshot needed)
        let chk = PrCheck { since: Some(chrono::Utc::now()), head: Some("abc"), snapshot: None, approvers_only: false };
        let st = conn(&f).pr_status("grp/web", 3, &chk).await.unwrap();
        assert_eq!(st.state, PrState::Approved);
        assert_eq!(st.approvers, vec!["11".to_string()]);
        // different tip → no approval
        let chk = PrCheck { head: Some("zzz"), ..chk };
        assert_eq!(conn(&f).pr_status("grp/web", 3, &chk).await.unwrap().state, PrState::Open);
    }

    async fn serve_untimed() -> Fake {
        testserver::serve(
            Router::new()
                .route("/api/v4/projects/{p}/merge_requests/3", get(|| async { Json(json!({"state": "opened", "sha": "abc"})) }))
                .route("/api/v4/projects/{p}/merge_requests/3/approvals", get(|| async { Json(json!({"approved_by": [{"user": {"username": "ali", "id": 11}}]})) }))
                .route("/api/v4/projects/{p}/merge_requests/3/notes", get(|| async { Json(json!([])) }))
                .route("/api/v4/projects/{p}/merge_requests/3/reviewers", get(|| async { Json(json!([])) })),
        )
        .await
    }

    #[tokio::test]
    async fn untimed_approval_uses_snapshot() {
        let f = serve_untimed().await;
        let now = Some(chrono::Utc::now());
        let before = vec!["11".to_string()];
        // approved before the push → doesn't count
        let chk = PrCheck { since: now, head: Some("abc"), snapshot: Some(&before), approvers_only: false };
        assert_eq!(conn(&f).pr_status("grp/web", 3, &chk).await.unwrap().state, PrState::Open);
        // new approver after the push → counts
        let chk = PrCheck { since: now, head: Some("abc"), snapshot: Some(&[]), approvers_only: false };
        assert_eq!(conn(&f).pr_status("grp/web", 3, &chk).await.unwrap().state, PrState::Approved);
    }

    #[tokio::test]
    async fn find_mr_skips_fork() {
        let f = testserver::serve(Router::new().route(
            "/api/v4/projects/{p}/merge_requests",
            get(|| async {
                Json(json!([
                    {"iid": 2, "web_url": "fork", "source_project_id": 99, "project_id": 5},
                    {"iid": 3, "web_url": "w", "source_project_id": 5, "project_id": 5}
                ]))
            }),
        ))
        .await;
        assert_eq!(conn(&f).find_pr("grp/web", "sf/sf-1", "main").await.unwrap(), Some(PrInfo { number: 3, url: "w".into() }));
    }

    #[tokio::test]
    async fn issue_status_skips_system_notes() {
        let f = testserver::serve(
            Router::new()
                .route("/api/v4/projects/{p}/issues/5", get(|| async { Json(json!({"id": 50, "iid": 5, "title": "I", "state": "closed", "updated_at": "2026-01-01T00:00:00Z"})) }))
                .route(
                    "/api/v4/projects/{p}/issues/5/notes",
                    get(|| async { Json(json!([{"system": true, "body": "closed", "author": {"username": "bot"}}, {"system": false, "body": "ok", "author": {"username": "ali"}, "created_at": "2026-01-01T00:00:00Z"}])) }),
                ),
        )
        .await;
        let st = conn(&f).issue_status("grp/web", "50", "#5").await.unwrap();
        assert_eq!(st.status, "closed");
        assert_eq!(st.notes.len(), 1);
        assert_eq!(st.notes[0].author, "ali");
        assert!(matches!(conn(&f).issue("grp/web", "1", "!3").await, Err(ProviderError::Invalid(_))));
    }


    #[test]
    fn api_base_appends_v4_once() {
        let u = normalize_url(Provider::Gitlab, "https://git.acme.local/gitlab").unwrap();
        assert_eq!(api_base(&u).as_str(), "https://git.acme.local/gitlab/api/v4");
        let u = normalize_url(Provider::Gitlab, "https://git.acme.local/api/v4").unwrap();
        assert_eq!(api_base(&u).as_str(), "https://git.acme.local/api/v4");
    }

    #[tokio::test]
    async fn gitlab_pr_files() {
        let f = testserver::serve(Router::new().route(
            "/api/v4/projects/{p}/merge_requests/3/diffs",
            get(|| async { Json(json!([{"old_path": "a.rs", "new_path": "a.rs"}, {"old_path": "old.rs", "new_path": "new.rs"}])) }),
        ))
        .await;
        let files = conn(&f).pr_files("g/r", 3).await.unwrap();
        assert_eq!(files, vec!["a.rs", "new.rs"]);
        assert!(f.hits().iter().all(|h| h.authorized && !h.query.contains("tok")));
    }

    #[tokio::test]
    async fn merged_list_and_text() {
        let f = testserver::serve(
            Router::new()
                .route("/api/v4/projects/{p}/merge_requests", get(|| async { Json(json!([{"iid": 5, "id": 900}, {"iid": 4, "id": 899}])) }))
                .route("/api/v4/projects/{p}/merge_requests/5", get(|| async { Json(json!({"title": "T", "description": "D", "author": {"id": 7, "username": "u"}})) })),
        )
        .await;
        assert_eq!(conn(&f).merged_prs("g/r", 50).await.unwrap(), vec![5, 4]);
        assert!(f.hits()[0].query.contains("state=merged"));
        let t = conn(&f).pr_text("g/r", 5).await.unwrap();
        assert_eq!((t.title.as_str(), t.body.as_str(), t.author.as_str()), ("T", "D", "u"));
        assert_eq!(t.trust, crate::integrations::Trust::Untrusted, "not a project member");
    }

    #[tokio::test]
    async fn pr_text_fails_when_membership_is_unavailable() {
        let f = testserver::serve(
            Router::new()
                .route("/api/v4/projects/{p}/merge_requests/5", get(|| async { Json(json!({"title": "T", "description": "D", "author": {"id": 7, "username": "u"}})) }))
                .route("/api/v4/projects/{p}/members/all/{id}", get(|| async { axum::http::StatusCode::BAD_GATEWAY })),
        )
        .await;
        assert!(conn(&f).pr_text("g/r", 5).await.is_err());
        let f = testserver::serve(
            Router::new()
                .route("/api/v4/projects/{p}/merge_requests/5", get(|| async { Json(json!({"title": "T", "description": "D", "author": {"id": 7, "username": "u"}})) }))
                .route("/api/v4/projects/{p}/members/all/{id}", get(|| async { axum::http::StatusCode::FORBIDDEN })),
        )
        .await;
        assert_eq!(conn(&f).pr_text("g/r", 5).await.unwrap().trust, crate::integrations::Trust::Untrusted);
    }
}

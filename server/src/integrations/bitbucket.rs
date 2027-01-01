//! Bitbucket Cloud (api.bitbucket.org/2.0) and Bitbucket Server / Data Center (<address>/rest/api/1.0).
//! Cloud: Atlassian email + API token (Basic) or a repo/workspace access token (Bearer).
//! Server/DC: HTTP access token (Bearer).

use reqwest::Url;
use serde_json::Value;

use super::*;

fn is_cloud(base: &Url) -> bool {
    matches!(host_of(base).as_str(), "bitbucket.org" | "www.bitbucket.org" | "api.bitbucket.org")
}

fn cloud_api() -> Url {
    Url::parse("https://api.bitbucket.org/2.0").expect("constant URL")
}

/// Server root: the user may have typed /rest/api/1.0 too
fn server_root(base: &Url) -> Url {
    let mut u = base.clone();
    let p = u.path().trim_end_matches('/').trim_end_matches("/rest/api/1.0").to_string();
    u.set_path(if p.is_empty() { "/" } else { &p });
    u
}

fn server_api(base: &Url) -> Url {
    at(&server_root(base), &["rest", "api", "1.0"])
}

pub(super) async fn verify(c: &Conn) -> PResult<String> {
    if is_cloud(&c.base) {
        let me = c.get(at(&cloud_api(), &["user"]), &[]).await?;
        return s(&me, "/username")
            .or_else(|| s(&me, "/nickname"))
            .or_else(|| s(&me, "/display_name"))
            .ok_or_else(|| ProviderError::BadResponse("username".into()));
    }
    // whoami returns empty for anonymous requests; empty means the token is invalid
    let name = c.get_text(at(&server_root(&c.base), &["plugins", "servlet", "applinks", "whoami"])).await?;
    let name = name.trim();
    if name.is_empty() || name.starts_with('<') {
        return Err(ProviderError::Unauthorized);
    }
    Ok(name.to_string())
}

pub(super) async fn scopes(c: &Conn) -> PResult<Vec<ExternalScope>> {
    if is_cloud(&c.base) {
        let v = c
            .get(at(&cloud_api(), &["repositories"]), &[("role", "member"), ("pagelen", "100"), ("sort", "-updated_on")])
            .await?;
        return Ok(arr(&v, "/values")
            .iter()
            .filter_map(|r| Some(ExternalScope { id: s(r, "/full_name")?, name: s(r, "/full_name")?, url: s(r, "/links/html/href") }))
            .collect());
    }
    let v = c.get(at(&server_api(&c.base), &["repos"]), &[("limit", "200")]).await?;
    Ok(arr(&v, "/values")
        .iter()
        .filter_map(|r| {
            let id = format!("{}/{}", s(r, "/project/key")?, s(r, "/slug")?);
            Some(ExternalScope { name: id.clone(), id, url: s(r, "/links/self/0/href") })
        })
        .collect())
}

/// Issue tracking for Bitbucket is mostly in Jira; open pull requests come from here.
pub(super) async fn items(c: &Conn, scope: &ExternalScope) -> PResult<Vec<ExternalItem>> {
    let (a, b) = split_pair(&scope.id)?;
    if is_cloud(&c.base) {
        let v = c
            .get(at(&cloud_api(), &["repositories", a, b, "pullrequests"]), &[("state", "OPEN"), ("pagelen", "50")])
            .await?;
        return Ok(parse_cloud(&v, &scope.id));
    }
    let v = c
        .get(at(&server_api(&c.base), &["projects", a, "repos", b, "pull-requests"]), &[("state", "OPEN"), ("limit", "50")])
        .await?;
    Ok(parse_server(&v, &scope.id))
}

fn parse_cloud(v: &Value, scope: &str) -> Vec<ExternalItem> {
    arr(v, "/values")
        .iter()
        .filter_map(|p| {
            Some(ExternalItem {
                id: s(p, "/id")?,
                key: format!("#{}", s(p, "/id")?),
                title: s(p, "/title")?,
                kind: "pr".into(),
                status: s(p, "/state"),
                assignee: s(p, "/author/display_name"),
                url: s(p, "/links/html/href"),
                updated_at: s(p, "/updated_on"),
                scope: scope.to_string(),
            })
        })
        .collect()
}

fn parse_server(v: &Value, scope: &str) -> Vec<ExternalItem> {
    arr(v, "/values")
        .iter()
        .filter_map(|p| {
            Some(ExternalItem {
                id: s(p, "/id")?,
                key: format!("#{}", s(p, "/id")?),
                title: s(p, "/title")?,
                kind: "pr".into(),
                status: s(p, "/state"),
                assignee: s(p, "/author/user/displayName"),
                url: s(p, "/links/self/0/href"),
                updated_at: ms_to_rfc3339(p, "/updatedDate"),
                scope: scope.to_string(),
            })
        })
        .collect()
}

// ---------- pull request ----------

fn cloud(c: &Conn) -> Url {
    c.root(cloud_api())
}

fn quoted(branch: &str) -> PResult<String> {
    if branch.contains('"') || branch.contains('\\') {
        return Err(ProviderError::Invalid(tr!("Geçersiz dal adı: {}", "Invalid branch name: {}", branch)));
    }
    Ok(format!("\"{branch}\""))
}

fn num(v: &Value, ptr: &str) -> PResult<u64> {
    v.pointer(ptr).and_then(Value::as_u64).ok_or_else(|| ProviderError::BadResponse(ptr.trim_start_matches('/').into()))
}

pub(super) async fn find_pr(c: &Conn, scope: &str, source: &str, target: &str) -> PResult<Option<PrInfo>> {
    let (a, b) = split_pair(scope)?;
    if is_cloud(&c.base) {
        let full = format!("{a}/{b}");
        let q = format!(
            "source.branch.name={} AND destination.branch.name={} AND source.repository.full_name={} AND state=\"OPEN\"",
            quoted(source)?,
            quoted(target)?,
            quoted(&full)?
        );
        let v = c.get(at(&cloud(c), &["repositories", a, b, "pullrequests"]), &[("q", &q)]).await?;
        // The source repo is verified again without trusting the query filter (not a fork PR)
        return arr(&v, "/values")
            .iter()
            .find(|p| s(p, "/source/repository/full_name").is_some_and(|f| f.eq_ignore_ascii_case(&full)))
            .map(|p| Ok(PrInfo { number: num(p, "/id")?, url: s(p, "/links/html/href").unwrap_or_default() }))
            .transpose();
    }
    let at_ref = format!("refs/heads/{source}");
    let v = c
        .get(
            at(&server_api(&c.base), &["projects", a, "repos", b, "pull-requests"]),
            &[("state", "OPEN"), ("direction", "OUTGOING"), ("at", &at_ref), ("limit", "50")],
        )
        .await?;
    let want = format!("refs/heads/{target}");
    let same_repo = |p: &Value| {
        s(p, "/fromRef/repository/slug").is_some_and(|x| x.eq_ignore_ascii_case(b)) && s(p, "/fromRef/repository/project/key").is_some_and(|x| x.eq_ignore_ascii_case(a))
    };
    arr(&v, "/values")
        .iter()
        .find(|p| s(p, "/toRef/id").as_deref() == Some(want.as_str()) && same_repo(p))
        .map(|p| Ok(PrInfo { number: num(p, "/id")?, url: s(p, "/links/self/0/href").unwrap_or_default() }))
        .transpose()
}

pub(super) async fn open_pr(c: &Conn, p: &NewPr<'_>) -> PResult<PrInfo> {
    let (a, b) = split_pair(p.scope)?;
    if is_cloud(&c.base) {
        let body = serde_json::json!({
            "title": p.title, "description": p.body, "draft": p.draft,
            "source": { "branch": { "name": p.source } }, "destination": { "branch": { "name": p.target } },
        });
        let v = c.post(at(&cloud(c), &["repositories", a, b, "pullrequests"]), &[], &body).await?;
        return Ok(PrInfo { number: num(&v, "/id")?, url: s(&v, "/links/html/href").unwrap_or_default() });
    }
    let mut body = serde_json::json!({
        "title": p.title, "description": p.body,
        "fromRef": { "id": format!("refs/heads/{}", p.source) }, "toRef": { "id": format!("refs/heads/{}", p.target) },
    });
    if p.draft {
        body["draft"] = true.into();
    }
    let v = c.post(at(&server_api(&c.base), &["projects", a, "repos", b, "pull-requests"]), &[], &body).await?;
    Ok(PrInfo { number: num(&v, "/id")?, url: s(&v, "/links/self/0/href").unwrap_or_default() })
}

/// Max pages (of 100) of Bitbucket Server activity to read; exceeding it is an error (fail-closed)
const MAX_ACTIVITY_PAGES: usize = 10;

async fn server_activities(c: &Conn, base: &Url) -> PResult<Vec<Value>> {
    let mut out = vec![];
    let mut start = 0u64;
    for _ in 0..MAX_ACTIVITY_PAGES {
        let st = start.to_string();
        let v = c.get(at(base, &["activities"]), &[("limit", "100"), ("start", &st)]).await?;
        out.extend(arr(&v, "/values").iter().cloned());
        if v.pointer("/isLastPage").and_then(Value::as_bool) != Some(false) {
            return Ok(out);
        }
        start = v.pointer("/nextPageStart").and_then(Value::as_u64).ok_or_else(|| ProviderError::BadResponse("nextPageStart".into()))?;
    }
    Err(ProviderError::BadResponse(tr!("çok fazla etkinlik (>{} sayfa)", "too many activities (>{} pages)", MAX_ACTIVITY_PAGES)))
}

pub(super) async fn pr_read(c: &Conn, scope: &str, number: u64, chk: &PrCheck<'_>) -> PResult<super::pr::PrRead> {
    use super::pr::{PrRead, RawState, Review, Verdict, ts};
    let (a, b) = split_pair(scope)?;
    let n = number.to_string();
    if is_cloud(&c.base) {
        let base = at(&cloud(c), &["repositories", a, b, "pullrequests", &n]);
        let (pr, comments) = tokio::join!(c.get(base.clone(), &[]), c.get(at(&base, &["comments"]), &[("sort", "-created_on"), ("pagelen", "50")]));
        let pr = pr?;
        let raw = match s(&pr, "/state").as_deref() {
            Some("MERGED") => RawState::Merged,
            Some("DECLINED" | "SUPERSEDED") => RawState::Closed,
            _ => RawState::Open,
        };
        // Approver's repo permission: write/admin → counts; anything else doesn't. If the permission endpoint
        // can't be used because of token scope (401/403), there is no fallback to the REVIEWER role either (who
        // assigned the role can't be verified) and a warning is returned. A rejection always counts.
        let mut can_approve: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
        let mut perms_unreadable = false;
        for x in arr(&pr, "/participants").iter().filter(|x| s(x, "/state").as_deref() == Some("approved")) {
            let Some(id) = s(x, "/user/account_id").or_else(|| s(x, "/user/uuid")) else { continue };
            if can_approve.contains_key(&id) {
                continue;
            }
            let ok = match c.get(at(&cloud(c), &["repositories", a, b, "permissions-config", "users", &id]), &[]).await {
                Ok(v) => matches!(s(&v, "/permission").as_deref(), Some("write" | "admin")),
                Err(ProviderError::Unauthorized | ProviderError::Forbidden) => {
                    perms_unreadable = true;
                    false
                }
                Err(_) => false,
            };
            can_approve.insert(id, ok);
        }
        let reviews = arr(&pr, "/participants")
            .iter()
            .map(|x| Review {
                author_id: s(x, "/user/account_id").or_else(|| s(x, "/user/uuid")).unwrap_or_default(),
                author: s(x, "/user/display_name").unwrap_or_default(),
                verdict: match s(x, "/state").as_deref() {
                    Some("approved") if s(x, "/user/account_id").or_else(|| s(x, "/user/uuid")).and_then(|i| can_approve.get(&i).copied()).unwrap_or(false) => Verdict::Approved,
                    Some("approved") => Verdict::Other,
                    Some("changes_requested") => Verdict::ChangesRequested,
                    _ => Verdict::Other,
                },
                at: ts(s(x, "/participated_on")),
                body: String::new(),
            })
            .collect();
        let notes = arr(&comments?, "/values")
            .iter()
            .filter(|x| x.pointer("/deleted").and_then(Value::as_bool) != Some(true))
            .map(|x| Note {
                author_id: s(x, "/user/account_id").or_else(|| s(x, "/user/uuid")),
                location: s(x, "/inline/path").map(|p| match s(x, "/inline/to") {
                    Some(l) => format!("{p}:{l}"),
                    None => p,
                }),
                ..Note::new(s(x, "/user/display_name"), s(x, "/content/raw"), ts(s(x, "/created_on")))
            })
            .collect();
        let mut st = PrRead { raw, reviews, notes, head: s(&pr, "/source/commit/hash"), warnings: vec![] };
        if perms_unreadable {
            st.warnings.push(tr!(
                "Bitbucket token'ı izin okuyamıyor; onaylar doğrulanamadığı için sayılmıyor. Token'a depo yönetici/izin okuma kapsamı verin ya da 'merged' kuralını kullanın.",
                "The Bitbucket token cannot read permissions; approvals are not counted because they cannot be verified. Give the token repository admin/permission-read scope or use the 'merged' rule."
            ));
        }
        return Ok(st);
    }
    let base = at(&server_api(&c.base), &["projects", a, "repos", b, "pull-requests", &n]);
    let (pr, acts) = tokio::join!(c.get(base.clone(), &[]), server_activities(c, &base));
    let (pr, acts) = (pr?, acts?);
    let raw = match s(&pr, "/state").as_deref() {
        Some("MERGED") => RawState::Merged,
        Some("DECLINED") => RawState::Closed,
        _ => RawState::Open,
    };
    let ms = |v: &Value| v.pointer("/createdDate").and_then(Value::as_i64).and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis);
    // Time of the latest review activity per author
    let uid = |v: &Value, ptr: &str| v.pointer(ptr).map(|x| x.to_string()).unwrap_or_default();
    let mut last: Vec<(String, chrono::DateTime<chrono::Utc>)> = vec![];
    for a in &acts {
        if matches!(s(a, "/action").as_deref(), Some("APPROVED" | "REVIEWED" | "UNAPPROVED"))
            && let (u, Some(t)) = (uid(a, "/user/id"), ms(a))
            && !u.is_empty()
        {
            match last.iter_mut().find(|(n, _)| *n == u) {
                Some(e) if e.1 < t => e.1 = t,
                Some(_) => {}
                None => last.push((u, t)),
            }
        }
    }
    let reviews = arr(&pr, "/reviewers")
        .iter()
        .map(|x| {
            let author_id = uid(x, "/user/id");
            let at = last.iter().find(|(n, _)| *n == author_id).map(|(_, t)| *t);
            let verdict = match s(x, "/status").as_deref() {
                // An approval whose time can't be determined counts as stale (it may predate the push)
                Some("APPROVED") if at.is_none() && chk.since.is_some() => Verdict::Other,
                Some("APPROVED") => Verdict::Approved,
                Some("NEEDS_WORK") => Verdict::ChangesRequested,
                _ => Verdict::Other,
            };
            Review { at, verdict, author_id, author: s(x, "/user/name").unwrap_or_default(), body: String::new() }
        })
        .collect();
    let notes = acts
        .iter()
        .filter(|a| s(a, "/action").as_deref() == Some("COMMENTED"))
        .map(|a| Note {
            author_id: s(a, "/comment/author/id").or_else(|| s(a, "/user/id")).or_else(|| s(a, "/comment/author/name")),
            location: s(a, "/commentAnchor/path").map(|p| match s(a, "/commentAnchor/line") {
                Some(l) => format!("{p}:{l}"),
                None => p,
            }),
            ..Note::new(s(a, "/comment/author/displayName"), s(a, "/comment/text"), ms(a))
        })
        .collect();
    Ok(PrRead { raw, reviews, notes, head: s(&pr, "/fromRef/latestCommit"), warnings: vec![] })
}

/// Merged PRs (newest first)
pub(super) async fn merged_prs(c: &Conn, scope: &str, limit: usize) -> PResult<Vec<u64>> {
    let (a, b) = split_pair(scope)?;
    let mut out = vec![];
    let mut start = 0u64;
    for page in 1..=MAX_MERGED_PAGES {
        let (v, last) = if is_cloud(&c.base) {
            let p = page.to_string();
            let v = c.get(at(&cloud(c), &["repositories", a, b, "pullrequests"]), &[("state", "MERGED"), ("sort", "-updated_on"), ("pagelen", "50"), ("page", &p)]).await?;
            let last = s(&v, "/next").is_none();
            (v, last)
        } else {
            let st = start.to_string();
            let v = c.get(at(&server_api(&c.base), &["projects", a, "repos", b, "pull-requests"]), &[("state", "MERGED"), ("order", "NEWEST"), ("limit", "100"), ("start", &st)]).await?;
            let next = v.pointer("/nextPageStart").and_then(Value::as_u64);
            start = next.unwrap_or_default();
            let last = v.pointer("/isLastPage").and_then(Value::as_bool) != Some(false) || next.is_none();
            (v, last)
        };
        out.extend(arr(&v, "/values").iter().filter_map(|x| x.pointer("/id").and_then(Value::as_u64)));
        if last || out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

pub(super) async fn pr_text(c: &Conn, scope: &str, number: u64) -> PResult<super::pr::PrText> {
    let (a, b) = split_pair(scope)?;
    let n = number.to_string();
    let (v, author) = if is_cloud(&c.base) {
        (c.get(at(&cloud(c), &["repositories", a, b, "pullrequests", &n]), &[]).await?, "/author/display_name")
    } else {
        (c.get(at(&server_api(&c.base), &["projects", a, "repos", b, "pull-requests", &n]), &[]).await?, "/author/user/displayName")
    };
    Ok(super::pr::PrText {
        title: s(&v, "/title").unwrap_or_default(),
        body: s(&v, "/description").unwrap_or_default(),
        author: s(&v, author).unwrap_or_default(),
        trust: super::pr::Trust::Unknown,
    })
}

/// Files changed by the PR. Cloud: `diffstat` (the next page number is read from `next`, the address
/// isn't followed; 3 pages at most). Server: `changes`.
pub(super) async fn pr_files(c: &Conn, scope: &str, number: u64) -> PResult<Vec<String>> {
    let (a, b) = split_pair(scope)?;
    let n = number.to_string();
    let mut out = vec![];
    if is_cloud(&c.base) {
        let url = at(&cloud(c), &["repositories", a, b, "pullrequests", &n, "diffstat"]);
        let mut page = "1".to_string();
        for _ in 0..3 {
            let v = c.get(url.clone(), &[("pagelen", "100"), ("page", &page)]).await?;
            out.extend(arr(&v, "/values").iter().filter_map(|d| s(d, "/new/path").or_else(|| s(d, "/old/path"))));
            let next = s(&v, "/next").and_then(|u| Url::parse(&u).ok()).and_then(|u| u.query_pairs().find(|(k, _)| k == "page").map(|(_, v)| v.into_owned()));
            match next.filter(|p| p.chars().all(|c| c.is_ascii_digit()) && *p != page) {
                Some(p) => page = p,
                None => break,
            }
        }
    } else {
        let v = c.get(at(&server_api(&c.base), &["projects", a, "repos", b, "pull-requests", &n, "changes"]), &[("limit", "500")]).await?;
        out.extend(arr(&v, "/values").iter().filter_map(|d| s(d, "/path/toString")));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::testserver;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    #[tokio::test]
    async fn cloud_find_open_status() {
        let now = chrono::Utc::now();
        let after = (now + chrono::Duration::minutes(1)).to_rfc3339();
        let pr = move |state: &'static str| {
            let after = after.clone();
            move || {
                let after = after.clone();
                async move { Json(json!({"state": state, "participants": [{"user": {"display_name": "Ayşe", "account_id": "acc-1"}, "state": "changes_requested", "participated_on": after}]})) }
            }
        };
        let f = testserver::serve(
            Router::new()
                .route("/repositories/w/r/pullrequests", get(|| async {
                    Json(json!({"values": [
                        {"id": 3, "links": {"html": {"href": "fork"}}, "source": {"repository": {"full_name": "mallory/r"}}},
                        {"id": 4, "links": {"html": {"href": "h"}}, "source": {"repository": {"full_name": "w/r"}}}
                    ]}))
                }).post(|| async { Json(json!({"id": 5, "links": {"html": {"href": "h5"}}})) }))
                .route("/repositories/w/r/pullrequests/4", get(pr("OPEN")))
                .route("/repositories/w/r/pullrequests/6", get(pr("DECLINED")))
                .route("/repositories/w/r/pullrequests/4/comments", get(|| async { Json(json!({"values": [{"deleted": true, "content": {"raw": "gone"}, "user": {"display_name": "x"}}, {"content": {"raw": "fix"}, "user": {"display_name": "Ayşe"}, "created_on": "2999-01-01T00:00:00Z", "inline": {"path": "a.rs", "to": 4}}]})) }))
                .route("/repositories/w/r/pullrequests/6/comments", get(|| async { Json(json!({"values": []})) })),
        )
        .await;
        let c = Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, "").unwrap(), Some("me@x".into()), "tok".into()).unwrap().with_api(f.url.clone());
        assert_eq!(c.find_pr("w/r", "sf/sf-1", "main").await.unwrap(), Some(PrInfo { number: 4, url: "h".into() }));
        let q = f.hits()[0].query.clone();
        let decoded = reqwest::Url::parse(&format!("http://x/?{q}")).unwrap().query_pairs().find(|(k, _)| k == "q").map(|(_, v)| v.into_owned()).unwrap();
        assert!(decoded.contains("source.branch.name=\"sf/sf-1\""), "{decoded}");
        assert!(decoded.contains("source.repository.full_name=\"w/r\""), "{decoded}");
        c.open_pr(&NewPr { scope: "w/r", source: "sf/sf-1", target: "main", title: "t", body: "b", draft: true }).await.unwrap();
        assert_eq!(f.hits().last().unwrap().body["draft"], true);
        let chk = PrCheck { since: Some(now), head: None, snapshot: None, approvers_only: false };
        let st = c.pr_status("w/r", 4, &chk).await.unwrap();
        assert_eq!(st.state, PrState::ChangesRequested);
        assert!(st.notes.iter().all(|n| n.body != "gone"));
        assert!(st.notes.iter().any(|n| n.location.as_deref() == Some("a.rs:4")));
        assert_eq!(c.pr_status("w/r", 6, &chk).await.unwrap().state, PrState::Closed);
    }

    #[tokio::test]
    async fn cloud_approval_requires_write_permission() {
        let at = (chrono::Utc::now() + chrono::Duration::minutes(1)).to_rfc3339();
        let part = move |id: &str, role: &str| json!({"user": {"display_name": id, "account_id": id}, "role": role, "state": "approved", "participated_on": at.clone()});
        let serve = |parts: Vec<serde_json::Value>, perm: Option<(axum::http::StatusCode, &'static str)>| async move {
            let parts = std::sync::Arc::new(parts);
            let mut r = Router::new()
                .route("/repositories/w/r/pullrequests/4", get(move || {
                    let p = parts.clone();
                    async move { Json(json!({"state": "OPEN", "source": {"commit": {"hash": "abc"}}, "participants": *p})) }
                }))
                .route("/repositories/w/r/pullrequests/4/comments", get(|| async { Json(json!({"values": []})) }));
            if let Some((code, p)) = perm {
                r = r.route(
                    "/repositories/w/r/permissions-config/users/{id}",
                    get(move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                        let p = if id == "writer" { "write" } else { p };
                        (code, Json(json!({"permission": p})))
                    }),
                );
            }
            testserver::serve(r).await
        };
        let chk = PrCheck { since: Some(chrono::Utc::now()), head: Some("abc"), snapshot: None, approvers_only: false };
        let conn = |f: &testserver::Fake| Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, "").unwrap(), Some("me@x".into()), "tok".into()).unwrap().with_api(f.url.clone());
        // permission endpoint present: approval from read permission doesn't count, from write permission does
        let f = serve(vec![part("reader", "REVIEWER")], Some((axum::http::StatusCode::OK, "read"))).await;
        assert_eq!(conn(&f).pr_status("w/r", 4, &chk).await.unwrap().state, PrState::Open);
        let f = serve(vec![part("writer", "PARTICIPANT")], Some((axum::http::StatusCode::OK, "read"))).await;
        assert_eq!(conn(&f).pr_status("w/r", 4, &chk).await.unwrap().state, PrState::Approved);
        assert!(conn(&f).pr_status("w/r", 4, &chk).await.unwrap().warnings.is_empty());
        // per-user 404: approval doesn't count (no REVIEWER fallback)
        let f = serve(vec![part("r1", "REVIEWER")], Some((axum::http::StatusCode::NOT_FOUND, "x"))).await;
        let st = conn(&f).pr_status("w/r", 4, &chk).await.unwrap();
        assert_eq!(st.state, PrState::Open);
        assert!(st.warnings.is_empty());
        // permission endpoint unusable because of token scope (401/403): the REVIEWER role doesn't make the
        // approval count either (who assigned the role can't be verified) + warning; rejection still counts
        for code in [axum::http::StatusCode::FORBIDDEN, axum::http::StatusCode::UNAUTHORIZED] {
            let f = serve(vec![part("r1", "REVIEWER")], Some((code, "x"))).await;
            let st = conn(&f).pr_status("w/r", 4, &chk).await.unwrap();
            assert_eq!(st.state, PrState::Open, "{code}");
            assert_eq!(st.warnings.len(), 1, "{code}");
            let rej = json!({"user": {"display_name": "r2", "account_id": "r2"}, "role": "REVIEWER", "state": "changes_requested", "participated_on": (chrono::Utc::now() + chrono::Duration::minutes(1)).to_rfc3339()});
            let f = serve(vec![part("r1", "REVIEWER"), rej], Some((code, "x"))).await;
            assert_eq!(conn(&f).pr_status("w/r", 4, &chk).await.unwrap().state, PrState::ChangesRequested, "{code}");
        }
        // other error (5xx): doesn't count
        let f = serve(vec![part("r1", "REVIEWER")], Some((axum::http::StatusCode::BAD_GATEWAY, "x"))).await;
        assert_eq!(conn(&f).pr_status("w/r", 4, &chk).await.unwrap().state, PrState::Open);
    }

    #[tokio::test]
    async fn server_find_filters_target() {
        let f = testserver::serve(Router::new().route(
            "/rest/api/1.0/projects/P/repos/r/pull-requests",
            get(|| async {
                Json(json!({"values": [
                    {"id": 1, "toRef": {"id": "refs/heads/dev"}, "fromRef": {"repository": {"slug": "r", "project": {"key": "P"}}}, "links": {"self": [{"href": "h1"}]}},
                    {"id": 3, "toRef": {"id": "refs/heads/main"}, "fromRef": {"repository": {"slug": "r", "project": {"key": "~MALLORY"}}}, "links": {"self": [{"href": "h3"}]}},
                    {"id": 2, "toRef": {"id": "refs/heads/main"}, "fromRef": {"repository": {"slug": "r", "project": {"key": "P"}}}, "links": {"self": [{"href": "h2"}]}}
                ]}))
            }),
        ))
        .await;
        let c = Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, f.url.as_str()).unwrap(), None, "tok".into()).unwrap();
        assert_eq!(c.find_pr("P/r", "sf/sf-1", "main").await.unwrap(), Some(PrInfo { number: 2, url: "h2".into() }));
    }

    /// Bitbucket Server: `pages` are activity pages (with isLastPage/nextPageStart), reviewer state `status`
    async fn server_with(status: &'static str, pages: Vec<Vec<serde_json::Value>>) -> testserver::Fake {
        let pages = std::sync::Arc::new(pages);
        testserver::serve(
            Router::new()
                .route(
                    "/rest/api/1.0/projects/P/repos/r/pull-requests/2",
                    get(move || async move { Json(json!({"state": "OPEN", "fromRef": {"latestCommit": "abc"}, "reviewers": [{"user": {"name": "ali", "id": 7}, "status": status}]})) }),
                )
                .route(
                    "/rest/api/1.0/projects/P/repos/r/pull-requests/2/activities",
                    get(move |q: axum::extract::Query<std::collections::HashMap<String, String>>| {
                        let pages = pages.clone();
                        async move {
                            let start: usize = q.get("start").and_then(|p| p.parse().ok()).unwrap_or(0);
                            let i = start / 100;
                            let last = i + 1 >= pages.len();
                            Json(json!({"values": pages.get(i).cloned().unwrap_or_default(), "isLastPage": last, "nextPageStart": (i + 1) * 100}))
                        }
                    }),
                ),
        )
        .await
    }

    fn act(action: &str, offset_min: i64) -> serde_json::Value {
        json!({"action": action, "user": {"name": "ali", "id": 7}, "createdDate": (chrono::Utc::now() + chrono::Duration::minutes(offset_min)).timestamp_millis()})
    }

    fn srv(f: &testserver::Fake) -> Conn {
        Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, f.url.as_str()).unwrap(), None, "tok".into()).unwrap()
    }

    fn since_now() -> PrCheck<'static> {
        PrCheck { since: Some(chrono::Utc::now()), head: Some("abc"), snapshot: None, approvers_only: false }
    }

    #[tokio::test]
    async fn server_review_time_from_activities() {
        let f = server_with("NEEDS_WORK", vec![vec![act("REVIEWED", -5)]]).await;
        assert_eq!(srv(&f).pr_status("P/r", 2, &since_now()).await.unwrap().state, PrState::Open);
        let f = server_with("NEEDS_WORK", vec![vec![act("REVIEWED", 5)]]).await;
        assert_eq!(srv(&f).pr_status("P/r", 2, &since_now()).await.unwrap().state, PrState::ChangesRequested);
    }

    #[tokio::test]
    async fn server_activities_are_paginated() {
        let filler: Vec<serde_json::Value> = (0..100).map(|_| json!({"action": "OPENED", "user": {"name": "x", "id": 1}, "createdDate": 0})).collect();
        // approval on the second page, after the push → counts
        let f = server_with("APPROVED", vec![filler.clone(), vec![act("APPROVED", 5)]]).await;
        assert_eq!(srv(&f).pr_status("P/r", 2, &since_now()).await.unwrap().state, PrState::Approved);
        assert_eq!(f.hits().iter().filter(|h| h.path.ends_with("/activities")).count(), 2);
        // error if the limit is exceeded (not counted as approved)
        let f = server_with("APPROVED", vec![filler; MAX_ACTIVITY_PAGES + 1]).await;
        assert!(srv(&f).pr_status("P/r", 2, &since_now()).await.is_err());
    }

    #[tokio::test]
    async fn server_untimed_approval_not_counted_but_change_request_is() {
        // no approval activity (time unknown) → doesn't count when there is a since
        let f = server_with("APPROVED", vec![vec![]]).await;
        assert_eq!(srv(&f).pr_status("P/r", 2, &since_now()).await.unwrap().state, PrState::Open);
        let f = server_with("NEEDS_WORK", vec![vec![]]).await;
        assert_eq!(srv(&f).pr_status("P/r", 2, &since_now()).await.unwrap().state, PrState::ChangesRequested);
    }

    #[test]
    fn detects_cloud_and_server() {
        assert!(is_cloud(&normalize_url(Provider::Bitbucket, "").unwrap()));
        let srv = normalize_url(Provider::Bitbucket, "https://bb.acme.com/rest/api/1.0").unwrap();
        assert!(!is_cloud(&srv));
        assert_eq!(server_api(&srv).as_str(), "https://bb.acme.com/rest/api/1.0");
    }

    #[test]
    fn parses_server_prs() {
        let v = json!({ "values": [{ "id": 3, "title": "Fix", "state": "OPEN", "updatedDate": 1767225600000_i64,
            "author": { "user": { "displayName": "Ayşe" } }, "links": { "self": [{ "href": "h" }] } }] });
        let items = parse_server(&v, "PRJ/web");
        assert_eq!(items[0].key, "#3");
        assert_eq!(items[0].assignee.as_deref(), Some("Ayşe"));
        assert!(items[0].updated_at.as_deref().unwrap().starts_with("2026-01-01"));
    }

    #[tokio::test]
    async fn bitbucket_cloud_pr_files_follows_next() {
        use axum::extract::Query;
        use std::collections::HashMap;
        let f = testserver::serve(Router::new().route(
            "/repositories/w/r/pullrequests/4/diffstat",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q.get("page").map(String::as_str) == Some("2") {
                    Json(json!({"values": [{"new": null, "old": {"path": "gone.rs"}}]}))
                } else {
                    Json(json!({"values": [{"new": {"path": "a.rs"}, "old": {"path": "a.rs"}}], "next": "https://evil.example/x?page=2&pagelen=100"}))
                }
            }),
        ))
        .await;
        let c = Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, "").unwrap(), Some("me@x".into()), "tok".into()).unwrap().with_api(f.url.clone());
        assert_eq!(c.pr_files("w/r", 4).await.unwrap(), vec!["a.rs", "gone.rs"]);
        let hits = f.hits();
        assert_eq!(hits.len(), 2, "next host is not followed, only its page number");
        assert!(hits.iter().all(|h| h.authorized && !h.query.contains("tok")));
    }

    #[tokio::test]
    async fn bitbucket_server_pr_files() {
        let f = testserver::serve(Router::new().route(
            "/rest/api/1.0/projects/P/repos/r/pull-requests/2/changes",
            get(|| async { Json(json!({"values": [{"path": {"toString": "src/a.rs"}}, {"path": {"toString": "b.rs"}}]})) }),
        ))
        .await;
        let c = Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, f.url.as_str()).unwrap(), None, "tok".into()).unwrap();
        assert_eq!(c.pr_files("P/r", 2).await.unwrap(), vec!["b.rs", "src/a.rs"], "sorted");
        assert!(f.hits().iter().all(|h| h.authorized && !h.query.contains("tok")));
    }

    #[tokio::test]
    async fn merged_list_and_text() {
        let text = |author: serde_json::Value| Json(json!({"title": "T", "description": "D", "author": author}));
        let f = testserver::serve(
            Router::new()
                .route("/repositories/w/r/pullrequests", get(|| async { Json(json!({"values": [{"id": 3}, {"id": 2}]})) }))
                .route("/repositories/w/r/pullrequests/3", get(move || async move { text(json!({"display_name": "A"})) })),
        )
        .await;
        let c = Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, "").unwrap(), Some("me@x".into()), "tok".into()).unwrap().with_api(f.url.clone());
        assert_eq!(c.merged_prs("w/r", 50).await.unwrap(), vec![3, 2]);
        assert!(f.hits()[0].query.contains("state=MERGED"));
        assert_eq!(c.pr_text("w/r", 3).await.unwrap().author, "A");

        let page = |axum::extract::RawQuery(q): axum::extract::RawQuery| async move {
            Json(if q.unwrap_or_default().contains("start=0") {
                json!({"values": [{"id": 9}], "isLastPage": false, "nextPageStart": 1})
            } else {
                json!({"values": [{"id": 8}], "isLastPage": true})
            })
        };
        let f = testserver::serve(
            Router::new()
                .route("/rest/api/1.0/projects/P/repos/r/pull-requests", get(page))
                .route("/rest/api/1.0/projects/P/repos/r/pull-requests/9", get(move || async move { text(json!({"user": {"displayName": "B"}})) })),
        )
        .await;
        let c = Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, f.url.as_str()).unwrap(), None, "tok".into()).unwrap();
        assert_eq!(c.merged_prs("P/r", 50).await.unwrap(), vec![9, 8]);
        assert_eq!(c.pr_text("P/r", 9).await.unwrap().author, "B");
    }
}

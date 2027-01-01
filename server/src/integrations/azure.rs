//! Azure DevOps Services (dev.azure.com/<organization>) and Azure DevOps Server (<address>/<collection>).
//! Auth: Personal Access Token, Basic ":<PAT>". Required scope: Work Items (Read), Project and Team (Read).

use reqwest::Url;
use serde_json::{json, Value};

use super::*;

fn is_cloud(base: &Url) -> bool {
    let h = host_of(base);
    h == "dev.azure.com" || h.ends_with(".visualstudio.com")
}

/// Server versions can be old; 6.0 exists since Azure DevOps Server 2020
fn version(base: &Url) -> &'static str {
    if is_cloud(base) { "7.1" } else { "6.0" }
}

pub(super) async fn verify(c: &Conn) -> PResult<String> {
    // An endpoint that requires auth first: connectionData also answers anonymous access
    c.get(at(&c.base, &["_apis", "projects"]), &[("$top", "1"), ("api-version", version(&c.base))]).await?;
    let data = c.get(at(&c.base, &["_apis", "connectionData"]), &[]).await?;
    Ok(s(&data, "/authenticatedUser/properties/Account/$value")
        .or_else(|| s(&data, "/authenticatedUser/providerDisplayName"))
        .unwrap_or_else(|| "PAT".into()))
}

pub(super) async fn scopes(c: &Conn) -> PResult<Vec<ExternalScope>> {
    let v = c.get(at(&c.base, &["_apis", "projects"]), &[("$top", "200"), ("api-version", version(&c.base))]).await?;
    Ok(arr(&v, "/value")
        .iter()
        .filter_map(|p| {
            let name = s(p, "/name")?;
            Some(ExternalScope { url: Some(at(&c.base, &[&name]).to_string()), id: name.clone(), name })
        })
        .collect())
}

const WIQL: &str = "SELECT [System.Id] FROM WorkItems WHERE [System.TeamProject] = @project \
    AND [System.State] NOT IN ('Closed', 'Done', 'Removed') ORDER BY [System.ChangedDate] DESC";

const FIELDS: &str = "System.Id,System.Title,System.State,System.WorkItemType,System.AssignedTo,System.ChangedDate";

pub(super) async fn items(c: &Conn, scope: &ExternalScope) -> PResult<Vec<ExternalItem>> {
    let project = check_id(&scope.id)?;
    let ver = version(&c.base);
    let ids = c
        .post(at(&c.base, &[project, "_apis", "wit", "wiql"]), &[("$top", "50"), ("api-version", ver)], &json!({ "query": WIQL }))
        .await?;
    let ids: Vec<String> = arr(&ids, "/workItems").iter().filter_map(|w| s(w, "/id")).take(50).collect();
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let joined = ids.join(",");
    let v = c
        .get(at(&c.base, &["_apis", "wit", "workitems"]), &[("ids", &joined), ("fields", FIELDS), ("api-version", ver)])
        .await?;
    Ok(parse(&v, &c.base, project))
}

fn parse(v: &Value, base: &Url, project: &str) -> Vec<ExternalItem> {
    arr(v, "/value")
        .iter()
        .filter_map(|w| {
            let id = s(w, "/id")?;
            Some(ExternalItem {
                key: format!("#{id}"),
                url: Some(at(base, &[project, "_workitems", "edit", &id]).to_string()),
                title: s(w, "/fields/System.Title")?,
                kind: s(w, "/fields/System.WorkItemType").unwrap_or_else(|| "work item".into()),
                status: s(w, "/fields/System.State"),
                // Identity object in newer versions, "Name <email>" text in older ones
                assignee: s(w, "/fields/System.AssignedTo/displayName").or_else(|| s(w, "/fields/System.AssignedTo")),
                updated_at: s(w, "/fields/System.ChangedDate"),
                scope: project.to_string(),
                id,
            })
        })
        .collect()
}

// ---------- pull request ----------

fn root(c: &Conn) -> Url {
    c.root(c.base.clone())
}

fn pr_url(c: &Conn, project: &str, repo: &str, id: u64) -> String {
    at(&c.base, &[project, "_git", repo, "pullrequest", &id.to_string()]).to_string()
}

fn pr_id(v: &Value) -> PResult<u64> {
    v.pointer("/pullRequestId").and_then(Value::as_u64).ok_or_else(|| ProviderError::BadResponse("pullRequestId".into()))
}

pub(super) async fn find_pr(c: &Conn, scope: &str, source: &str, target: &str) -> PResult<Option<PrInfo>> {
    let (project, repo) = split_pair(scope)?;
    let (src, dst) = (format!("refs/heads/{source}"), format!("refs/heads/{target}"));
    let v = c
        .get(
            at(&root(c), &[project, "_apis", "git", "repositories", repo, "pullrequests"]),
            &[
                ("searchCriteria.status", "active"),
                ("searchCriteria.sourceRefName", &src),
                ("searchCriteria.targetRefName", &dst),
                ("api-version", version(&c.base)),
            ],
        )
        .await?;
    // PRs opened from a fork are not accepted (the same branch name can come from another repo)
    arr(&v, "/value")
        .iter()
        .find(|p| p.pointer("/forkSource").is_none_or(Value::is_null))
        .map(|p| Ok(PrInfo { number: pr_id(p)?, url: pr_url(c, project, repo, pr_id(p)?) }))
        .transpose()
}

pub(super) async fn open_pr(c: &Conn, p: &NewPr<'_>) -> PResult<PrInfo> {
    let (project, repo) = split_pair(p.scope)?;
    let body = json!({
        "sourceRefName": format!("refs/heads/{}", p.source), "targetRefName": format!("refs/heads/{}", p.target),
        "title": p.title, "description": p.body, "isDraft": p.draft,
    });
    let v = c
        .post(at(&root(c), &[project, "_apis", "git", "repositories", repo, "pullrequests"]), &[("api-version", version(&c.base))], &body)
        .await?;
    let id = pr_id(&v)?;
    Ok(PrInfo { number: id, url: pr_url(c, project, repo, id) })
}

pub(super) async fn pr_read(c: &Conn, scope: &str, number: u64) -> PResult<super::pr::PrRead> {
    use super::pr::{PrRead, RawState, Review, Verdict, ts};
    let (project, repo) = split_pair(scope)?;
    let n = number.to_string();
    let ver = [("api-version", version(&c.base))];
    let base = at(&root(c), &[project, "_apis", "git", "repositories", repo, "pullrequests", &n]);
    let (pr, threads) = tokio::join!(c.get(base.clone(), &ver), c.get(at(&base, &["threads"]), &ver));
    let pr = pr?;
    let raw = match s(&pr, "/status").as_deref() {
        Some("completed") => RawState::Merged,
        Some("abandoned") => RawState::Closed,
        _ => RawState::Open,
    };
    let reviews = arr(&pr, "/reviewers")
        .iter()
        .map(|r| Review {
            author_id: s(r, "/id").or_else(|| s(r, "/uniqueName")).unwrap_or_default(),
            author: s(r, "/displayName").unwrap_or_default(),
            verdict: match r.pointer("/vote").and_then(Value::as_i64) {
                Some(10 | 5) => Verdict::Approved,
                Some(-10 | -5) => Verdict::ChangesRequested,
                _ => Verdict::Other,
            },
            at: None,
            body: String::new(),
        })
        .collect();
    let mut notes = vec![];
    for t in arr(&threads?, "/value") {
        if t.pointer("/isDeleted").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let location = s(t, "/threadContext/filePath").map(|p| match s(t, "/threadContext/rightFileStart/line") {
            Some(l) => format!("{p}:{l}"),
            None => p,
        });
        for m in arr(t, "/comments") {
            if s(m, "/commentType").as_deref() != Some("text") || m.pointer("/isDeleted").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            notes.push(Note { location: location.clone(), author_id: s(m, "/author/id").or_else(|| s(m, "/author/uniqueName")), ..Note::new(s(m, "/author/displayName"), s(m, "/content"), ts(s(m, "/publishedDate"))) });
        }
    }
    Ok(PrRead { raw, reviews, notes, head: s(&pr, "/lastMergeSourceCommit/commitId"), warnings: vec![] })
}

// ---------- work item ----------

fn work_item_id(id: &str) -> PResult<&str> {
    if id.is_empty() || id.len() > 12 || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(ProviderError::Invalid(tr!("Geçersiz work item kimliği: {}", "Invalid work item id: {}", id)));
    }
    Ok(id)
}

const ITEM_FIELDS: &str = "System.Title,System.State,System.ChangedDate,System.TeamProject,System.WorkItemType";

pub(super) async fn issue(c: &Conn, scope: &str, item_id: &str) -> PResult<ExternalItem> {
    let id = work_item_id(item_id)?;
    let v = c.get(at(&root(c), &["_apis", "wit", "workitems", id]), &[("fields", ITEM_FIELDS), ("api-version", version(&c.base))]).await?;
    let project = s(&v, "/fields/System.TeamProject").unwrap_or_else(|| scope.to_string());
    parse(&json!({ "value": [v] }), &c.base, &project).pop().ok_or_else(|| ProviderError::BadResponse("work item".into()))
}

/// Converts an HTML comment body to plain text
pub(super) fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&").trim().to_string()
}

pub(super) async fn issue_status(c: &Conn, scope: &str, item_id: &str) -> PResult<IssueStatus> {
    use super::pr::ts;
    let id = work_item_id(item_id)?;
    let v = c.get(at(&root(c), &["_apis", "wit", "workitems", id]), &[("fields", ITEM_FIELDS), ("api-version", version(&c.base))]).await?;
    let project = s(&v, "/fields/System.TeamProject").unwrap_or_else(|| scope.to_string());
    let project = check_id(&project)?;
    let ver = if is_cloud(&c.base) { "7.1-preview.4" } else { "6.0-preview.3" };
    let comments = c.get(at(&root(c), &[project, "_apis", "wit", "workItems", id, "comments"]), &[("$top", "10"), ("order", "desc"), ("api-version", ver)]).await?;
    let notes = arr(&comments, "/comments")
        .iter()
        .map(|x| Note {
            author: s(x, "/createdBy/displayName").unwrap_or_default(),
            body: strip_html(&s(x, "/text").unwrap_or_default()),
            at: ts(s(x, "/createdDate")),
            location: None,
            trust: super::pr::Trust::Unknown,
            id: super::pr::json_id(x),
            author_id: s(x, "/createdBy/id").or_else(|| s(x, "/createdBy/uniqueName")),
        })
        .collect();
    Ok(super::pr::issue_status(s(&v, "/fields/System.State").unwrap_or_default(), notes))
}

/// Completed (merged) PRs (newest first)
pub(super) async fn merged_prs(c: &Conn, scope: &str, limit: usize) -> PResult<Vec<u64>> {
    let (project, repo) = split_pair(scope)?;
    let url = at(&root(c), &[project, "_apis", "git", "repositories", repo, "pullrequests"]);
    let mut out: Vec<u64> = vec![];
    for page in 0..MAX_MERGED_PAGES {
        let skip = (page * 100).to_string();
        let v = c.get(url.clone(), &[("searchCriteria.status", "completed"), ("$top", "100"), ("$skip", &skip), ("api-version", version(&c.base))]).await?;
        let items = arr(&v, "/value");
        out.extend(items.iter().filter_map(|x| pr_id(x).ok()));
        if items.len() < 100 || out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

pub(super) async fn pr_text(c: &Conn, scope: &str, number: u64) -> PResult<super::pr::PrText> {
    let (project, repo) = split_pair(scope)?;
    let v = c.get(at(&root(c), &[project, "_apis", "git", "repositories", repo, "pullrequests", &number.to_string()]), &[("api-version", version(&c.base))]).await?;
    Ok(super::pr::PrText {
        title: s(&v, "/title").unwrap_or_default(),
        body: s(&v, "/description").unwrap_or_default(),
        author: s(&v, "/createdBy/displayName").unwrap_or_default(),
        trust: super::pr::Trust::Unknown,
    })
}

/// Files changed by the PR: the changes of the last iteration (folder entries are skipped)
pub(super) async fn pr_files(c: &Conn, scope: &str, number: u64) -> PResult<Vec<String>> {
    let (project, repo) = split_pair(scope)?;
    let ver = [("api-version", version(&c.base))];
    let base = at(&root(c), &[project, "_apis", "git", "repositories", repo, "pullRequests", &number.to_string(), "iterations"]);
    let its = c.get(base.clone(), &ver).await?;
    let Some(last) = arr(&its, "/value").iter().filter_map(|i| i.pointer("/id").and_then(Value::as_u64)).max() else {
        return Ok(vec![]);
    };
    let v = c.get(at(&base, &[&last.to_string(), "changes"]), &[("$top", "500"), ver[0]]).await?;
    Ok(arr(&v, "/changeEntries")
        .iter()
        .filter(|e| e.pointer("/item/isFolder").and_then(Value::as_bool) != Some(true))
        .filter_map(|e| s(e, "/item/path"))
        .map(|p| p.trim_start_matches('/').to_string())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::testserver;
    use axum::routing::get;
    use axum::{Json, Router};

    #[tokio::test]
    async fn find_open_and_status() {
        let f = testserver::serve(
            Router::new()
                .route("/DefaultCollection/proj/_apis/git/repositories/web/pullrequests", get(|| async { Json(json!({"value": [{"pullRequestId": 11, "forkSource": {"repository": {"name": "evil"}}}, {"pullRequestId": 12}]})) }).post(|| async { Json(json!({"pullRequestId": 13})) }))
                .route("/DefaultCollection/proj/_apis/git/repositories/web/pullrequests/12", get(|| async { Json(json!({"status": "active", "reviewers": [{"displayName": "A", "vote": -5}]})) }))
                .route("/DefaultCollection/proj/_apis/git/repositories/web/pullrequests/13", get(|| async { Json(json!({"status": "completed", "reviewers": []})) }))
                .route("/DefaultCollection/proj/_apis/git/repositories/web/pullrequests/{n}/threads", get(|| async { Json(json!({"value": []})) })),
        )
        .await;
        let base = normalize_url(Provider::AzureDevops, &format!("{}DefaultCollection", f.url)).unwrap();
        let c = Conn::new(Provider::AzureDevops, base, None, "tok".into()).unwrap();
        let info = c.find_pr("proj/web", "sf/sf-1", "main").await.unwrap().unwrap();
        assert_eq!(info.number, 12);
        assert!(info.url.ends_with("/proj/_git/web/pullrequest/12"), "{}", info.url);
        assert!(f.hits()[0].query.contains("api-version=6.0"), "{}", f.hits()[0].query);
        let opened = c.open_pr(&NewPr { scope: "proj/web", source: "sf/sf-1", target: "main", title: "t", body: "b", draft: true }).await.unwrap();
        assert_eq!(opened.number, 13);
        assert_eq!(f.hits().last().unwrap().body["isDraft"], true);
        let chk = PrCheck { since: Some(chrono::Utc::now()), head: None, snapshot: None, approvers_only: false };
        assert_eq!(c.pr_status("proj/web", 12, &chk).await.unwrap().state, PrState::ChangesRequested);
        assert_eq!(c.pr_status("proj/web", 13, &PrCheck::default()).await.unwrap().state, PrState::Merged);
    }

    #[tokio::test]
    async fn votes_use_push_snapshot_and_head() {
        let f = testserver::serve(
            Router::new()
                .route(
                    "/c/p/_apis/git/repositories/r/pullrequests/1",
                    get(|| async {
                        Json(json!({"status": "active", "lastMergeSourceCommit": {"commitId": "abc"}, "reviewers": [{"id": "g-old", "displayName": "A", "vote": 10}, {"id": "g-new", "displayName": "A", "vote": 0}]}))
                    }),
                )
                .route("/c/p/_apis/git/repositories/r/pullrequests/1/threads", get(|| async { Json(json!({"value": []})) })),
        )
        .await;
        let c = Conn::new(Provider::AzureDevops, normalize_url(Provider::AzureDevops, &format!("{}c", f.url)).unwrap(), None, "tok".into()).unwrap();
        let now = Some(chrono::Utc::now());
        let old = vec!["g-old".to_string()];
        assert_eq!(c.pr_status("p/r", 1, &PrCheck { since: now, head: Some("abc"), snapshot: Some(&old), approvers_only: false }).await.unwrap().state, PrState::Open);
        let st = c.pr_status("p/r", 1, &PrCheck { since: now, head: Some("abc"), snapshot: Some(&[]), approvers_only: false }).await.unwrap();
        assert_eq!(st.state, PrState::Approved);
        assert_eq!(st.approvers, vec!["g-old".to_string()]);
        assert_eq!(c.pr_status("p/r", 1, &PrCheck { since: now, head: Some("def"), snapshot: Some(&[]), approvers_only: false }).await.unwrap().state, PrState::Open);
    }

    #[tokio::test]
    async fn system_threads_are_skipped() {
        let f = testserver::serve(
            Router::new()
                .route("/c/p/_apis/git/repositories/r/pullrequests/1", get(|| async { Json(json!({"status": "active", "reviewers": []})) }))
                .route(
                    "/c/p/_apis/git/repositories/r/pullrequests/1/threads",
                    get(|| async {
                        Json(json!({"value": [
                            {"comments": [{"commentType": "system", "content": "updated", "author": {"displayName": "sys"}}]},
                            {"isDeleted": true, "comments": [{"commentType": "text", "content": "gone"}]},
                            {"threadContext": {"filePath": "/a.rs", "rightFileStart": {"line": 9}}, "comments": [{"commentType": "text", "content": "fix", "author": {"displayName": "B"}, "publishedDate": "2999-01-01T00:00:00Z"}]}
                        ]}))
                    }),
                ),
        )
        .await;
        let c = Conn::new(Provider::AzureDevops, normalize_url(Provider::AzureDevops, &format!("{}c", f.url)).unwrap(), None, "tok".into()).unwrap();
        let st = c.pr_status("p/r", 1, &PrCheck::default()).await.unwrap();
        assert_eq!(st.notes.len(), 1, "{:?}", st.notes);
        assert_eq!(st.notes[0].location.as_deref(), Some("/a.rs:9"));
    }

    #[tokio::test]
    async fn work_item_status_and_html_comments() {
        let f = testserver::serve(
            Router::new()
                .route("/c/_apis/wit/workitems/42", get(|| async { Json(json!({"id": 42, "fields": {"System.Title": "T", "System.State": "Resolved", "System.TeamProject": "proj", "System.ChangedDate": "2026-01-01T00:00:00Z"}})) }))
                .route("/c/proj/_apis/wit/workItems/42/comments", get(|| async { Json(json!({"comments": [{"text": "<p>Fix &amp; retry</p>", "createdBy": {"displayName": "A"}, "createdDate": "2026-01-02T00:00:00Z"}]})) })),
        )
        .await;
        let c = Conn::new(Provider::AzureDevops, normalize_url(Provider::AzureDevops, &format!("{}c", f.url)).unwrap(), None, "tok".into()).unwrap();
        let st = c.issue_status("proj", "42", "#42").await.unwrap();
        assert_eq!(st.status, "Resolved");
        assert_eq!(st.notes[0].body, "Fix & retry");
        assert!(f.hits().last().unwrap().query.contains("6.0-preview.3"));
        assert_eq!(c.issue("proj", "42", "#42").await.unwrap().title, "T");
    }


    #[test]
    fn parses_work_items() {
        let v = json!({ "value": [{ "id": 42, "fields": { "System.Title": "Login", "System.State": "Active",
            "System.WorkItemType": "Bug", "System.AssignedTo": { "displayName": "Can" } } }] });
        let base = normalize_url(Provider::AzureDevops, "https://dev.azure.com/acme").unwrap();
        let items = parse(&v, &base, "Web App");
        assert_eq!(items[0].key, "#42");
        assert_eq!(items[0].assignee.as_deref(), Some("Can"));
        assert_eq!(items[0].url.as_deref(), Some("https://dev.azure.com/acme/Web%20App/_workitems/edit/42"));
        assert_eq!(version(&base), "7.1");
    }

    #[tokio::test]
    async fn azure_pr_files_uses_last_iteration() {
        let f = testserver::serve(
            Router::new()
                .route("/c/p/_apis/git/repositories/r/pullRequests/1/iterations", get(|| async { Json(serde_json::json!({"value": [{"id": 1}, {"id": 2}]})) }))
                .route(
                    "/c/p/_apis/git/repositories/r/pullRequests/1/iterations/2/changes",
                    get(|| async {
                        Json(serde_json::json!({"changeEntries": [
                            {"item": {"path": "/src", "isFolder": true}},
                            {"item": {"path": "/src/a.rs"}},
                            {"item": {"path": "/b.rs"}}
                        ]}))
                    }),
                ),
        )
        .await;
        let c = Conn::new(Provider::AzureDevops, normalize_url(Provider::AzureDevops, &format!("{}c", f.url)).unwrap(), None, "tok".into()).unwrap();
        assert_eq!(c.pr_files("p/r", 1).await.unwrap(), vec!["b.rs", "src/a.rs"], "sorted");
        let hits = f.hits();
        assert!(!hits.iter().any(|h| h.path.contains("iterations/1/")));
        assert!(hits.iter().all(|h| h.authorized && !h.query.contains("tok")));
    }

    #[tokio::test]
    async fn merged_list_and_text() {
        let f = testserver::serve(
            Router::new()
                .route("/c/proj/_apis/git/repositories/web/pullrequests", get(|| async { Json(json!({"value": [{"pullRequestId": 12}, {"pullRequestId": 11}]})) }))
                .route("/c/proj/_apis/git/repositories/web/pullrequests/12", get(|| async { Json(json!({"title": "T", "description": "D", "createdBy": {"displayName": "A"}})) })),
        )
        .await;
        let c = Conn::new(Provider::AzureDevops, normalize_url(Provider::AzureDevops, &format!("{}c", f.url)).unwrap(), None, "tok".into()).unwrap();
        assert_eq!(c.merged_prs("proj/web", 50).await.unwrap(), vec![12, 11]);
        assert!(f.hits()[0].query.contains("completed"));
        let t = c.pr_text("proj/web", 12).await.unwrap();
        assert_eq!((t.body.as_str(), t.author.as_str()), ("D", "A"));
    }
}

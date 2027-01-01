//! Jira Cloud (<site>.atlassian.net, REST v3) and Jira Server / Data Center (REST v2).
//! Cloud: Atlassian email + API token (Basic). Server/DC: Personal Access Token (Bearer).

use reqwest::Url;
use serde_json::{json, Value};

use super::*;

fn is_cloud(base: &Url) -> bool {
    let h = host_of(base);
    h.ends_with(".atlassian.net") || h.ends_with(".jira.com")
}

#[cfg(test)]
fn api(base: &Url) -> Url {
    at(base, &["rest", "api", if is_cloud(base) { "3" } else { "2" }])
}

/// API root of the connection (tests can override the site root; the version still comes from `base`)
fn api_of(c: &Conn) -> Url {
    at(&c.root(c.base.clone()), &["rest", "api", if is_cloud(&c.base) { "3" } else { "2" }])
}

pub(super) async fn verify(c: &Conn) -> PResult<String> {
    let me = c.get(at(&api_of(c), &["myself"]), &[]).await?;
    s(&me, "/emailAddress")
        .or_else(|| s(&me, "/name"))
        .or_else(|| s(&me, "/displayName"))
        .or_else(|| s(&me, "/accountId"))
        .ok_or_else(|| ProviderError::BadResponse("myself".into()))
}

pub(super) async fn scopes(c: &Conn) -> PResult<Vec<ExternalScope>> {
    let (list, ptr) = if is_cloud(&c.base) {
        let v = c.get(at(&api_of(c), &["project", "search"]), &[("maxResults", "100"), ("orderBy", "name")]).await?;
        (v, "/values")
    } else {
        (c.get(at(&api_of(c), &["project"]), &[]).await?, "")
    };
    Ok(arr(&list, ptr)
        .iter()
        .filter_map(|p| {
            let key = s(p, "/key")?;
            Some(ExternalScope {
                url: Some(at(&c.base, &["browse", &key]).to_string()),
                name: format!("{} · {}", key, s(p, "/name").unwrap_or_default()),
                id: key,
            })
        })
        .collect())
}

/// The project key goes into JQL; only letters, digits and "_" are accepted.
fn jql_for(key: &str) -> PResult<String> {
    if key.is_empty() || key.len() > 50 || !key.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
        return Err(ProviderError::Invalid(tr!("Geçersiz Jira proje anahtarı: {}", "Invalid Jira project key: {}", key)));
    }
    Ok(format!(r#"project = "{key}" AND statusCategory != Done ORDER BY updated DESC"#))
}

const FIELDS: &str = "summary,status,assignee,updated,issuetype";

pub(super) async fn items(c: &Conn, scope: &ExternalScope) -> PResult<Vec<ExternalItem>> {
    let jql = jql_for(&scope.id)?;
    let v = if is_cloud(&c.base) {
        // The old /search was removed in Cloud; /search/jql replaces it
        let body = json!({ "jql": jql, "maxResults": 50, "fields": FIELDS.split(',').collect::<Vec<_>>() });
        c.post(at(&api_of(c), &["search", "jql"]), &[], &body).await?
    } else {
        c.get(at(&api_of(c), &["search"]), &[("jql", &jql), ("maxResults", "50"), ("fields", FIELDS)]).await?
    };
    Ok(parse(&v, &c.base, &scope.id))
}

fn parse(v: &Value, base: &Url, scope: &str) -> Vec<ExternalItem> {
    arr(v, "/issues")
        .iter()
        .filter_map(|i| {
            let key = s(i, "/key")?;
            Some(ExternalItem {
                id: s(i, "/id")?,
                url: Some(at(base, &["browse", &key]).to_string()),
                key,
                title: s(i, "/fields/summary")?,
                kind: s(i, "/fields/issuetype/name").unwrap_or_else(|| "issue".into()),
                status: s(i, "/fields/status/name"),
                assignee: s(i, "/fields/assignee/displayName"),
                updated_at: s(i, "/fields/updated"),
                scope: scope.to_string(),
            })
        })
        .collect()
}

// ---------- single record ----------

/// "PRJ-42" format: letters/digits/_ + "-" + number
fn check_key(key: &str) -> PResult<&str> {
    let ok = key.split_once('-').is_some_and(|(p, n)| {
        !p.is_empty() && p.len() <= 50 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !n.is_empty() && n.len() <= 12 && n.chars().all(|c| c.is_ascii_digit())
    });
    if ok { Ok(key) } else { Err(ProviderError::Invalid(tr!("Geçersiz Jira anahtarı: {}", "Invalid Jira key: {}", key))) }
}

pub(super) async fn issue(c: &Conn, scope: &str, key: &str) -> PResult<ExternalItem> {
    let key = check_key(key.trim())?;
    let v = c.get(at(&api_of(c), &["issue", key]), &[("fields", FIELDS)]).await?;
    parse(&json!({ "issues": [v] }), &c.base, scope).pop().ok_or_else(|| ProviderError::BadResponse("issue".into()))
}

/// Text in an Atlassian Document Format body; newlines at paragraph ends
pub(super) fn adf_text(v: &Value) -> String {
    fn walk(v: &Value, out: &mut String) {
        if let Some(t) = v.get("text").and_then(Value::as_str) {
            out.push_str(t);
        }
        if v.get("type").and_then(Value::as_str) == Some("hardBreak") {
            out.push('\n');
        }
        for c in v.get("content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            walk(c, out);
        }
        if matches!(v.get("type").and_then(Value::as_str), Some("paragraph" | "heading" | "listItem" | "codeBlock" | "blockquote")) && !out.ends_with('\n') {
            out.push('\n');
        }
    }
    let mut out = String::new();
    walk(v, &mut out);
    out.trim().to_string()
}

pub(super) async fn issue_status(c: &Conn, key: &str) -> PResult<IssueStatus> {
    use super::pr::ts;
    let key = check_key(key.trim())?;
    let base = at(&api_of(c), &["issue", key]);
    let (v, comments) = tokio::join!(
        c.get(base.clone(), &[("fields", FIELDS)]),
        c.get(at(&base, &["comment"]), &[("orderBy", "-created"), ("maxResults", "10")]),
    );
    let v = v?;
    let cloud = is_cloud(&c.base);
    // Jira times have the format "2026-01-01T10:00:00.000+0000"
    let jts = |x: Option<String>| ts(x.clone()).or_else(|| x.and_then(|x| chrono::DateTime::parse_from_str(&x, "%Y-%m-%dT%H:%M:%S%.f%z").ok().map(|d| d.with_timezone(&chrono::Utc))));
    let notes = arr(&comments?, "/comments")
        .iter()
        .map(|x| Note {
            author: s(x, "/author/displayName").unwrap_or_default(),
            body: if cloud { x.get("body").map(adf_text).unwrap_or_default() } else { s(x, "/body").unwrap_or_default() },
            at: jts(s(x, "/created")),
            location: None,
            trust: super::pr::Trust::Unknown,
            id: super::pr::json_id(x),
            author_id: s(x, "/author/accountId").or_else(|| s(x, "/author/key")).or_else(|| s(x, "/author/name")),
        })
        .collect();
    Ok(super::pr::issue_status(s(&v, "/fields/status/name").unwrap_or_default(), notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::testserver;
    use axum::routing::get;
    use axum::{Json, Router};

    #[test]
    fn adf_text_handles_nested_content() {
        let v = json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Fix the "}, {"type": "text", "text": "button"}]},
            {"type": "bulletList", "content": [{"type": "listItem", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "a"}]}]}]}
        ]});
        assert_eq!(adf_text(&v), "Fix the button\na");
    }

    fn jira_routes(cloud: bool) -> Router {
        let body = if cloud {
            json!({"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Fix the button"}]}, {"type": "paragraph", "content": [{"type": "text", "text": "Try again"}]}]})
        } else {
            json!("Fix the button")
        };
        let v = if cloud { "3" } else { "2" };
        Router::new()
            .route(&format!("/rest/api/{v}/issue/PRJ-1"), get(|| async { Json(json!({"id": "10", "key": "PRJ-1", "fields": {"summary": "S", "status": {"name": "Test Rejected"}, "updated": "2026-01-01T10:00:00.000+0000"}})) }))
            .route(&format!("/rest/api/{v}/issue/PRJ-1/comment"), get(move || {
                let body = body.clone();
                async move { Json(json!({"comments": [{"author": {"displayName": "Ayşe"}, "body": body, "created": "2026-01-02T10:00:00.000+0000"}]})) }
            }))
    }

    #[tokio::test]
    async fn issue_status_server_and_cloud_adf() {
        let f = testserver::serve(jira_routes(false)).await;
        let c = Conn::new(Provider::Jira, normalize_url(Provider::Jira, f.url.as_str()).unwrap(), None, "tok".into()).unwrap();
        let st = c.issue_status("PRJ", "10", "PRJ-1").await.unwrap();
        assert_eq!(st.status, "Test Rejected");
        assert_eq!(st.notes[0].body, "Fix the button");
        assert!(st.notes[0].at.is_some());
        assert_eq!(c.issue("PRJ", "10", "PRJ-1").await.unwrap().key, "PRJ-1");

        let f = testserver::serve(jira_routes(true)).await;
        let c = Conn::new(Provider::Jira, normalize_url(Provider::Jira, "https://acme.atlassian.net").unwrap(), Some("a@b".into()), "tok".into()).unwrap().with_api(f.url.clone());
        let st = c.issue_status("PRJ", "10", "PRJ-1").await.unwrap();
        assert_eq!(st.notes[0].body, "Fix the button\nTry again");
    }


    #[test]
    fn cloud_uses_v3_server_v2() {
        let cloud = normalize_url(Provider::Jira, "acme.atlassian.net").unwrap();
        assert_eq!(api(&cloud).as_str(), "https://acme.atlassian.net/rest/api/3");
        let dc = normalize_url(Provider::Jira, "https://jira.acme.com/jira").unwrap();
        assert_eq!(api(&dc).as_str(), "https://jira.acme.com/jira/rest/api/2");
    }

    #[test]
    fn jql_rejects_injection() {
        assert!(jql_for("PRJ").is_ok());
        assert!(jql_for(r#"PRJ" OR project != "X"#).is_err());
    }

    #[test]
    fn parses_issues() {
        let v = json!({ "issues": [{ "id": "10", "key": "PRJ-4", "fields": { "summary": "S", "status": { "name": "In Progress" },
            "issuetype": { "name": "Bug" }, "assignee": null, "updated": "2026-01-01" } }] });
        let base = normalize_url(Provider::Jira, "acme.atlassian.net").unwrap();
        let items = parse(&v, &base, "PRJ");
        assert_eq!(items[0].url.as_deref(), Some("https://acme.atlassian.net/browse/PRJ-4"));
        assert_eq!(items[0].kind, "Bug");
        assert_eq!(items[0].assignee, None);
    }
}

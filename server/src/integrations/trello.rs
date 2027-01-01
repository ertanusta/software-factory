//! Trello (cloud only). API key + token are sent in the `Authorization: OAuth …` header.

use reqwest::Url;
use serde_json::Value;

use super::*;

fn api() -> Url {
    Url::parse("https://api.trello.com/1").expect("constant URL")
}

pub(super) async fn verify(c: &Conn) -> PResult<String> {
    let me = c.get(at(&c.root(api()), &["members", "me"]), &[("fields", "username,fullName")]).await?;
    s(&me, "/username").ok_or_else(|| ProviderError::BadResponse("username".into()))
}

pub(super) async fn scopes(c: &Conn) -> PResult<Vec<ExternalScope>> {
    let v = c.get(at(&c.root(api()), &["members", "me", "boards"]), &[("filter", "open"), ("fields", "name,url")]).await?;
    Ok(arr(&v, "")
        .iter()
        .filter_map(|b| Some(ExternalScope { id: s(b, "/id")?, name: s(b, "/name")?, url: s(b, "/url") }))
        .collect())
}

/// Cards; the name of the list a card is in is used as its status.
pub(super) async fn items(c: &Conn, scope: &ExternalScope) -> PResult<Vec<ExternalItem>> {
    let id = check_id(&scope.id)?;
    if !id.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return Err(ProviderError::Invalid(tr!("Geçersiz pano kimliği: {}", "Invalid board id: {}", id)));
    }
    let (lists, cards) = tokio::join!(
        c.get(at(&c.root(api()), &["boards", id, "lists"]), &[("filter", "open"), ("fields", "name")]),
        c.get(
            at(&c.root(api()), &["boards", id, "cards"]),
            &[("filter", "open"), ("fields", "name,idList,shortUrl,dateLastActivity,idShort")],
        ),
    );
    let mut items = parse(&lists?, &cards?, &scope.id);
    items.truncate(50);
    Ok(items)
}

fn parse(lists: &Value, cards: &Value, scope: &str) -> Vec<ExternalItem> {
    let list_name = |id: &str| arr(lists, "").iter().find(|l| s(l, "/id").as_deref() == Some(id)).and_then(|l| s(l, "/name"));
    arr(cards, "")
        .iter()
        .filter_map(|card| {
            Some(ExternalItem {
                id: s(card, "/id")?,
                key: format!("#{}", s(card, "/idShort")?),
                title: s(card, "/name")?,
                kind: "card".into(),
                status: s(card, "/idList").and_then(|l| list_name(&l)),
                assignee: None,
                url: s(card, "/shortUrl"),
                updated_at: s(card, "/dateLastActivity"),
                scope: scope.to_string(),
            })
        })
        .collect()
}

// ---------- single card ----------

fn card_id(id: &str) -> PResult<&str> {
    if id.is_empty() || id.len() > 40 || !id.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        return Err(ProviderError::Invalid(tr!("Geçersiz kart kimliği: {}", "Invalid card id: {}", id)));
    }
    Ok(id)
}

async fn card(c: &Conn, id: &str) -> PResult<Value> {
    c.get(at(&c.root(api()), &["cards", id]), &[("fields", "name,idList,shortUrl,dateLastActivity,idShort"), ("list", "true")]).await
}

pub(super) async fn issue(c: &Conn, scope: &str, item_id: &str) -> PResult<ExternalItem> {
    let id = card_id(item_id)?;
    let v = card(c, id).await?;
    let lists = v.get("list").cloned().map(|l| serde_json::json!([l])).unwrap_or(serde_json::json!([]));
    parse(&lists, &serde_json::json!([v]), scope).pop().ok_or_else(|| ProviderError::BadResponse("card".into()))
}

pub(super) async fn issue_status(c: &Conn, item_id: &str) -> PResult<IssueStatus> {
    use super::pr::ts;
    let id = card_id(item_id)?;
    let (v, acts) = tokio::join!(card(c, id), c.get(at(&c.root(api()), &["cards", id, "actions"]), &[("filter", "commentCard"), ("limit", "10")]));
    let v = v?;
    let notes = arr(&acts?, "")
        .iter()
        .map(|x| Note { author: s(x, "/memberCreator/fullName").unwrap_or_default(), body: s(x, "/data/text").unwrap_or_default(), at: ts(s(x, "/date")), location: None, trust: super::pr::Trust::Unknown, id: super::pr::json_id(x), author_id: s(x, "/memberCreator/id").or_else(|| s(x, "/idMemberCreator")) })
        .collect();
    Ok(super::pr::issue_status(s(&v, "/list/name").unwrap_or_default(), notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn card_status_is_list_name() {
        let lists = json!([{ "id": "L1", "name": "Doing" }]);
        let cards = json!([{ "id": "c1", "idShort": 12, "name": "Card", "idList": "L1", "shortUrl": "u" }]);
        let items = parse(&lists, &cards, "b");
        assert_eq!(items[0].status.as_deref(), Some("Doing"));
        assert_eq!(items[0].key, "#12");
    }

    #[tokio::test]
    async fn card_issue_status_is_list_name() {
        use crate::integrations::testserver;
        use axum::routing::get;
        use axum::{Json, Router};
        let f = testserver::serve(
            Router::new()
                .route("/cards/abc123", get(|| async { Json(json!({"id": "abc123", "idShort": 4, "name": "K", "idList": "L", "list": {"id": "L", "name": "Done"}, "dateLastActivity": "2026-01-01T00:00:00Z"})) }))
                .route("/cards/abc123/actions", get(|| async { Json(json!([{"data": {"text": "ok"}, "memberCreator": {"fullName": "A"}, "date": "2026-01-01T00:00:00Z"}])) })),
        )
        .await;
        let c = Conn::new(Provider::Trello, normalize_url(Provider::Trello, "").unwrap(), Some("key".into()), "tok".into()).unwrap().with_api(f.url.clone());
        let st = c.issue_status("b", "abc123", "#4").await.unwrap();
        assert_eq!(st.status, "Done");
        assert_eq!(st.notes[0].body, "ok");
        assert_eq!(c.issue("b", "abc123", "#4").await.unwrap().status.as_deref(), Some("Done"));
        assert!(f.hits().iter().all(|h| h.authorized && !h.query.contains("tok")));
    }

    #[tokio::test]
    async fn fingerprint_ignores_activity_date_but_not_new_comment() {
        use crate::integrations::testserver;
        use axum::routing::get;
        use axum::{Json, Router};
        type St = std::sync::Arc<std::sync::Mutex<(String, Vec<serde_json::Value>)>>;
        let st: St = std::sync::Arc::new(std::sync::Mutex::new(("2026-01-01T00:00:00Z".into(), vec![json!({"id": "a1", "data": {"text": "ok"}, "memberCreator": {"fullName": "A"}, "date": "2026-01-01T00:00:00Z"})])));
        let (s1, s2) = (st.clone(), st.clone());
        let f = testserver::serve(
            Router::new()
                .route(
                    "/cards/abc123",
                    get(move || {
                        let d = s1.lock().unwrap().0.clone();
                        async move { Json(json!({"id": "abc123", "idShort": 4, "name": "K", "idList": "L", "list": {"id": "L", "name": "Rejected"}, "dateLastActivity": d})) }
                    }),
                )
                .route(
                    "/cards/abc123/actions",
                    get(move || {
                        let a = s2.lock().unwrap().1.clone();
                        async move { Json(serde_json::Value::Array(a)) }
                    }),
                ),
        )
        .await;
        let c = Conn::new(Provider::Trello, normalize_url(Provider::Trello, "").unwrap(), Some("key".into()), "tok".into()).unwrap().with_api(f.url.clone());
        let fp1 = c.issue_status("b", "abc123", "#4").await.unwrap().fingerprint;
        st.lock().unwrap().0 = "2026-02-01T00:00:00Z".into();
        assert_eq!(c.issue_status("b", "abc123", "#4").await.unwrap().fingerprint, fp1, "unrelated activity");
        st.lock().unwrap().1.insert(0, json!({"id": "a2", "data": {"text": "still wrong"}, "memberCreator": {"fullName": "A"}, "date": "2026-02-02T00:00:00Z"}));
        assert_ne!(c.issue_status("b", "abc123", "#4").await.unwrap().fingerprint, fp1, "new comment");
    }

}

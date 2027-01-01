//! Local fake HTTP server for tests: records incoming requests (nothing goes to the real network).

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::Request;
use axum::middleware::Next;
use axum::response::Response;
use reqwest::Url;

#[derive(Debug, Clone)]
pub(crate) struct Hit {
    pub method: String,
    pub path: String,
    pub query: String,
    /// There was an `Authorization` or `PRIVATE-TOKEN` header
    pub authorized: bool,
    pub body: serde_json::Value,
}

pub(crate) struct Fake {
    pub url: Url,
    pub hits: Arc<Mutex<Vec<Hit>>>,
}

impl Fake {
    pub(crate) fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
    }
}

/// Binds `router` to `127.0.0.1:0`; writes every request to `hits`. Every fake server comes with the
/// GitHub permission endpoint (`with_gh_permissions`).
pub(crate) async fn serve(router: axum::Router) -> Fake {
    let router = with_gh_permissions(router);
    let hits: Arc<Mutex<Vec<Hit>>> = Arc::default();
    let h = hits.clone();
    let app = router.layer(axum::middleware::from_fn(move |req: Request<Body>, next: Next| {
        let h = h.clone();
        async move {
            let (parts, body) = req.into_parts();
            let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap_or_default();
            let hit = Hit {
                method: parts.method.to_string(),
                path: parts.uri.path().to_string(),
                query: parts.uri.query().unwrap_or_default().to_string(),
                authorized: parts.headers.contains_key("authorization") || parts.headers.contains_key("private-token"),
                body: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            };
            h.lock().unwrap().push(hit);
            let resp: Response = next.run(Request::from_parts(parts, Body::from(bytes))).await;
            resp
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Fake { url: Url::parse(&format!("http://{addr}")).unwrap(), hits }
}

/// Adds the permission endpoint to the fake GHE `o/r` repo: logins starting with `ro-` have read
/// permission, those starting with `gone-` get 404, all others have write permission
pub(crate) fn with_gh_permissions(r: axum::Router) -> axum::Router {
    use axum::extract::Path;
    r.route(
        "/api/v3/repos/o/r/collaborators/{login}/permission",
        axum::routing::get(|Path(login): Path<String>| async move {
            if login.starts_with("gone-") {
                return (axum::http::StatusCode::NOT_FOUND, axum::Json(serde_json::json!({"message": "Not Found"})));
            }
            // error paths: deny- 403, slow- 429, down- 503, odd- 422 (cannot be classified → unknown)
            for (pre, code) in [("deny-", 403), ("slow-", 429), ("down-", 503), ("odd-", 422)] {
                if login.starts_with(pre) {
                    return (axum::http::StatusCode::from_u16(code).unwrap(), axum::Json(serde_json::json!({"message": "x"})));
                }
            }
            let p = if login.starts_with("ro-") { "read" } else { "write" };
            (axum::http::StatusCode::OK, axum::Json(serde_json::json!({"permission": p})))
        }),
    )
}

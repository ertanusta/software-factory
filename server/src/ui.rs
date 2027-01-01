//! Serves the built UI (`web/` next to the binary in a release package). In a source checkout there is no
//! such folder and the UI runs from the vite dev server.

use std::path::Path;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use tower_http::services::{ServeDir, ServeFile};

/// Unknown paths get `index.html` (the UI has its own router), except `/api` and `/assets`: a missing file
/// there is a 404.
pub fn attach(app: Router, web: &Path) -> Router {
    let files = Router::new()
        .route("/api/{*rest}", axum::routing::any(|| async { StatusCode::NOT_FOUND }))
        .nest_service("/assets", ServeDir::new(web.join("assets")))
        .fallback_service(ServeDir::new(web).fallback(ServeFile::new(web.join("index.html"))))
        // After an update the browser must not keep using the old page
        .layer(axum::middleware::map_response(|mut r: Response| async {
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            r
        }));
    app.merge(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn serves_the_ui_without_hiding_missing_api_routes() {
        let d = tempfile::tempdir().unwrap();
        let web = d.path().join("web");
        std::fs::create_dir_all(web.join("assets")).unwrap();
        std::fs::write(web.join("index.html"), "INDEX").unwrap();
        std::fs::write(web.join("assets/a.js"), "JS").unwrap();
        std::fs::write(d.path().join("secret"), "SECRET").unwrap();
        let (api, _s, _d) = crate::jobs::routes::tests::test_app().await;
        let app = attach(api, &web);
        let get = |uri: &'static str| {
            let app = app.clone();
            async move {
                let r = app.oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
                let (st, cache) = (r.status().as_u16(), r.headers().get("cache-control").is_some());
                (st, cache, String::from_utf8_lossy(&r.into_body().collect().await.unwrap().to_bytes()).into_owned())
            }
        };
        for uri in ["/", "/projects/p1/jobs", "/settings"] {
            assert_eq!(get(uri).await, (200, true, "INDEX".into()), "{uri}");
        }
        assert_eq!(get("/assets/a.js").await.2, "JS");
        assert_eq!(get("/assets/old.js").await.0, 404);
        assert_eq!(get("/api/nope").await.0, 404);
        assert_eq!(get("/api/projects/p1/nope").await.0, 404);
        assert!(get("/api/projects").await.2.contains("\"p1\""));
        for uri in ["/../secret", "/%2e%2e/secret", "/assets/%2e%2e/%2e%2e/secret"] {
            assert!(!get(uri).await.2.contains("SECRET"), "{uri}");
        }
    }
}

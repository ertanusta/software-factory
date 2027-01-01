//! Guard for human decision endpoints: a permission decision, a quarantine decision (and later
//! guardrail approve/revert endpoints) must come only from the SF UI, i.e. from an allowed browser
//! origin. `guard_mutations` applies the same rule to every state-changing request outside
//! `/api/agent/*`; known non-browser callers (`sf` CLI admin commands and the memory hook) are listed
//! explicitly in `cli_exempt`.
//!
//! Remaining risk: any local process running under the same user id (UID), including an agent command
//! the user approved, can forge the `Origin`/`Sec-Fetch-Site` headers and read the CLI token file.
//! This guard stops agent-token, non-browser and ordinary calls; real isolation needs an OS sandbox
//! (awaiting the user's decision).

use std::sync::OnceLock;

use axum::extract::{FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;

static ALLOWED: OnceLock<Vec<String>> = OnceLock::new();
static CLI_TOKEN: OnceLock<String> = OnceLock::new();

/// Header the `sf` CLI sends for endpoints without an Origin
pub const CLI_HEADER: &str = "x-sf-cli";
/// CLI token file in the server data folder (0600). Neither its path nor its value goes into the
/// agent/slot environment.
pub const CLI_TOKEN_FILE: &str = "cli-token";

pub(crate) fn random_token() -> String {
    use ring::rand::SecureRandom;
    let mut b = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut b).expect("random number generation failed");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// At server start: a new token is generated on every start and written to `<data_dir>/cli-token` with
/// 0600 permissions (temp file + rename). File format: token on the first line, the server's port on
/// the second (`sf` sends the token only to the local server on this port).
pub fn init_cli_token(data_dir: &std::path::Path, port: u16) -> anyhow::Result<()> {
    let token = write_cli_token(data_dir, port)?;
    let _ = CLI_TOKEN.set(token);
    Ok(())
}

fn write_cli_token(data_dir: &std::path::Path, port: u16) -> anyhow::Result<String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = data_dir.join(CLI_TOKEN_FILE);
    let tmp = data_dir.join(format!("{CLI_TOKEN_FILE}.tmp"));
    let token = random_token();
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(format!("{token}\n{port}\n").as_bytes())?;
    drop(f);
    std::fs::rename(&tmp, &path)?;
    Ok(token)
}

/// Current CLI token (if not initialized, as in tests, random per process)
pub fn cli_token() -> &'static str {
    CLI_TOKEN.get_or_init(random_token)
}

/// Constant-time comparison
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn cli_token_ok(headers: &axum::http::HeaderMap) -> bool {
    headers.get(CLI_HEADER).is_some_and(|v| same(v.as_bytes(), cli_token().as_bytes()))
}

/// Allowed browser origins for state-changing requests: the SF UI (server port) and the vite dev server
/// (5173) on localhost / 127.0.0.1 / [::1]; extendable with `SF_ALLOWED_ORIGINS` (comma-separated).
/// No other local port (e.g. a slot app) is allowed.
pub fn allowed_origins(port: u16) -> Vec<String> {
    let mut out = vec![];
    for p in [port, 5173] {
        for h in ["localhost", "127.0.0.1", "[::1]"] {
            out.push(format!("http://{h}:{p}"));
        }
    }
    if let Ok(extra) = std::env::var("SF_ALLOWED_ORIGINS") {
        out.extend(extra.split(',').map(|o| o.trim().trim_end_matches('/').to_ascii_lowercase()).filter(|o| !o.is_empty()));
    }
    out
}

/// Called once with the port at server start; if not called (tests), the default port is 7171
pub fn init(port: u16) {
    let _ = ALLOWED.set(allowed_origins(port));
}

fn allowed() -> &'static [String] {
    ALLOWED.get_or_init(|| allowed_origins(7171))
}

/// Decision from headers: no agent token, `Origin` present and allowed, `Sec-Fetch-Site`, if present,
/// `same-origin`/`none`
pub fn check(headers: &axum::http::HeaderMap, allowed: &[String]) -> bool {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if headers.contains_key(header::AUTHORIZATION) {
        return false;
    }
    let Some(origin) = get(header::ORIGIN.as_str()) else { return false };
    if !allowed.contains(&origin.trim_end_matches('/').to_ascii_lowercase()) {
        return false;
    }
    !matches!(get("sec-fetch-site"), Some(site) if site != "same-origin" && site != "none")
}

/// The same decision for a GET that only the UI may make. A browser sends no `Origin` with a GET of its own
/// page, so the origin may also come from `Referer`; without either the request is refused, and
/// `Sec-Fetch-Site`, if present, must be `same-origin`.
fn check_read(headers: &axum::http::HeaderMap, allowed: &[String]) -> bool {
    let get = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    if headers.contains_key(header::AUTHORIZATION) {
        return false;
    }
    if headers.get("sec-fetch-site").is_some_and(|v| v.as_bytes() != b"same-origin") {
        return false;
    }
    let origin = match get(header::ORIGIN) {
        Some(o) => o.trim_end_matches('/').to_ascii_lowercase(),
        None => match get(header::REFERER).and_then(|r| reqwest::Url::parse(r).ok()) {
            Some(u) => u.origin().ascii_serialization(),
            None => return false,
        },
    };
    allowed.contains(&origin)
}

fn forbidden() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "forbidden", err_tr!("Bu karar yalnız arayüzden verilebilir", "This decision can only be made from the UI"))
}

/// State-changing endpoints that, outside the UI, only the `sf` CLI (admin commands and the memory
/// hook) may call: they require a valid CLI token (`X-SF-CLI`, `<data_dir>/cli-token`); a request
/// carrying an agent token is rejected here too. Agents can't run `sf` automatically and can't read the
/// data folder with Claude Code tools (`--disallowedTools`); for same-UID processes see the module note.
fn cli_exempt(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(
        seg.as_slice(),
        ["api", "memory-lint", "check"]
            | ["api", "projects", _, "jobs", _, "move" | "approve" | "answer"]
            | ["api", "projects", _, "slots", "assign"]
            | ["api", "projects", _, "slots", _, "release"]
    )
}

/// Every state-changing (POST/PUT/PATCH/DELETE) request outside `/api/agent/*` must come from the UI
pub async fn guard_mutations(req: Request, next: Next) -> Response {
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    if method.is_safe() || path.starts_with("/api/agent/") {
        return next.run(req).await;
    }
    let h = req.headers();
    let ok = check(h, allowed()) || (cli_exempt(&method, &path) && !h.contains_key(header::AUTHORIZATION) && cli_token_ok(h));
    if ok {
        next.run(req).await
    } else {
        tracing::warn!(%method, %path, "rejected a state-changing request from outside the UI");
        forbidden().into_response()
    }
}

/// Extractor for human decision endpoints: adding a `_human: HumanOnly` parameter to the handler is enough
pub struct HumanOnly;

impl<S: Send + Sync> FromRequestParts<S> for HumanOnly {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if check(&parts.headers, allowed()) {
            Ok(HumanOnly)
        } else {
            tracing::warn!(path = %parts.uri.path(), "human decision endpoint called by a non-browser request");
            Err(forbidden())
        }
    }
}

/// Like `HumanOnly`, for GET endpoints whose answer is meant for the user alone
pub struct HumanReader;

impl<S: Send + Sync> FromRequestParts<S> for HumanReader {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if check_read(&parts.headers, allowed()) { Ok(HumanReader) } else { Err(ApiError::new(StatusCode::FORBIDDEN, "forbidden", err_tr!("Bu bilgi yalnız arayüzden okunabilir", "This can only be read from the UI"))) }
    }
}

/// The `sf` binary's own client, for tests of what it gets from the server
#[cfg(test)]
#[allow(dead_code)]
#[path = "bin/sf/client.rs"]
pub(crate) mod sf_client;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::http::HeaderMap;

    /// Origin the tests send for a UI request
    pub(crate) const UI_ORIGIN: &str = "http://localhost:7171";

    fn h(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, v.parse().unwrap());
        }
        m
    }

    /// Raw POST (only with the given headers); returns the status code
    pub(crate) async fn post_with(app: &axum::Router, uri: &str, headers: &[(&str, &str)], body: serde_json::Value) -> StatusCode {
        use tower::ServiceExt;
        let mut req = axum::http::Request::builder().method("POST").uri(uri).header(header::CONTENT_TYPE, "application/json");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        app.clone().oneshot(req.body(axum::body::Body::from(body.to_string())).unwrap()).await.unwrap().status()
    }

    #[test]
    fn cli_exemptions_are_narrow() {
        assert!(cli_exempt(&Method::POST, "/api/projects/p1/jobs/j1/approve"));
        assert!(cli_exempt(&Method::POST, "/api/projects/p1/slots/a/release"));
        assert!(cli_exempt(&Method::POST, "/api/memory-lint/check"));
        assert!(!cli_exempt(&Method::POST, "/api/projects/p1/jobs/j1/start"));
        assert!(!cli_exempt(&Method::POST, "/api/projects/p1/jobs/j1/quarantine/q1"));
        assert!(!cli_exempt(&Method::POST, "/api/projects/p1/jobs/j1/permission"));
        assert!(!cli_exempt(&Method::PATCH, "/api/projects/p1"));
        assert!(!cli_exempt(&Method::DELETE, "/api/projects/p1/jobs/j1/approve"));
    }

    #[tokio::test]
    async fn every_mutation_outside_agent_api_needs_ui_origin() {
        use crate::jobs::routes::tests::test_app;
        let (app, _s, _d) = test_app().await;
        let patch = |headers: Vec<(&'static str, &'static str)>| {
            let app = app.clone();
            async move {
                use tower::ServiceExt;
                let mut req = axum::http::Request::builder().method("PATCH").uri("/api/projects/p1").header(header::CONTENT_TYPE, "application/json");
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                app.oneshot(req.body(axum::body::Body::from(r#"{"name":"renamed"}"#)).unwrap()).await.unwrap().status()
            }
        };
        assert_eq!(patch(vec![]).await, StatusCode::FORBIDDEN, "no Origin");
        assert_eq!(patch(vec![("origin", UI_ORIGIN), ("authorization", "Bearer t")]).await, StatusCode::FORBIDDEN, "agent token");
        assert_eq!(patch(vec![("origin", UI_ORIGIN)]).await, StatusCode::OK);
        // sf CLI admin command: requires a valid CLI token instead of Origin (no job → 404)
        let approve = "/api/projects/p1/jobs/nope/approve";
        let tok = cli_token();
        let body = serde_json::json!({});
        assert_eq!(post_with(&app, approve, &[], body.clone()).await, StatusCode::FORBIDDEN, "no token");
        assert_eq!(post_with(&app, approve, &[(CLI_HEADER, "wrong")], body.clone()).await, StatusCode::FORBIDDEN, "wrong token");
        assert_eq!(post_with(&app, approve, &[(CLI_HEADER, tok)], body.clone()).await, StatusCode::NOT_FOUND, "valid CLI token passes");
        assert_eq!(post_with(&app, approve, &[(CLI_HEADER, tok), ("authorization", "Bearer t")], body.clone()).await, StatusCode::FORBIDDEN);
        assert_eq!(post_with(&app, "/api/projects/p1/jobs/nope/start", &[(CLI_HEADER, tok)], body.clone()).await, StatusCode::FORBIDDEN, "token only for exempt routes");
        assert!(post_with(&app, "/api/memory-lint/check", &[(CLI_HEADER, tok)], serde_json::json!({"filePath": "/x/CLAUDE.md"})).await.is_success());
    }

    #[test]
    fn cli_token_file_is_private_and_rotates() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(CLI_TOKEN_FILE);
        std::fs::write(&path, "old").unwrap();
        let a = write_cli_token(d.path(), 7272).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{a}\n7272\n"));
        assert_eq!(a.len(), 64);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let b = write_cli_token(d.path(), 7272).unwrap();
        assert_ne!(a, b, "rotated at every start");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{b}\n7272\n"));
    }

    #[test]
    fn read_rules() {
        let a = allowed_origins(7171);
        let ok = |p: &[(&'static str, &str)]| check_read(&h(p), &a);
        let page = "http://localhost:7171/projects/p1/jobs?job=j1";
        assert!(ok(&[("referer", page), ("sec-fetch-site", "same-origin")]), "what a page sends with a GET");
        assert!(ok(&[("referer", page)]), "no Sec-Fetch-Site over plain http from another host");
        assert!(ok(&[("origin", UI_ORIGIN)]));
        assert!(!ok(&[]) && !ok(&[("sec-fetch-site", "same-origin")]), "no origin at all");
        assert!(!ok(&[("referer", "not a url")]) && !ok(&[("referer", "http://localhost:71710/")]) && !ok(&[("referer", "http://localhost:7171@evil.example/")]));
        assert!(!ok(&[("origin", "http://localhost:3000"), ("referer", page)]), "Origin decides if there is one");
        for site in ["same-site", "cross-site", "none"] {
            assert!(!ok(&[("referer", page), ("sec-fetch-site", site)]), "{site}");
        }
        assert!(!ok(&[("referer", page), ("authorization", "Bearer x")]), "agent token");
    }

    #[test]
    fn rules() {
        let a = allowed_origins(7171);
        assert!(check(&h(&[("origin", UI_ORIGIN)]), &a));
        assert!(check(&h(&[("origin", "http://127.0.0.1:5173/"), ("sec-fetch-site", "same-origin")]), &a));
        assert!(check(&h(&[("origin", UI_ORIGIN), ("sec-fetch-site", "none")]), &a));
        assert!(!check(&h(&[]), &a), "missing Origin");
        assert!(!check(&h(&[("origin", "http://localhost:3000")]), &a), "slot app port");
        assert!(!check(&h(&[("origin", UI_ORIGIN), ("authorization", "Bearer x")]), &a), "agent token");
        assert!(!check(&h(&[("origin", UI_ORIGIN), ("sec-fetch-site", "same-site")]), &a));
        assert!(!check(&h(&[("origin", UI_ORIGIN), ("sec-fetch-site", "cross-site")]), &a));
    }
}

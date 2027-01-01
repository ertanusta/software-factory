//! The test agent's `http` tool: a safe HTTP request to the slot app, by path only.
//! The target is always `http://localhost:<slot service port>`; the agent cannot set host/scheme/port.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const MAX_PATH: usize = 2048;
const MAX_HEADERS: usize = 20;
pub const MAX_REQUEST_BODY: usize = 1024 * 1024;
/// The response body is truncated after this many bytes
pub const MAX_RESPONSE_BODY: usize = 16 * 1024;
const MAX_RESPONSE_HEADERS: usize = 30;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpInput {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpOutput {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub truncated: bool,
    pub ms: u64,
}

fn bad_char(c: char) -> bool {
    c.is_whitespace() || c.is_control()
}

/// Validates the request before sending it; returns the valid method.
pub fn check(input: &HttpInput) -> Result<reqwest::Method, String> {
    let m = input.method.trim().to_ascii_uppercase();
    if !METHODS.contains(&m.as_str()) {
        return Err(format!("unsupported method: {} (use one of {})", input.method, METHODS.join(", ")));
    }
    let p = &input.path;
    if !p.starts_with('/') || p.starts_with("//") || p.contains("://") || p.chars().any(bad_char) || p.len() > MAX_PATH {
        return Err(format!("invalid path: pass a path such as /api/items?x=1 (no URL, spaces or control characters, at most {MAX_PATH} characters)"));
    }
    if input.headers.len() > MAX_HEADERS {
        return Err(format!("too many headers (at most {MAX_HEADERS})"));
    }
    for (k, v) in &input.headers {
        if k.eq_ignore_ascii_case("host") {
            return Err("the host header cannot be set".into());
        }
        if k.contains(['\r', '\n']) || v.contains(['\r', '\n']) || reqwest::header::HeaderName::from_bytes(k.as_bytes()).is_err() || reqwest::header::HeaderValue::from_str(v).is_err() {
            return Err(format!("invalid header: {k}"));
        }
    }
    if input.body.as_ref().is_some_and(|b| b.len() > MAX_REQUEST_BODY) {
        return Err(format!("request body too large (at most {} KiB)", MAX_REQUEST_BODY / 1024));
    }
    reqwest::Method::from_bytes(m.as_bytes()).map_err(|e| e.to_string())
}

fn clip_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Sends the request to `http://localhost:{port}{path}`; redirects are not followed.
pub async fn send(port: u32, input: HttpInput) -> anyhow::Result<HttpOutput> {
    let method = check(&input).map_err(anyhow::Error::msg)?;
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().timeout(TIMEOUT).build()?;
    let mut req = client.request(method, format!("http://localhost:{port}{}", input.path));
    for (k, v) in &input.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(b) = input.body {
        req = req.body(b);
    }
    let started = Instant::now();
    let mut res = req.send().await?;
    let status = res.status().as_u16();
    let headers = res
        .headers()
        .iter()
        .take(MAX_RESPONSE_HEADERS)
        .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect();
    let mut buf: Vec<u8> = vec![];
    let mut truncated = false;
    while let Some(chunk) = res.chunk().await? {
        buf.extend_from_slice(&chunk);
        if buf.len() > MAX_RESPONSE_BODY {
            truncated = true;
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let body = clip_utf8(&text, MAX_RESPONSE_BODY).to_string();
    truncated |= body.len() < text.len();
    Ok(HttpOutput { status, headers, body, truncated, ms: started.elapsed().as_millis() as u64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(method: &str, path: &str) -> HttpInput {
        HttpInput { method: method.into(), path: path.into(), service: None, headers: Default::default(), body: None }
    }

    #[test]
    fn check_rejects_bad_paths() {
        for p in ["http://evil", "//evil/x", "x", "/a b", "/a\r\nb", "/a\u{7f}", "/a://b", ""] {
            assert!(check(&input("GET", p)).is_err(), "{p:?}");
        }
        assert!(check(&input("GET", &format!("/{}", "a".repeat(2048)))).is_err());
        assert_eq!(check(&input("get", "/api?q=1")).unwrap(), reqwest::Method::GET);
    }

    #[test]
    fn check_rejects_bad_method_and_headers() {
        assert!(check(&input("TRACE", "/")).is_err());
        assert!(check(&input("CONNECT", "/")).is_err());
        let mut i = input("POST", "/");
        i.headers.insert("Host".into(), "evil".into());
        assert!(check(&i).is_err());
        let mut i = input("POST", "/");
        i.headers.insert("x-a".into(), "1\nx-b: 2".into());
        assert!(check(&i).is_err());
        let mut i = input("POST", "/");
        i.headers.insert("x a".into(), "1".into());
        assert!(check(&i).is_err());
        let mut i = input("POST", "/");
        i.body = Some("x".repeat(MAX_REQUEST_BODY + 1));
        assert!(check(&i).is_err());
        let mut i = input("POST", "/");
        i.headers.insert("content-type".into(), "application/json".into());
        i.body = Some("{}".into());
        assert!(check(&i).is_ok());
    }
}

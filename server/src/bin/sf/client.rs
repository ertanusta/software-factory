//! HTTP client to the server. Does not depend on the server crate's modules.

use std::time::Duration;

use serde_json::Value;

#[derive(Debug)]
pub enum CliError {
    /// Local validation error (exit code 1)
    Usage(String),
    /// The server returned an error (exit code 1)
    #[allow(dead_code)] // status is for detailed diagnostics later
    Api { status: u16, message: String },
    /// The server could not be reached (exit code 2)
    Unreachable(String),
    /// The command ran but the result is a failure (e.g. tests are red). The output is written to stdout as is,
    /// exit code 1.
    Failed(String),
}

impl CliError {
    pub fn exit_code(&self) -> i32 {
        match self {
            CliError::Usage(_) | CliError::Api { .. } | CliError::Failed(_) => 1,
            CliError::Unreachable(_) => 2,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            CliError::Usage(m) | CliError::Unreachable(m) | CliError::Failed(m) => m,
            CliError::Api { message, .. } => message,
        }
    }
}

pub struct Client {
    base: String,
    token: Option<String>,
    /// The server's CLI token (`X-SF-CLI`) for calls without an agent token (management / hook)
    cli: Option<String>,
    http: reqwest::blocking::Client,
}

/// Is the address loopback (the CLI token only goes to a local server)
fn loopback(base: &str) -> bool {
    reqwest::Url::parse(base).ok().and_then(|u| u.host_str().map(str::to_string)).is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1"))
}

/// Server endpoints that require the CLI token (same as `human::cli_exempt` on the server)
fn cli_route(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(
        seg.as_slice(),
        ["api", "memory-lint", "check"]
            | ["api", "projects", _, "jobs", _, "move" | "approve" | "answer"]
            | ["api", "projects", _, "slots", "assign"]
            | ["api", "projects", _, "slots", _, "release"]
    )
}

/// CLI token in the server's data folder and the server's port (`$SF_DATA_DIR` or `~/.softwarefactory`;
/// first line token, second line port); `None` if missing
fn read_cli_token() -> Option<(String, u16)> {
    let dir = std::env::var_os("SF_DATA_DIR").map(std::path::PathBuf::from).or_else(|| dirs::home_dir().map(|h| h.join(".softwarefactory")))?;
    parse_cli_token(&std::fs::read_to_string(dir.join("cli-token")).ok()?)
}

fn parse_cli_token(text: &str) -> Option<(String, u16)> {
    let mut lines = text.lines().map(str::trim);
    let token = lines.next().filter(|t| !t.is_empty())?.to_string();
    let port = lines.next()?.parse().ok()?;
    Some((token, port))
}

/// The token goes only to the server itself: loopback address and the port in the token file
fn token_target(base: &str, port: u16) -> bool {
    loopback(base) && reqwest::Url::parse(base).ok().and_then(|u| u.port_or_known_default()) == Some(port)
}

impl Client {
    pub fn new(base: &str, token: Option<String>) -> Self {
        // Redirects are not followed (so a request with the token is not carried to another address)
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("could not build HTTP client");
        Self { base: base.trim_end_matches('/').to_string(), token, cli: None, http }
    }

    /// Loads the server's CLI token for management and hook calls (when there is no agent token and only if
    /// the address is the SF server itself: loopback + the port in the token file)
    /// Was the CLI token loaded (for the hint on a management command error)
    pub fn has_cli_token(&self) -> bool {
        self.cli.is_some()
    }

    pub fn with_cli_token(mut self) -> Self {
        if self.token.is_none() {
            self.cli = read_cli_token().filter(|(_, port)| token_target(&self.base, *port)).map(|(t, _)| t);
        }
        self
    }

    pub fn get(&self, path: &str) -> Result<Value, CliError> {
        self.send(self.http.get(self.url(path)))
    }

    pub fn get_query(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, CliError> {
        self.send(self.http.get(self.url(path)).query(query))
    }

    pub fn post(&self, path: &str, body: Option<&Value>) -> Result<Value, CliError> {
        let req = self.with_cli(path, self.http.post(self.url(path)));
        self.send(match body {
            Some(b) => req.json(b),
            None => req,
        })
    }

    /// For long-running requests (tests): timeout of `secs` seconds instead of 30 s.
    pub fn post_slow(&self, path: &str, body: Option<&Value>, secs: u64) -> Result<Value, CliError> {
        let req = self.with_cli(path, self.http.post(self.url(path)).timeout(Duration::from_secs(secs)));
        self.send(match body {
            Some(b) => req.json(b),
            None => req,
        })
    }

    pub fn put(&self, path: &str, body: &Value) -> Result<Value, CliError> {
        self.send(self.http.put(self.url(path)).json(body))
    }

    /// The CLI token is added only to endpoints that require it (and only for a local server)
    fn with_cli(&self, path: &str, req: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        match &self.cli {
            Some(c) if cli_route(path) => req.header("X-SF-CLI", c),
            _ => req,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn send(&self, mut req: reqwest::blocking::RequestBuilder) -> Result<Value, CliError> {
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let res = req
            .send()
            .map_err(|_| CliError::Unreachable(format!("Software Factory server is not reachable at {}", self.base)))?;
        let status = res.status();
        let text = res.text().unwrap_or_default();
        if status.is_success() {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text).map_err(|e| CliError::Api { status: status.as_u16(), message: format!("invalid server response: {e}") });
        }
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        Err(CliError::Api { status: status.as_u16(), message })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_token_only_for_local_exempt_routes() {
        assert!(loopback("http://127.0.0.1:7171") && loopback("http://localhost:7171/") && loopback("http://[::1]:7171"));
        assert!(!loopback("http://example.com:7171") && !loopback("http://10.0.0.2:7171"));
        // only the port in the token file (the server itself), not the slot app's port
        assert!(token_target("http://127.0.0.1:7171", 7171) && token_target("http://localhost:7171/", 7171));
        assert!(!token_target("http://127.0.0.1:5110", 7171) && !token_target("http://example.com:7171", 7171) && !token_target("http://127.0.0.1", 7171));
        assert_eq!(parse_cli_token("abc\n7171\n"), Some(("abc".into(), 7171)));
        assert_eq!(parse_cli_token("abc"), None, "no port, no token");
        assert_eq!(parse_cli_token("\n7171"), None);
        assert!(cli_route("/api/projects/p1/jobs/j1/approve") && cli_route("/api/memory-lint/check") && cli_route("/api/projects/p/slots/a/release"));
        assert!(!cli_route("/api/projects/p1/jobs/j1/start") && !cli_route("/api/agent/done") && !cli_route("/api/projects/p1"));
    }

    #[test]
    fn unreachable_server_exit_code() {
        let err = Client::new("http://127.0.0.1:1", None).get("/api/agent/status").unwrap_err();
        assert!(matches!(err, CliError::Unreachable(_)));
        assert_eq!(err.exit_code(), 2);
        assert_eq!(err.message(), "Software Factory server is not reachable at http://127.0.0.1:1");
    }
}

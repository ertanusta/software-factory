//! External service integrations.
//!
//! - Code hosting: GitHub, GitLab, Bitbucket (cloud or self-hosted)
//! - Issue tracking: Jira, Trello, Azure DevOps
//!
//! Every provider offers the same three operations: verify the connection, list the scopes
//! (repo / project / board), fetch the open items in a scope. Outputs are converted to the
//! provider-independent `ExternalScope` / `ExternalItem` types.
//!
//! Tokens are kept in `secrets.json` (0600), not in the project record, and are never returned
//! to the frontend.

mod azure;
mod bitbucket;
mod github;
mod gitlab;
mod jira;
pub mod pr;
pub mod routes;
pub mod secrets;
#[cfg(test)]
pub(crate) mod testserver;
mod trello;

pub use pr::{IssueStatus, NewPr, Note, PrCheck, PrInfo, PrState, PrStatus, Trust, aggregate};

use std::sync::OnceLock;
use std::time::Duration;

use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use reqwest::{Method, RequestBuilder, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ApiError;

// ---------- model ----------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Github,
    Gitlab,
    Bitbucket,
    Jira,
    Trello,
    AzureDevops,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitlab => "GitLab",
            Self::Bitbucket => "Bitbucket",
            Self::Jira => "Jira",
            Self::Trello => "Trello",
            Self::AzureDevops => "Azure DevOps",
        }
    }
    /// Cloud address used when the address is left empty (required for those that can't be self-hosted)
    fn default_url(self) -> Option<&'static str> {
        match self {
            Self::Github => Some("https://github.com"),
            Self::Gitlab => Some("https://gitlab.com"),
            Self::Bitbucket => Some("https://bitbucket.org"),
            Self::Trello => Some("https://trello.com"),
            Self::Jira | Self::AzureDevops => None,
        }
    }
}

/// Repo (GitHub/GitLab/Bitbucket), project (Jira/Azure) or board (Trello)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalScope {
    pub id: String,
    pub name: String,
    pub url: Option<String>,
}

/// An item in the external service: issue, pull/merge request, card, work item
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalItem {
    pub id: String,
    /// Short key the user sees: "#12", "!7", "PRJ-42"
    pub key: String,
    pub title: String,
    /// "issue" | "pr" | "card" | Jira/Azure work item type ("Bug", "User Story"…)
    pub kind: String,
    pub status: Option<String>,
    /// Assignee; the author for PRs
    pub assignee: Option<String>,
    pub url: Option<String>,
    pub updated_at: Option<String>,
    pub scope: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    #[default]
    Unknown,
    Ok,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationStatus {
    pub state: CheckState,
    /// Account the token belongs to
    pub user: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

/// An integration linked to the project (without the token)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Integration {
    pub id: String,
    pub provider: Provider,
    pub name: String,
    /// Normalized service address (the organization's address if self-hosted)
    pub url: String,
    /// Email / username (Jira Cloud, Bitbucket Cloud) or API key (Trello)
    pub account: Option<String>,
    #[serde(default)]
    pub scopes: Vec<ExternalScope>,
    /// Last 4 characters of the token ("…a1b2")
    pub token_hint: Option<String>,
    /// The token goes over unencrypted http
    #[serde(default)]
    pub insecure: bool,
    #[serde(default)]
    pub status: IntegrationStatus,
    pub created_at: DateTime<Utc>,
}

pub fn token_hint(token: &str) -> String {
    let tail: String = token.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("…{tail}")
}

// ---------- address ----------

/// Validates and simplifies the address the user typed. https is assumed if there is no scheme;
/// user info, query and fragment are rejected; a trailing "/" is dropped.
pub fn normalize_url(provider: Provider, raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    let raw = if raw.is_empty() {
        provider
            .default_url()
            .ok_or_else(|| tr!("{} için sunucu adresi gerekli", "A server URL is required for {}", provider.label()))?
            .to_string()
    } else if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let mut url = Url::parse(&raw).map_err(|_| tr!("Geçersiz adres: {}", "Invalid URL: {}", raw))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(tr!("Adres http veya https olmalı", "URL must be http or https"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(tr!("Adreste sunucu yok", "URL has no host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(tr!("Kullanıcı adı/şifreyi adrese yazma; token alanını kullan", "Don't put credentials in the URL; use the token field"));
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_string();
    url.set_path(if path.is_empty() { "/" } else { &path });

    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    match provider {
        Provider::Trello if host != "trello.com" && host != "api.trello.com" => {
            return Err(tr!("Trello yalnızca trello.com üzerinde çalışır", "Trello only runs on trello.com"));
        }
        Provider::Trello => url = Url::parse("https://trello.com").expect("constant URL"),
        Provider::AzureDevops if host == "dev.azure.com" && url.path() == "/" => {
            return Err(tr!(
                "Azure DevOps adresi kuruluşu içermeli: https://dev.azure.com/kurulus",
                "Azure DevOps URL must include the organization: https://dev.azure.com/org"
            ));
        }
        _ => {}
    }
    Ok(url)
}

/// Is the token being sent over unencrypted http (except localhost)
pub fn is_insecure(url: &Url) -> bool {
    url.scheme() == "http" && !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Appends the path segment by segment; each is encoded separately (scope ids can't leak into the path).
pub(crate) fn at(base: &Url, segments: &[&str]) -> Url {
    let mut u = base.clone();
    {
        let mut p = u.path_segments_mut().expect("http URL");
        p.pop_if_empty();
        for s in segments {
            p.push(s);
        }
    }
    u
}

pub(crate) fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_ascii_lowercase()
}

/// `page` query value of the `rel="last"` address in the `Link` header
pub(crate) fn last_page(link: &str) -> Option<usize> {
    link.split(',').find(|part| part.contains(r#"rel="last""#)).and_then(|part| {
        let url = part.split(['<', '>']).nth(1)?;
        Url::parse(url).ok()?.query_pairs().find(|(k, _)| k == "page")?.1.parse().ok()
    })
}

// ---------- errors ----------

#[derive(Debug)]
pub enum ProviderError {
    Unreachable(String),
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Redirect(Option<String>),
    Status(u16, String),
    BadResponse(String),
    Invalid(String),
}

impl ProviderError {
    pub fn message(&self, provider: Provider) -> String {
        let p = provider.label();
        match self {
            Self::Unreachable(e) => tr!("{} sunucusuna ulaşılamadı: {}", "Could not reach {}: {}", p, e),
            Self::Unauthorized => tr!("{} token'ı reddetti; token veya hesap bilgisi hatalı ya da süresi dolmuş", "{} rejected the token; it is wrong or expired", p),
            Self::Forbidden => tr!("Token'ın bu işlem için yetkisi yok ({})", "The token lacks permission for this ({})", p),
            Self::NotFound => tr!("{} adresinde beklenen API bulunamadı; adresi kontrol et", "Expected {} API not found; check the URL", p),
            Self::RateLimited => tr!("{} istek sınırına takıldı; biraz sonra tekrar dene", "{} rate limit hit; try again shortly", p),
            Self::Redirect(Some(to)) => tr!("Adres başka bir yere yönlendiriyor: {}", "The URL redirects to {}", to),
            Self::Redirect(None) => tr!("Adres başka bir yere yönlendiriyor", "The URL redirects elsewhere"),
            Self::Status(code, body) => tr!("{} HTTP {} döndü: {}", "{} returned HTTP {}: {}", p, code, body),
            Self::BadResponse(e) => tr!("{} beklenmeyen yanıt verdi: {}", "{} sent an unexpected response: {}", p, e),
            Self::Invalid(e) => e.clone(),
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Self::Unreachable(_) => "upstream_unreachable",
            Self::Unauthorized => "upstream_unauthorized",
            Self::Forbidden => "upstream_forbidden",
            Self::NotFound => "upstream_not_found",
            Self::RateLimited => "upstream_rate_limited",
            Self::Redirect(_) => "upstream_redirect",
            Self::Status(..) | Self::BadResponse(_) => "upstream_error",
            Self::Invalid(_) => "invalid",
        }
    }

    pub fn into_api(self, provider: Provider) -> ApiError {
        let status = if matches!(self, Self::Invalid(_)) { StatusCode::UNPROCESSABLE_ENTITY } else { StatusCode::BAD_GATEWAY };
        ApiError::new(status, self.code(), self.message(provider))
    }
}

pub type PResult<T> = Result<T, ProviderError>;

// ---------- connection ----------

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            // Redirects are not followed: a token in a custom header (like PRIVATE-TOKEN) must not reach another
            // server
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(25))
            .user_agent(concat!("SoftwareFactory/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP client")
    })
}

const MAX_BODY: usize = 16 * 1024 * 1024;

/// An integration's connection, built with its credentials
pub struct Conn {
    pub provider: Provider,
    pub base: Url,
    pub account: Option<String>,
    token: String,
    /// Tests only: address used instead of the cloud provider's fixed API root
    pub api_override: Option<Url>,
}

/// Upper bound on the PR file list (fallback for memory distill)
pub const MAX_PR_FILES: usize = 300;

impl Conn {
    pub fn new(provider: Provider, base: Url, account: Option<String>, token: String) -> PResult<Self> {
        let account = account.map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
        if token.trim().is_empty() {
            return Err(ProviderError::Invalid(tr!("Token gerekli", "A token is required")));
        }
        if provider == Provider::Trello && account.is_none() {
            return Err(ProviderError::Invalid(tr!("Trello için API key gerekli", "Trello needs an API key")));
        }
        Ok(Self { provider, base, account, token: token.trim().to_string(), api_override: None })
    }

    /// In tests, points the cloud API root at the fake server
    #[cfg(test)]
    pub(crate) fn with_api(mut self, u: Url) -> Self {
        self.api_override = Some(u);
        self
    }

    /// The provider's API root: the test override if there is one
    pub(crate) fn root(&self, default: Url) -> Url {
        self.api_override.clone().unwrap_or(default)
    }

    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        let rb = http().request(method, url).header("Accept", "application/json");
        match self.provider {
            Provider::Github => rb
                .bearer_auth(&self.token)
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28"),
            Provider::Gitlab => rb.header("PRIVATE-TOKEN", &self.token),
            // Email + API token (Basic) in the cloud; Bearer on a server / with an access token
            Provider::Bitbucket | Provider::Jira => match &self.account {
                Some(a) => rb.basic_auth(a, Some(&self.token)),
                None => rb.bearer_auth(&self.token),
            },
            // Send the token in a header, not the address: query strings end up in logs
            Provider::Trello => rb.header(
                "Authorization",
                format!(r#"OAuth oauth_consumer_key="{}", oauth_token="{}""#, self.account.as_deref().unwrap_or_default(), self.token),
            ),
            // Return 401 for an invalid PAT instead of redirecting to the sign-in page
            Provider::AzureDevops => rb.basic_auth("", Some(&self.token)).header("X-TFS-FedAuthRedirect", "Suppress"),
        }
    }

    async fn send(&self, rb: RequestBuilder) -> PResult<Vec<u8>> {
        Ok(self.send_with_link(rb).await?.0)
    }

    /// Body + `Link` header (for paging)
    async fn send_with_link(&self, rb: RequestBuilder) -> PResult<(Vec<u8>, Option<String>)> {
        let resp = rb.send().await.map_err(|e| {
            let msg = if e.is_timeout() {
                tr!("zaman aşımı", "timed out")
            } else if e.is_connect() {
                tr!("bağlantı kurulamadı", "connection failed")
            } else {
                e.to_string()
            };
            ProviderError::Unreachable(msg)
        })?;
        let status = resp.status();
        if status.is_redirection() {
            let to = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
            // Redirect to a sign-in page = credentials rejected
            let lower = to.as_deref().unwrap_or_default().to_ascii_lowercase();
            if ["signin", "login", "/auth"].iter().any(|k| lower.contains(k)) {
                return Err(ProviderError::Unauthorized);
            }
            return Err(ProviderError::Redirect(to.map(|t| t.split(['?', '#']).next().unwrap_or_default().to_string())));
        }
        // Azure DevOps returns 203 + a sign-in page for an invalid PAT
        if status == StatusCode::NON_AUTHORITATIVE_INFORMATION {
            return Err(ProviderError::Unauthorized);
        }
        let link = resp.headers().get("link").and_then(|v| v.to_str().ok()).map(str::to_string);
        let body = resp.bytes().await.map_err(|e| ProviderError::Unreachable(e.to_string()))?;
        if body.len() > MAX_BODY {
            return Err(ProviderError::BadResponse(tr!("yanıt çok büyük", "response too large")));
        }
        match status.as_u16() {
            200..=299 => Ok((body.to_vec(), link)),
            401 => Err(ProviderError::Unauthorized),
            403 => Err(ProviderError::Forbidden),
            404 => Err(ProviderError::NotFound),
            429 => Err(ProviderError::RateLimited),
            code => {
                let text: String = String::from_utf8_lossy(&body).chars().take(200).collect();
                Err(ProviderError::Status(code, text.trim().to_string()))
            }
        }
    }

    async fn json(&self, rb: RequestBuilder) -> PResult<Value> {
        let body = self.send(rb).await?;
        serde_json::from_slice(&body).map_err(|_| {
            // An HTML sign-in page etc. usually means a wrong address or invalid credentials
            if body.trim_ascii_start().starts_with(b"<") {
                ProviderError::BadResponse(tr!("JSON yerine HTML geldi; adres veya token hatalı olabilir", "got HTML instead of JSON; the URL or token may be wrong"))
            } else {
                ProviderError::BadResponse(tr!("JSON çözülemedi", "could not parse JSON"))
            }
        })
    }

    pub(crate) async fn get(&self, url: Url, query: &[(&str, &str)]) -> PResult<Value> {
        self.json(self.request(Method::GET, url).query(query)).await
    }

    /// GET + last page number from the `Link: rel="last"` header (only the number is read; the address
    /// isn't followed)
    pub(crate) async fn get_last_page(&self, url: Url, query: &[(&str, &str)]) -> PResult<(Value, Option<usize>)> {
        let (body, link) = self.send_with_link(self.request(Method::GET, url).query(query)).await?;
        let v = serde_json::from_slice(&body).map_err(|_| ProviderError::BadResponse(tr!("JSON çözülemedi", "could not parse JSON")))?;
        Ok((v, link.as_deref().and_then(last_page)))
    }

    pub(crate) async fn get_text(&self, url: Url) -> PResult<String> {
        let body = self.send(self.request(Method::GET, url)).await?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    pub(crate) async fn post(&self, url: Url, query: &[(&str, &str)], body: &Value) -> PResult<Value> {
        self.json(self.request(Method::POST, url).query(query).json(body)).await
    }

    /// This provider doesn't support PRs
    pub(crate) fn no_prs<T>(&self) -> PResult<T> {
        let p = self.provider.label();
        Err(ProviderError::Invalid(tr!("{} pull request desteklemiyor", "{} does not support pull requests", p)))
    }

    /// Open `source` → `target` PR (if any)
    pub async fn find_pr(&self, scope: &str, source: &str, target: &str) -> PResult<Option<PrInfo>> {
        match self.provider {
            Provider::Github => github::find_pr(self, scope, source, target).await,
            Provider::Gitlab => gitlab::find_pr(self, scope, source, target).await,
            Provider::Bitbucket => bitbucket::find_pr(self, scope, source, target).await,
            Provider::AzureDevops => azure::find_pr(self, scope, source, target).await,
            Provider::Jira | Provider::Trello => self.no_prs(),
        }
    }

    pub async fn open_pr(&self, p: &NewPr<'_>) -> PResult<PrInfo> {
        match self.provider {
            Provider::Github => github::open_pr(self, p).await,
            Provider::Gitlab => gitlab::open_pr(self, p).await,
            Provider::Bitbucket => bitbucket::open_pr(self, p).await,
            Provider::AzureDevops => azure::open_pr(self, p).await,
            Provider::Jira | Provider::Trello => self.no_prs(),
        }
    }

    /// Merged PR numbers, newest first, at most `limit`
    pub async fn merged_prs(&self, scope: &str, limit: usize) -> PResult<Vec<u64>> {
        let mut v = match self.provider {
            Provider::Github => github::merged_prs(self, scope, limit).await,
            Provider::Gitlab => gitlab::merged_prs(self, scope, limit).await,
            Provider::Bitbucket => bitbucket::merged_prs(self, scope, limit).await,
            Provider::AzureDevops => azure::merged_prs(self, scope, limit).await,
            Provider::Jira | Provider::Trello => self.no_prs(),
        }?;
        // A record shifting between pages can arrive twice
        let mut seen = std::collections::HashSet::new();
        v.retain(|n| seen.insert(*n));
        v.truncate(limit);
        Ok(v)
    }

    /// All review texts and comments of a merged PR
    pub async fn pr_history(&self, scope: &str, number: u64) -> PResult<pr::PrHistory> {
        let read = match self.provider {
            Provider::Github => return github::pr_history(self, scope, number).await,
            Provider::Gitlab => gitlab::pr_read(self, scope, number).await,
            Provider::Bitbucket => bitbucket::pr_read(self, scope, number, &PrCheck::default()).await,
            Provider::AzureDevops => azure::pr_read(self, scope, number).await,
            Provider::Jira | Provider::Trello => self.no_prs(),
        }?;
        // With these providers a review decision carries no text; the text is in comments
        Ok(pr::PrHistory { reviews: read.reviews.into_iter().map(|r| (r, pr::Trust::Unknown)).collect(), comments: read.notes })
    }

    pub async fn pr_text(&self, scope: &str, number: u64) -> PResult<pr::PrText> {
        match self.provider {
            Provider::Github => github::pr_text(self, scope, number).await,
            Provider::Gitlab => gitlab::pr_text(self, scope, number).await,
            Provider::Bitbucket => bitbucket::pr_text(self, scope, number).await,
            Provider::AzureDevops => azure::pr_text(self, scope, number).await,
            Provider::Jira | Provider::Trello => self.no_prs(),
        }
    }

    /// Files changed by the PR (sorted, unique, at most `MAX_PR_FILES`)
    pub async fn pr_files(&self, scope: &str, number: u64) -> PResult<Vec<String>> {
        let mut v = match self.provider {
            Provider::Github => github::pr_files(self, scope, number).await,
            Provider::Gitlab => gitlab::pr_files(self, scope, number).await,
            Provider::Bitbucket => bitbucket::pr_files(self, scope, number).await,
            Provider::AzureDevops => azure::pr_files(self, scope, number).await,
            Provider::Jira | Provider::Trello => self.no_prs(),
        }?;
        v.retain(|p| !p.trim().is_empty());
        v.sort();
        v.dedup();
        v.truncate(MAX_PR_FILES);
        Ok(v)
    }

    /// Reads the single record to link as an external record (a PR/MR can't be linked)
    pub async fn issue(&self, scope: &str, item_id: &str, key: &str) -> PResult<ExternalItem> {
        match self.provider {
            Provider::Github => github::issue(self, scope, key).await,
            Provider::Gitlab => gitlab::issue(self, scope, key).await,
            Provider::Jira => jira::issue(self, scope, key).await,
            Provider::AzureDevops => azure::issue(self, scope, item_id).await,
            Provider::Trello => trello::issue(self, scope, item_id).await,
            Provider::Bitbucket => Err(bitbucket_issue_invalid()),
        }
    }

    /// Status and latest comments of the external record
    pub async fn issue_status(&self, scope: &str, item_id: &str, key: &str) -> PResult<IssueStatus> {
        match self.provider {
            Provider::Github => github::issue_status(self, scope, key).await,
            Provider::Gitlab => gitlab::issue_status(self, scope, key).await,
            Provider::Jira => jira::issue_status(self, key).await,
            Provider::AzureDevops => azure::issue_status(self, scope, item_id).await,
            Provider::Trello => trello::issue_status(self, item_id).await,
            Provider::Bitbucket => Err(bitbucket_issue_invalid()),
        }
    }

    /// PR status; reviews timed before `chk.since` (SF's last push), and, on tip mismatch, approvals and
    /// untimed approvals in the push-time snapshot don't count (`pr::counted`)
    pub async fn pr_status(&self, scope: &str, number: u64, chk: &PrCheck<'_>) -> PResult<PrStatus> {
        match self.provider {
            Provider::Github => github::pr_status(self, scope, number, chk).await,
            Provider::Gitlab => gitlab::pr_read(self, scope, number).await.map(|r| r.status(chk)),
            Provider::Bitbucket => bitbucket::pr_read(self, scope, number, chk).await.map(|r| r.status(chk)),
            Provider::AzureDevops => azure::pr_read(self, scope, number).await.map(|r| r.status(chk)),
            Provider::Jira | Provider::Trello => self.no_prs(),
        }
    }

    // ---------- dispatch by provider ----------

    /// Returns who the token belongs to; error if the credentials are wrong.
    pub async fn verify(&self) -> PResult<String> {
        match self.provider {
            Provider::Github => github::verify(self).await,
            Provider::Gitlab => gitlab::verify(self).await,
            Provider::Bitbucket => bitbucket::verify(self).await,
            Provider::Jira => jira::verify(self).await,
            Provider::Trello => trello::verify(self).await,
            Provider::AzureDevops => azure::verify(self).await,
        }
    }

    pub async fn scopes(&self) -> PResult<Vec<ExternalScope>> {
        match self.provider {
            Provider::Github => github::scopes(self).await,
            Provider::Gitlab => gitlab::scopes(self).await,
            Provider::Bitbucket => bitbucket::scopes(self).await,
            Provider::Jira => jira::scopes(self).await,
            Provider::Trello => trello::scopes(self).await,
            Provider::AzureDevops => azure::scopes(self).await,
        }
    }

    pub async fn items(&self, scope: &ExternalScope) -> PResult<Vec<ExternalItem>> {
        let mut items = match self.provider {
            Provider::Github => github::items(self, scope).await,
            Provider::Gitlab => gitlab::items(self, scope).await,
            Provider::Bitbucket => bitbucket::items(self, scope).await,
            Provider::Jira => jira::items(self, scope).await,
            Provider::Trello => trello::items(self, scope).await,
            Provider::AzureDevops => azure::items(self, scope).await,
        }?;
        items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(items)
    }
}

/// Max pages to read of the merged PR list
const MAX_MERGED_PAGES: usize = 10;

/// Connection with the stored credentials of the project's integration (else a clear error in the UI
/// language)
pub(crate) async fn conn_for(secrets: &secrets::Secrets, project: &crate::model::Project, iid: &str) -> Result<(Integration, Conn), ProviderError> {
    let i = project
        .integrations
        .iter()
        .find(|i| i.id == iid)
        .cloned()
        .ok_or_else(|| ProviderError::Invalid(tr!("Entegrasyon bulunamadı", "Integration not found")))?;
    let token = secrets
        .get(iid)
        .await
        .ok_or_else(|| ProviderError::Invalid(tr!("Bu entegrasyonun token'ı yok; yeniden gir", "This integration has no token; enter it again")))?;
    let base = normalize_url(i.provider, &i.url).map_err(ProviderError::Invalid)?;
    let conn = Conn::new(i.provider, base, i.account.clone(), token)?;
    Ok((i, conn))
}

/// Validates and simplifies the repo links in project settings
pub fn validate_repo_links(project: &crate::model::Project, links: Vec<crate::model::RepoLink>) -> Result<Vec<crate::model::RepoLink>, String> {
    let mut out: Vec<crate::model::RepoLink> = vec![];
    for mut l in links {
        let repo = l.repo.clone();
        if !project.git.repos.iter().any(|r| r.rel_path == l.repo) {
            return Err(tr!("Depo bulunamadı: {repo}", "Repository not found: {repo}"));
        }
        if out.iter().any(|o| o.repo == l.repo) {
            return Err(tr!("Bir depo için tek bağlantı seçilebilir: {repo}", "Only one connection per repository: {repo}"));
        }
        let Some(i) = project.integrations.iter().find(|i| i.id == l.integration_id) else {
            return Err(tr!("Entegrasyon bulunamadı", "Integration not found"));
        };
        if !matches!(i.provider, Provider::Github | Provider::Gitlab | Provider::Bitbucket | Provider::AzureDevops) {
            let p = i.provider.label();
            return Err(tr!("{p} depo bağlantısı olarak kullanılamaz", "{p} cannot be used as a repository connection"));
        }
        l.scope = l.scope.trim().trim_matches('/').to_string();
        let scope = l.scope.clone();
        let bad = || tr!("Geçersiz kapsam: '{scope}'", "Invalid scope: '{scope}'");
        if l.scope.is_empty() || l.scope.len() > 300 {
            return Err(bad());
        }
        let ok = match i.provider {
            Provider::Gitlab => l.scope.contains('/') && l.scope.split('/').all(|p| check_id(p).is_ok()),
            _ => split_pair(&l.scope).is_ok(),
        };
        if !ok {
            return Err(bad());
        }
        out.push(l);
    }
    Ok(out)
}

fn bitbucket_issue_invalid() -> ProviderError {
    ProviderError::Invalid(tr!("Bitbucket kayıtları dış kayıt olarak desteklenmiyor", "Bitbucket items are not supported as external items"))
}

pub(crate) fn pr_not_linkable() -> ProviderError {
    ProviderError::Invalid(tr!("Bu bir pull request; dış kayıt olarak bağlanamaz", "This is a pull request; it cannot be linked as an external item"))
}

/// "#12" / "!7" / "12" → 12
pub(crate) fn key_number(key: &str) -> PResult<String> {
    let n = key.trim().trim_start_matches(['#', '!']);
    if n.is_empty() || n.len() > 12 || !n.chars().all(|c| c.is_ascii_digit()) {
        return Err(ProviderError::Invalid(tr!("Geçersiz kayıt anahtarı: {}", "Invalid item key: {}", key)));
    }
    Ok(n.to_string())
}

// ---------- JSON helpers ----------

/// Takes the value at a path of the form `/a/b` as text (numbers are converted to text too)
pub(crate) fn s(v: &Value, ptr: &str) -> Option<String> {
    match v.pointer(ptr)? {
        Value::String(x) if !x.is_empty() => Some(x.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn arr<'a>(v: &'a Value, ptr: &str) -> &'a [Value] {
    v.pointer(ptr).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Converts epoch milliseconds to RFC3339 (Bitbucket Server)
pub(crate) fn ms_to_rfc3339(v: &Value, ptr: &str) -> Option<String> {
    v.pointer(ptr).and_then(Value::as_i64).and_then(DateTime::<Utc>::from_timestamp_millis).map(|d| d.to_rfc3339())
}

/// Id to be used as a path segment: can't be empty, "." or ".."
pub(crate) fn check_id(id: &str) -> PResult<&str> {
    if id.is_empty() || id == "." || id == ".." || id.len() > 300 {
        return Err(ProviderError::Invalid(tr!("Geçersiz kapsam: {}", "Invalid scope: {}", id)));
    }
    Ok(id)
}

/// Splits a scope id of the form "owner/repo"
pub(crate) fn split_pair(id: &str) -> PResult<(&str, &str)> {
    id.split_once('/')
        .filter(|(a, b)| check_id(a).is_ok() && check_id(b).is_ok() && !b.contains('/'))
        .ok_or_else(|| ProviderError::Invalid(tr!("Kapsam 'sahip/depo' biçiminde olmalı: {}", "Scope must look like 'owner/repo': {}", id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_urls() {
        let u = normalize_url(Provider::Github, "").unwrap();
        assert_eq!(u.as_str(), "https://github.com/");
        let u = normalize_url(Provider::Gitlab, "git.acme.local/").unwrap();
        assert_eq!(u.as_str(), "https://git.acme.local/");
        let u = normalize_url(Provider::Jira, "https://acme.atlassian.net/jira/?x=1#y").unwrap();
        assert_eq!(u.as_str(), "https://acme.atlassian.net/jira");
        assert!(normalize_url(Provider::Jira, "").is_err());
        assert!(normalize_url(Provider::Github, "ftp://x").is_err());
        assert!(normalize_url(Provider::Github, "https://u:p@github.com").is_err());
        assert!(normalize_url(Provider::AzureDevops, "https://dev.azure.com").is_err());
        assert!(normalize_url(Provider::AzureDevops, "https://dev.azure.com/acme").is_ok());
        assert!(normalize_url(Provider::Trello, "https://evil.example").is_err());
        assert!(is_insecure(&normalize_url(Provider::Gitlab, "http://git.acme.local").unwrap()));
        assert!(!is_insecure(&normalize_url(Provider::Gitlab, "http://localhost:8080").unwrap()));
    }

    #[test]
    fn path_segments_are_encoded() {
        let base = Url::parse("https://api.github.com").unwrap();
        let u = at(&base, &["repos", "a", "../../user", "issues"]);
        assert_eq!(u.path(), "/repos/a/..%2F..%2Fuser/issues");
        assert!(split_pair("a/b/c").is_err());
        assert!(split_pair("../x").is_err());
        assert!(check_id("..").is_err());
        assert_eq!(split_pair("org/repo").unwrap(), ("org", "repo"));
    }

    #[tokio::test]
    async fn bitbucket_issue_is_invalid() {
        let c = Conn::new(Provider::Bitbucket, normalize_url(Provider::Bitbucket, "").unwrap(), None, "t".into()).unwrap();
        assert!(matches!(c.issue("w/r", "1", "#1").await, Err(ProviderError::Invalid(_))));
        assert!(matches!(c.issue_status("w/r", "1", "#1").await, Err(ProviderError::Invalid(_))));
    }

    #[test]
    fn fingerprint_changes_on_new_comment() {
        let n = |id: &str, at: &str| Note { id: id.into(), ..Note::new(Some("a".into()), Some("b".into()), pr::ts(Some(at.into()))) };
        let a = pr::issue_status("Rejected".into(), vec![n("1", "2026-01-01T00:00:00Z")]);
        let b = pr::issue_status("Rejected".into(), vec![n("1", "2026-01-01T00:00:00Z")]);
        let c = pr::issue_status("Rejected".into(), vec![n("1", "2026-01-01T00:00:00Z"), n("2", "2026-01-02T00:00:00Z")]);
        let d = pr::issue_status("Approved".into(), vec![n("1", "2026-01-01T00:00:00Z")]);
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_ne!(a.fingerprint, c.fingerprint);
        assert_ne!(a.fingerprint, d.fingerprint);
    }


    #[test]
    fn hint_shows_only_tail() {
        assert_eq!(token_hint("ghp_abcdef1234"), "…1234");
    }
}

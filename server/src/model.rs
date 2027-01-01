//! Data model matching `web/src/api/types.ts` one to one.
//! Field names are camelCase in JSON.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeInfo {
    pub home: String,
    pub suggested_root: Option<String>,
    pub separator: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_git: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirListing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommit {
    pub hash: String,
    pub message: String,
    pub author: String,
    pub date: String,
}

/// A git repo. A project folder can contain more than one repo (e.g. 6 separate repos under one
/// folder).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoInfo {
    /// Path relative to the project folder. "." = project root (or the repo containing it)
    pub rel_path: String,
    pub name: String,
    /// Real root of the repo (absolute path)
    pub root: String,
    pub branch: Option<String>,
    pub remote_name: Option<String>,
    pub remote_url: Option<String>,
    pub last_commit: Option<GitCommit>,
    pub dirty: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathInspection {
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
    pub writable: bool,
    pub is_empty: bool,
    pub repos: Vec<RepoInfo>,
    pub existing_project_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum GitLinkSource {
    AutoDetected,
    Initialized,
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectGit {
    pub linked: bool,
    pub source: Option<GitLinkSource>,
    pub repos: Vec<RepoInfo>,
    pub scanned_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AnalysisStatus {
    #[default]
    Idle,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityItem {
    pub at: DateTime<Utc>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubProject {
    pub name: String,
    pub path: String,
    pub role: String,
    #[serde(default)]
    pub stack: Vec<String>,
    pub description: String,
    /// The subproject's own document, relative to the project root (e.g. `.claude/subprojects/api.md`)
    #[serde(default)]
    pub doc_path: Option<String>,
}

/// Relation between subprojects (e.g. web → api: REST calls)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Relation {
    pub from: String,
    pub to: String,
    /// api, shared-package, database, message-queue, build …
    pub kind: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    pub status: AnalysisStatus,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// The agent's latest steps (like "reading README.md"), newest last
    #[serde(default)]
    pub activity: Vec<ActivityItem>,
    /// "single" | "multi"
    pub layout: Option<String>,
    pub summary: Option<String>,
    #[serde(default)]
    pub stack: Vec<String>,
    #[serde(default)]
    pub subprojects: Vec<SubProject>,
    #[serde(default)]
    pub relations: Vec<Relation>,
    /// Slot working setup suggested by the analysis (commands, env, database)
    #[serde(default)]
    pub workspace: Option<crate::workspace::WorkspaceSuggestion>,
    /// Was the suggestion applied to slot settings automatically (not applied if the user changed the slots
    /// by hand)
    #[serde(default)]
    pub workspace_applied: bool,
    pub doc_path: Option<String>,
    /// Start of the analysis that wrote the current documents
    #[serde(default)]
    pub documented_at: Option<DateTime<Utc>>,
    /// Finished jobs whose work was not in the project folder when the current documents were written, so the
    /// documents do not know them
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmerged_jobs: Vec<String>,
    /// While an automatic refresh runs: the result it replaces, put back if it fails or the server stops
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Box<Analysis>>,
    pub error: Option<String>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
}

/// Token usage of an agent run
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl TokenUsage {
    pub fn add(&mut self, o: &TokenUsage) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }

    /// What was added after `base`
    pub fn since(&self, base: &TokenUsage) -> TokenUsage {
        TokenUsage {
            input: self.input.saturating_sub(base.input),
            output: self.output.saturating_sub(base.output),
            cache_read: self.cache_read.saturating_sub(base.cache_read),
            cache_write: self.cache_write.saturating_sub(base.cache_write),
        }
    }

    pub fn is_zero(&self) -> bool {
        self.input == 0 && self.output == 0 && self.cache_read == 0 && self.cache_write == 0
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RunKind {
    Analysis,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RunStatus {
    Queued,
    Running,
    Done,
    Failed,
}

/// Every running / waiting / finished agent process in the project. The dashboard is fed from these.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub kind: RunKind,
    pub title: String,
    pub status: RunStatus,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub queued_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<u64>,
    pub cost_usd: Option<f64>,
    pub usage: Option<TokenUsage>,
    pub error: Option<String>,
}

/// Limit of the kept process history
pub const MAX_RUNS: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub created_at: DateTime<Utc>,
    pub git: ProjectGit,
    #[serde(default)]
    pub analysis: Analysis,
    #[serde(default)]
    pub runs: Vec<Run>,
    /// GitHub/GitLab/Bitbucket and Jira/Trello/Azure DevOps connections (tokens are kept separately)
    #[serde(default)]
    pub integrations: Vec<crate::integrations::Integration>,
    /// Parallel development slots (each one a worktree)
    #[serde(default)]
    pub slots: crate::workspace::SlotSettings,
    /// Model and effort per stage
    #[serde(default = "crate::workspace::default_agents")]
    pub agents: Vec<crate::workspace::StepModel>,
    /// Did the user save the slot settings by hand; if so the analysis suggestion is not applied
    /// automatically
    #[serde(default)]
    pub slots_customized: bool,
    /// Pipeline settings (stage transitions, task mode, question wait time, key prefix)
    #[serde(default)]
    pub pipeline: crate::jobs::model::PipelineSettings,
    /// Repo connection used to open/follow PRs, per repo
    #[serde(default)]
    pub repo_links: Vec<RepoLink>,
    /// Were old model ids migrated once; after that an old model picked by the user is kept
    #[serde(default)]
    pub models_migrated: bool,
}

/// Repo connection of a repo (GitHub/GitLab/Bitbucket/Azure integration + scope)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RepoLink {
    /// `RepoInfo.rel_path`
    pub repo: String,
    pub integration_id: String,
    /// GitHub/Bitbucket `owner/repo`, GitLab full path, Azure `project/repo`
    pub scope: String,
}

/// An entry in the repo configuration (server internal only)
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConfigEntry {
    pub key: String,
    pub value: String,
}

impl ConfigEntry {
    /// Fingerprint of the entry: `HMAC-SHA256(installation key, key \0 value)`. The key is random per
    /// installation and stays in the secret store; low entropy values cannot be guessed from the
    /// fingerprint.
    pub fn fingerprint(&self, hmac_key: &[u8]) -> String {
        let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, hmac_key);
        let mut ctx = ring::hmac::Context::with_key(&k);
        ctx.update(self.key.as_bytes());
        ctx.update(&[0]);
        ctx.update(self.value.as_bytes());
        ctx.sign().as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Executable entry (`core.sshCommand`, credential helper): never masked
    pub fn is_executable(&self) -> bool {
        let k = self.key.to_ascii_lowercase();
        k == "core.sshcommand" || (k.starts_with("credential.") && k.ends_with(".helper"))
    }

    /// Key to show on screen (user:password in the URL masked)
    pub fn display_key(&self) -> String {
        mask_secrets(&self.key).0
    }

    /// Value to show on screen: an executable value in full, secret parts masked in the others
    pub fn display_value(&self) -> String {
        if self.is_executable() { self.value.clone() } else { mask_secrets(&self.value).0 }
    }

    /// Was anything hidden in the display
    pub fn is_masked(&self) -> bool {
        mask_secrets(&self.key).1 || (!self.is_executable() && mask_secrets(&self.value).1)
    }
}

/// An approved entry: masked key (for display only) + fingerprint
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedEntry {
    pub key: String,
    pub fingerprint: String,
}

impl ApprovedEntry {
    pub fn of(e: &ConfigEntry, hmac_key: &[u8]) -> Self {
        ApprovedEntry { key: e.display_key(), fingerprint: e.fingerprint(hmac_key) }
    }
}

/// Approved remote connection settings of a repo (all the entries at approval time). Stored in the
/// secret store (`secrets.json`, 0600), not in the project record; not part of project responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteApproval {
    pub entries: Vec<ApprovedEntry>,
    pub approved_at: DateTime<Utc>,
}

/// Secret part that may be masked: only this strict character set. A part containing shell syntax (`$`,
/// backtick, `|`, `(`, `;` …) is not hidden, it is shown as is (a command that will run must not be
/// concealed).
fn maskable(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '='))
}

/// For URL user info: the strict set + `:` (user:password separator) and `%` (encoding)
fn maskable_userinfo(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=' | ':' | '%'))
}

/// Masks the parts that may be secret: `user:password@` in a URL and inline values like `password=`,
/// `token=`, `secret=` (quoted values up to the matching closing quote). Only a part matching the
/// strict character set is masked. Returned bool: was anything hidden.
pub fn mask_secrets(s: &str) -> (String, bool) {
    let mut any = false;
    // 1) URL user info: up to the last "@" between "://" and the next "/" (or space/quote)
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail.find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'').unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) if maskable_userinfo(&authority[..at]) => {
                out.push_str("***");
                out.push_str(&authority[at..]);
                any = true;
            }
            _ => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    // 2) Inline secret values
    const NAMES: [&str; 8] = ["password", "passwd", "pass", "pwd", "token", "secret", "apikey", "api_key"];
    let lower = out.to_ascii_lowercase();
    let bytes = out.as_bytes();
    let mut masked = String::with_capacity(out.len());
    let mut i = 0;
    while i < out.len() {
        let starts_word = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let hit = starts_word
            .then(|| NAMES.iter().flat_map(|n| [format!("{n}="), format!("{n}:")]).find(|p| lower[i..].starts_with(p.as_str())).map(|p| p.len()))
            .flatten();
        let Some(len) = hit else {
            let ch = out[i..].chars().next().unwrap();
            masked.push(ch);
            i += ch.len_utf8();
            continue;
        };
        masked.push_str(&out[i..i + len]);
        let mut j = i + len;
        // space after the separator (e.g. "password: x")
        while j < out.len() && bytes[j] == b' ' {
            masked.push(' ');
            j += 1;
        }
        if j < out.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
            // Quoted value: up to the matching closing quote (`\` escape in double quotes)
            let q = bytes[j];
            let mut k = j + 1;
            let mut close = None;
            while k < out.len() {
                if q == b'"' && bytes[k] == b'\\' {
                    k += 2;
                    continue;
                }
                if bytes[k] == q {
                    close = Some(k);
                    break;
                }
                k += 1;
            }
            match close {
                Some(c) if maskable(&out[j + 1..c]) => {
                    masked.push(q as char);
                    masked.push_str("***");
                    masked.push(q as char);
                    any = true;
                    i = c + 1;
                }
                Some(c) => {
                    masked.push_str(&out[j..=c]);
                    i = c + 1;
                }
                None => {
                    masked.push_str(&out[j..]);
                    i = out.len();
                }
            }
            continue;
        }
        let start = j;
        while j < out.len() && !matches!(bytes[j], b' ' | b'\t' | b'\n' | b'&' | b';') {
            j += 1;
        }
        let token = &out[start..j];
        if maskable(token) {
            masked.push_str("***");
            any = true;
        } else {
            masked.push_str(token);
        }
        i = j;
    }
    (masked, any)
}

impl Project {
    pub fn run_mut(&mut self, id: &str) -> Option<&mut Run> {
        self.runs.iter_mut().find(|r| r.id == id)
    }

    pub fn push_run(&mut self, run: Run) {
        self.runs.push(run);
        if self.runs.len() > MAX_RUNS {
            let n = self.runs.len() - MAX_RUNS;
            self.runs.drain(..n);
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum CreateProjectInput {
    #[serde(rename_all = "camelCase")]
    Open { path: String, name: Option<String> },
    #[serde(rename_all = "camelCase")]
    Create { parent_path: String, name: String, init_git: bool },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProjectInput {
    pub name: Option<String>,
    pub git_linked: Option<bool>,
    pub slots: Option<crate::workspace::SlotSettings>,
    pub agents: Option<Vec<crate::workspace::StepModel>>,
    pub pipeline: Option<crate::jobs::model::PipelineSettings>,
    pub repo_links: Option<Vec<RepoLink>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_project_has_no_links_or_approvals() {
        let p: Project = serde_json::from_value(serde_json::json!({
            "id": "p", "name": "n", "path": "/x", "createdAt": "2026-01-01T00:00:00Z",
            "git": { "linked": false, "source": null, "repos": [], "scannedAt": null }
        }))
        .unwrap();
        assert!(p.repo_links.is_empty());
    }
}

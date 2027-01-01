//! Skill import from a URL. A Claude Code skill is a folder (`SKILL.md` +
//! helper files), usually shared on GitHub; this module downloads that folder and writes it to the
//! project's `.claude/skills/<name>/` directory. The global `~/.claude` is not used.
//!
//! Supported addresses:
//! - `github.com/<owner>/<repo>` and `.../tree/<ref>/<folder>`: the folder (or the skills under it)
//! - `github.com/.../blob/<ref>/<path>/SKILL.md`: that skill's folder
//! - a single `SKILL.md` at `raw.githubusercontent.com/...` or another https address
//!
//! If the folder holds more than one skill, nothing is written and the candidate list is returned.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::claude_files::{self, ClaudeFile, WriteMode};

const MAX_FILES: usize = 100;
const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_CANDIDATES: usize = 200;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub name: String,
    pub path: String,
    pub url: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ImportResult {
    #[serde(rename_all = "camelCase")]
    Imported { name: String, files: Vec<ClaudeFile>, skipped: Vec<String>, source: String },
    /// The address holds more than one skill; the user must pick one
    Choose { candidates: Vec<Candidate> },
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SkillExists(pub String);

#[derive(Debug, PartialEq, Eq)]
struct GithubRef {
    owner: String,
    repo: String,
    /// Branch/tag/commit; HEAD (default branch) if not given
    git_ref: String,
    path: String,
    /// blob address: points to a single file
    blob: bool,
}

/// DNS that resolves only to public internet addresses: local network, loopback and
/// link-local addresses are filtered out (SSRF). Redirects also go through this resolver.
struct PublicOnly;

fn is_public(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified() || v.is_broadcast()
                || v.is_multicast() || v.is_documentation()
                || o[0] == 0 || (o[0] == 100 && (64..128).contains(&o[1])) || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) || o[0] >= 240)
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let seg = v.segments()[0];
            !(v.is_loopback() || v.is_unspecified() || v.is_multicast() || (seg & 0xfe00) == 0xfc00 || (seg & 0xffc0) == 0xfe80)
        }
    }
}

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| is_public(a.ip())).collect();
            if addrs.is_empty() {
                return Err(tr!("{host} genel bir adrese çözümlenmiyor", "{host} does not resolve to a public address").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .dns_resolver(std::sync::Arc::new(PublicOnly))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::custom(|a| {
                // Redirects to literal IP addresses do not go through DNS; check them separately
                let bad = a.url().scheme() != "https"
                    || a.url().host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()).is_some_and(|ip| !is_public(ip));
                if bad || a.previous().len() > 5 { a.stop() } else { a.follow() }
            }))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("SoftwareFactory/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .build()
            .expect("HTTP client")
    })
}

fn parse_github(url: &str) -> Option<GithubRef> {
    let u = reqwest::Url::parse(url).ok()?;
    let segs: Vec<String> = u.path_segments()?.filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
    match u.host_str()? {
        "github.com" | "www.github.com" => {
            let (owner, repo) = (segs.first()?.clone(), segs.get(1)?.trim_end_matches(".git").to_string());
            match segs.get(2).map(String::as_str) {
                None => Some(GithubRef { owner, repo, git_ref: "HEAD".into(), path: String::new(), blob: false }),
                Some(kind @ ("tree" | "blob")) => Some(GithubRef {
                    owner,
                    repo,
                    git_ref: segs.get(3)?.clone(),
                    path: segs[4..].join("/"),
                    blob: kind == "blob",
                }),
                _ => None,
            }
        }
        "raw.githubusercontent.com" if segs.len() >= 4 => Some(GithubRef {
            owner: segs[0].clone(),
            repo: segs[1].clone(),
            git_ref: segs[2].clone(),
            path: segs[3..].join("/"),
            blob: true,
        }),
        _ => None,
    }
}

fn github_token() -> Option<String> {
    std::env::var("SF_GITHUB_TOKEN").or_else(|_| std::env::var("GITHUB_TOKEN")).ok().filter(|t| !t.is_empty())
}

async fn get(url: &str, api: bool) -> anyhow::Result<reqwest::Response> {
    let mut req = client().get(url);
    if api {
        req = req.header("Accept", "application/vnd.github+json");
        if let Some(t) = github_token() {
            req = req.bearer_auth(t);
        }
    }
    let res = req.send().await.with_context(|| tr!("{url} adresine ulaşılamadı", "Could not reach {url}"))?;
    let status = res.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        bail!(tr!("Bulunamadı (404). Depo özel olabilir ya da adres hatalı.", "Not found (404). The repository may be private or the URL is wrong."));
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        bail!(tr!(
            "GitHub istek sınırına takıldı. SF_GITHUB_TOKEN ortam değişkeniyle bir token verin.",
            "Hit the GitHub rate limit. Provide a token via the SF_GITHUB_TOKEN environment variable."
        ));
    }
    anyhow::ensure!(status.is_success(), "{}", tr!("İstek başarısız: {status}", "Request failed: {status}"));
    Ok(res)
}

async fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    let res = get(url, false).await?;
    if res.content_length().is_some_and(|n| n > MAX_FILE_BYTES) {
        bail!(tr!("Dosya çok büyük (en fazla 512 KB)", "File is too large (max 512 KB)"));
    }
    let bytes = res.bytes().await?;
    anyhow::ensure!(bytes.len() as u64 <= MAX_FILE_BYTES, "{}", tr!("Dosya çok büyük (en fazla 512 KB)", "File is too large (max 512 KB)"));
    Ok(bytes.to_vec())
}

/// `name:` in the SKILL.md frontmatter
fn frontmatter_name(content: &str) -> Option<String> {
    let rest = content.strip_prefix("---\n").or_else(|| content.strip_prefix("---\r\n"))?;
    let end = rest.find("\n---")?;
    rest[..end].lines().find_map(|l| l.strip_prefix("name:")).map(|v| v.trim().trim_matches(['"', '\'']).to_string())
}

/// Skill folder name: a-z 0-9 - _ (at most 64)
fn to_slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(64).collect()
}

fn pick_name(override_name: Option<&str>, skill_md: &[u8], fallback: &str) -> anyhow::Result<String> {
    let from_md = frontmatter_name(&String::from_utf8_lossy(skill_md));
    let name = [override_name.map(str::to_string), from_md, Some(fallback.to_string())]
        .into_iter()
        .flatten()
        .map(|n| to_slug(&n))
        .find(|n| !n.is_empty())
        .unwrap_or_default();
    anyhow::ensure!(!name.is_empty(), "{}", tr!("Skill adı belirlenemedi; bir ad girin", "Could not determine a skill name; enter one"));
    Ok(name)
}

fn skill_rel(name: &str, file: &str) -> String {
    format!(".claude/skills/{name}/{file}")
}

/// Prepares the target folder: error if it exists and must not be overwritten; otherwise deletes the old one.
fn prepare(root: &Path, name: &str, overwrite: bool) -> anyhow::Result<()> {
    let exists = std::fs::symlink_metadata(root.join(".claude/skills").join(name)).is_ok();
    if exists {
        if !overwrite {
            bail!(SkillExists(tr!("'{name}' adında bir skill zaten var", "A skill named '{name}' already exists")));
        }
        claude_files::delete_skill(root, name)?;
    }
    Ok(())
}

pub async fn import(root: &Path, url: &str, name: Option<&str>, overwrite: bool) -> anyhow::Result<ImportResult> {
    let url = url.trim();
    anyhow::ensure!(url.starts_with("https://"), "{}", tr!("Adres https:// ile başlamalı", "The URL must start with https://"));
    // Literal IP addresses do not go through the DNS resolver; no requests to the local network
    let parsed = reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!(tr!("Geçersiz adres", "Invalid URL")))?;
    if let Some(ip) = parsed.host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()) {
        anyhow::ensure!(is_public(ip), "{}", tr!("Yerel ağ adreslerinden skill indirilemez", "Skills cannot be downloaded from local network addresses"));
    }
    match parse_github(url) {
        Some(gh) => import_github(root, gh, url, name, overwrite).await,
        None => import_single(root, url, name, overwrite).await,
    }
}

/// Non-GitHub address: a single SKILL.md
async fn import_single(root: &Path, url: &str, name: Option<&str>, overwrite: bool) -> anyhow::Result<ImportResult> {
    let body = download(url).await?;
    let text = String::from_utf8(body).map_err(|_| anyhow::anyhow!(tr!("Adres metin dosyası döndürmedi", "The URL did not return a text file")))?;
    anyhow::ensure!(
        text.trim_start().starts_with("---"),
        "{}",
        tr!("Bu bir SKILL.md değil (frontmatter yok). Bir GitHub klasör adresi ya da SKILL.md adresi verin.", "This is not a SKILL.md (no frontmatter). Give a GitHub folder URL or a SKILL.md URL.")
    );
    let fallback = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.path_segments().and_then(|mut s| s.rfind(|x| !x.is_empty() && *x != "SKILL.md").map(str::to_string)))
        .unwrap_or_default();
    let fallback = fallback.trim_end_matches(".md");
    let name = pick_name(name, text.as_bytes(), fallback)?;
    let root = root.to_path_buf();
    let url = url.to_string();
    tokio::task::spawn_blocking(move || {
        prepare(&root, &name, overwrite)?;
        let f = claude_files::write(&root, &skill_rel(&name, "SKILL.md"), &text, WriteMode::Create)?;
        Ok(ImportResult::Imported { name, files: vec![f], skipped: vec![], source: url })
    })
    .await?
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
}

async fn import_github(root: &Path, gh: GithubRef, url: &str, name: Option<&str>, overwrite: bool) -> anyhow::Result<ImportResult> {
    let GithubRef { owner, repo, git_ref, path, blob } = gh;
    let raw = |p: &str| format!("https://raw.githubusercontent.com/{owner}/{repo}/{git_ref}/{p}");

    // Single file (blob): if it is SKILL.md take its folder, otherwise use that file as SKILL.md
    let mut dir = path.trim_matches('/').to_string();
    if blob {
        match dir.rsplit_once('/') {
            Some((parent, "SKILL.md")) => dir = parent.to_string(),
            None if dir == "SKILL.md" => dir = String::new(),
            _ => return import_single(root, &raw(&dir), name, overwrite).await,
        }
    }

    let tree_url = format!("https://api.github.com/repos/{owner}/{repo}/git/trees/{git_ref}?recursive=1");
    let tree: Value = get(&tree_url, true).await?.json().await?;
    let entries: Vec<TreeEntry> = serde_json::from_value(tree.get("tree").cloned().unwrap_or_default())?;
    let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };

    // If the target folder has no SKILL.md, the skills under it become candidates
    let has_skill = entries.iter().any(|e| e.kind == "blob" && e.path == format!("{prefix}SKILL.md"));
    if !has_skill {
        let mut cands: Vec<Candidate> = entries
            .iter()
            .filter(|e| e.kind == "blob" && e.path.starts_with(&prefix) && e.path.ends_with("/SKILL.md"))
            .filter_map(|e| {
                let d = e.path.trim_end_matches("/SKILL.md");
                let n = d.rsplit('/').next()?.to_string();
                Some(Candidate { name: n, path: d.to_string(), url: format!("https://github.com/{owner}/{repo}/tree/{git_ref}/{d}") })
            })
            .take(MAX_CANDIDATES)
            .collect();
        cands.sort_by(|a, b| a.path.cmp(&b.path));
        return match cands.len() {
            0 => bail!(tr!("Bu adreste SKILL.md bulunamadı", "No SKILL.md found at this URL")),
            1 => {
                let next = GithubRef { owner, repo, git_ref, path: cands.remove(0).path, blob: false };
                Box::pin(import_github(root, next, url, name, overwrite)).await
            }
            _ => Ok(ImportResult::Choose { candidates: cands }),
        };
    }

    // Files in the folder: allowed paths, size and count limits
    let mut files = vec![];
    let mut skipped = vec![];
    for e in entries.iter().filter(|e| e.kind == "blob" && e.path.starts_with(&prefix)) {
        let rel = &e.path[prefix.len()..];
        let ok = claude_files::classify(&skill_rel("x", rel)).is_some()
            && e.size.unwrap_or(0) <= MAX_FILE_BYTES
            && files.len() < MAX_FILES;
        if ok { files.push(rel.to_string()) } else { skipped.push(rel.to_string()) }
    }

    let skill_md = download(&raw(&format!("{prefix}SKILL.md"))).await?;
    let fallback = if dir.is_empty() { repo.clone() } else { dir.rsplit('/').next().unwrap_or(&dir).to_string() };
    let name = pick_name(name, &skill_md, &fallback)?;

    // Download everything first, then write: no half skill left behind
    let mut contents = vec![];
    for f in &files {
        let bytes = if f == "SKILL.md" { skill_md.clone() } else { download(&raw(&format!("{prefix}{f}"))).await? };
        contents.push((f.clone(), bytes));
    }
    let root = root.to_path_buf();
    let source = url.to_string();
    tokio::task::spawn_blocking(move || {
        prepare(&root, &name, overwrite)?;
        let mut written = vec![];
        for (f, bytes) in contents {
            written.push(claude_files::write_bytes(&root, &skill_rel(&name, &f), &bytes, WriteMode::Create)?);
        }
        Ok(ImportResult::Imported { name, files: written, skipped, source })
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_urls() {
        let t = parse_github("https://github.com/anthropics/skills/tree/main/skills/pdf").unwrap();
        assert_eq!((t.owner.as_str(), t.repo.as_str(), t.git_ref.as_str(), t.path.as_str(), t.blob), ("anthropics", "skills", "main", "skills/pdf", false));
        let r = parse_github("https://github.com/o/r.git").unwrap();
        assert_eq!((r.git_ref.as_str(), r.path.as_str()), ("HEAD", ""));
        let b = parse_github("https://github.com/o/r/blob/v1/a/SKILL.md").unwrap();
        assert!(b.blob);
        let raw = parse_github("https://raw.githubusercontent.com/o/r/main/x/SKILL.md").unwrap();
        assert_eq!(raw.path, "x/SKILL.md");
        assert!(parse_github("https://github.com/o/r/issues/3").is_none());
        assert!(parse_github("https://example.com/SKILL.md").is_none());
    }

    #[test]
    fn private_addresses_rejected() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.1.1", "169.254.169.254", "172.16.0.1", "::1", "fd00::1", "fe80::1", "::ffff:127.0.0.1", "100.64.0.1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_public("140.82.112.3".parse().unwrap()));
    }

    #[tokio::test]
    async fn localhost_url_is_refused() {
        let root = std::env::temp_dir();
        assert!(import(&root, "https://127.0.0.1/SKILL.md", None, false).await.is_err());
        assert!(import(&root, "https://localhost/SKILL.md", None, false).await.is_err());
    }

    #[test]
    fn names() {
        assert_eq!(frontmatter_name("---\nname: \"PDF Tools\"\ndescription: x\n---\n").as_deref(), Some("PDF Tools"));
        assert_eq!(pick_name(None, b"---\nname: PDF Tools\n---\n", "x").unwrap(), "pdf-tools");
        assert_eq!(pick_name(Some("Mine"), b"", "x").unwrap(), "mine");
        assert_eq!(pick_name(None, b"# no fm", "fallback").unwrap(), "fallback");
    }
}

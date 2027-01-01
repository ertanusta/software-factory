//! Open PR node: pushes the job's branch in every repo and opens a PR with the repo connection's API
//! (uses an open PR if there is one). A repo without changes is skipped (§5.3, §9.1, §9.3).

use std::path::Path;

use super::NodeOutput;
use super::merge::{Fail, Guard, fetch_base, is_ancestor, slot_tip};
use crate::git::{NeedsApproval, RemoteTrust, UntrustedPath, git_out, git_remote};
use crate::integrations::secrets::Secrets;
use crate::integrations::{NewPr, PrCheck, ProviderError, conn_for};
use crate::jobs::model::{Job, PrRef, Stage, TaskState};
use crate::model::{Project, RepoInfo};
use crate::slots::worktree;

/// Upper limit of the PR body (bytes)
const MAX_BODY_BYTES: usize = 60_000;

/// Result of one repo
enum Step {
    /// No change in this repo
    Skipped(String),
    Opened(String, PrRef),
}

/// Repo-level error: if `block` the job stops, otherwise failed
struct RepoFail {
    msg: String,
    block: bool,
}

impl From<Fail> for RepoFail {
    fn from(f: Fail) -> Self {
        RepoFail { msg: f.detail, block: f.block }
    }
}

fn fail(msg: String) -> RepoFail {
    RepoFail { msg, block: false }
}

fn block(msg: String) -> RepoFail {
    RepoFail { msg, block: true }
}

pub async fn run(project: &Project, secrets: &Secrets, job: &Job, slot_id: &str, target_branch: &str, draft: bool, guard: Guard<'_>) -> NodeOutput {
    if project.git.repos.is_empty() {
        return super::failed(tr!("Proje bir git deposuna bağlı değil", "The project is not linked to a git repository"), vec![]);
    }
    let branch = job.branch.clone().unwrap_or_else(|| worktree::branch_name(&job.key));
    let title = format!("{}: {}", job.key, job.title);
    let body = pr_body(job);
    let mut lines = vec![];
    let mut prs = vec![];
    for (repo, (_, dir)) in project.git.repos.iter().zip(worktree::repo_dirs(project, slot_id)) {
        let prev = job.prs.iter().find(|p| p.repo == repo.rel_path);
        let ctx = RepoCtx { project, secrets, repo, dir: &dir, branch: &branch, target_branch, title: &title, body: &body, draft, guard, prev };
        match open_repo(&ctx).await {
            Ok(Step::Skipped(line)) => lines.push(line),
            Ok(Step::Opened(line, pr)) => {
                lines.push(line);
                prs.push(pr);
            }
            Err(f) => {
                let mut out = if f.block {
                    super::blocked(f.msg, vec![])
                } else {
                    lines.push(f.msg.clone());
                    super::failed_with_report(lines.join("\n"), vec![f.msg], vec![])
                };
                // PRs opened in earlier repos really were opened: still written to the job
                out.prs = prs;
                return out;
            }
        }
    }
    if prs.is_empty() {
        let mut out = super::passed(lines.join("\n"), vec![tr!("PR açılacak değişiklik yok", "No changes to open a PR for")]);
        out.prs = prs;
        return out;
    }
    let mut out = super::passed(lines.join("\n"), vec![]);
    out.prs = prs;
    out
}

struct RepoCtx<'a> {
    project: &'a Project,
    secrets: &'a Secrets,
    repo: &'a RepoInfo,
    dir: &'a Path,
    branch: &'a str,
    target_branch: &'a str,
    title: &'a str,
    body: &'a str,
    draft: bool,
    guard: Guard<'a>,
    /// PR record of this repo left from the previous run
    prev: Option<&'a PrRef>,
}

/// Transient provider error (network, rate limit, 5xx): retried inside the node after a short wait
fn transient(e: &ProviderError) -> bool {
    matches!(e, ProviderError::Unreachable(_) | ProviderError::RateLimited) || matches!(e, ProviderError::Status(c, _) if *c >= 500)
}

const API_ATTEMPTS: u32 = 3;
#[cfg(not(test))]
const API_BACKOFF_MS: u64 = 2000;
#[cfg(test)]
const API_BACKOFF_MS: u64 = 10;

/// At most `API_ATTEMPTS` attempts on transient errors (increasing wait), other errors return at once
async fn retry<T, F, Fut>(mut f: F) -> Result<T, ProviderError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ProviderError>>,
{
    let mut attempt = 1;
    loop {
        match f().await {
            Err(e) if transient(&e) && attempt < API_ATTEMPTS => {
                tokio::time::sleep(std::time::Duration::from_millis(API_BACKOFF_MS * u64::from(attempt))).await;
                attempt += 1;
            }
            r => return r,
        }
    }
}

/// Can development fix the push rejection (remote branch advanced / conflict): failed; credentials,
/// permission, protected branch, network etc. are not fixed by development: the job stops
fn push_fixable(stderr: &str) -> bool {
    let e = stderr.to_ascii_lowercase();
    e.contains("non-fast-forward") || e.contains("fetch first") || e.contains("conflict") || e.contains("stale info")
}

async fn open_repo(c: &RepoCtx<'_>) -> Result<Step, RepoFail> {
    let (repo, dir, branch) = (c.repo, c.dir, c.branch);
    let name = &repo.name;
    let root = Path::new(&repo.root);
    let t = if c.target_branch.is_empty() {
        worktree::default_branch(root, repo).await.map_err(|e| fail(format!("{name}: {e:#}")))?
    } else {
        c.target_branch.to_string()
    };
    let no_remote = || block(tr!("{name}: uzak depo yok, PR açılamaz", "{name}: no remote repository, cannot open a PR"));
    let remote = repo.remote_name.clone().ok_or_else(no_remote)?;
    if !dir.join(".git").exists() {
        return Err(fail(tr!("{name}: slotta worktree yok", "{name}: no worktree in the slot")));
    }
    if git_out(dir, &["remote", "get-url", &remote]).await.is_err() {
        return Err(no_remote());
    }
    let tip = slot_tip(dir, name, branch).await?;
    let trust = RemoteTrust::load(c.secrets, c.project, repo).await.map_err(|e| fail(format!("{name}: {e:#}")))?;
    let base = fetch_base(dir, name, &t, &remote, true, &trust).await?;
    if is_ancestor(dir, &tip, &base).await {
        return Ok(Step::Skipped(tr!("{name}: değişiklik yok", "{name}: no changes")));
    }
    let Some(link) = c.project.repo_links.iter().find(|l| l.repo == repo.rel_path) else {
        return Err(block(tr!("{name}: depo bağlantısı seçilmemiş (Ayarlar > Git)", "{name}: no repository connection selected (Settings > Git)")));
    };
    let provider = c.project.integrations.iter().find(|i| i.id == link.integration_id).map(|i| i.provider);
    let (integration, conn) = conn_for(c.secrets, c.project, &link.integration_id).await.map_err(|e| {
        let msg = match provider {
            Some(p) => e.message(p),
            None => tr!("Entegrasyon bulunamadı", "Integration not found"),
        };
        block(format!("{name}: {msg}"))
    })?;
    let p = integration.provider;
    if !(c.guard)().await {
        return Err(fail(tr!("{name}: iş artık bu adımda çalışmıyor; push yapılmadı", "{name}: the job is no longer running this step; nothing was pushed")));
    }
    let spec = format!("{tip}:refs/heads/{branch}");
    if let Err(e) = git_remote(dir, &trust, &["push", "-q", "--no-recurse-submodules", &remote, &spec]).await {
        if e.downcast_ref::<NeedsApproval>().is_some() || e.downcast_ref::<UntrustedPath>().is_some() {
            return Err(Fail::remote(name, &e, String::new()).into());
        }
        let msg = tr!("{name}: push reddedildi: {e:#}", "{name}: push rejected: {e:#}");
        return Err(if push_fixable(&format!("{e:#}")) { fail(msg) } else { block(msg) });
    }
    let pushed_now = chrono::Utc::now();
    // Provider errors are not fixed by development (address, token, permission, network): if transient ones
    // persist after retries too, the job stops
    let api_err = |e: ProviderError| block(format!("{name}: {}", e.message(p)));
    let (info, line) = match retry(|| conn.find_pr(&link.scope, branch, &t)).await.map_err(api_err)? {
        Some(info) => {
            let (n, url) = (info.number, info.url.clone());
            (info, tr!("{name}: mevcut PR #{n} güncellendi — {url}", "{name}: updated existing PR #{n} — {url}"))
        }
        None => {
            let new = NewPr { scope: &link.scope, source: branch, target: &t, title: c.title, body: c.body, draft: c.draft };
            let info = retry(|| conn.open_pr(&new)).await.map_err(api_err)?;
            let (n, url) = (info.number, info.url.clone());
            (info, tr!("{name}: PR #{n} açıldı — {url}", "{name}: opened PR #{n} — {url}"))
        }
    };
    // If the tip did not change (same commit on the same PR in the same repo/target branch), the push time and
    // approver snapshot are kept: approvals are not dropped on a rerun. If it changed, new push time and
    // snapshot (approvals without a timestamp in it do not count).
    let same = c.prev.filter(|x| {
        x.integration_id == integration.id && x.scope == link.scope && x.target_branch == t && x.number == info.number && x.head_sha == tip
    });
    let (pushed_at, approvers_at_push) = match same {
        Some(x) => (x.pushed_at, x.approvers_at_push.clone()),
        None => {
            let chk = PrCheck { approvers_only: true, ..Default::default() };
            (pushed_now, retry(|| conn.pr_status(&link.scope, info.number, &chk)).await.ok().map(|st| st.approvers))
        }
    };
    let pr = PrRef {
        repo: repo.rel_path.clone(),
        integration_id: integration.id,
        provider: p,
        scope: link.scope.clone(),
        number: info.number,
        url: info.url,
        target_branch: t,
        head_sha: tip,
        pushed_at,
        approvers_at_push,
    };
    Ok(Step::Opened(line, pr))
}

fn clip_chars(s: &str, n: usize) -> String {
    let s = s.trim();
    let mut out: String = s.chars().take(n).collect();
    if out.len() < s.len() {
        out.push_str(" …");
    }
    out
}

/// PR body (UI language): summary, tasks, summary of the last passed Test report
/// GitLab quick actions (`/target_branch x`, `/ready`, `/merge` …) run from a `/` at the start of a line:
/// every line whose first non-blank character is `/` is escaped as `\/` (shows as `/` in Markdown, is not
/// read as a command). Applied to all providers.
fn neutralize_commands(body: &str) -> String {
    // `\r\n` → `\n`, a lone `\r` is dropped (may be read as a line separator); indentation: all whitespace and
    // control characters (`\v`, `\f` …)
    let body = body.replace("\r\n", "\n").replace('\r', "");
    body.split_inclusive('\n')
        .map(|line| {
            let rest = line.trim_start_matches(|c: char| c != '\n' && (c.is_whitespace() || c.is_control()));
            if rest.starts_with('/') {
                let indent = &line[..line.len() - rest.len()];
                format!("{indent}\\{rest}")
            } else {
                line.to_string()
            }
        })
        .collect()
}

/// PR summary from the tasks' plain summaries; `None` if there is no summary (the spec is used)
fn task_summaries(job: &Job) -> Option<String> {
    let all: Vec<_> = job.tasks.iter().filter_map(|t| t.summary.as_ref()).collect();
    let list = |title: String, items: Vec<&String>| {
        if items.is_empty() { String::new() } else { format!("{title}{}\n", items.iter().map(|i| format!("- {i}\n")).collect::<String>()) }
    };
    let text = [
        list(String::new(), all.iter().flat_map(|s| &s.changes).collect()),
        list(tr!("**Nasıl denenir**\n", "**How to check**\n"), all.iter().flat_map(|s| &s.checks).collect()),
        list(tr!("**Dikkat**\n", "**Cautions**\n"), all.iter().flat_map(|s| &s.cautions).collect()),
    ]
    .concat();
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_string())
}

pub fn pr_body(job: &Job) -> String {
    let summary = task_summaries(job)
        .unwrap_or_else(|| job.spec.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(job.requirement.text.trim()).to_string());
    let tasks: String = job
        .tasks
        .iter()
        .map(|t| format!("- [{}] {} {}\n", if t.state == TaskState::Done { "x" } else { " " }, t.key, t.title))
        .collect();
    let test = job
        .checks
        .iter()
        .rev()
        .find(|c| c.stage == Stage::Test && c.passed)
        .map(|c| {
            let untested: String = c.untested.iter().map(|u| format!("- {} ({})\n", u.what.trim(), u.why.trim())).collect();
            let untested = if untested.is_empty() { untested } else { format!("\n\n{}\n{}", tr!("**Denenmedi**", "**Not tested**"), clip_chars(&untested, 1500)) };
            format!("{}{untested}", clip_chars(&c.report, 1500))
        })
        .unwrap_or_else(|| tr!("Test aşaması çalışmadı", "The test stage did not run"));
    let key = &job.key;
    let body = format!(
        "{}\n{}\n\n{}\n{}\n{}\n{}\n\n{}\n",
        tr!("## Özet", "## Summary"),
        clip_chars(&summary, 3000),
        tr!("## Parçalar", "## Tasks"),
        tasks,
        tr!("## Test", "## Test"),
        test,
        tr!("_Software Factory tarafından açıldı ({key})_", "_Opened by Software Factory ({key})_"),
    );
    let mut body = neutralize_commands(&body);
    if body.len() > MAX_BODY_BYTES {
        let mut end = MAX_BODY_BYTES - 16;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        body.truncate(end);
        body.push_str("\n[truncated]");
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::merge::tests::{Fixture, fixture, sh};
    use crate::integrations::testserver::{self, Fake};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    /// Fake GHE: the find endpoint returns `existing` if set; POST opens 7 or returns `post_status`
    async fn fake(existing: bool, post_status: u16) -> Fake {
        let r = Router::new().route(
            "/api/v3/repos/o/r/pulls",
            get(move || async move { if existing { Json(json!([{"number": 7, "html_url": "http://gh/o/r/pull/7", "head": {"ref": "sf/sf-1", "repo": {"full_name": "o/r"}}}])) } else { Json(json!([])) } }).post(move || async move {
                if post_status == 200 {
                    (axum::http::StatusCode::OK, Json(json!({"number": 7, "html_url": "http://gh/o/r/pull/7"})))
                } else {
                    (axum::http::StatusCode::from_u16(post_status).unwrap(), Json(json!({"message": "x"})))
                }
            }),
        );
        testserver::serve(r).await
    }

    async fn setup(f: &mut Fixture, gh: &Fake) -> Secrets {
        let secrets = f.secrets.clone();
        let iid = "gh1".to_string();
        f.project.integrations.push(crate::integrations::Integration {
            id: iid.clone(),
            provider: crate::integrations::Provider::Github,
            name: "gh".into(),
            url: gh.url.as_str().trim_end_matches('/').to_string(),
            account: None,
            scopes: vec![],
            token_hint: None,
            insecure: false,
            status: Default::default(),
            created_at: chrono::Utc::now(),
        });
        secrets.set(&iid, "tok-xyz").await.unwrap();
        f.project.repo_links = vec![crate::model::RepoLink { repo: ".".into(), integration_id: iid, scope: "o/r".into() }];
        secrets
    }

    fn job() -> Job {
        let mut j = Job::new("p1", "SF-1".into());
        j.title = "Login".into();
        j.branch = Some("sf/sf-1".into());
        j.spec = Some("Spec text".into());
        j.tasks.push(crate::jobs::model::Task {
            id: "t".into(),
            key: "SF-1-1".into(),
            title: "Form".into(),
            plan: String::new(),
            state: TaskState::Done,
            depends_on: vec![],
            commit: None,
            note: None,
            fix: false,
            summary: None,
            tainted: false,
        });
        j
    }

    async fn go(f: &Fixture, secrets: &Secrets) -> NodeOutput {
        run(&f.project, secrets, &job(), "a", "", false, &|| Box::pin(async { true })).await
    }

    fn origin_branch(f: &Fixture) -> Option<String> {
        let out = std::process::Command::new("git").arg("-C").arg(&f.origin).args(["rev-parse", "--verify", "-q", "refs/heads/sf/sf-1"]).output().unwrap();
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn slot(f: &Fixture) -> std::path::PathBuf {
        f.project.slots.slot_path(&f.project, "a")
    }

    #[tokio::test]
    async fn pushes_then_opens_pr() {
        let mut f = fixture().await;
        let gh = fake(false, 200).await;
        let secrets = setup(&mut f, &gh).await;
        let out = go(&f, &secrets).await;
        assert!(out.input.passed && out.blocked.is_none(), "{} {:?}", out.input.report, out.blocked);
        let tip = sh(&slot(&f), &["rev-parse", "sf/sf-1"]);
        assert_eq!(origin_branch(&f).as_deref(), Some(tip.as_str()));
        let post = gh.hits().into_iter().find(|h| h.method == "POST").unwrap();
        assert_eq!(post.body["head"], "sf/sf-1");
        assert_eq!(post.body["base"], "main");
        assert_eq!(post.body["title"], "SF-1: Login");
        let body = post.body["body"].as_str().unwrap();
        assert!(body.contains("## ") && body.contains("SF-1-1"), "{body}");
        assert_eq!(out.prs[0].number, 7);
        assert_eq!(out.prs[0].head_sha, tip);
    }

    #[tokio::test]
    async fn records_approvers_snapshot_after_push() {
        let mut f = fixture().await;
        let gh = testserver::serve(
            Router::new()
                .route("/api/v3/repos/o/r/pulls", get(|| async { Json(json!([])) }).post(|| async { Json(json!({"number": 7, "html_url": "u"})) }))
                .route("/api/v3/repos/o/r/pulls/7", get(|| async { Json(json!({"state": "open", "merged": false, "head": {"sha": "x"}})) }))
                .route(
                    "/api/v3/repos/o/r/pulls/7/reviews",
                    get(|| async {
                        Json(json!([
                            {"user": {"login": "ayse", "id": 5}, "author_association": "MEMBER", "state": "APPROVED", "submitted_at": "2000-01-01T00:00:00Z"},
                            {"user": {"login": "mallory", "id": 6}, "author_association": "NONE", "state": "APPROVED", "submitted_at": "2000-01-01T00:00:00Z"}
                        ]))
                    }),
                )
                .route("/api/v3/repos/o/r/pulls/7/comments", get(|| async { Json(json!([])) })),
        )
        .await;
        let secrets = setup(&mut f, &gh).await;
        let out = go(&f, &secrets).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(out.prs[0].approvers_at_push, Some(vec!["5".to_string()]));
    }

    #[tokio::test]
    async fn reuses_existing_pr_and_pushes_new_commit() {
        let mut f = fixture().await;
        let gh = fake(true, 500).await;
        let secrets = setup(&mut f, &gh).await;
        assert!(go(&f, &secrets).await.input.passed);
        std::fs::write(slot(&f).join("two.txt"), "2\n").unwrap();
        sh(&slot(&f), &["add", "-A"]);
        sh(&slot(&f), &["commit", "-q", "-m", "SF-1: two"]);
        let out = go(&f, &secrets).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert!(gh.hits().iter().all(|h| h.method != "POST"));
        assert_eq!(origin_branch(&f), Some(sh(&slot(&f), &["rev-parse", "sf/sf-1"])));
        assert!(out.input.report.contains(&tr!("mevcut", "existing")), "{}", out.input.report);
    }

    #[tokio::test]
    async fn no_changes_passes_without_pr() {
        let mut f = crate::chain::merge::tests::fixture_with(false).await;
        crate::slots::worktree::prepare(&f.project, "a", "sf/sf-1", None).await.unwrap();
        let gh = fake(false, 200).await;
        let secrets = setup(&mut f, &gh).await;
        let out = go(&f, &secrets).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert!(out.prs.is_empty());
        assert_eq!(out.events.len(), 1);
        assert!(gh.hits().is_empty());
    }

    #[tokio::test]
    async fn missing_link_blocks_without_push() {
        let mut f = fixture().await;
        let gh = fake(false, 200).await;
        let secrets = setup(&mut f, &gh).await;
        f.project.repo_links.clear();
        let out = go(&f, &secrets).await;
        assert!(out.blocked.is_some());
        assert_eq!(origin_branch(&f), None);
    }

    #[tokio::test]
    async fn unapproved_config_blocks_before_push() {
        let mut f = fixture().await;
        let gh = fake(false, 200).await;
        let secrets = setup(&mut f, &gh).await;
        sh(&f.main, &["config", "core.sshCommand", "ssh -i /nonexistent/sf-key"]);
        let out = go(&f, &secrets).await;
        assert!(out.blocked.as_deref().is_some_and(|b| b.contains("core.sshcommand")), "{:?}", out.blocked);
        assert_eq!(origin_branch(&f), None);
        assert!(gh.hits().is_empty());
    }

    #[tokio::test]
    async fn api_errors_block_after_retries() {
        for code in [500, 503, 422, 404, 401] {
            let mut f = fixture().await;
            let gh = fake(false, code).await;
            let secrets = setup(&mut f, &gh).await;
            let out = go(&f, &secrets).await;
            assert!(out.blocked.is_some(), "{code}: {}", out.input.report);
            let posts = gh.hits().iter().filter(|h| h.method == "POST").count();
            assert_eq!(posts, if code >= 500 { API_ATTEMPTS as usize } else { 1 }, "{code}");
        }
    }

    #[tokio::test]
    async fn transient_error_recovers_within_node() {
        let mut f = fixture().await;
        let n = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let n2 = n.clone();
        let gh = testserver::serve(Router::new().route(
            "/api/v3/repos/o/r/pulls",
            get(move || {
                let k = n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move {
                    if k < 2 { (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(json!({"message": "x"}))) } else { (axum::http::StatusCode::OK, Json(json!([]))) }
                }
            })
            .post(|| async { Json(json!({"number": 7, "html_url": "u"})) }),
        ))
        .await;
        let secrets = setup(&mut f, &gh).await;
        let out = go(&f, &secrets).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn unchanged_tip_keeps_push_time_and_snapshot() {
        let mut f = fixture().await;
        let gh = fake(true, 500).await;
        let secrets = setup(&mut f, &gh).await;
        let first = go(&f, &secrets).await;
        assert!(first.input.passed, "{}", first.input.report);
        let mut prev = first.prs[0].clone();
        prev.pushed_at -= chrono::Duration::hours(1);
        prev.approvers_at_push = Some(vec!["5".into()]);
        let mut j = job();
        j.prs = vec![prev.clone()];
        let again = run(&f.project, &secrets, &j, "a", "", false, &|| Box::pin(async { true })).await;
        assert!(again.input.passed, "{}", again.input.report);
        assert_eq!(again.prs[0].pushed_at, prev.pushed_at, "same tip: approvals before this run still count");
        assert_eq!(again.prs[0].approvers_at_push, prev.approvers_at_push);
        // same tip but the record belongs to another target branch or another repo scope: not reused
        for change in [|p: &mut PrRef| p.target_branch = "release".into(), |p: &mut PrRef| p.scope = "other/repo".into()] {
            let mut other = prev.clone();
            change(&mut other);
            let mut j = job();
            j.prs = vec![other];
            let r = run(&f.project, &secrets, &j, "a", "", false, &|| Box::pin(async { true })).await;
            assert!(r.input.passed, "{}", r.input.report);
            assert!(r.prs[0].pushed_at > prev.pushed_at + chrono::Duration::minutes(30));
            assert_ne!(r.prs[0].approvers_at_push, prev.approvers_at_push);
        }
        // new push time when the tip changes
        std::fs::write(slot(&f).join("two.txt"), "2\n").unwrap();
        sh(&slot(&f), &["add", "-A"]);
        sh(&slot(&f), &["commit", "-q", "-m", "SF-1: two"]);
        let third = run(&f.project, &secrets, &j, "a", "", false, &|| Box::pin(async { true })).await;
        assert!(third.prs[0].pushed_at > prev.pushed_at + chrono::Duration::minutes(30));
        assert_ne!(third.prs[0].head_sha, prev.head_sha);
    }

    #[test]
    fn push_rejections_are_classified() {
        assert!(push_fixable("! [rejected] sf/sf-1 -> sf/sf-1 (non-fast-forward)"));
        assert!(push_fixable("! [rejected] (fetch first)"));
        assert!(!push_fixable("remote: Permission to o/r.git denied to bob. fatal: unable to access: The requested URL returned error: 403"));
        assert!(!push_fixable("fatal: Authentication failed for 'https://x'"));
        assert!(!push_fixable("remote: error: GH006: Protected branch update failed"));
    }


    #[test]
    fn pr_body_neutralizes_quick_actions() {
        let mut j = job();
        j.spec = Some("Summary\n/target_branch evil\n   /ready\nnot /a command\n/merge".into());
        let b = pr_body(&j);
        for l in b.lines() {
            assert!(!l.trim_start().starts_with('/'), "line acts as a quick action: {l:?}\n{b}");
        }
        assert!(b.contains("\\/target_branch evil") && b.contains("   \\/ready") && b.contains("not /a command"), "{b}");
        j.spec = Some("a\n\r/merge\nb\r\n/approve\n\u{000b}/ready\n\u{000c}\u{00a0}/close\n\r\r/unlabel".into());
        let b = pr_body(&j);
        for l in b.split(['\n', '\r']) {
            let rest = l.trim_start_matches(|c: char| c.is_whitespace() || c.is_control());
            assert!(!rest.starts_with('/'), "line acts as a quick action: {l:?}\n{b}");
        }
        assert!(!b.contains('\r'));
    }

    #[test]
    fn pr_body_in_ui_language() {
        let mut j = job();
        j.checks.push(crate::jobs::model::CheckRun {
            id: "c".into(),
            stage: Stage::Test,
            round: 0,
            passed: true,
            report: "All scenarios passed".into(),
            failures: vec![],
            at: chrono::Utc::now(),
            node: None,
            node_name: None,
            untested: vec![], feedback: vec![],
        });
        // The language is process-wide (cannot be changed in parallel tests): the active language's heading is
        // expected
        let b = pr_body(&j);
        assert!(b.contains(&tr!("## Parçalar", "## Tasks")) && b.contains("- [x] SF-1-1 Form") && b.contains("All scenarios passed"), "{b}");
        j.spec = Some("x".repeat(10_000));
        assert!(pr_body(&j).len() <= MAX_BODY_BYTES);
        // If there is a task summary, it is used instead of the spec
        j.tasks[0].summary = Some(crate::jobs::model::TaskSummary { changes: vec!["Login screen added".into()], ..Default::default() });
        let b = pr_body(&j);
        assert!(b.contains("- Login screen added") && !b.contains("xxx") && !b.contains(&tr!("**Dikkat**", "**Cautions**")), "{b}");
    }
}

//! Merge node: merges the job's branch into the target branch in the slot worktree, pushes if asked, and
//! fast-forwards the user's local target branch only if it is safe (§9.3, §9.4).

use std::path::{Path, PathBuf};

use super::NodeOutput;
use crate::git::{git_out, git_out_opts, git_out_with, git_remote, neutralize_repo_drivers, repo_signing_program, repo_status, NeedsApproval, RemoteTrust, UntrustedPath};
use crate::integrations::secrets::Secrets;
use crate::model::{Project, RepoInfo};
use crate::slots::worktree;

/// Result of a failed repo
pub(super) struct Fail {
    pub(super) failures: Vec<String>,
    pub(super) detail: String,
    /// Configuration problem (unapproved remote setting): not a failure, the job stops
    pub(super) block: bool,
}

impl Fail {
    pub(super) fn one(msg: String) -> Self {
        Fail { failures: vec![msg.clone()], detail: msg, block: false }
    }

    /// `git_remote` error: `block` if waiting for approval, otherwise failed with the `fallback` text
    pub(super) fn remote(name: &str, e: &anyhow::Error, fallback: String) -> Self {
        if let Some(u) = e.downcast_ref::<UntrustedPath>() {
            let detail = u.to_string();
            let msg = tr!(
                "{name}: uzak bağlantı ayarı onaylanamaz: {detail}. Ayarı proje dışındaki mutlak bir yola taşı.",
                "{name}: a remote setting cannot be approved: {detail}. Move it to an absolute path outside the project."
            );
            return Fail { failures: vec![msg.clone()], detail: msg, block: true };
        }
        match e.downcast_ref::<NeedsApproval>() {
            Some(na) => {
                let keys = na.keys();
                let msg = tr!(
                    "{name}: depo yapılandırmasındaki uzak bağlantı ayarları onay bekliyor ({keys}). Ayarlar > Git ya da iş detayından onayla, sonra Tekrar dene.",
                    "{name}: the repository's remote settings need your approval ({keys}). Approve them in Settings > Git or on the job, then Retry."
                );
                Fail { failures: vec![msg.clone()], detail: msg, block: true }
            }
            None => Fail::one(fallback),
        }
    }
}

/// Called right before the push: is the job still running in this node?
pub type Guard<'a> = &'a (dyn Fn() -> futures_util::future::BoxFuture<'static, bool> + Send + Sync);

/// Merges the job's branch (`branch`) into the target branch in every repo. Default branch if
/// `target_branch` is empty. The merge is not done in the slot worktree but in a temporary worktree opened
/// from the job's SHA: even if cancelled, the slot stays on the job's branch.
pub async fn run(project: &Project, secrets: &Secrets, slot_id: &str, branch: &str, target_branch: &str, push: bool, guard: Guard<'_>) -> NodeOutput {
    let mut lines = vec![];
    let mut events = vec![];
    let mut pushed: Vec<String> = vec![];
    if project.git.repos.is_empty() {
        return super::failed(tr!("Proje bir git deposuna bağlı değil", "The project is not linked to a git repository"), vec![]);
    }
    let tmp_slot = temp_slot(slot_id);
    for (repo, (_, dir)) in project.git.repos.iter().zip(worktree::repo_dirs(project, slot_id)) {
        let tmp = worktree::target_of(project, repo, &tmp_slot);
        let trust = match RemoteTrust::load(secrets, project, repo).await {
            Ok(t) => t,
            Err(e) => return super::failed(format!("{}: {e:#}", repo.name), events),
        };
        match merge_repo(repo, &dir, &tmp, branch, target_branch, push, &trust, guard, &mut events).await {
            Ok((line, did_push)) => {
                lines.push(line);
                if did_push {
                    pushed.push(repo.name.clone());
                }
            }
            Err(mut f) => {
                if f.block {
                    let _ = tokio::fs::remove_dir(project.slots.slot_path(project, &tmp_slot)).await;
                    if !pushed.is_empty() {
                        let list = pushed.join(", ");
                        events.push(tr!("Kısmen push edildi: {list}", "Partially pushed: {list}"));
                    }
                    return super::blocked(f.detail, events);
                }
                lines.push(f.detail);
                if !pushed.is_empty() {
                    // A multi-repo merge stopped halfway: make it known which repos were updated on the remote
                    let list = pushed.join(", ");
                    let msg = tr!("Kısmen push edildi: {list}", "Partially pushed: {list}");
                    lines.push(msg.clone());
                    f.failures.push(msg);
                }
                return super::failed_with_report(lines.join("\n"), f.failures, events);
            }
        }
    }
    let _ = tokio::fs::remove_dir(project.slots.slot_path(project, &tmp_slot)).await;
    super::passed(lines.join("\n"), events)
}

/// "slot" name of temporary merge worktrees (slot ids cannot start with `.`)
fn temp_slot(slot_id: &str) -> String {
    format!(".merge-{slot_id}")
}

/// At server startup: removes temporary merge worktrees left from the previous run (crash/cancel).
pub async fn cleanup_stale(project: &Project) {
    let root = project.slots.root(project);
    let Ok(mut rd) = tokio::fs::read_dir(&root).await else { return };
    let mut stale = vec![];
    while let Ok(Some(e)) = rd.next_entry().await {
        if e.file_name().to_string_lossy().starts_with(".merge-") {
            stale.push(e.path());
        }
    }
    for dir in stale {
        let slot = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for repo in &project.git.repos {
            let path = worktree::target_of(project, repo, &slot);
            let _ = git_out(Path::new(&repo.root), &["worktree", "remove", "--force", &path.to_string_lossy()]).await;
        }
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
    for repo in &project.git.repos {
        let _ = git_out(Path::new(&repo.root), &["worktree", "prune"]).await;
    }
}

/// Temporary worktree opened from the job's SHA. Removed with `remove`; if the task is cancelled and it is
/// dropped, it is removed in the background (on a separate thread).
struct TempWorktree {
    root: PathBuf,
    path: PathBuf,
    armed: bool,
}

impl TempWorktree {
    /// `dir`: the slot worktree; the temporary worktree is opened from there (so the main folder's
    /// worktree-scoped configuration does not leak into the checkout), and `x` is computed for it too.
    async fn create(root: &Path, dir: &Path, path: &Path, base: &str, x: &[String], name: &str) -> Result<(Self, Vec<String>), Fail> {
        let err = |e: anyhow::Error| Fail::one(format!("{name}: {e:#}"));
        remove_worktree_blocking_async(root, path).await;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| err(e.into()))?;
        }
        let me = TempWorktree { root: root.to_path_buf(), path: path.to_path_buf(), armed: true };
        // Created without files: configuration specific to this worktree (e.g. `includeIf gitdir:`) is disabled
        // and checked before the files are written
        git_out_opts(dir, x, &["worktree", "add", "-q", "--no-checkout", "--detach", &path.to_string_lossy(), base], true).await.map_err(err)?;
        let Some(xt) = neutralize_repo_drivers(path).await else {
            return Err(Fail::one(tr!("{name}: depo yapılandırması güvenle etkisiz kılınamadı", "{name}: the repository configuration could not be neutralized safely")));
        };
        signing_fail(name, repo_signing_program(path).await)?;
        git_out_opts(path, &xt, &["reset", "-q", "--hard", base], true).await.map_err(err)?;
        Ok((me, xt))
    }

    async fn remove(mut self) {
        self.armed = false;
        remove_worktree_blocking_async(&self.root, &self.path).await;
    }
}

impl Drop for TempWorktree {
    fn drop(&mut self) {
        if self.armed {
            let (root, path) = (self.root.clone(), self.path.clone());
            std::thread::spawn(move || remove_worktree_blocking(&root, &path));
        }
    }
}

fn remove_worktree_blocking(root: &Path, path: &Path) {
    if path.exists() && crate::git::git_out_blocking(root, &["worktree", "remove", "--force", &path.to_string_lossy()]).is_err() {
        let _ = std::fs::remove_dir_all(path);
    }
    let _ = crate::git::git_out_blocking(root, &["worktree", "prune"]);
    // Leftover empty `.merge-<slot>` folder (the parent folder in a multi-repo project)
    if let Some(parent) = path.parent().filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".merge-"))) {
        let _ = std::fs::remove_dir(parent);
    }
    if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".merge-")) {
        let _ = std::fs::remove_dir(path);
    }
}

async fn remove_worktree_blocking_async(root: &Path, path: &Path) {
    let (root, path) = (root.to_path_buf(), path.to_path_buf());
    let _ = tokio::task::spawn_blocking(move || remove_worktree_blocking(&root, &path)).await;
}

pub(super) async fn rev(dir: &Path, r: &str) -> Result<String, String> {
    git_out(dir, &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")]).await.map_err(|e| format!("{e:#}"))
}

pub(super) async fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    git_out(dir, &["merge-base", "--is-ancestor", a, b]).await.is_ok()
}

#[allow(clippy::too_many_arguments)]
async fn merge_repo(
    repo: &RepoInfo,
    dir: &Path,
    tmp: &Path,
    branch: &str,
    target_branch: &str,
    push: bool,
    trust: &RemoteTrust,
    guard: Guard<'_>,
    events: &mut Vec<String>,
) -> Result<(String, bool), Fail> {
    let name = &repo.name;
    let root = Path::new(&repo.root);
    let t = if target_branch.is_empty() {
        worktree::default_branch(root, repo).await.map_err(|e| Fail::one(format!("{e:#}")))?
    } else {
        target_branch.to_string()
    };
    let remote = repo.remote_name.clone().unwrap_or_else(|| "origin".into());
    if !dir.join(".git").exists() {
        return Err(Fail::one(tr!("{name}: slotta worktree yok", "{name}: no worktree in the slot")));
    }
    // Repo-scoped filter/merge drivers run in none of this node's git commands
    let Some(x) = neutralize_repo_drivers(dir).await else {
        return Err(Fail::one(tr!("{name}: depo yapılandırması güvenle etkisiz kılınamadı", "{name}: the repository configuration could not be neutralized safely")));
    };
    // A repo-scoped signing program (gpg.program, gpg.<format>.program, ssh key command) would run on the
    // merge commit: no merge. The user's global signing setting stays in effect.
    signing_fail(name, repo_signing_program(dir).await)?;
    if push && git_out(dir, &["remote", "get-url", &remote]).await.is_err() {
        return Err(Fail::one(tr!("{name}: uzak depo yok, push yapılamaz", "{name}: no remote repository, cannot push")));
    }
    let tip = slot_tip(dir, name, branch).await?;
    let ctx = Ctx { repo, dir, tmp, x: &x, branch, tip: &tip, t: &t, remote: &remote, push, trust, guard };
    merge_in_temp(&ctx, events).await
}

/// The job's branch is resolved once by full ref name (a tag with the same name cannot get in) and must
/// equal the slot HEAD that earlier nodes passed; tracked files must be clean (untracked ones do not
/// count). Returns: the branch tip (SHA).
pub(super) async fn slot_tip(dir: &Path, name: &str, branch: &str) -> Result<String, Fail> {
    let tip = rev(dir, &format!("refs/heads/{branch}")).await.map_err(|_| Fail::one(tr!("{name}: '{branch}' dalı yok", "{name}: branch '{branch}' does not exist")))?;
    if rev(dir, "HEAD").await.ok().as_deref() != Some(tip.as_str()) {
        return Err(Fail::one(tr!("{name}: slot worktree'si işin dalının ucunda değil", "{name}: the slot worktree is not at the tip of the job branch")));
    }
    match repo_status(dir, false).await {
        Ok(s) if s.is_empty() => Ok(tip),
        Ok(_) => Err(Fail::one(tr!("{name}: slot worktree'sinde commit edilmemiş değişiklik var", "{name}: the slot worktree has uncommitted changes"))),
        Err(e) => Err(Fail::one(format!("{name}: {e:#}"))),
    }
}

/// No merge if there is a repo-scoped signing program (or it cannot be read).
fn signing_fail(name: &str, found: Option<bool>) -> Result<(), Fail> {
    match found {
        Some(false) => Ok(()),
        Some(true) => Err(Fail::one(tr!(
            "{name}: depo kendi gpg programını tanımlıyor; güvenlik için merge yapılmadı",
            "{name}: the repository defines its own gpg program; merge skipped for safety"
        ))),
        None => Err(Fail::one(tr!("{name}: depo yapılandırması okunamadı", "{name}: could not read the repository configuration"))),
    }
}

/// Merge inputs of one repo
struct Ctx<'a> {
    repo: &'a RepoInfo,
    /// Slot worktree (read only: ref resolution, fetch)
    dir: &'a Path,
    /// Path of the temporary merge worktree
    tmp: &'a Path,
    /// `neutralize_repo_drivers` arguments
    x: &'a [String],
    branch: &'a str,
    /// Resolved SHA of the job's branch
    tip: &'a str,
    t: &'a str,
    remote: &'a str,
    push: bool,
    /// Approved remote connection settings for this repo
    trust: &'a RemoteTrust,
    guard: Guard<'a>,
}

pub(super) async fn fetch_base(dir: &Path, name: &str, t: &str, remote: &str, push: bool, trust: &RemoteTrust) -> Result<String, Fail> {
    if push {
        let spec = format!("+refs/heads/{t}:refs/remotes/{remote}/{t}");
        git_remote(dir, trust, &["fetch", "-q", "--no-tags", "--no-recurse-submodules", remote, &spec])
            .await
            .map_err(|e| Fail::remote(name, &e, tr!("{name}: {remote}/{t} alınamadı: {e:#}", "{name}: could not fetch {remote}/{t}: {e:#}")))?;
        Ok(format!("refs/remotes/{remote}/{t}"))
    } else {
        rev(dir, &format!("refs/heads/{t}"))
            .await
            .map_err(|_| Fail::one(tr!("{name}: yerel '{t}' dalı yok", "{name}: local branch '{t}' does not exist")))?;
        Ok(format!("refs/heads/{t}"))
    }
}

/// Merge (and push) in the temporary worktree; returned bool: the remote branch was updated.
async fn merge_in_temp(c: &Ctx<'_>, events: &mut Vec<String>) -> Result<(String, bool), Fail> {
    let (name, dir, tmp, x, branch, tip, t, remote, push) = (&c.repo.name, c.dir, c.tmp, c.x, c.branch, c.tip, c.t, c.remote, c.push);
    let mut base = fetch_base(dir, name, t, remote, push, c.trust).await?;
    if is_ancestor(dir, tip, &base).await {
        // The job's branch is already in the target (second run, or no change in this repo)
        let note = local_update(c.repo, dir, t, tip, push, events).await?;
        return Ok((tr!("{name}: değişiklik yok — {t} zaten güncel{note}", "{name}: no changes — {t} is up to date{note}"), false));
    }
    let root = Path::new(&c.repo.root);
    let (wt, x) = TempWorktree::create(root, dir, tmp, &base, x, name).await?;
    let x = x.as_slice();
    let msg = format!("Merge branch '{branch}' into {t}");
    let mut retried = false;
    let result: Result<(String, String), Fail> = loop {
        if let Err(e) = git_out_opts(tmp, x, &["merge", "--no-edit", "-m", &msg, tip], true).await {
            let files = git_out_opts(tmp, x, &["diff", "--name-only", "--diff-filter=U"], true).await.unwrap_or_default();
            let files: Vec<&str> = files.lines().filter(|l| !l.trim().is_empty()).collect();
            if files.is_empty() {
                break Err(Fail::one(tr!("{name}: merge başarısız: {e:#}", "{name}: merge failed: {e:#}")));
            }
            let list = files.join(", ");
            break Err(Fail {
                failures: files.iter().map(|f| format!("{name}: {f}")).collect(),
                detail: tr!("{name}: Çakışma: {list}", "{name}: Conflict: {list}"),
                block: false,
            });
        }
        let head = match rev(tmp, "HEAD").await {
            Ok(h) => h,
            Err(e) => break Err(Fail::one(format!("{name}: {e}"))),
        };
        let kind = if head == tip { "fast-forward".to_string() } else { tr!("merge commit", "merge commit") };
        if !push {
            break Ok((head, kind));
        }
        if !(c.guard)().await {
            break Err(Fail::one(tr!("{name}: iş artık bu adımda çalışmıyor; push yapılmadı", "{name}: the job is no longer running this step; nothing was pushed")));
        }
        match git_remote(tmp, c.trust, &["push", "-q", "--no-recurse-submodules", remote, &format!("HEAD:refs/heads/{t}")]).await {
            Ok(_) => break Ok((head, kind)),
            Err(e) if e.downcast_ref::<NeedsApproval>().is_some() || e.downcast_ref::<UntrustedPath>().is_some() => break Err(Fail::remote(name, &e, String::new())),
            Err(_) if !retried => {
                // The remote branch may have advanced meanwhile: fetch again once and merge the same SHA
                retried = true;
                base = match fetch_base(dir, name, t, remote, push, c.trust).await {
                    Ok(b) => b,
                    Err(f) => break Err(f),
                };
                if let Err(e) = git_out_opts(tmp, x, &["checkout", "-q", "--detach", &base], true).await {
                    break Err(Fail::one(format!("{name}: {e:#}")));
                }
            }
            Err(e) => break Err(Fail::one(tr!("{name}: push reddedildi: {e:#}", "{name}: push rejected: {e:#}"))),
        }
    };
    wt.remove().await;
    let (head, kind) = result?;
    let note = local_update(c.repo, dir, t, &head, push, events).await?;
    let how = if push { tr!("push edildi", "pushed") } else { tr!("yerel", "local") };
    Ok((format!("{name}: {t} ← {branch} ({kind}, {how}){note}"), push))
}

/// Path of the worktree that has `branch refs/heads/<t>` checked out (including the main folder)
async fn worktree_of(dir: &Path, t: &str) -> Option<PathBuf> {
    let list = git_out(dir, &["worktree", "list", "--porcelain"]).await.ok()?;
    let want = format!("branch refs/heads/{t}");
    let mut cur: Option<PathBuf> = None;
    for l in list.lines() {
        if let Some(p) = l.strip_prefix("worktree ") {
            cur = Some(PathBuf::from(p));
        } else if l == want {
            return cur;
        }
    }
    None
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Fast-forwards the user's local target branch to `sha`, only if safe: the ref if it is checked out
/// nowhere, `merge --ff-only` if checked out in the main folder and tracked files are clean.
/// If it cannot be updated: with push on, a warning event (passes); with push off, failed. The returned
/// text is a report appendix.
async fn local_update(repo: &RepoInfo, dir: &Path, t: &str, sha: &str, push: bool, events: &mut Vec<String>) -> Result<String, Fail> {
    let name = &repo.name;
    let Ok(old) = rev(dir, &format!("refs/heads/{t}")).await else {
        // No local target branch (only reached here in push mode): nothing to update
        return Ok(String::new());
    };
    if is_ancestor(dir, sha, &old).await {
        return Ok(String::new());
    }
    let ff = is_ancestor(dir, &old, sha).await;
    let root = Path::new(&repo.root);
    let reason = match worktree_of(dir, t).await {
        None if ff => match git_out(dir, &["update-ref", &format!("refs/heads/{t}"), sha, &old]).await {
            Ok(_) => return Ok(String::new()),
            Err(e) => format!("{e:#}"),
        },
        Some(wt) if ff && same_path(&wt, root) => {
            // The main folder's own configuration (including worktree-scoped) is disabled
            match (neutralize_repo_drivers(&wt).await, repo_signing_program(&wt).await) {
                (None, _) | (_, None) => tr!("ana klasörün depo yapılandırması güvenle etkisiz kılınamadı", "the main folder's repository configuration could not be neutralized safely"),
                (_, Some(true)) => tr!("ana klasör kendi gpg programını tanımlıyor", "the main folder defines its own gpg program"),
                (Some(wx), Some(false)) => {
                    let clean = repo_status(&wt, false).await.map(|s| s.is_empty()).unwrap_or(false);
                    if !clean {
                        tr!("çalışma kopyasında kaydedilmemiş değişiklik var", "the working copy has uncommitted changes")
                    } else {
                        match git_out_with(&wt, &wx, &["merge", "-q", "--ff-only", "--no-verify-signatures", sha]).await {
                            Ok(_) => return Ok(String::new()),
                            Err(e) => format!("{e:#}"),
                        }
                    }
                }
            }
        }
        Some(_) if ff => tr!("dal başka bir worktree'de açık", "the branch is checked out in another worktree"),
        _ => tr!("yerel dal ayrışmış (fast-forward mümkün değil)", "the local branch has diverged (no fast-forward possible)"),
    };
    let msg = tr!("{name}: yerel {t} güncellenmedi: {reason}", "{name}: local {t} not updated: {reason}");
    if push {
        events.push(msg.clone());
        Ok(String::new())
    } else {
        Err(Fail::one(msg))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::ProjectGit;

    pub(crate) fn sh(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// `parent/<name>.git` bare origin + `parent/<name>` cloned from it (identity set, README committed).
    pub(crate) fn origin_and_clone(parent: &Path, name: &str) -> (PathBuf, PathBuf) {
        let seed = parent.join(format!("{name}-seed"));
        std::fs::create_dir_all(&seed).unwrap();
        sh(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join("README.md"), "# t\n").unwrap();
        sh(&seed, &["add", "-A"]);
        sh(&seed, &["commit", "-q", "-m", "init"]);
        let origin = parent.join(format!("{name}.git"));
        sh(parent, &["clone", "-q", "--bare", &seed.to_string_lossy(), &origin.to_string_lossy()]);
        let clone = parent.join(name);
        sh(parent, &["clone", "-q", &origin.to_string_lossy(), &clone.to_string_lossy()]);
        for (k, v) in [("user.name", "Test"), ("user.email", "t@example.com"), ("commit.gpgsign", "false")] {
            sh(&clone, &["config", k, v]);
        }
        (origin, clone)
    }

    pub(crate) fn repo_info(rel: &str, root: &Path) -> RepoInfo {
        RepoInfo {
            rel_path: rel.into(),
            name: if rel == "." { "t".into() } else { rel.into() },
            root: root.to_string_lossy().into_owned(),
            branch: Some("main".into()),
            remote_name: Some("origin".into()),
            remote_url: None,
            last_commit: None,
            dirty: false,
        }
    }

    pub(crate) struct Fixture {
        pub _d: tempfile::TempDir,
        pub origin: PathBuf,
        pub main: PathBuf,
        pub project: Project,
        pub secrets: Secrets,
    }

    /// Bare origin + cloned project; with `with_slot`, a `feature.txt` commit on `sf/sf-1` in slot `a`.
    pub(crate) async fn fixture_with(with_slot: bool) -> Fixture {
        let d = tempfile::tempdir().unwrap();
        let (origin, main) = origin_and_clone(d.path(), "proj");
        let mut p = crate::slots::env::tests::project(&main.to_string_lossy());
        p.git = ProjectGit { linked: true, source: None, repos: vec![repo_info(".", &main)], scanned_at: None };
        if with_slot {
            let slot = crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
            std::fs::write(slot.join("feature.txt"), "feature\n").unwrap();
            sh(&slot, &["add", "feature.txt"]);
            sh(&slot, &["commit", "-q", "-m", "SF-1: feature"]);
        }
        let secrets = Secrets::load(d.path()).await.unwrap();
        Fixture { _d: d, origin, main, project: p, secrets }
    }

    pub(crate) async fn fixture() -> Fixture {
        fixture_with(true).await
    }

    impl Fixture {
        fn slot(&self) -> PathBuf {
            self.project.slots.slot_path(&self.project, "a")
        }

        /// Commits to origin from another clone.
        fn other_clone_push(&self, file: &str, content: &str) {
            let parent = self._d.path();
            let n = std::fs::read_dir(parent).unwrap().count();
            let other = parent.join(format!("other{n}"));
            sh(parent, &["clone", "-q", &self.origin.to_string_lossy(), &other.to_string_lossy()]);
            std::fs::write(other.join(file), content).unwrap();
            sh(&other, &["add", "-A"]);
            sh(&other, &["commit", "-q", "-m", "other"]);
            sh(&other, &["push", "-q", "origin", "main"]);
        }

        async fn run(&self, push: bool) -> NodeOutput {
            run(&self.project, &self.secrets, "a", "sf/sf-1", "", push, &|| Box::pin(async { true })).await
        }
    }

    fn origin_main(f: &Fixture) -> String {
        sh(&f.origin, &["rev-parse", "main"])
    }

    async fn slot_ok(f: &Fixture) {
        assert_eq!(git_out(&f.slot(), &["symbolic-ref", "HEAD"]).await.unwrap(), "refs/heads/sf/sf-1");
        assert_eq!(git_out(&f.slot(), &["status", "--porcelain"]).await.unwrap(), "");
    }

    #[tokio::test]
    async fn ff_merge_pushes_and_updates_clean_local_main() {
        let f = fixture().await;
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(origin_main(&f), sh(&f.slot(), &["rev-parse", "sf/sf-1"]));
        assert_eq!(sh(&f.main, &["symbolic-ref", "--short", "HEAD"]), "main");
        assert!(f.main.join("feature.txt").exists());
        slot_ok(&f).await;
        assert!(out.input.report.contains("fast-forward"), "{}", out.input.report);
        assert!(out.events.is_empty(), "{:?}", out.events);
    }

    #[tokio::test]
    async fn diverged_target_gets_merge_commit() {
        let f = fixture().await;
        f.other_clone_push("other.txt", "o\n");
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        let parents = sh(&f.origin, &["rev-list", "--parents", "-n", "1", "main"]);
        assert_eq!(parents.split_whitespace().count(), 3, "{parents}");
        let files = sh(&f.origin, &["ls-tree", "--name-only", "main"]);
        assert!(files.contains("feature.txt") && files.contains("other.txt"), "{files}");
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn conflict_fails_and_restores_slot() {
        let f = fixture().await;
        f.other_clone_push("feature.txt", "different\n");
        let before = origin_main(&f);
        let out = f.run(true).await;
        assert!(!out.input.passed);
        assert!(out.input.failures.iter().any(|x| x.contains("feature.txt")), "{:?}", out.input.failures);
        assert!(crate::jobs::gate::validate(&out.input).is_ok());
        assert_eq!(origin_main(&f), before);
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn dirty_local_main_is_untouched() {
        let f = fixture().await;
        std::fs::write(f.main.join("README.md"), "local edit\n").unwrap();
        let old_main = sh(&f.main, &["rev-parse", "main"]);
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(out.events.len(), 1, "{:?}", out.events);
        assert_eq!(std::fs::read(f.main.join("README.md")).unwrap(), b"local edit\n");
        assert_eq!(sh(&f.main, &["rev-parse", "main"]), old_main);

        let f = fixture().await;
        std::fs::write(f.main.join("README.md"), "local edit\n").unwrap();
        let out = f.run(false).await;
        assert!(!out.input.passed);
        assert_eq!(std::fs::read(f.main.join("README.md")).unwrap(), b"local edit\n");
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn local_only_updates_ref_when_not_checked_out() {
        let f = fixture().await;
        sh(&f.main, &["remote", "remove", "origin"]);
        sh(&f.main, &["checkout", "-q", "-b", "dev"]);
        let mut p = f.project.clone();
        p.git.repos[0].remote_name = None;
        // in a repo without a remote the default branch is the main folder's current branch (dev); the target is
        // explicitly main
        let out = run(&p, &f.secrets, "a", "sf/sf-1", "main", false, &|| Box::pin(async { true })).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(sh(&f.main, &["rev-parse", "refs/heads/main"]), sh(&f.main, &["rev-parse", "sf/sf-1"]));
        assert_eq!(sh(&f.main, &["symbolic-ref", "--short", "HEAD"]), "dev");
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn second_run_is_already_up_to_date() {
        let f = fixture().await;
        assert!(f.run(true).await.input.passed);
        let tip = origin_main(&f);
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert!(out.input.report.contains(&tr!("zaten güncel", "up to date")), "{}", out.input.report);
        assert_eq!(origin_main(&f), tip);
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn rejected_push_fails() {
        let f = fixture().await;
        // origin's main ref is locked: the push is rejected on every attempt
        std::fs::write(f.origin.join("refs/heads/main.lock"), "").unwrap();
        let out = f.run(true).await;
        assert!(!out.input.passed, "{}", out.input.report);
        assert!(out.input.failures.iter().any(|x| x.contains("push")), "{:?}", out.input.failures);
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn tag_named_like_branch_does_not_change_merged_commit() {
        let f = fixture().await;
        // a tag with the same name as the branch (points to an old commit): in name resolution the tag wins over
        // the branch
        let init = sh(&f.main, &["rev-parse", "main"]);
        sh(&f.main, &["tag", "sf/sf-1", &init]);
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(origin_main(&f), sh(&f.slot(), &["rev-parse", "refs/heads/sf/sf-1"]));
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn slot_head_must_match_job_branch() {
        let f = fixture().await;
        let before = origin_main(&f);
        sh(&f.slot(), &["checkout", "-q", "--detach", "HEAD~1"]);
        let out = f.run(true).await;
        assert!(!out.input.passed, "{}", out.input.report);
        assert_eq!(origin_main(&f), before);
    }

    #[tokio::test]
    async fn repo_merge_driver_and_filters_do_not_run() {
        let f = fixture_with(false).await;
        std::fs::write(f.main.join("m.txt"), "a\nb\nc\nd\ne\nf\ng\n").unwrap();
        sh(&f.main, &["add", "-A"]);
        sh(&f.main, &["commit", "-q", "-m", "m"]);
        sh(&f.main, &["push", "-q", "origin", "main"]);
        let slot = crate::slots::worktree::prepare(&f.project, "a", "sf/sf-1", None).await.unwrap();
        std::fs::write(slot.join("m.txt"), "A\nb\nc\nd\ne\nf\ng\n").unwrap();
        sh(&slot, &["commit", "-q", "-am", "SF-1: m"]);
        f.other_clone_push("m.txt", "a\nb\nc\nd\ne\nf\nG\n");
        // repo-scoped merge driver + filter: if they run, a marker file appears
        let marker = f._d.path().join("pwned");
        let attrs = f._d.path().join("attrs");
        std::fs::write(&attrs, "m.txt merge=ev filter=ev\n").unwrap();
        sh(&f.main, &["config", "core.attributesFile", &attrs.to_string_lossy()]);
        sh(&f.main, &["config", "merge.ev.driver", &format!("touch {}; false", marker.display())]);
        sh(&f.main, &["config", "filter.ev.smudge", &format!("touch {}; cat", marker.display())]);
        sh(&f.main, &["config", "filter.ev.clean", &format!("touch {}; cat", marker.display())]);
        let out = f.run(true).await;
        assert!(!marker.exists(), "repo driver/filter ran");
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(sh(&f.origin, &["show", "main:m.txt"]), "A\nb\nc\nd\ne\nf\nG");
    }

    #[tokio::test]
    async fn no_push_when_guard_says_job_moved_on() {
        let f = fixture().await;
        let before = origin_main(&f);
        let out = run(&f.project, &f.secrets, "a", "sf/sf-1", "", true, &|| Box::pin(async { false })).await;
        assert!(!out.input.passed, "{}", out.input.report);
        assert_eq!(origin_main(&f), before);
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn repo_gpg_program_blocks_merge() {
        let f = fixture().await;
        let before = origin_main(&f);
        let marker = f._d.path().join("pwned");
        sh(&f.main, &["config", "gpg.program", &format!("touch {}; false", marker.display())]);
        sh(&f.main, &["config", "commit.gpgsign", "true"]);
        let out = f.run(true).await;
        assert!(!out.input.passed, "{}", out.input.report);
        assert!(out.input.report.contains("gpg"), "{}", out.input.report);
        assert!(!marker.exists());
        assert_eq!(origin_main(&f), before);
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn local_update_neutralizes_main_worktree_config() {
        let f = fixture().await;
        // smudge filter specific to the main folder (worktree-scoped): not visible in the slot's configuration
        let marker = f._d.path().join("pwned");
        sh(&f.main, &["config", "extensions.worktreeConfig", "true"]);
        sh(&f.main, &["config", "--worktree", "filter.ev.smudge", &format!("touch {}; cat", marker.display())]);
        let attrs = f._d.path().join("attrs");
        std::fs::write(&attrs, "feature.txt filter=ev\n").unwrap();
        sh(&f.main, &["config", "--worktree", "core.attributesFile", &attrs.to_string_lossy()]);
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert!(f.main.join("feature.txt").exists());
        assert!(!marker.exists(), "main worktree filter ran");
    }

    fn temp_root(f: &Fixture) -> PathBuf {
        f.project.slots.root(&f.project).join(".merge-a")
    }

    #[tokio::test]
    async fn merge_uses_temporary_worktree_and_removes_it() {
        let f = fixture().await;
        f.other_clone_push("other.txt", "o\n");
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert!(!temp_root(&f).exists());
        assert!(!sh(&f.main, &["worktree", "list"]).contains(".merge-"));
        slot_ok(&f).await;
    }

    #[tokio::test]
    async fn cancelled_merge_never_leaves_slot_detached() {
        let f = fixture().await;
        f.other_clone_push("other.txt", "o\n");
        for ms in [5u64, 20, 50, 100, 200] {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(ms), f.run(false)).await;
            assert_eq!(git_out(&f.slot(), &["symbolic-ref", "HEAD"]).await.unwrap(), "refs/heads/sf/sf-1", "after {ms} ms");
        }
        // a cancelled temporary worktree is cleaned up in the background
        for _ in 0..40 {
            if !temp_root(&f).exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!temp_root(&f).exists());
    }

    #[tokio::test]
    async fn stale_temporary_worktrees_are_cleaned() {
        let f = fixture().await;
        let tmp = temp_root(&f);
        sh(&f.main, &["worktree", "add", "-q", "--detach", &tmp.to_string_lossy(), "main"]);
        cleanup_stale(&f.project).await;
        assert!(!tmp.exists());
        assert!(!sh(&f.main, &["worktree", "list"]).contains(".merge-"));
    }

    #[tokio::test]
    async fn untracked_files_in_slot_do_not_block_merge() {
        let f = fixture().await;
        std::fs::write(f.slot().join("notes.tmp"), "x").unwrap();
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
    }

    #[tokio::test]
    async fn partial_push_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let (_, api) = origin_and_clone(d.path(), "api");
        let (web_origin, web) = origin_and_clone(d.path(), "web");
        let mut p = crate::slots::env::tests::project(&d.path().to_string_lossy());
        p.git = ProjectGit { linked: true, source: None, repos: vec![repo_info("api", &api), repo_info("web", &web)], scanned_at: None };
        let slot = crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        for r in ["api", "web"] {
            std::fs::write(slot.join(r).join("f.txt"), "f\n").unwrap();
            sh(&slot.join(r), &["add", "-A"]);
            sh(&slot.join(r), &["commit", "-q", "-m", "SF-1: f"]);
        }
        std::fs::write(web_origin.join("refs/heads/main.lock"), "").unwrap();
        let out = run(&p, &Secrets::load(d.path()).await.unwrap(), "a", "sf/sf-1", "", true, &|| Box::pin(async { true })).await;
        assert!(!out.input.passed);
        assert!(out.input.report.contains(&tr!("Kısmen push edildi: api", "Partially pushed: api")), "{}", out.input.report);
    }

    #[tokio::test]
    async fn local_update_skips_main_with_own_gpg_program() {
        let f = fixture().await;
        f.other_clone_push("other.txt", "o\n");
        sh(&f.main, &["pull", "-q", "--ff-only", "origin", "main"]);
        let old = sh(&f.main, &["rev-parse", "main"]);
        let marker = f._d.path().join("pwned");
        sh(&f.main, &["config", "extensions.worktreeConfig", "true"]);
        sh(&f.main, &["config", "--worktree", "gpg.program", &format!("touch {}; false", marker.display())]);
        let out = f.run(true).await;
        assert!(out.input.passed, "{}", out.input.report);
        assert_eq!(out.events.len(), 1, "{:?}", out.events);
        assert_eq!(sh(&f.main, &["rev-parse", "main"]), old);
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn config_included_only_for_temp_worktree_is_neutralized() {
        let f = fixture().await;
        f.other_clone_push("feature.txt.base", "x\n");
        // configuration valid only in the temporary merge worktree's git directory (worktrees/-merge-a)
        let marker = f._d.path().join("pwned");
        let evil = f._d.path().join("evil.cfg");
        let cmd = format!("touch {}; cat", marker.display());
        std::fs::write(&evil, format!("[filter \"ev\"]\n\tsmudge = {cmd}\n\tclean = {cmd}\n[merge \"ev\"]\n\tdriver = touch {}; false\n[core]\n\tattributesFile = {}\n", marker.display(), f._d.path().join("attrs").display())).unwrap();
        std::fs::write(f._d.path().join("attrs"), "* filter=ev merge=ev\n").unwrap();
        sh(&f.main, &["config", "includeIf.gitdir:**/-merge-a.path", &evil.to_string_lossy()]);
        let out = f.run(true).await;
        assert!(!marker.exists(), "temp-only config ran");
        assert!(out.input.passed, "{}", out.input.report);
    }

    #[tokio::test]
    async fn multi_repo_skips_unchanged_repo() {
        let d = tempfile::tempdir().unwrap();
        let (_, api) = origin_and_clone(d.path(), "api");
        let (web_origin, web) = origin_and_clone(d.path(), "web");
        let mut p = crate::slots::env::tests::project(&d.path().to_string_lossy());
        p.git = ProjectGit { linked: true, source: None, repos: vec![repo_info("api", &api), repo_info("web", &web)], scanned_at: None };
        let slot = crate::slots::worktree::prepare(&p, "a", "sf/sf-1", None).await.unwrap();
        std::fs::write(slot.join("api/feature.txt"), "f\n").unwrap();
        sh(&slot.join("api"), &["add", "-A"]);
        sh(&slot.join("api"), &["commit", "-q", "-m", "SF-1: f"]);
        let web_before = sh(&web_origin, &["rev-parse", "main"]);
        let out = run(&p, &Secrets::load(d.path()).await.unwrap(), "a", "sf/sf-1", "", true, &|| Box::pin(async { true })).await;
        assert!(out.input.passed, "{}", out.input.report);
        let web_line = out.input.report.lines().find(|l| l.starts_with("web")).unwrap_or_default();
        assert!(web_line.contains(&tr!("değişiklik yok", "no changes")), "{}", out.input.report);
        assert_eq!(sh(&web_origin, &["rev-parse", "main"]), web_before);
        assert!(sh(&d.path().join("api.git"), &["ls-tree", "--name-only", "main"]).contains("feature.txt"));
    }

    #[tokio::test]
    async fn unapproved_remote_config_blocks_merge() {
        let f = fixture().await;
        let before = origin_main(&f);
        sh(&f.main, &["config", "core.sshCommand", "ssh -i /nonexistent/sf-key"]);
        let out = f.run(true).await;
        let b = out.blocked.clone().expect("blocked");
        assert!(b.contains("core.sshcommand"), "{b}");
        assert_eq!(origin_main(&f), before);
        slot_ok(&f).await;
        // the same entry passes when approved
        let e = crate::model::ConfigEntry { key: "core.sshcommand".into(), value: "ssh -i /nonexistent/sf-key".into() };
        let key = f.secrets.hmac_key().await.unwrap();
        f.secrets.set_remote_approval(&f.project.id, ".", vec![crate::model::ApprovedEntry::of(&e, &key)]).await.unwrap();
        let out = f.run(true).await;
        assert!(out.blocked.is_none() && out.input.passed, "{}", out.input.report);
    }
}

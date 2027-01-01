//! Self update: downloads the package of the latest GitHub release, verifies it, replaces the installed
//! files (server, `sf`, UI) and restarts the server in place.
//!
//! Only works for an install made from a release package, recognized by the `web/` folder next to the
//! binary. A source checkout is updated with git.
//!
//! The package is trusted because it comes from the project's GitHub release over TLS; the SHA-256 GitHub
//! reports for the file only guards against a broken download.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::api::AppState;
use crate::error::{ApiError, ApiResult};

const API: &str = "https://api.github.com/repos/ertanusta/software-factory";
const SERVER: &str = "sf-server";
/// Replaced in this order; the server binary is last, so an interrupted update still starts the old server
const PARTS: [&str; 3] = ["web", "sf", SERVER];
/// The version replaced by the last update
const PREVIOUS: &str = ".previous";
const WORK: &str = ".update";

fn platform() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        _ => return None,
    })
}

/// `v1.2.3` / `1.2.3`; pre-releases are not offered
fn version(tag: &str) -> Option<(u64, u64, u64)> {
    let mut it = tag.strip_prefix('v').unwrap_or(tag).split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(v)
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Clone, Deserialize)]
struct ReleaseAsset {
    name: String,
    url: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone)]
struct Latest {
    version: String,
    page: String,
    asset: Option<ReleaseAsset>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Idle,
    Downloading,
    Installing,
    Restarting,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub current: String,
    /// Installed from a release package
    pub packaged: bool,
    /// `None`: not checked yet, or nothing has been released
    pub latest: Option<String>,
    /// Release page of `latest`
    pub page: Option<String>,
    /// `latest` is newer than `current`
    pub available: bool,
    pub phase: Phase,
    /// 0–100 while downloading
    pub percent: u8,
    pub error: Option<String>,
}

struct State {
    latest: Option<Latest>,
    phase: Phase,
    error: Option<String>,
}

struct Inner {
    api: String,
    current: String,
    target: Option<&'static str>,
    /// Folder of the release package this server runs from
    dir: Option<PathBuf>,
    http: reqwest::Client,
    downloaded: AtomicU64,
    /// One update at a time
    running: AtomicBool,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct Updater(Arc<Inner>);

/// The installed package's folder: has `web/` next to the running binary
pub fn package_dir() -> Option<PathBuf> {
    let exe = std::fs::canonicalize(std::env::current_exe().ok()?).ok()?;
    let dir = exe.parent()?;
    (exe.file_name()? == SERVER && dir.join("web/index.html").is_file()).then(|| dir.to_path_buf())
}

impl Updater {
    pub fn new(dir: Option<PathBuf>) -> Self {
        // For trying an update against a local fake of the GitHub API
        let api = std::env::var("SF_UPDATE_API").unwrap_or_else(|_| API.into());
        Self::with(api, env!("CARGO_PKG_VERSION"), platform(), dir)
    }

    fn with(api: String, current: &str, target: Option<&'static str>, dir: Option<PathBuf>) -> Self {
        Self(Arc::new(Inner {
            api,
            current: current.into(),
            target,
            dir,
            http: reqwest::Client::builder().user_agent("software-factory").build().unwrap_or_default(),
            downloaded: AtomicU64::new(0),
            running: AtomicBool::new(false),
            state: Mutex::new(State { latest: None, phase: Phase::Idle, error: None }),
        }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Folder of the installed release package
    pub fn package(&self) -> Option<&Path> {
        self.0.dir.as_deref()
    }

    pub fn status(&self) -> Status {
        let s = self.state();
        let size = s.latest.as_ref().and_then(|l| l.asset.as_ref()).map_or(0, |a| a.size);
        Status {
            current: self.0.current.clone(),
            packaged: self.0.dir.is_some(),
            latest: s.latest.as_ref().map(|l| l.version.clone()),
            page: s.latest.as_ref().map(|l| l.page.clone()),
            available: s.latest.as_ref().is_some_and(|l| version(&l.version) > version(&self.0.current)),
            phase: s.phase,
            percent: (self.0.downloaded.load(Ordering::Relaxed) * 100).checked_div(size).unwrap_or(0).min(100) as u8,
            error: s.error.clone(),
        }
    }

    /// Reads the latest release from GitHub
    pub async fn check(&self) -> anyhow::Result<Status> {
        let url = format!("{}/releases/latest", self.0.api);
        let resp = self.0.http.get(&url).header("accept", "application/vnd.github+json").timeout(Duration::from_secs(20)).send().await?;
        let latest = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            None
        } else {
            let r: Release = resp.error_for_status()?.json().await?;
            let name = self.0.target.map(|t| format!("software-factory-{t}.tar.gz"));
            Some(Latest {
                version: r.tag_name.strip_prefix('v').unwrap_or(&r.tag_name).to_string(),
                page: r.html_url,
                asset: r.assets.into_iter().find(|a| Some(&a.name) == name.as_ref()),
            })
        };
        self.state().latest = latest;
        Ok(self.status())
    }

    /// Downloads and installs the latest release; returns the folder whose server must be started now.
    /// `busy`: awaited right before the files are replaced, since a job
    /// may start during the download.
    async fn install(&self, busy: impl Future<Output = bool>) -> anyhow::Result<PathBuf> {
        let dir = self.0.dir.clone().context(tr!("Bu kurulum kaynak koddan; git ile güncelleyin", "This install was built from source; update it with git"))?;
        self.0.downloaded.store(0, Ordering::Relaxed);
        self.check().await.context(tr!("GitHub'a ulaşılamadı", "Could not reach GitHub"))?;
        if !self.status().available {
            bail!(tr!("Zaten en yeni sürüm kurulu", "The latest version is already installed"));
        }
        let Some(latest) = self.state().latest.clone() else { bail!("no release") };
        let asset = latest.asset.context(tr!("Bu sürümde bu bilgisayar için paket yok", "This release has no package for this computer"))?;
        let sha = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).context("the release file has no SHA-256")?.to_string();

        // On the same file system as the install, so files are moved with a rename
        let work = dir.join(WORK);
        let _ = tokio::fs::remove_dir_all(&work).await;
        tokio::fs::create_dir_all(&work).await.with_context(|| tr!("Kurulum klasörüne yazılamıyor: {}", "Cannot write to the install folder: {}", dir.display()))?;
        let done = self.install_in(&dir, &work, &asset, &sha, &latest.version, busy).await;
        let _ = tokio::fs::remove_dir_all(&work).await;
        done.map(|()| dir)
    }

    async fn install_in(&self, dir: &Path, work: &Path, asset: &ReleaseAsset, sha: &str, version: &str, busy: impl Future<Output = bool>) -> anyhow::Result<()> {
        let archive = work.join("package.tar.gz");
        let req = self.0.http.get(&asset.url).header("accept", "application/octet-stream");
        crate::download::fetch(req, asset.size, sha, &archive, &self.0.downloaded).await.context(tr!("İndirilemedi", "Download failed"))?;

        self.state().phase = Phase::Installing;
        let out = tokio::process::Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(work).stdin(std::process::Stdio::null()).output().await.context("tar")?;
        if !out.status.success() {
            bail!("tar: {}", String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect::<String>());
        }
        let new = work.join("software-factory");
        verify(&new, version).await?;
        if busy.await {
            bail!(busy_message());
        }
        let (dir, new) = (dir.to_path_buf(), new);
        tokio::task::spawn_blocking(move || replace(&dir, &new)).await?
    }
}

fn busy_message() -> String {
    tr!("Çalışan iş var. Bitince ya da durdurunca güncelleyin; güncelleme sunucuyu yeniden başlatır.", "Work is in progress. Update once it finishes or is stopped; the update restarts the server.")
}

/// The unpacked package is complete and its server runs on this computer
async fn verify(new: &Path, version: &str) -> anyhow::Result<()> {
    for f in [SERVER, "sf", "web/index.html"] {
        if !std::fs::symlink_metadata(new.join(f)).is_ok_and(|m| m.is_file()) {
            bail!("incomplete package: {f}");
        }
    }
    let run = tokio::process::Command::new(new.join(SERVER)).arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(30), run).await.context("the new server did not answer")??;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || text.trim() != format!("{SERVER} {version}") {
        let err: String = String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect();
        bail!(tr!("Yeni sürüm bu bilgisayarda çalışmıyor. {err}", "The new version does not run on this computer. {err}"));
    }
    Ok(())
}

/// Moves the new files into place; the old ones go to `.previous`. If a step fails, the old files are put
/// back.
fn replace(dir: &Path, new: &Path) -> anyhow::Result<()> {
    let old = dir.join(PREVIOUS);
    let _ = std::fs::remove_dir_all(&old);
    std::fs::create_dir(&old)?;
    let mut moved: Vec<&str> = vec![];
    let result = PARTS.iter().try_for_each(|name| {
        let (from, to, back) = (new.join(name), dir.join(name), old.join(name));
        if to.is_dir() {
            std::fs::rename(&to, &back)?;
            moved.push(name);
        } else if to.exists() {
            // The name always points at a complete file: a hard link keeps the old one, the rename replaces it
            std::fs::hard_link(&to, &back).or_else(|_| std::fs::copy(&to, &back).map(|_| ()))?;
            moved.push(name);
        }
        std::fs::rename(&from, &to)
    });
    if let Err(e) = result {
        for name in moved.iter().rev() {
            let to = dir.join(name);
            if to.is_dir() {
                let _ = std::fs::remove_dir_all(&to);
            }
            if let Err(e) = std::fs::rename(old.join(name), &to) {
                tracing::error!("could not restore {}: {e}", to.display());
            }
        }
        return Err(e).context(tr!("Dosyalar değiştirilemedi", "Could not replace the files"));
    }
    Ok(())
}

/// Whether a restart would interrupt something: a job that is running or waiting for an answer (its
/// session is open), an agent, a project analysis, a memory task, a model or
/// browser install
async fn busy(s: &AppState) -> bool {
    use crate::jobs::model::JobState;
    if s.orch.agents_running() > 0 || crate::memory_audit::any_running() || s.memory.distilling() || s.memory.local().status().installing || crate::agent::browser::status(&s.data_dir).installing {
        return true;
    }
    for p in s.store.list().await {
        if p.analysis.status == crate::model::AnalysisStatus::Running || s.jobs.list(&p.id).await.iter().any(|j| matches!(j.state, JobState::Running | JobState::Question)) {
            return true;
        }
    }
    false
}

/// Replaces this process with the new server: same process id, terminal, arguments and environment.
/// Returns only on failure.
fn restart(dir: &Path) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    std::process::Command::new(dir.join(SERVER)).args(std::env::args_os().skip(1)).exec()
}

// ---------- endpoints ----------

pub fn routes() -> axum::Router<AppState> {
    use axum::routing::{get, post};
    axum::Router::new().route("/api/system/update", get(status_route).post(install_route)).route("/api/system/update/check", post(check_route))
}

async fn status_route(axum::extract::State(s): axum::extract::State<AppState>) -> axum::Json<Status> {
    axum::Json(s.update.status())
}

async fn check_route(axum::extract::State(s): axum::extract::State<AppState>) -> ApiResult<axum::Json<Status>> {
    match s.update.check().await {
        Ok(st) => Ok(axum::Json(st)),
        Err(e) => {
            tracing::warn!("update check failed: {e:#}");
            Err(ApiError::new(axum::http::StatusCode::BAD_GATEWAY, "update_check", tr!("GitHub'a ulaşılamadı", "Could not reach GitHub")))
        }
    }
}

async fn install_route(_human: crate::human::HumanOnly, axum::extract::State(s): axum::extract::State<AppState>) -> ApiResult<(axum::http::StatusCode, axum::Json<Status>)> {
    if s.update.0.dir.is_none() {
        return Err(ApiError::invalid(tr!("Bu kurulum kaynak koddan; git ile güncelleyin", "This install was built from source; update it with git")));
    }
    if busy(&s).await {
        return Err(ApiError::conflict(busy_message()));
    }
    if s.update.0.running.swap(true, Ordering::SeqCst) {
        return Err(ApiError::conflict(tr!("Güncelleme zaten sürüyor", "An update is already running")));
    }
    {
        let mut st = s.update.state();
        (st.phase, st.error) = (Phase::Downloading, None);
    }
    let st = s.clone();
    tokio::spawn(async move {
        let u = st.update.clone();
        let error = match u.install(busy(&st)).await {
            Ok(dir) => {
                u.state().phase = Phase::Restarting;
                tracing::info!("update installed, restarting");
                // They would be left without an owner
                st.procs.stop_all().await;
                st.memory.local().stop().await;
                let e = restart(&dir);
                tracing::error!("could not restart after the update: {e}");
                tr!("Yeni sürüm kuruldu ama sunucu yeniden başlatılamadı; elle yeniden başlatın. {e}", "The new version is installed but the server could not restart; restart it yourself. {e}")
            }
            Err(e) => {
                tracing::warn!("update failed: {e:#}");
                format!("{e:#}")
            }
        };
        {
            let mut s = u.state();
            (s.phase, s.error) = (Phase::Idle, Some(error));
        }
        u.0.running.store(false, Ordering::SeqCst);
    });
    Ok((axum::http::StatusCode::ACCEPTED, axum::Json(s.update.status())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::testserver::{Fake, serve};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    const TARGET: &str = "test-target";

    fn put(dir: &Path, name: &str, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn read(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap_or_default()
    }

    fn server(says: &str) -> String {
        format!("#!/bin/sh\necho 'sf-server {says}'\n")
    }

    /// An install of 0.1.0
    fn installed(root: &Path) -> PathBuf {
        let dir = root.join("app");
        put(&dir, SERVER, &server("0.1.0"));
        put(&dir, "sf", "old sf");
        put(&dir, "web/index.html", "old ui");
        put(&dir, "web/assets/old.js", "old");
        dir
    }

    /// Release archive made of the given files
    fn package(root: &Path, files: &[(&str, &str)]) -> Vec<u8> {
        let src = root.join("pkg");
        for (n, t) in files {
            put(&src.join("software-factory"), n, t);
        }
        let out = root.join("p.tar.gz");
        assert!(std::process::Command::new("tar").arg("-czf").arg(&out).arg("-C").arg(&src).arg("software-factory").status().unwrap().success());
        std::fs::read(out).unwrap()
    }

    async fn github(tag: &'static str, asset: &str, body: Vec<u8>, sha: Option<String>) -> Fake {
        let sha = sha.unwrap_or_else(|| crate::download::hex(ring::digest::digest(&ring::digest::SHA256, &body).as_ref()));
        let (name, size) = (asset.to_string(), body.len());
        serve(
            Router::new()
                .route(
                    "/releases/latest",
                    get(move |h: axum::http::HeaderMap| async move {
                        let host = h["host"].to_str().unwrap().to_string();
                        Json(json!({ "tag_name": tag, "html_url": "https://example.com/r", "assets": [
                            { "name": "other.tar.gz", "url": "http://x/", "size": 1, "digest": null },
                            { "name": name, "url": format!("http://{host}/file"), "size": size, "digest": format!("sha256:{sha}") },
                        ]}))
                    }),
                )
                .route("/file", get(move || async move { body })),
        )
        .await
    }

    fn updater(f: &Fake, dir: Option<PathBuf>) -> Updater {
        Updater::with(f.url.as_str().trim_end_matches('/').into(), "0.1.0", Some(TARGET), dir)
    }

    const ASSET: &str = "software-factory-test-target.tar.gz";

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version("v0.10.0") > version("0.9.9"));
        assert_eq!(version("v1.2.3"), Some((1, 2, 3)));
        for bad in ["v1.2", "1.2.3.4", "v1.2.3-rc1", "nightly", ""] {
            assert_eq!(version(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn installs_every_part_and_keeps_the_old_version() {
        let d = tempfile::tempdir().unwrap();
        let dir = installed(d.path());
        let new = server("0.2.0");
        let body = package(d.path(), &[(SERVER, &new), ("sf", "new sf"), ("web/index.html", "new ui")]);
        let f = github("v0.2.0", ASSET, body, None).await;
        let u = updater(&f, Some(dir.clone()));
        assert!(u.check().await.unwrap().available);
        assert_eq!(u.install(async { false }).await.unwrap(), dir);
        assert_eq!((read(&dir, SERVER), read(&dir, "sf"), read(&dir, "web/index.html")), (new, "new sf".into(), "new ui".into()));
        assert!(!dir.join("web/assets/old.js").exists(), "the old UI is replaced as a whole");
        assert_eq!((read(&dir, ".previous/sf-server"), read(&dir, ".previous/web/index.html")), (server("0.1.0"), "old ui".into()));
        assert!(!dir.join(WORK).exists());
        assert_eq!(u.status().percent, 100);
    }

    #[tokio::test]
    async fn a_bad_package_changes_nothing() {
        let ok = server("0.2.0");
        let all = |s: &'static str| vec![(SERVER, s), ("sf", "x"), ("web/index.html", "x")];
        let cases = [
            ("checksum", vec![(SERVER, ok.as_str()), ("sf", "x"), ("web/index.html", "x")], Some("0".repeat(64))),
            ("incomplete", vec![(SERVER, ok.as_str()), ("sf", "x")], None),
            ("does not run", all("#!/bin/sh\necho broken >&2; exit 1\n"), None),
            ("does not run", all("#!/bin/sh\necho 'sf-server 0.1.5'\n"), None),
        ];
        for (expect, files, sha) in cases {
            let d = tempfile::tempdir().unwrap();
            let dir = installed(d.path());
            let f = github("v0.2.0", ASSET, package(d.path(), &files), sha).await;
            let e = format!("{:#}", updater(&f, Some(dir.clone())).install(async { false }).await.unwrap_err());
            assert!(e.contains(expect), "{expect}: {e}");
            assert_eq!((read(&dir, SERVER), read(&dir, "web/index.html")), (server("0.1.0"), "old ui".into()), "{expect}");
            assert!(!dir.join(WORK).exists() && !dir.join(PREVIOUS).exists());
        }
    }

    #[tokio::test]
    async fn nothing_is_replaced_if_work_started_during_the_download() {
        let d = tempfile::tempdir().unwrap();
        let dir = installed(d.path());
        let body = package(d.path(), &[(SERVER, &server("0.2.0")), ("sf", "x"), ("web/index.html", "x")]);
        let f = github("v0.2.0", ASSET, body, None).await;
        let e = updater(&f, Some(dir.clone())).install(async { true }).await.unwrap_err();
        assert!(e.to_string().contains("in progress"), "{e}");
        assert_eq!(read(&dir, "sf"), "old sf");
    }

    #[test]
    fn a_failed_replace_puts_the_old_files_back() {
        let d = tempfile::tempdir().unwrap();
        let dir = installed(d.path());
        let new = d.path().join("new");
        put(&new, "web/index.html", "new ui");
        put(&new, "sf", "new sf");
        // no server binary: the last step fails
        assert!(replace(&dir, &new).is_err());
        assert_eq!((read(&dir, SERVER), read(&dir, "sf"), read(&dir, "web/index.html")), (server("0.1.0"), "old sf".into(), "old ui".into()));
        assert!(dir.join("web/assets/old.js").exists());
    }

    #[tokio::test]
    async fn same_or_older_release_is_not_offered() {
        let d = tempfile::tempdir().unwrap();
        for tag in ["v0.1.0", "v0.0.9", "nightly"] {
            let dir = installed(d.path());
            let f = github(tag, ASSET, vec![1], None).await;
            let u = updater(&f, Some(dir));
            assert!(!u.check().await.unwrap().available, "{tag}");
            assert!(u.install(async { false }).await.is_err());
            assert!(f.hits().iter().all(|h| h.path != "/file"), "{tag}");
        }
    }

    #[tokio::test]
    async fn no_release_and_no_package_for_this_computer() {
        let f = serve(Router::new()).await;
        let st = updater(&f, None).check().await.unwrap();
        assert!(st.latest.is_none() && !st.available && !st.packaged);
        let d = tempfile::tempdir().unwrap();
        let f = github("v0.2.0", "software-factory-else.tar.gz", vec![1], None).await;
        let e = updater(&f, Some(installed(d.path()))).install(async { false }).await.unwrap_err();
        assert!(e.to_string().contains("no package"), "{e}");
    }

    #[tokio::test]
    async fn install_needs_the_ui_and_idle_jobs() {
        use crate::human::tests::{UI_ORIGIN, post_with};
        use crate::jobs::model::JobState;
        let d = tempfile::tempdir().unwrap();
        let f = github("v0.1.0", ASSET, vec![1], None).await;
        let (_, mut s, _d) = crate::jobs::routes::tests::test_app().await;
        let uri = "/api/system/update";
        let ui = [("origin", UI_ORIGIN)];
        s.update = updater(&f, None);
        let source = crate::api::router(s.clone());
        assert_eq!(post_with(&source, uri, &ui, json!({})).await, 422, "source checkout");
        s.update = updater(&f, Some(installed(d.path())));
        let app = crate::api::router(s.clone());
        assert_eq!(post_with(&app, uri, &[], json!({})).await, 403);
        assert_eq!(post_with(&app, uri, &[("origin", UI_ORIGIN), ("authorization", "Bearer t")], json!({})).await, 403);
        let job = s.jobs.create("p1", "SF", |j| j.state = JobState::Question).await.unwrap();
        assert_eq!(post_with(&app, uri, &ui, json!({})).await, 409, "a job's session is open");
        s.jobs.update("p1", &job.id, |j| j.state = JobState::Waiting).await.unwrap();
        assert_eq!(post_with(&app, uri, &ui, json!({})).await, 202);
    }
}

//! Headless Playwright MCP for the test session: pinned versions, working folder and the `--mcp-config` entry.
//! No file is written into the project; Playwright's working root is the job folder in the SF data folder.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Playwright MCP server (version pinned; runs with `npx -y`)
pub const PLAYWRIGHT_MCP_PKG: &str = "@playwright/mcp@0.0.87";
/// The Playwright that `PLAYWRIGHT_MCP_PKG` depends on; browser binaries are installed with it
pub const PLAYWRIGHT_PKG: &str = "playwright@1.66.0-alpha-2026-12-10";

/// Browser tools the test agent may use. Tools that run arbitrary JS (`browser_evaluate`,
/// `browser_run_code_unsafe`) are left out: `--allowed-origins` is not a security boundary, code inside
/// the page could send requests to other origins (e.g. the SF API). No file upload or cookie/storage either.
pub const ALLOWED: &[&str] = &[
    "mcp__playwright__browser_navigate",
    "mcp__playwright__browser_navigate_back",
    "mcp__playwright__browser_snapshot",
    "mcp__playwright__browser_click",
    "mcp__playwright__browser_type",
    "mcp__playwright__browser_fill_form",
    "mcp__playwright__browser_select_option",
    "mcp__playwright__browser_press_key",
    "mcp__playwright__browser_hover",
    "mcp__playwright__browser_wait_for",
    "mcp__playwright__browser_handle_dialog",
    "mcp__playwright__browser_console_messages",
    "mcp__playwright__browser_network_requests",
    "mcp__playwright__browser_network_request",
    "mcp__playwright__browser_take_screenshot",
    "mcp__playwright__browser_tabs",
    "mcp__playwright__browser_resize",
    "mcp__playwright__browser_close",
];

/// `SF_NPX_BIN` ya da `npx`
pub fn npx_bin() -> String {
    std::env::var("SF_NPX_BIN").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "npx".into())
}

/// Playwright's working root and output folder: `<data>/test-artifacts/<project>/<job>`
pub fn artifacts_dir(data_dir: &Path, project_id: &str, job_id: &str) -> PathBuf {
    data_dir.join("test-artifacts").join(project_id).join(job_id)
}

/// Prepares the test working folder: it is cleared only on a new round (the round marker in the folder
/// differs); a restart within the same round keeps the earlier screenshots.
pub async fn prepare_artifacts(dir: &Path, round: u32) {
    let mark = dir.join(".sf-round");
    let current = tokio::fs::read_to_string(&mark).await.ok();
    if current.as_deref().map(str::trim) != Some(round.to_string().as_str()) {
        let _ = tokio::fs::remove_dir_all(dir).await;
    }
    let _ = tokio::fs::create_dir_all(dir).await;
    let _ = tokio::fs::write(&mark, round.to_string()).await;
}

/// Deletes the job's test output (when the job becomes Done or is deleted).
pub async fn remove_artifacts(data_dir: &Path, project_id: &str, job_id: &str) {
    let dir = artifacts_dir(data_dir, project_id, job_id);
    if tokio::fs::try_exists(&dir).await.unwrap_or(false) {
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}

/// Install marker: `<data>/browser/<PLAYWRIGHT_PKG>.<kind>` (`ok` or `failed`)
pub fn marker(data_dir: &Path, kind: &str) -> PathBuf {
    data_dir.join("browser").join(format!("{PLAYWRIGHT_PKG}.{kind}"))
}

/// Is the browser installed for this SF data folder?
pub fn installed(data_dir: &Path) -> bool {
    marker(data_dir, "ok").is_file()
}

/// Allowed origins: localhost and 127.0.0.1 for each port, joined with `;`
pub fn origins(ports: &[u32]) -> String {
    ports.iter().flat_map(|p| [format!("http://localhost:{p}"), format!("http://127.0.0.1:{p}")]).collect::<Vec<_>>().join(";")
}

/// The `playwright` server in `--mcp-config`: the `sf browser-mcp` launcher changes into `dir` and execs npx.
pub fn server_entry(sf: &str, dir: &Path, ports: &[u32]) -> Value {
    json!({
        "type": "stdio",
        "command": sf,
        "args": [
            "browser-mcp", "--dir", dir.to_string_lossy(), "--",
            npx_bin(), "-y", PLAYWRIGHT_MCP_PKG,
            "--headless", "--isolated", "--ignore-roots", "--browser", "chromium",
            "--output-dir", ".", "--viewport-size", "1280x800",
            "--allowed-origins", origins(ports),
        ]
    })
}

// ---------- install ----------

/// Timeout per install step
const INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const ERROR_TAIL_CHARS: usize = 600;

/// Data folders with an install in progress (in memory; a second install in the same folder gets 409)
fn installing() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static S: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> = std::sync::OnceLock::new();
    S.get_or_init(Default::default)
}

/// Is an install in progress for this data folder?
pub fn is_installing(data_dir: &Path) -> bool {
    installing().lock().unwrap().contains(data_dir)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStatus {
    pub npx: bool,
    pub installed: bool,
    pub installing: bool,
    /// Error of the last failed install (from the `.failed` marker; still visible after a restart)
    pub error: Option<String>,
}

/// Is `npx` runnable (a file if a path is given, otherwise on PATH)?
pub fn npx_available(npx: &str) -> bool {
    if npx.contains('/') {
        return Path::new(npx).is_file();
    }
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(npx).is_file()))
}

pub fn status_with(data_dir: &Path, npx: &str) -> BrowserStatus {
    BrowserStatus {
        npx: npx_available(npx),
        installed: installed(data_dir),
        installing: is_installing(data_dir),
        error: std::fs::read_to_string(marker(data_dir, "failed")).ok().map(|e| e.trim().to_string()),
    }
}

pub fn status(data_dir: &Path) -> BrowserStatus {
    status_with(data_dir, &npx_bin())
}

fn tail(text: &str) -> String {
    let t = text.trim();
    let n = t.chars().count();
    if n <= ERROR_TAIL_CHARS { t.to_string() } else { t.chars().skip(n - ERROR_TAIL_CHARS).collect() }
}

async fn run_step(npx: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(npx);
    cmd.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let line = format!("npx {}", args.join(" "));
    match tokio::time::timeout(INSTALL_TIMEOUT, cmd.output()).await {
        Err(_) => Err(tr!("{line}: zaman aşımı", "{line}: timed out")),
        Ok(Err(e)) => Err(format!("{line}: {e}")),
        Ok(Ok(o)) if o.status.success() => Ok(()),
        Ok(Ok(o)) => {
            let out = format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            Err(format!("{line}: {}", tail(&out)))
        }
    }
}

/// Installs Chromium into Playwright's own cache and caches the MCP package (so the first session does
/// not hit a startup timeout). Writes `.ok` on success, `.failed` with the error text on failure.
async fn install(data_dir: &Path, npx: &str) {
    let dir = data_dir.join("browser");
    let result = async {
        tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
        run_step(npx, &["-y", PLAYWRIGHT_PKG, "install", "chromium"]).await?;
        run_step(npx, &["-y", PLAYWRIGHT_MCP_PKG, "--help"]).await
    }
    .await;
    match result {
        Ok(()) => {
            let _ = tokio::fs::write(marker(data_dir, "ok"), chrono::Utc::now().to_rfc3339()).await;
            let _ = tokio::fs::remove_file(marker(data_dir, "failed")).await;
            tracing::info!("browser installed ({PLAYWRIGHT_PKG})");
        }
        Err(e) => {
            tracing::warn!("browser install failed: {e}");
            let _ = tokio::fs::write(marker(data_dir, "failed"), e).await;
        }
    }
}

/// Starts the install in the background ("Install" / "Retry"): deletes the previous error marker.
/// `Err` if an install is already running in the same data folder.
pub fn start_install_with(data_dir: &Path, npx: &str) -> Result<tokio::task::JoinHandle<()>, ()> {
    let key = data_dir.to_path_buf();
    if !installing().lock().unwrap().insert(key.clone()) {
        return Err(());
    }
    let _ = std::fs::remove_file(marker(data_dir, "failed"));
    let npx = npx.to_string();
    Ok(tokio::spawn(async move {
        install(&key, &npx).await;
        installing().lock().unwrap().remove(&key);
    }))
}

/// At server startup: starts the install if it is not installed, the previous attempt did not fail and
/// npx is available.
pub fn auto_install_with(data_dir: &Path, npx: &str) -> Option<tokio::task::JoinHandle<()>> {
    if installed(data_dir) || marker(data_dir, "failed").exists() || !npx_available(npx) {
        return None;
    }
    start_install_with(data_dir, npx).ok()
}

/// Called only by `main.rs` (tests and `api::router` do not call it).
pub fn auto_install_on_start(data_dir: PathBuf) {
    if auto_install_with(&data_dir, &npx_bin()).is_some() {
        tracing::info!("browser not installed; installing in the background ({PLAYWRIGHT_PKG})");
    }
}

// ---------- endpoints ----------

pub fn routes() -> axum::Router<crate::api::AppState> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/api/system/browser", get(status_route))
        .route("/api/system/browser/install", post(install_route))
}

async fn status_route(axum::extract::State(s): axum::extract::State<crate::api::AppState>) -> axum::Json<BrowserStatus> {
    axum::Json(status(&s.data_dir))
}

async fn install_route(
    axum::extract::State(s): axum::extract::State<crate::api::AppState>,
) -> crate::error::ApiResult<(axum::http::StatusCode, axum::Json<BrowserStatus>)> {
    start_install_with(&s.data_dir, &npx_bin()).map_err(|_| crate::error::ApiError::conflict(tr!("Tarayıcı kurulumu zaten sürüyor", "The browser installation is already running")))?;
    Ok((axum::http::StatusCode::ACCEPTED, axum::Json(status(&s.data_dir))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn artifacts_cleared_only_on_new_round() {
        let d = tempfile::tempdir().unwrap();
        let dir = artifacts_dir(d.path(), "p1", "j1");
        prepare_artifacts(&dir, 0).await;
        std::fs::write(dir.join("shot.png"), "x").unwrap();
        // restart within the same round: earlier screenshots are kept
        prepare_artifacts(&dir, 0).await;
        assert!(dir.join("shot.png").exists());
        // new round: cleared
        prepare_artifacts(&dir, 1).await;
        assert!(dir.is_dir() && !dir.join("shot.png").exists());
        remove_artifacts(d.path(), "p1", "j1").await;
        assert!(!dir.exists());
    }

    #[test]
    fn entry_points_into_artifacts_dir() {
        let data = std::path::Path::new("/data");
        let dir = artifacts_dir(data, "p1", "j1");
        assert_eq!(dir, std::path::PathBuf::from("/data/test-artifacts/p1/j1"));
        let v = server_entry("/bin/sf", &dir, &[5110, 5111]);
        assert_eq!(v["command"], "/bin/sf");
        let args: Vec<String> = v["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
        assert_eq!(&args[..3], ["browser-mcp", "--dir", "/data/test-artifacts/p1/j1"]);
        assert_eq!(args[3], "--");
        for f in ["--headless", "--isolated", "--ignore-roots", PLAYWRIGHT_MCP_PKG] {
            assert!(args.iter().any(|a| a == f), "{f}");
        }
        let origins = &args[args.iter().position(|a| a == "--allowed-origins").unwrap() + 1];
        for o in ["http://localhost:5110", "http://127.0.0.1:5110", "http://localhost:5111", "http://127.0.0.1:5111"] {
            assert!(origins.split(';').any(|x| x == o), "{o} in {origins}");
        }
        assert!(!v.to_string().contains("SF_TOKEN"));
        assert!(v.get("env").is_none());
    }

    #[test]
    fn allowed_excludes_unsafe() {
        assert!(ALLOWED.iter().all(|t| t.starts_with("mcp__playwright__browser_")));
        assert!(ALLOWED.contains(&"mcp__playwright__browser_navigate"));
        for bad in ["evaluate", "run_code", "file_upload", "cookie", "storage", "route", "init"] {
            assert!(!ALLOWED.iter().any(|t| t.contains(bad)), "{bad}");
        }
    }

    use std::os::unix::fs::PermissionsExt;

    /// Fake npx: writes calls to the `calls` file; `mode` ok | fail | slow
    fn fake_npx(dir: &Path, mode: &str) -> String {
        let p = dir.join(format!("npx-{mode}"));
        let body = match mode {
            "fail" => "echo \"$*\" >> \"$(dirname \"$0\")/calls\"; echo 'network down' >&2; exit 1",
            "slow" => "echo \"$*\" >> \"$(dirname \"$0\")/calls\"; sleep 1; exit 0",
            _ => "echo \"$*\" >> \"$(dirname \"$0\")/calls\"; exit 0",
        };
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls")).unwrap_or_default().lines().map(str::to_string).collect()
    }

    #[tokio::test]
    async fn install_writes_marker() {
        let d = tempfile::tempdir().unwrap();
        let npx = fake_npx(d.path(), "ok");
        start_install_with(d.path(), &npx).unwrap().await.unwrap();
        assert!(installed(d.path()));
        let c = calls(d.path());
        assert_eq!(c, [format!("-y {PLAYWRIGHT_PKG} install chromium"), format!("-y {PLAYWRIGHT_MCP_PKG} --help")]);
        let st = status_with(d.path(), &npx);
        assert!(st.npx && st.installed && !st.installing && st.error.is_none());
    }

    #[tokio::test]
    async fn failed_install_reports_error_no_marker() {
        let d = tempfile::tempdir().unwrap();
        let npx = fake_npx(d.path(), "fail");
        start_install_with(d.path(), &npx).unwrap().await.unwrap();
        assert!(!installed(d.path()));
        let st = status_with(d.path(), &npx);
        assert!(st.error.as_deref().unwrap_or("").contains("network down"), "{:?}", st.error);
        assert!(!st.installing);
    }

    #[tokio::test]
    async fn second_install_while_running_is_409() {
        let d = tempfile::tempdir().unwrap();
        let npx = fake_npx(d.path(), "slow");
        let h = start_install_with(d.path(), &npx).unwrap();
        assert!(status_with(d.path(), &npx).installing && is_installing(d.path()));
        assert!(start_install_with(d.path(), &npx).is_err());
        assert!(auto_install_with(d.path(), &npx).is_none());
        h.await.unwrap();
        assert!(installed(d.path()));
    }

    #[test]
    fn status_reports_missing_npx() {
        let d = tempfile::tempdir().unwrap();
        let st = status_with(d.path(), "/nonexistent/npx");
        assert!(!st.npx && !st.installed);
        assert!(npx_available(&fake_npx(d.path(), "ok")));
    }

    #[tokio::test]
    async fn startup_installs_once() {
        let d = tempfile::tempdir().unwrap();
        let npx = fake_npx(d.path(), "ok");
        auto_install_with(d.path(), &npx).expect("starts").await.unwrap();
        assert!(installed(d.path()));
        let n = calls(d.path()).len();
        assert!(auto_install_with(d.path(), &npx).is_none());
        assert_eq!(calls(d.path()).len(), n);
    }

    #[tokio::test]
    async fn startup_skips_after_failure() {
        let d = tempfile::tempdir().unwrap();
        let npx = fake_npx(d.path(), "fail");
        start_install_with(d.path(), &npx).unwrap().await.unwrap();
        let n = calls(d.path()).len();
        let ok = fake_npx(d.path(), "ok");
        assert!(auto_install_with(d.path(), &ok).is_none());
        assert_eq!(calls(d.path()).len(), n);
    }

    #[test]
    fn startup_skips_without_npx() {
        let d = tempfile::tempdir().unwrap();
        assert!(auto_install_with(d.path(), "/nonexistent/npx").is_none());
        assert!(!marker(d.path(), "failed").exists());
    }

    #[tokio::test]
    async fn retry_clears_failure() {
        let d = tempfile::tempdir().unwrap();
        start_install_with(d.path(), &fake_npx(d.path(), "fail")).unwrap().await.unwrap();
        assert!(marker(d.path(), "failed").exists());
        start_install_with(d.path(), &fake_npx(d.path(), "ok")).unwrap().await.unwrap();
        assert!(!marker(d.path(), "failed").exists());
        assert!(installed(d.path()));
    }

    #[tokio::test]
    async fn routes_report_status_and_conflict() {
        let (app, s, _d) = crate::jobs::routes::tests::test_app().await;
        let (st, v) = crate::jobs::routes::tests::call(&app, "GET", "/api/system/browser", None).await;
        assert_eq!(st, axum::http::StatusCode::OK);
        assert_eq!(v["installed"], false);
        assert!(v["npx"].is_boolean() && v["installing"].is_boolean() && v.get("error").is_some());
        // second request while the install is running: 409
        let npx = fake_npx(&s.data_dir, "slow");
        let h = start_install_with(&s.data_dir, &npx).unwrap();
        let (st, _) = crate::jobs::routes::tests::call(&app, "POST", "/api/system/browser/install", None).await;
        assert_eq!(st, axum::http::StatusCode::CONFLICT);
        h.await.unwrap();
    }

    #[test]
    fn installed_reads_marker() {
        let d = tempfile::tempdir().unwrap();
        assert!(!installed(d.path()));
        let m = marker(d.path(), "ok");
        std::fs::create_dir_all(m.parent().unwrap()).unwrap();
        std::fs::write(&m, "").unwrap();
        assert!(installed(d.path()));
    }
}

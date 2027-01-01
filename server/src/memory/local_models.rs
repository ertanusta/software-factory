//! Local models: `multilingual-e5-small` (semantic search) and `bge-reranker-v2-m3` (reranking).
//! llama.cpp's `llama-server` runs as a sidecar process, only on 127.0.0.1 and with a random API key.
//! If not installed, or if any step fails, calls return `None`; search carries on without models.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use serde::Serialize;
use serde_json::{json, Value};

use super::vectors::DIM;

const LLAMA: &str = "llama-b13805";
/// Install marker; bumped when one of the pinned files changes
const READY: &str = "ready-1";

/// File to download. A file sitting under its final name is verified (verification happens before the
/// rename).
#[derive(Clone, Debug)]
pub struct Asset {
    pub file: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    /// `tar.gz`: extracted into the `LLAMA` folder after verification
    pub archive: bool,
}

fn platform_assets(os: &str, arch: &str) -> Option<Vec<Asset>> {
    let (name, size, sha) = match (os, arch) {
        ("macos", "aarch64") => ("macos-arm64", 17971972, "5b5650479549b1f7d0d0a72d3155908a367d853402b3793b78609d8e15c6841b"),
        ("linux", "x86_64") => ("ubuntu-x64", 24877904, "6c2631f792b1e86b9da1f8b9863b8013029a0a435f6091ce5f2c0c598261fad4"),
        ("linux", "aarch64") => ("ubuntu-arm64", 20310927, "85e09dc2a07146a566c801566b8dc3a3f5461b163ee95e4d1c32ab0abfd6af36"),
        _ => return None,
    };
    Some(vec![
        Asset {
            file: format!("{LLAMA}.tar.gz"),
            url: format!("https://github.com/ggml-org/llama.cpp/releases/download/b13805/llama-b13805-bin-{name}.tar.gz"),
            sha256: sha.into(),
            size,
            archive: true,
        },
        Asset {
            file: Kind::Embed.model().into(),
            url: "https://huggingface.co/TwinSunsLLC/multilingual-e5-small-gguf/resolve/b6cac9615d4ecce28d7f22539b7322d695fc2886/multilingual-e5-small-q8_0.gguf".into(),
            sha256: "e011debc1208e31bf7b6aebee2d9fc8bd2ca11694a77ed66ac9d0c9d0a877c93".into(),
            size: 132439008,
            archive: false,
        },
        Asset {
            file: Kind::Rerank.model().into(),
            url: "https://huggingface.co/gpustack/bge-reranker-v2-m3-GGUF/resolve/3093af03b1a635e67b084b1d8c03c5f5e020fd05/bge-reranker-v2-m3-Q8_0.gguf".into(),
            sha256: "a43c7c9b11a4c1517e5bf95151960e1621d1b72f7a493364b01e386cf1aaa1d3".into(),
            size: 635676416,
            archive: false,
        },
    ])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Embed,
    Rerank,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Embed => "embed",
            Kind::Rerank => "rerank",
        }
    }
    fn model(self) -> &'static str {
        match self {
            Kind::Embed => "multilingual-e5-small-q8_0.gguf",
            Kind::Rerank => "bge-reranker-v2-m3-Q8_0.gguf",
        }
    }
    /// e5 knows at most 512 positions; the token count does not exceed the character count (apart from the
    /// prefix and special tokens)
    fn args(self) -> &'static [&'static str] {
        match self {
            Kind::Embed => &["--embeddings", "--pooling", "mean", "-c", "512", "-b", "512", "-ub", "512"],
            Kind::Rerank => &["--reranking", "-c", "2048", "-b", "2048", "-ub", "2048"],
        }
    }
}

/// e5 input prefix
#[derive(Clone, Copy, Debug)]
pub enum Input {
    Query,
    Passage,
}

const EMBED_CHARS: usize = 480;
const RERANK_QUERY_CHARS: usize = 500;
const RERANK_DOC_CHARS: usize = 1000;
/// The first start takes much longer than later ones (~14 s on a fast Mac, then ~1 s). It does not hold
/// up search: search has its own time limit.
const START_TIMEOUT: Duration = Duration::from_secs(90);
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// A server that failed to start or does not answer is not retried for this long
const COOLDOWN: Duration = Duration::from_secs(60);
/// Longest wait for a response or data during a download
const STALL: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
/// An idle server unloads the model from memory
const SLEEP_IDLE_SECS: &str = "300";

struct Running {
    /// `None`: the fixed address in tests
    child: Option<tokio::process::Child>,
    url: String,
    key: String,
}

#[derive(Default)]
struct Server {
    running: Option<Running>,
    failed_at: Option<Instant>,
}

struct Inner {
    dir: PathBuf,
    assets: Option<Vec<Asset>>,
    /// Downloads (follows the system proxy setting)
    http: reqwest::Client,
    /// Sidecar processes: no proxy (so that text and key do not leave the computer), connections are not
    /// kept (so a closed connection is not mistaken for a dead server)
    loopback: reqwest::Client,
    installing: AtomicBool,
    downloaded: AtomicU64,
    /// Install error
    error: Mutex<Option<String>>,
    /// Last run error of the installed models (in `Kind` order); a successful call clears it
    broken: Mutex<[Option<String>; 2]>,
    embed: tokio::sync::Mutex<Server>,
    rerank: tokio::sync::Mutex<Server>,
}

#[derive(Clone)]
pub struct LocalModels(Arc<Inner>);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub supported: bool,
    pub installed: bool,
    pub installing: bool,
    /// 0–100 while installing
    pub percent: u8,
    pub size_mb: u64,
    /// Install error, or (while `installed`) why the models are not working
    pub error: Option<String>,
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

impl LocalModels {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_assets(dir, platform_assets(std::env::consts::OS, std::env::consts::ARCH))
    }

    pub fn with_assets(dir: PathBuf, assets: Option<Vec<Asset>>) -> Self {
        Self(Arc::new(Inner {
            dir,
            assets,
            http: reqwest::Client::new(),
            loopback: reqwest::Client::builder().no_proxy().pool_max_idle_per_host(0).build().unwrap_or_default(),
            installing: AtomicBool::new(false),
            downloaded: AtomicU64::new(0),
            error: Mutex::new(None),
            broken: Default::default(),
            embed: Default::default(),
            rerank: Default::default(),
        }))
    }

    /// Models treated as installed, with their servers running at the given address (tests)
    #[cfg(test)]
    pub fn fixed(dir: &Path, url: &str) -> Self {
        let m = Self::with_assets(dir.join("local-models"), Some(vec![]));
        std::fs::create_dir_all(&m.0.dir).unwrap();
        std::fs::write(m.0.dir.join(READY), "").unwrap();
        for s in [&m.0.embed, &m.0.rerank] {
            s.try_lock().unwrap().running = Some(Running { child: None, url: url.trim_end_matches('/').into(), key: "k".into() });
        }
        m
    }

    pub fn ready(&self) -> bool {
        self.0.assets.is_some() && self.0.dir.join(READY).is_file()
    }

    fn total(&self) -> u64 {
        self.0.assets.iter().flatten().map(|a| a.size).sum()
    }

    pub fn status(&self) -> Status {
        let total = self.total();
        let done = self.0.downloaded.load(Ordering::Relaxed);
        Status {
            supported: self.0.assets.is_some(),
            installed: self.ready(),
            installing: self.0.installing.load(Ordering::SeqCst),
            percent: (done * 100).checked_div(total).unwrap_or(0).min(100) as u8,
            size_mb: total.div_ceil(1 << 20),
            error: self.0.error.lock().unwrap_or_else(|e| e.into_inner()).clone().or_else(|| self.0.broken.lock().unwrap_or_else(|e| e.into_inner()).iter().flatten().next().cloned()),
        }
    }

    fn set_broken(&self, k: Kind, e: Option<String>) {
        self.0.broken.lock().unwrap_or_else(|e| e.into_inner())[k as usize] = e;
    }

    // ---------- install ----------

    /// Starts the install (a repair if already installed) in the background; `None` if one is running or the
    /// platform is not supported.
    pub fn start_install(&self) -> Option<tokio::task::JoinHandle<()>> {
        let assets = self.0.assets.clone()?;
        if self.0.installing.swap(true, Ordering::SeqCst) {
            return None;
        }
        self.0.downloaded.store(0, Ordering::Relaxed);
        *self.0.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let me = self.clone();
        Some(tokio::spawn(async move {
            match me.install(&assets).await {
                Ok(()) => tracing::info!("local memory models installed"),
                Err(e) => {
                    tracing::warn!("could not install local memory models: {e:#}");
                    *me.0.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(cut(&format!("{e:#}"), 400));
                }
            }
            me.0.installing.store(false, Ordering::SeqCst);
        }))
    }

    async fn install(&self, assets: &[Asset]) -> anyhow::Result<()> {
        let dir = &self.0.dir;
        tokio::fs::create_dir_all(dir).await.with_context(|| format!("create {}", dir.display()))?;
        // Repair: running servers are dropped, files on disk are verified again
        let _ = tokio::fs::remove_file(dir.join(READY)).await;
        for k in [Kind::Embed, Kind::Rerank] {
            *self.server(k).lock().await = Server::default();
            self.set_broken(k, None);
        }
        for a in assets {
            let target = if a.archive { dir.join(LLAMA) } else { dir.join(&a.file) };
            if tokio::fs::try_exists(&target).await? {
                let ok = if a.archive { self.check_bin().await.is_ok() } else { intact(target.clone(), a.size, a.sha256.clone()).await };
                if ok {
                    self.0.downloaded.fetch_add(a.size, Ordering::Relaxed);
                    continue;
                }
                if a.archive {
                    tokio::fs::remove_dir_all(&target).await?;
                } else {
                    tokio::fs::remove_file(&target).await?;
                }
            }
            let part = dir.join(format!("{}.part", a.file));
            let got = self.download(a, &part).await;
            if let Err(e) = got {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(e.context(a.file.clone()));
            }
            if a.archive {
                let r = unpack(&part, &target).await;
                let _ = tokio::fs::remove_file(&part).await;
                r?;
            } else {
                tokio::fs::rename(&part, &target).await?;
            }
        }
        if assets.iter().any(|a| a.archive) {
            self.check_bin().await?;
            // Not counted as installed until both models actually start
            for k in [Kind::Embed, Kind::Rerank] {
                let running = self.spawn(k).await?;
                *self.server(k).lock().await = Server { running: Some(running), failed_at: None };
            }
        }
        tokio::fs::write(dir.join(READY), "").await?;
        Ok(())
    }

    /// Whether `llama-server` can start; a missing system library shows up here (e.g. libgomp on Linux)
    async fn check_bin(&self) -> anyhow::Result<()> {
        let out = tokio::process::Command::new(self.bin()).arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true).output();
        let out = tokio::time::timeout(START_TIMEOUT, out).await.context("llama-server --version timed out")??;
        if !out.status.success() {
            bail!("{}", explain_start_error(&String::from_utf8_lossy(&out.stderr)));
        }
        Ok(())
    }

    /// Downloads the file; error if its size or SHA-256 does not match
    async fn download(&self, a: &Asset, part: &Path) -> anyhow::Result<()> {
        use tokio::io::AsyncWriteExt;
        let mut resp = tokio::time::timeout(STALL, self.0.http.get(&a.url).send()).await.context("download stalled")??.error_for_status()?;
        let mut f = tokio::fs::File::create(part).await?;
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        let mut n = 0u64;
        while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk()).await.context("download stalled")?? {
            n += chunk.len() as u64;
            if n > a.size {
                bail!("unexpected size");
            }
            hash.update(&chunk);
            f.write_all(&chunk).await?;
            self.0.downloaded.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        f.flush().await?;
        // So a power cut does not leave a half file under the final name
        f.sync_all().await?;
        let sum: String = hash.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if n != a.size || sum != a.sha256 {
            bail!("checksum mismatch");
        }
        Ok(())
    }

    // ---------- servers ----------

    fn bin(&self) -> PathBuf {
        self.0.dir.join(LLAMA).join("llama-server")
    }

    fn server(&self, k: Kind) -> &tokio::sync::Mutex<Server> {
        match k {
            Kind::Embed => &self.0.embed,
            Kind::Rerank => &self.0.rerank,
        }
    }

    fn pid_file(&self, k: Kind) -> PathBuf {
        self.0.dir.join(format!("{}.pid", k.name()))
    }

    /// Shuts down a server left over from a previous SF run (verifies the pid is still our binary)
    fn reap(&self, k: Kind) {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let file = self.pid_file(k);
        let Some(pid) = std::fs::read_to_string(&file).ok().and_then(|s| s.trim().parse::<u32>().ok()) else { return };
        let _ = std::fs::remove_file(&file);
        let Ok(mut sys) = System::new() else { return };
        let p = Pid::from_u32(pid);
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[p]), true, ProcessRefreshKind::nothing().with_exe(UpdateKind::Always));
        let ours = std::fs::canonicalize(self.bin()).ok();
        let exe = sys.process(p).and_then(|x| x.exe()).and_then(|e| std::fs::canonicalize(e).ok());
        if ours.is_some() && exe == ours {
            crate::slots::procs::signal_pid(pid, true);
        }
    }

    /// At server startup: shuts down leftover processes
    pub fn reap_orphans(&self) {
        self.reap(Kind::Embed);
        self.reap(Kind::Rerank);
    }

    async fn spawn(&self, k: Kind) -> anyhow::Result<Running> {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = &self.0.dir;
        self.reap(k);
        let key = crate::human::random_token();
        let key_file = dir.join(format!("{}.key", k.name()));
        let _ = std::fs::remove_file(&key_file);
        std::io::Write::write_all(&mut std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&key_file)?, key.as_bytes())?;
        // Free port: bound and released; if someone else takes it in between, the server cannot start and is
        // retried after the cooldown
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let log = std::fs::File::create(dir.join(format!("{}.log", k.name())))?;
        let mut child = tokio::process::Command::new(self.bin())
            .arg("-m")
            .arg(dir.join(k.model()))
            .args(["--host", "127.0.0.1", "--port", &port.to_string(), "-np", "1", "--no-webui", "--sleep-idle-seconds", SLEEP_IDLE_SECS, "--api-key-file"])
            .arg(&key_file)
            .args(k.args())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .context("llama-server")?;
        if let Some(pid) = child.id() {
            let _ = std::fs::write(self.pid_file(k), pid.to_string());
        }
        let url = format!("http://127.0.0.1:{port}");
        let until = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(st) = child.try_wait()? {
                bail!("llama-server exited ({st}); {}", dir.join(format!("{}.log", k.name())).display());
            }
            let ok = self.0.loopback.get(format!("{url}/health")).timeout(Duration::from_secs(2)).send().await.is_ok_and(|r| r.status().is_success());
            if ok {
                return Ok(Running { child: Some(child), url, key });
            }
            if Instant::now() > until {
                bail!("llama-server did not become ready");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Address and key of the running server; starts it if needed
    async fn ensure(&self, k: Kind) -> Option<(String, String)> {
        let mut s = self.server(k).lock().await;
        // A repair may have started while waiting for the lock
        if !self.ready() {
            return None;
        }
        if let Some(r) = &mut s.running {
            if r.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(None))) {
                return Some((r.url.clone(), r.key.clone()));
            }
            s.running = None;
        }
        if s.failed_at.is_some_and(|t| t.elapsed() < COOLDOWN) {
            return None;
        }
        match self.spawn(k).await {
            Ok(r) => {
                let out = (r.url.clone(), r.key.clone());
                *s = Server { running: Some(r), failed_at: None };
                Some(out)
            }
            Err(e) => {
                tracing::warn!("local model server did not start ({}): {e:#}", k.name());
                s.failed_at = Some(Instant::now());
                self.set_broken(k, Some(cut(&format!("{e:#}"), 400)));
                None
            }
        }
    }

    /// Runs the request in a separate task: a server that is starting does not die even if the search time
    /// runs out and the caller gives up; a server that does not answer is dropped and goes into cooldown
    async fn call(&self, k: Kind, path: &'static str, body: Value) -> Option<Value> {
        let me = self.clone();
        tokio::spawn(async move { me.call_inner(k, path, body).await }).await.ok().flatten()
    }

    async fn call_inner(&self, k: Kind, path: &str, body: Value) -> Option<Value> {
        let (url, key) = self.ensure(k).await?;
        let r = self.0.loopback.post(format!("{url}{path}")).bearer_auth(key).timeout(CALL_TIMEOUT).json(&body).send().await;
        let e = match r {
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(v) => {
                    self.set_broken(k, None);
                    return Some(v);
                }
                Err(e) => e,
            },
            // The server is up, the request was refused
            Ok(r) => {
                tracing::warn!("local model rejected the request ({}): {}", k.name(), r.status());
                return None;
            }
            Err(e) => e,
        };
        tracing::warn!("local model did not respond ({}): {e}", k.name());
        let mut s = self.server(k).lock().await;
        // A server restarted in the meantime is not touched
        if s.running.as_ref().is_some_and(|r| r.url == url) {
            *s = Server { running: None, failed_at: Some(Instant::now()) };
            self.set_broken(k, Some(tr!("Model yanıt vermedi: {e}", "The model did not respond: {e}")));
        }
        None
    }

    /// Unit vectors of the texts (in input order)
    pub async fn embed(&self, input: Input, texts: &[String]) -> Option<Vec<Vec<f32>>> {
        let prefix = match input {
            Input::Query => "query: ",
            Input::Passage => "passage: ",
        };
        let items: Vec<String> = texts.iter().map(|t| format!("{prefix}{}", cut(t, EMBED_CHARS))).collect();
        let v = self.call(Kind::Embed, "/v1/embeddings", json!({ "input": items })).await?;
        let rows = v.get("data")?.as_array()?;
        let mut out: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        for (i, r) in rows.iter().enumerate() {
            let at = r.get("index").and_then(Value::as_u64).map_or(i, |x| x as usize);
            let e: Vec<f32> = r.get("embedding")?.as_array()?.iter().map(|x| x.as_f64().unwrap_or(f64::NAN) as f32).collect();
            let norm = e.iter().map(|x| x * x).sum::<f32>().sqrt();
            if e.len() != DIM || !norm.is_finite() || norm == 0.0 {
                return None;
            }
            *out.get_mut(at)? = Some(e.into_iter().map(|x| x / norm).collect());
        }
        out.into_iter().collect()
    }

    /// Relevance scores of the documents to the query (in input order). Only comparable among themselves;
    /// the absolute values cannot be used as a threshold.
    pub async fn rerank(&self, query: &str, docs: &[String]) -> Option<Vec<f32>> {
        let documents: Vec<String> = docs.iter().map(|d| cut(d, RERANK_DOC_CHARS)).collect();
        let v = self.call(Kind::Rerank, "/v1/rerank", json!({ "query": cut(query, RERANK_QUERY_CHARS), "documents": documents })).await?;
        let mut out: Vec<Option<f32>> = vec![None; docs.len()];
        for r in v.get("results")?.as_array()? {
            let at = r.get("index")?.as_u64()? as usize;
            let s = r.get("relevance_score")?.as_f64()? as f32;
            *out.get_mut(at)? = s.is_finite().then_some(s);
        }
        out.into_iter().collect()
    }
}

/// Whether the file's size and SHA-256 match
async fn intact(path: PathBuf, size: u64, sha256: String) -> bool {
    let check = move || -> std::io::Result<bool> {
        let mut f = std::fs::File::open(path)?;
        if f.metadata()?.len() != size {
            return Ok(false);
        }
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = std::io::Read::read(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
        Ok(hash.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>() == sha256)
    };
    matches!(tokio::task::spawn_blocking(check).await, Ok(Ok(true)))
}

/// System requirements of the prebuilt Linux package (tried in an Ubuntu 24.04 container)
fn explain_start_error(stderr: &str) -> String {
    let e = cut(stderr.trim(), 200);
    if stderr.contains("GLIBC_") {
        return tr!("Bu Linux sürümü eski: glibc 2.38 ya da yenisi gerekir (ör. Ubuntu 24.04, Debian 13). {e}", "This Linux release is too old: glibc 2.38 or newer is required (e.g. Ubuntu 24.04, Debian 13). {e}");
    }
    if stderr.contains("shared libraries") {
        return tr!("Eksik sistem kitaplığı; libgomp1 ve libssl3 paketlerini kurup tekrar deneyin. {e}", "Missing system library; install the libgomp1 and libssl3 packages and try again. {e}");
    }
    format!("llama-server: {e}")
}

/// Extracts the archive into a temporary folder and moves the `LLAMA` folder inside it into place
async fn unpack(archive: &Path, target: &Path) -> anyhow::Result<()> {
    let tmp = target.with_extension("unpack");
    let _ = tokio::fs::remove_dir_all(&tmp).await;
    tokio::fs::create_dir_all(&tmp).await?;
    let out = tokio::process::Command::new("tar").arg("-xzf").arg(archive).arg("-C").arg(&tmp).stdin(std::process::Stdio::null()).output().await.context("tar")?;
    if !out.status.success() {
        bail!("tar: {}", cut(String::from_utf8_lossy(&out.stderr).trim(), 300));
    }
    tokio::fs::rename(tmp.join(LLAMA), target).await.context("unexpected archive layout")?;
    let _ = tokio::fs::remove_dir_all(&tmp).await;
    Ok(())
}

// ---------- endpoints ----------

pub fn routes() -> axum::Router<crate::api::AppState> {
    use axum::routing::{get, post};
    axum::Router::new().route("/api/system/memory-models", get(status_route)).route("/api/system/memory-models/install", post(install_route))
}

async fn status_route(axum::extract::State(s): axum::extract::State<crate::api::AppState>) -> axum::Json<Status> {
    axum::Json(s.memory.local().status())
}

async fn install_route(
    axum::extract::State(s): axum::extract::State<crate::api::AppState>,
) -> crate::error::ApiResult<(axum::http::StatusCode, axum::Json<Status>)> {
    let m = s.memory.local();
    if !m.status().supported {
        return Err(crate::error::ApiError::invalid(tr!("Bu bilgisayar için hazır model paketi yok", "There is no prebuilt model package for this computer")));
    }
    if m.start_install().is_none() {
        return Err(crate::error::ApiError::conflict(tr!("Model kurulumu zaten sürüyor", "The model installation is already running")));
    }
    Ok((axum::http::StatusCode::ACCEPTED, axum::Json(m.status())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::testserver::serve;
    use axum::routing::{get, post};
    use axum::{Json, Router};

    fn sha(b: &[u8]) -> String {
        ring::digest::digest(&ring::digest::SHA256, b).as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn asset(url: &reqwest::Url, file: &str, body: &[u8]) -> Asset {
        Asset { file: file.into(), url: format!("{url}{file}"), sha256: sha(body), size: body.len() as u64, archive: false }
    }

    #[tokio::test]
    async fn bad_checksum_is_rejected_and_retry_works() {
        let d = tempfile::tempdir().unwrap();
        // broken content (same size) on the first request, then the correct one
        let n = Arc::new(AtomicU64::new(0));
        let f = serve(Router::new().route("/m.gguf", get(move || async move { if n.fetch_add(1, Ordering::SeqCst) == 0 { "evil" } else { "good" } }))).await;
        let m = LocalModels::with_assets(d.path().join("lm"), Some(vec![asset(&f.url, "m.gguf", b"good")]));
        m.start_install().unwrap().await.unwrap();
        let s = m.status();
        assert!(!s.installed && !s.installing);
        assert!(s.error.unwrap().contains("checksum"));
        assert_eq!(std::fs::read_dir(d.path().join("lm")).unwrap().count(), 0, "no partial file is left");
        m.start_install().unwrap().await.unwrap();
        let s = m.status();
        assert!(s.installed && s.error.is_none());
        assert_eq!(s.percent, 100);
    }

    #[tokio::test]
    async fn finished_files_are_not_downloaded_again() {
        let d = tempfile::tempdir().unwrap();
        let f = serve(Router::new().route("/a.gguf", get(|| async { "aaaa" }))).await;
        let m = LocalModels::with_assets(d.path().join("lm"), Some(vec![asset(&f.url, "a.gguf", b"aaaa"), asset(&f.url, "b.gguf", b"bbbb")]));
        m.start_install().unwrap().await.unwrap();
        m.start_install().unwrap().await.unwrap();
        assert!(!m.ready());
        assert_eq!(f.hits().iter().filter(|h| h.path == "/a.gguf").count(), 1);
        assert_eq!(f.hits().iter().filter(|h| h.path == "/b.gguf").count(), 2);
    }

    #[tokio::test]
    async fn unsupported_platform() {
        assert!(platform_assets("macos", "x86_64").is_none());
        assert!(platform_assets("macos", "aarch64").is_some() && platform_assets("linux", "x86_64").is_some());
        let d = tempfile::tempdir().unwrap();
        let m = LocalModels::with_assets(d.path().into(), None);
        assert!(m.start_install().is_none());
        assert!(!m.status().supported);
        assert!(m.embed(Input::Query, &["x".into()]).await.is_none());
    }

    #[test]
    fn start_error_names_the_missing_requirement() {
        let e = explain_start_error("llama-server: error while loading shared libraries: libgomp.so.1: cannot open shared object file");
        assert!(e.contains("libgomp1") && e.contains("libssl3"), "{e}");
        assert!(explain_start_error("libc.so.6: version `GLIBC_2.38' not found (required by x)").contains("glibc 2.38"));
        assert_eq!(explain_start_error("boom\n"), "llama-server: boom");
    }

    fn vec_of(x: f32) -> Vec<f32> {
        let mut v = vec![0.0; DIM];
        v[0] = x;
        v
    }

    #[tokio::test]
    async fn embed_checks_shape() {
        let d = tempfile::tempdir().unwrap();
        let f = serve(Router::new().route(
            "/v1/embeddings",
            post(|Json(b): Json<Value>| async move {
                let n = b["input"].as_array().unwrap().len();
                Json(match n {
                    // out of order, not unit length
                    2 => json!({"data": [{"index": 1, "embedding": vec_of(-3.0)}, {"index": 0, "embedding": vec_of(2.0)}]}),
                    // missing row
                    3 => json!({"data": [{"index": 0, "embedding": vec_of(1.0)}]}),
                    4 => json!({"data": [{"index": 9, "embedding": vec_of(1.0)}]}),
                    _ => json!({"data": [{"index": 0, "embedding": [1.0, 2.0]}]}),
                })
            }),
        ))
        .await;
        let m = LocalModels::fixed(d.path(), f.url.as_str());
        let t = |n: usize| vec!["ş".repeat(900); n];
        let v = m.embed(Input::Passage, &t(2)).await.unwrap();
        assert_eq!((v[0][0], v[1][0]), (1.0, -1.0));
        let hit = &f.hits()[0];
        assert!(hit.authorized);
        assert_eq!(hit.body["input"][0].as_str().unwrap().chars().count(), "passage: ".len() + EMBED_CHARS);
        for n in [1, 3, 4] {
            assert!(m.embed(Input::Query, &t(n)).await.is_none(), "{n}");
        }
    }

    #[tokio::test]
    async fn rerank_maps_by_index() {
        let d = tempfile::tempdir().unwrap();
        let f = serve(Router::new().route(
            "/v1/rerank",
            post(|Json(b): Json<Value>| async move {
                Json(match b["documents"].as_array().unwrap().len() {
                    2 => json!({"results": [{"index": 1, "relevance_score": -1.5}, {"index": 0, "relevance_score": -9.0}]}),
                    _ => json!({"results": [{"index": 0, "relevance_score": 1.0}]}),
                })
            }),
        ))
        .await;
        let m = LocalModels::fixed(d.path(), f.url.as_str());
        assert_eq!(m.rerank("q", &["a".into(), "b".into()]).await.unwrap(), vec![-9.0, -1.5]);
        assert!(m.rerank("q", &["a".into(), "b".into(), "c".into()]).await.is_none(), "missing scores");
    }

    #[tokio::test]
    async fn failed_server_cools_down() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let m = LocalModels::with_assets(d.path().into(), Some(vec![]));
        std::fs::write(d.path().join(READY), "").unwrap();
        std::fs::create_dir_all(d.path().join(LLAMA)).unwrap();
        std::fs::write(m.bin(), format!("#!/bin/sh\necho x >> '{}/starts'\nexit 1\n", d.path().display())).unwrap();
        std::fs::set_permissions(m.bin(), std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..3 {
            assert!(m.embed(Input::Query, &["x".into()]).await.is_none());
        }
        assert_eq!(std::fs::read_to_string(d.path().join("starts")).unwrap().lines().count(), 1);
    }

    /// A server that does not answer (died) is dropped and goes into cooldown
    #[tokio::test]
    async fn dead_server_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let m = LocalModels::fixed(d.path(), "http://127.0.0.1:1");
        assert!(m.rerank("q", &["a".into()]).await.is_none());
        let s = m.0.rerank.lock().await;
        assert!(s.running.is_none() && s.failed_at.is_some());
    }

    fn script(m: &LocalModels, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(m.0.dir.join(LLAMA)).unwrap();
        std::fs::write(m.bin(), format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(m.bin(), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A search that is given up on does not kill a starting server and start it over
    #[tokio::test]
    async fn cancelled_call_keeps_the_start_running() {
        let d = tempfile::tempdir().unwrap();
        let m = LocalModels::with_assets(d.path().into(), Some(vec![]));
        std::fs::write(d.path().join(READY), "").unwrap();
        script(&m, &format!("echo x >> '{}/starts'\nexec sleep 20", d.path().display()));
        for _ in 0..2 {
            let r = tokio::time::timeout(Duration::from_millis(700), m.embed(Input::Query, &["x".into()])).await;
            assert!(r.is_err());
        }
        assert_eq!(std::fs::read_to_string(d.path().join("starts")).unwrap().lines().count(), 1);
    }

    /// An address that accepts the connection and never answers does not hold the install forever
    #[tokio::test]
    async fn silent_download_host_fails_the_install() {
        let d = tempfile::tempdir().unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url: reqwest::Url = format!("http://{}/", l.local_addr().unwrap()).parse().unwrap();
        let _hold = tokio::spawn(async move {
            let mut open = vec![];
            while let Ok((s, _)) = l.accept().await {
                open.push(s);
            }
        });
        let m = LocalModels::with_assets(d.path().join("lm"), Some(vec![asset(&url, "m.gguf", b"good")]));
        tokio::time::timeout(Duration::from_secs(10), m.start_install().unwrap()).await.expect("install never ends").unwrap();
        let s = m.status();
        assert!(!s.installing && s.error.is_some());
    }

    /// A model that is installed but cannot start shows in the status; reinstalling replaces the broken file
    #[tokio::test]
    async fn broken_install_is_reported_and_repaired() {
        let d = tempfile::tempdir().unwrap();
        let f = serve(Router::new().route("/m.gguf", get(|| async { "good" }))).await;
        let m = LocalModels::with_assets(d.path().join("lm"), Some(vec![asset(&f.url, "m.gguf", b"good")]));
        m.start_install().unwrap().await.unwrap();
        script(&m, "exit 1");
        std::fs::write(m.0.dir.join("m.gguf"), "go").unwrap();
        assert!(m.status().error.is_none());
        assert!(m.embed(Input::Query, &["x".into()]).await.is_none());
        let s = m.status();
        assert!(s.installed && s.error.is_some(), "start failure is visible");
        m.start_install().unwrap().await.unwrap();
        assert_eq!(std::fs::read_to_string(m.0.dir.join("m.gguf")).unwrap(), "good");
        let s = m.status();
        assert!(s.installed && s.error.is_none());
    }

    /// Requests go straight to the local server even when a system proxy is set.
    /// Runs itself in a separate process so the environment variable does not affect other tests.
    #[tokio::test]
    async fn loopback_ignores_proxy() {
        const CHILD: &str = "SF_TEST_LOOPBACK_CHILD";
        let d = tempfile::tempdir().unwrap();
        if std::env::var(CHILD).is_ok() {
            let f = serve(Router::new().route("/v1/rerank", post(|| async { Json(json!({"results": [{"index": 0, "relevance_score": 1.0}]})) }))).await;
            let m = LocalModels::fixed(d.path(), f.url.as_str());
            assert_eq!(m.rerank("q", &["a".into()]).await, Some(vec![1.0]));
            return;
        }
        let out = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "memory::local_models::tests::loopback_ignores_proxy"])
            .env(CHILD, "1")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("http_proxy", "http://127.0.0.1:1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }
}

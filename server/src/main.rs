#[macro_use]
mod i18n;
mod agent;
mod agent_api;
mod analysis;
mod api;
mod approvals;
mod autonomous;
mod budget_history;
mod chain;
mod claude_files;
mod context_budget;
mod db;
mod doc_refresh;
mod download;
mod error;
mod git;
mod guardrails;
mod human;
mod integrations;
mod jobs;
mod memory;
mod memory_audit;
mod memory_files;
mod memory_guard;
mod memory_lint;
mod model;
mod models;
mod orchestrator;
mod permissions;
mod resources;
mod skill_import;
mod slots;
mod store;
mod ui;
mod unmerged;
mod update;
mod usage;
mod workspace;

use std::net::SocketAddr;

use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

use human::allowed_origins;

fn is_local_host(host: &str) -> bool {
    let hostname = if host.starts_with('[') {
        host.split_once(']').map(|(h, _)| &h[1..]).unwrap_or(host)
    } else {
        host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
    };
    matches!(hostname, "localhost" | "127.0.0.1" | "::1")
}

/// Whether the `Origin` header is accepted. With no header (curl, sf CLI, agents), current behavior:
/// accept. For state changing methods (POST/PUT/PATCH/DELETE) the origin must be on the allow list; for
/// read requests any local origin is enough (with no CORS header the response cannot be read).
fn origin_ok(origin: Option<&str>, method: &axum::http::Method, allowed: &[String]) -> bool {
    let Some(o) = origin else { return true };
    let o = o.trim_end_matches('/').to_ascii_lowercase();
    if method.is_safe() {
        return o.split_once("://").map(|(_, rest)| is_local_host(rest)).unwrap_or(false);
    }
    allowed.contains(&o)
}

/// Because the server reaches the local file system and can start paid analysis:
/// - DNS rebinding: the Host header must be localhost.
/// - CSRF: state changing requests from another site (or another local port) are refused. Known limit:
///   local processes that send no `Origin` (slot app, script) can call the API since there is no
///   authentication; closing this needs a session token.
async fn local_only(axum::extract::State(allowed): axum::extract::State<std::sync::Arc<Vec<String>>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let header_str = |name| h.get(name).and_then(|v: &header::HeaderValue| v.to_str().ok());

    let host_ok = header_str(header::HOST).map(is_local_host).unwrap_or(false);
    let origin_ok = origin_ok(header_str(header::ORIGIN), req.method(), &allowed);
    let fetch_site_ok = !matches!(header_str(header::HeaderName::from_static("sec-fetch-site")), Some("cross-site" | "same-site"));

    if host_ok && origin_ok && fetch_site_ok {
        next.run(req).await
    } else {
        tracing::warn!(?host_ok, ?origin_ok, ?fetch_site_ok, "rejected a non-local request");
        (StatusCode::FORBIDDEN, "localhost only").into_response()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // `--version` is also how an update checks that the new server runs. Anything else is refused: all
    // settings are environment variables, and a mistyped command must not start a server on the user's data.
    if let Some(arg) = std::env::args().nth(1) {
        if arg == "--version" {
            println!("sf-server {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        anyhow::bail!("unknown argument: {arg}");
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "sf_server=info,tower_http=warn".into()))
        .init();

    let data_dir = agent::runner::server_data_dir();
    let port: u16 = std::env::var("SF_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(7171);

    tokio::fs::create_dir_all(&data_dir).await?;
    // Token for the `sf` CLI's management endpoints without Origin (0600)
    human::init_cli_token(&data_dir, port)?;
    // The language setting is loaded first: later messages are produced in the chosen language
    let settings = i18n::SettingsStore::load(&data_dir).await?;
    let store = store::Store::load(&data_dir).await?;
    let jobs = jobs::JobStore::load(&data_dir).await?;
    let leases = slots::lease::Leases::load(&data_dir).await?;
    let secrets = integrations::secrets::Secrets::load(&data_dir).await?;
    let analysis = analysis::AnalysisConfig::from_env();
    tracing::info!(data_dir = %data_dir.display(), model = %analysis.model, effort = %analysis.effort, "Software Factory server starting");

    let models = models::Models::load(&data_dir, &analysis.claude_bin);
    models.spawn();

    let resources = resources::Monitor::new();
    resources.spawn(store.clone());
    // In existing projects, SF files and the worktree folder should be in the local exclude list
    for p in store.list().await {
        api::sync_excludes(&p).await;
        agent::managed::sync_logged(&p).await;
    }

    let package = update::package_dir();
    let orch = orchestrator::Orchestrator::new(&format!("http://127.0.0.1:{port}"));
    let state = api::AppState { orch, models, store, settings, secrets, analysis, resources, jobs, tokens: agent_api::AgentTokens::default(), leases, transcripts: agent::transcript::Transcripts::new(&data_dir), procs: Default::default(), memory: memory::Memory::new(&data_dir, memory::MemoryConfig::from_env()), guard: guardrails::GuardConfig::from_env(), data_dir: data_dir.clone(), update: update::Updater::new(package.clone()), usage: usage::UsageStore::load(&data_dir) };
    slots::watchdog::spawn(state.clone());
    // Headless Chromium for the UI test of the Test stage: if not installed, installed once in the
    // background
    agent::browser::auto_install_on_start(data_dir.clone());
    // For development/browser testing only: check interval of Wait nodes (at least 5 s)
    if let Some(secs) = std::env::var("SF_WAIT_POLL_SECS").ok().and_then(|v| v.parse::<u64>().ok()).filter(|s| *s >= 5) {
        state.orch.set_wait_interval(std::time::Duration::from_secs(secs));
    }
    // For development/browser testing only: check interval of the memory distill queue (at least 5 s)
    if let Some(secs) = std::env::var("SF_MEMORY_POLL_SECS").ok().and_then(|v| v.parse::<u64>().ok()).filter(|s| *s >= 5) {
        state.orch.set_memory_interval(std::time::Duration::from_secs(secs));
    }
    state.memory.local().reap_orphans();
    agent::orphans::reap(&data_dir).await;
    state.orch.start(state.clone());
    human::init(port);
    let mut app = api::router(state);
    if let Some(dir) = &package {
        app = ui::attach(app, &dir.join("web"));
    }
    let app = app
        .layer(middleware::from_fn_with_state(std::sync::Arc::new(allowed_origins(port)), local_only))
        .layer(TraceLayer::new_for_http());

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Method;
    use tower::ServiceExt;

    #[test]
    fn origin_rules() {
        let allowed = allowed_origins(7171);
        let post = Method::POST;
        assert!(origin_ok(None, &post, &allowed));
        assert!(origin_ok(Some("http://localhost:7171"), &post, &allowed));
        assert!(origin_ok(Some("http://127.0.0.1:5173/"), &post, &allowed));
        assert!(!origin_ok(Some("http://localhost:3000"), &post, &allowed), "another local port (slot app)");
        assert!(!origin_ok(Some("https://evil.example"), &post, &allowed));
        assert!(!origin_ok(Some("null"), &Method::DELETE, &allowed));
        assert!(origin_ok(Some("http://localhost:3000"), &Method::GET, &allowed), "reads: any local origin");
        assert!(!origin_ok(Some("https://evil.example"), &Method::GET, &allowed));
    }

    #[tokio::test]
    async fn foreign_origin_post_is_403() {
        let app = axum::Router::new()
            .route("/api/x", axum::routing::post(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(std::sync::Arc::new(allowed_origins(7171)), local_only));
        let send = |origin: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut r = Request::builder().method("POST").uri("/api/x").header(header::HOST, "127.0.0.1:7171");
                if let Some(o) = origin {
                    r = r.header(header::ORIGIN, o);
                }
                app.oneshot(r.body(Body::empty()).unwrap()).await.unwrap().status()
            }
        };
        assert_eq!(send(Some("https://evil.example")).await, StatusCode::FORBIDDEN);
        assert_eq!(send(Some("http://localhost:4000")).await, StatusCode::FORBIDDEN);
        assert_eq!(send(None).await, StatusCode::OK);
        assert_eq!(send(Some("http://localhost:7171")).await, StatusCode::OK);
    }

    #[test]
    fn local_hosts() {
        for h in ["localhost", "localhost:5173", "127.0.0.1:7171", "[::1]:7171"] {
            assert!(is_local_host(h), "{h}");
        }
        for h in ["evil.example", "localhost.evil.com:80", "127.0.0.1.nip.io"] {
            assert!(!is_local_host(h), "{h}");
        }
    }
}

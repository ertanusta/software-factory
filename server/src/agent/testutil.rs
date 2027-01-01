//! Test harness for agent tests: a real git project, `fake-claude.sh` and an HTTP server.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use crate::api::AppState;

pub(crate) struct Harness {
    pub state: AppState,
    pub dir: tempfile::TempDir,
    pub url: String,
    /// File where the fake claude writes `resume=<id>` on every start
    pub log: PathBuf,
}

/// Path of a wrapper that runs the fake `claude` script with `scenario` (so parallel tests do not share
/// the environment).
pub(crate) fn fake_claude(dir: &std::path::Path, scenario: &str, log: &std::path::Path) -> String {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude.sh");
    let wrapper = dir.join("claude");
    std::fs::write(&wrapper, format!("#!/bin/sh\nSF_FAKE_SCENARIO={scenario} SF_FAKE_LOG={} exec {script} \"$@\"\n", log.display())).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    wrapper.to_string_lossy().into_owned()
}

/// Project `p1` (git, 3 slots) is registered; the server listens on a random port.
pub(crate) async fn harness_with(scenario: &str, customize: impl FnOnce(&mut AppState, &mut crate::model::Project, &str)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let proj_dir = dir.path().join("proj");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let mut project = crate::slots::testutil::git_project(&proj_dir);
    let log = dir.path().join("fake.log");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    let mut analysis = crate::analysis::AnalysisConfig::from_env();
    analysis.claude_bin = fake_claude(dir.path(), scenario, &log);
    let mut state = AppState {
        store: crate::store::Store::load(&data).await.unwrap(),
        settings: crate::i18n::SettingsStore::load(&data).await.unwrap(),
        secrets: crate::integrations::secrets::Secrets::load(&data).await.unwrap(),
        analysis,
        models: crate::models::Models::load(&data, "/nonexistent/claude"),
        resources: crate::resources::Monitor::new(),
        jobs: crate::jobs::JobStore::load(&data).await.unwrap(),
        tokens: Default::default(),
        leases: crate::slots::lease::Leases::load(&data).await.unwrap(),
        transcripts: crate::agent::transcript::Transcripts::new(&data),
        orch: crate::orchestrator::Orchestrator::new_with(&url, None, std::time::Duration::from_secs(30)),
        procs: Default::default(),
        memory: crate::memory::testutil::mem(&data),
        guard: crate::guardrails::GuardConfig { claude_bin: "/nonexistent/claude".into(), ..crate::guardrails::GuardConfig::from_env() },
        usage: crate::usage::UsageStore::load(&data),
        data_dir: data,
        update: crate::update::Updater::new(None),
    };
    customize(&mut state, &mut project, &url);
    state.store.insert(project).await.unwrap();
    let app = crate::api::router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Harness { state, dir, url, log }
}

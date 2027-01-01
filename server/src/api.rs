use std::convert::Infallible;
use std::path::{Path, PathBuf};

use axum::extract::{Path as UrlPath, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio_stream::wrappers::BroadcastStream;

use crate::analysis::{self, AnalysisConfig};
use crate::claude_files::{self, ClaudeFile, WriteMode};
use crate::error::{ApiError, ApiResult};
use crate::git;
use crate::i18n::{Settings, SettingsStore, UpdateSettings};
use crate::integrations::{self, secrets::Secrets};
use crate::model::*;
use crate::store::Store;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub settings: SettingsStore,
    /// Selectable Claude models (taken from Claude Code)
    pub models: crate::models::Models,
    pub secrets: Secrets,
    pub analysis: AnalysisConfig,
    pub resources: crate::resources::Monitor,
    pub jobs: crate::jobs::JobStore,
    pub tokens: crate::agent_api::AgentTokens,
    pub leases: crate::slots::lease::Leases,
    pub transcripts: crate::agent::transcript::Transcripts,
    pub orch: crate::orchestrator::Orchestrator,
    pub procs: crate::slots::procs::AppProcs,
    /// Root folder of server data such as app logs
    pub data_dir: PathBuf,
    /// Project job memory (SQLite per project)
    pub memory: crate::memory::Memory,
    /// Model/timeout setting of the agent guardrails
    pub guard: crate::guardrails::GuardConfig,
    /// Self update from GitHub releases
    pub update: crate::update::Updater,
    /// How full the Claude usage limits are
    pub usage: crate::usage::UsageStore,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/fs/home", get(home))
        .route("/api/fs/list", get(list_dir))
        .route("/api/fs/inspect", get(inspect))
        .route("/api/projects", get(list_projects).post(create_project))
        .route("/api/projects/{id}", get(get_project).patch(update_project))
        .route("/api/projects/{id}/git/rescan", post(rescan_git))
        .route("/api/projects/{id}/remote-config", get(remote_config))
        .route("/api/projects/{id}/remote-config/approve", post(approve_remote_config))
        .route("/api/projects/{id}/analyze", post(analyze))
        .route("/api/projects/{id}/doc", get(get_doc))
        .route("/api/projects/{id}/unmerged", get(crate::unmerged::list))
        .route("/api/projects/{id}/autonomous", axum::routing::put(crate::autonomous::switch))
        .route("/api/projects/{id}/doc-refresh", get(crate::doc_refresh::status))
        .route("/api/projects/{id}/claude", get(list_claude_files))
        .route("/api/projects/{id}/context-budget", get(context_budget))
        .route("/api/projects/{id}/memory-lint", get(memory_lint))
        .route("/api/memory-lint/check", post(memory_lint_check))
        .route("/api/projects/{id}/memory-guard", get(guard_status).put(guard_set))
        .route("/api/projects/{id}/memory-audit", get(audit_get).post(audit_start))
        .route("/api/projects/{id}/memory-audit/proposals/{pid}/apply", post(audit_apply))
        .route("/api/projects/{id}/memory-audit/proposals/{pid}/reject", post(audit_reject))
        .route("/api/projects/{id}/eval", get(eval_get))
        .route("/api/projects/{id}/claude/file", get(read_claude_file).put(write_claude_file).delete(delete_claude_file))
        .route("/api/projects/{id}/auto-memory/file", get(read_memory_file).put(write_memory_file))
        .route("/api/claude-global/file", get(read_global_file))
        .route("/api/projects/{id}/claude/skills/import", post(import_skill))
        .route("/api/projects/{id}/claude/skills/{name}", axum::routing::delete(delete_skill))
        .route("/api/projects/{id}/resources", get(project_resources))
        .route("/api/usage", get(get_usage))
        .route("/api/settings", get(get_settings).put(update_settings))
        .route("/api/events", get(events))
        .merge(crate::models::routes())
        .merge(integrations::routes::routes())
        .merge(crate::jobs::routes::routes())
        .merge(crate::slots::routes::routes())
        .merge(crate::agent_api::routes())
        .merge(crate::memory::routes::routes())
        .merge(crate::memory::seed_routes::routes())
        .merge(crate::memory::local_models::routes())
        .merge(crate::permissions::routes())
        .merge(crate::update::routes())
        .merge(crate::agent::browser::routes())
        .merge(crate::guardrails::routes::routes())
        // State-changing requests outside `/api/agent/*` come only from the UI (see `human`)
        .layer(axum::middleware::from_fn(crate::human::guard_mutations))
        .with_state(state)
}

// ---------- helpers ----------

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Expands "~", cleans up extra "/"; turns it into the real path (symlinks) if it exists.
pub(crate) fn normalize(raw: &str) -> PathBuf {
    let raw = raw.trim();
    let p = if raw == "~" {
        home_dir()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(raw)
    };
    let p: PathBuf = p.components().collect();
    std::fs::canonicalize(&p).unwrap_or(p)
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

pub(crate) fn slugify(s: &str) -> String {
    let mapped: String = s
        .trim()
        .chars()
        .flat_map(|c| match c {
            'ç' | 'Ç' => "c".chars().collect::<Vec<_>>(),
            'ğ' | 'Ğ' => vec!['g'],
            'ı' | 'I' | 'İ' => vec!['i'],
            'ö' | 'Ö' => vec!['o'],
            'ş' | 'Ş' => vec!['s'],
            'ü' | 'Ü' => vec!['u'],
            c => c.to_lowercase().collect(),
        })
        .collect();
    let mut out = String::new();
    for c in mapped.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

// ---------- file system ----------

async fn home() -> Json<HomeInfo> {
    let h = home_dir();
    let suggested = ["Projects", "projects", "Developer", "dev", "code", "src", "workspace"]
        .iter()
        .map(|d| h.join(d))
        .find(|p| p.is_dir());
    Json(HomeInfo {
        home: path_str(&h),
        suggested_root: suggested.map(|p| path_str(&p)),
        separator: std::path::MAIN_SEPARATOR.to_string(),
    })
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

async fn list_dir(Query(q): Query<PathQuery>) -> ApiResult<Json<DirListing>> {
    let path = normalize(&q.path);
    if !path.is_dir() {
        return Err(ApiError::not_found(tr!("Klasör bulunamadı", "Folder not found")));
    }
    let listing = tokio::task::spawn_blocking(move || {
        let mut entries: Vec<DirEntry> = std::fs::read_dir(&path)
            .map_err(|e| ApiError::forbidden(tr!("Klasör okunamadı: {e}", "Could not read folder: {e}")))?
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| DirEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                is_git: git::has_git_marker(&e.path()),
                path: path_str(&e.path()),
            })
            .collect();
        entries.sort_by_key(|e| e.name.to_lowercase());
        Ok::<_, ApiError>(DirListing {
            parent: path.parent().map(path_str),
            path: path_str(&path),
            entries,
        })
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(listing))
}

async fn inspect_path(store: &Store, path: &Path) -> PathInspection {
    let meta = tokio::fs::metadata(path).await.ok();
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    let is_empty = is_dir && std::fs::read_dir(path).map(|mut r| r.next().is_none()).unwrap_or(false);
    let repos = if is_dir { git::discover_repos(path).await } else { vec![] };
    PathInspection {
        path: path_str(path),
        exists: meta.is_some(),
        is_dir,
        writable: meta.map(|m| !m.permissions().readonly()).unwrap_or(false),
        is_empty,
        repos,
        existing_project_id: store.find_by_path(&path_str(path)).await.map(|p| p.id),
    }
}

async fn inspect(State(s): State<AppState>, Query(q): Query<PathQuery>) -> Json<PathInspection> {
    Json(inspect_path(&s.store, &normalize(&q.path)).await)
}

// ---------- projects ----------

async fn list_projects(State(s): State<AppState>) -> Json<Vec<Project>> {
    Json(s.store.list().await)
}

async fn get_project(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Project>> {
    s.store.get(&id).await.map(Json).ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))
}

async fn create_project(State(s): State<AppState>, Json(input): Json<CreateProjectInput>) -> ApiResult<Json<Project>> {
    let (path, name, source) = match input {
        CreateProjectInput::Open { path, name } => {
            let path = normalize(&path);
            if !path.is_dir() {
                return Err(ApiError::not_found(tr!("Bu klasör mevcut değil", "This folder does not exist")));
            }
            if s.store.find_by_path(&path_str(&path)).await.is_some() {
                return Err(ApiError::conflict(tr!("Bu klasör zaten bir proje olarak ekli", "This folder is already added as a project")));
            }
            let name = name
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            (path, name, GitLinkSource::AutoDetected)
        }
        CreateProjectInput::Create { parent_path, name, init_git } => {
            let parent = normalize(&parent_path);
            if !parent.is_dir() {
                return Err(ApiError::not_found(tr!("Üst klasör mevcut değil", "Parent folder does not exist")));
            }
            let folder = slugify(&name);
            if folder.is_empty() {
                return Err(ApiError::invalid(tr!("Geçerli bir proje adı girin", "Enter a valid project name")));
            }
            let path = parent.join(&folder);
            if path.exists() {
                return Err(ApiError::conflict(tr!("Bu isimde bir klasör zaten var", "A folder with this name already exists")));
            }
            tokio::fs::create_dir(&path)
                .await
                .map_err(|e| ApiError::forbidden(tr!("Klasör oluşturulamadı: {e}", "Could not create folder: {e}")))?;
            if init_git {
                git::init(&path).await?;
            }
            (path, name.trim().to_string(), if init_git { GitLinkSource::Initialized } else { GitLinkSource::AutoDetected })
        }
    };

    let repos = git::discover_repos(&path).await;
    let project = Project {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        path: path_str(&path),
        created_at: Utc::now(),
        git: ProjectGit {
            linked: !repos.is_empty(),
            source: (!repos.is_empty()).then_some(source),
            repos,
            scanned_at: Some(Utc::now()),
        },
        analysis: Analysis::default(),
        runs: vec![],
        integrations: vec![],
        slots: Default::default(),
        agents: crate::workspace::default_agents(),
        slots_customized: false,
        repo_links: vec![],
        pipeline: Default::default(),
        models_migrated: true,
    };
    let project = s.store.insert(project).await?;
    sync_excludes(&project).await;
    crate::agent::managed::sync_logged(&project).await;

    // The analysis agent starts as soon as the project is connected
    analysis::start(s.store.clone(), s.jobs.clone(), s.analysis.for_project(&project), project.id.clone()).await?;
    Ok(Json(s.store.get(&project.id).await.unwrap_or(project)))
}

async fn update_project(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(input): Json<UpdateProjectInput>,
) -> ApiResult<Json<Project>> {
    let current = s.store.get(&id).await.ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    if input.git_linked == Some(true) && current.git.repos.is_empty() {
        return Err(ApiError::invalid(tr!("Bağlanacak git deposu bulunamadı", "No git repository found to link")));
    }
    let slots = input.slots.map(|x| x.validate()).transpose()?;
    if let Some(x) = &slots {
        x.check_new_commands(&current.slots)?;
    }
    let agents = input.agents.map(crate::workspace::validate_agents).transpose()?;
    let pipeline = input.pipeline.map(|x| x.validate()).transpose()?;
    let repo_links = input.repo_links.map(|l| integrations::validate_repo_links(&current, l)).transpose().map_err(ApiError::invalid)?;
    let p = s
        .store
        .update(&id, |p| {
            if let Some(n) = input.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                p.name = n.to_string();
            }
            if let Some(x) = slots {
                p.slots = x;
                p.slots_customized = true;
            }
            if let Some(x) = agents {
                p.agents = x;
            }
            if let Some(x) = pipeline {
                // Changed only through its own endpoint, after the user has confirmed it
                let autonomous = p.pipeline.autonomous;
                p.pipeline = x;
                p.pipeline.autonomous = autonomous;
            }
            if let Some(x) = repo_links {
                p.repo_links = x;
            }
            if let Some(l) = input.git_linked {
                p.git.linked = l;
                if l && p.git.source.is_none() {
                    p.git.source = Some(GitLinkSource::Manual);
                }
            }
        })
        .await?
        .ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    sync_excludes(&p).await;
    crate::agent::managed::sync_logged(&p).await;
    Ok(Json(p))
}

/// Adds the SF files and the worktree folder to the repo's local exclude list
/// (does not touch `.gitignore`); an error is only logged.
pub async fn sync_excludes(p: &Project) {
    let p = p.clone();
    match tokio::task::spawn_blocking(move || crate::workspace::ensure_excludes(&p)).await {
        Ok(Ok(true)) => tracing::info!("SF files added to .git/info/exclude"),
        Ok(Err(e)) => tracing::warn!("could not update .git/info/exclude: {e}"),
        _ => {}
    }
}

async fn rescan_git(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Project>> {
    let current = s.store.get(&id).await.ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    let repos = git::discover_repos(Path::new(&current.path)).await;
    let p = s
        .store
        .update(&id, |p| {
            let had_none = p.git.repos.is_empty();
            p.git.repos = repos;
            p.git.scanned_at = Some(Utc::now());
            if p.git.repos.is_empty() {
                p.git.linked = false;
                p.git.source = None;
            } else if had_none {
                p.git.linked = true;
                p.git.source = Some(GitLinkSource::AutoDetected);
            }
        })
        .await?
        .ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    sync_excludes(&p).await;
    Ok(Json(p))
}

// ---------- remote connection setting approval ----------

/// Screen view of an entry: executable value in full, sensitive parts masked in the others
/// (full on a `reveal` request). Approval is requested with a list of `fingerprint`s (HMAC).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EntryView {
    key: String,
    value: String,
    fingerprint: String,
    approved: bool,
    /// Part of it is hidden in the view (full value via `?reveal=<repo>`)
    masked: bool,
    /// Cannot be approved: it refers to a path inside the project or a relative path
    rejected: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteConfigView {
    repo: String,
    name: String,
    entries: Vec<EntryView>,
    needs_approval: bool,
    /// One of the entries is shown masked: the full value must be seen before approval
    masked: bool,
    /// Values are unmasked in this response
    revealed: bool,
    error: Option<String>,
}

async fn remote_config_views(s: &AppState, p: &Project, reveal: Option<&str>) -> ApiResult<Vec<RemoteConfigView>> {
    let key = s.secrets.hmac_key().await?;
    let mut out = vec![];
    for r in &p.git.repos {
        let revealed = reveal == Some(r.rel_path.as_str());
        let mut v = RemoteConfigView { repo: r.rel_path.clone(), name: r.name.clone(), entries: vec![], needs_approval: false, masked: false, revealed, error: None };
        let roots = git::trust_roots(p, &r.root);
        match git::remote_trust_entries(Path::new(&r.root)).await {
            Some(entries) => {
                let approved_list = s.secrets.remote_approval(&p.id, &r.rel_path).await;
                let mut left: Vec<&str> = approved_list.iter().map(|a| a.fingerprint.as_str()).collect();
                for e in entries {
                    let fingerprint = e.fingerprint(&key);
                    let rejected = git::path_violation(&e, &roots).map(|v| v.message());
                    let approved = rejected.is_none()
                        && match left.iter().position(|x| *x == fingerprint) {
                            Some(i) => {
                                left.swap_remove(i);
                                true
                            }
                            None => false,
                        };
                    let masked = !revealed && e.is_masked();
                    v.needs_approval |= !approved;
                    v.masked |= masked;
                    let (key, value) = if revealed { (e.key.clone(), e.value.clone()) } else { (e.display_key(), e.display_value()) };
                    v.entries.push(EntryView { key, value, fingerprint, approved, masked, rejected });
                }
            }
            None => {
                v.needs_approval = true;
                v.error = Some(tr!("Depo yapılandırması okunamadı", "Could not read the repository configuration"));
            }
        }
        out.push(v);
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
struct RemoteConfigQuery {
    /// This repo's values are returned unmasked (only in this response; stored nowhere)
    reveal: Option<String>,
}

async fn remote_config(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Query(q): Query<RemoteConfigQuery>) -> ApiResult<Json<Vec<RemoteConfigView>>> {
    let p = s.store.get(&id).await.ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    Ok(Json(remote_config_views(&s, &p, q.reveal.as_deref()).await?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApproveBody {
    repo: String,
    /// Fingerprints of the list the client saw
    fingerprints: Vec<String>,
    /// The client saw the values unmasked (required if there is a masked entry)
    #[serde(default)]
    revealed: bool,
}

async fn approve_remote_config(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(b): Json<ApproveBody>) -> ApiResult<Json<Vec<RemoteConfigView>>> {
    let p = s.store.get(&id).await.ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    let repo = p.git.repos.iter().find(|r| r.rel_path == b.repo).ok_or_else(|| ApiError::not_found(tr!("Depo bulunamadı", "Repository not found")))?;
    let current = git::remote_trust_entries(Path::new(&repo.root))
        .await
        .ok_or_else(|| ApiError::conflict(tr!("Depo yapılandırması okunamadı", "Could not read the repository configuration")))?;
    let key = s.secrets.hmac_key().await?;
    let mut now: Vec<String> = current.iter().map(|e| e.fingerprint(&key)).collect();
    let mut seen = b.fingerprints.clone();
    now.sort();
    seen.sort();
    if now != seen {
        // A value the user has not seen cannot be approved
        return Err(ApiError::conflict(tr!("Ayarlar değişmiş; listeyi yenileyip tekrar onayla", "The settings changed; reload the list and approve again")));
    }
    let roots = git::trust_roots(&p, &repo.root);
    if let Some((e, v)) = current.iter().find_map(|e| git::path_violation(e, &roots).map(|r| (e, r))) {
        let k = e.display_key();
        let r = v.message();
        return Err(ApiError::invalid(tr!(
            "{k} onaylanamaz: {r}. Yalnız ssh ve bilinen seçenekler, bilinen kimlik yardımcıları ya da proje dışındaki mutlak yollar onaylanabilir.",
            "{k} cannot be approved: {r}. Only ssh with known options, known credential helpers or absolute paths outside the project can be approved."
        )));
    }
    if !b.revealed && current.iter().any(|e| e.is_masked()) {
        return Err(ApiError::invalid(tr!(
            "Maskeli değerler var; onaylamadan önce tam değerleri göster",
            "Some values are masked; show the full values before approving"
        )));
    }
    let entries: Vec<ApprovedEntry> = current.iter().map(|e| ApprovedEntry::of(e, &key)).collect();
    s.secrets.set_remote_approval(&p.id, &b.repo, entries).await?;
    Ok(Json(remote_config_views(&s, &p, None).await?))
}

async fn project_resources(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<crate::resources::ResourceReport>> {
    let p = s.store.get(&id).await.ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    Ok(Json(s.resources.report(&p).await))
}

async fn analyze(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Project>> {
    let Some(project) = s.store.get(&id).await else {
        return Err(ApiError::not_found(tr!("Proje bulunamadı", "Project not found")));
    };
    if !analysis::start(s.store.clone(), s.jobs.clone(), s.analysis.for_project(&project), id.clone()).await? {
        return Err(ApiError::conflict(tr!("Analiz zaten çalışıyor", "Analysis is already running")));
    }
    Ok(Json(s.store.get(&id).await.unwrap()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectDoc {
    path: String,
    content: String,
}

async fn get_doc(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<ProjectDoc>> {
    let p = s.store.get(&id).await.ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    let path = p.analysis.doc_path.ok_or_else(|| ApiError::not_found(tr!("Henüz proje belgesi yok", "No project document yet")))?;
    let content = tokio::fs::read_to_string(&path).await.map_err(|_| ApiError::not_found(tr!("Proje belgesi okunamadı", "Could not read the project document")))?;
    Ok(Json(ProjectDoc { path, content }))
}

// ---------- .claude files ----------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeFiles {
    dir: String,
    files: Vec<ClaudeFile>,
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileInput {
    path: String,
    content: String,
    /// if true, returns 409 when the file already exists (creating a new file)
    #[serde(default)]
    create: bool,
    /// if "base64", the content is a binary file (image, font … when importing a skill)
    #[serde(default)]
    encoding: Option<String>,
}

async fn project_root(s: &AppState, id: &str) -> ApiResult<PathBuf> {
    let p = s.store.get(id).await.ok_or_else(|| ApiError::not_found(tr!("Proje bulunamadı", "Project not found")))?;
    let root = PathBuf::from(p.path);
    if !root.is_dir() {
        return Err(ApiError::not_found(tr!("Proje klasörü bulunamadı", "Project folder not found")));
    }
    Ok(root)
}

/// File operations are blocking IO; errors are returned to the user in an understandable form.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> ApiResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::from(anyhow::Error::from(e)))?
        .map_err(|e| {
            if e.is::<claude_files::AlreadyExists>() {
                ApiError::conflict(e.to_string())
            } else {
                ApiError::invalid(format!("{e:#}"))
            }
        })
}

async fn list_claude_files(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<ClaudeFiles>> {
    let root = project_root(&s, &id).await?;
    let dir = path_str(&root.join(claude_files::DIR));
    let files = blocking(move || Ok(claude_files::list(&root))).await?;
    Ok(Json(ClaudeFiles { dir, files }))
}

async fn context_budget(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<crate::context_budget::ContextBudget>> {
    let root = project_root(&s, &id).await?;
    let home = crate::context_budget::claude_home();
    Ok(Json(blocking(move || Ok(crate::context_budget::measure(&root, &home))).await?))
}

async fn memory_lint(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<crate::memory_lint::LintReport>> {
    let root = project_root(&s, &id).await?;
    let dir = crate::context_budget::memory_dir(&crate::context_budget::claude_home(), &root);
    Ok(Json(blocking(move || Ok(crate::memory_lint::lint_dir(&dir, &root, chrono::Utc::now()))).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryCheckBody {
    file_path: String,
    cwd: Option<String>,
}

#[derive(Serialize)]
struct MemoryCheckResult {
    applies: bool,
    file: Option<String>,
    messages: Vec<String>,
}

/// For the Claude Code hook: findings of a single memory file (messages in English)
async fn memory_lint_check(Json(b): Json<MemoryCheckBody>) -> ApiResult<Json<MemoryCheckResult>> {
    let home = crate::context_budget::claude_home();
    let res = blocking(move || {
        let path = std::path::PathBuf::from(&b.file_path);
        let cwd = b.cwd.as_deref().map(std::path::Path::new);
        Ok(match crate::memory_lint::check_for_hook(&path, cwd, &home, chrono::Utc::now()) {
            Some(findings) => MemoryCheckResult {
                applies: true,
                file: Some(b.file_path.clone()),
                messages: findings.iter().map(crate::memory_lint::hook_message).collect(),
            },
            None => MemoryCheckResult { applies: false, file: None, messages: Vec::new() },
        })
    })
    .await?;
    Ok(Json(res))
}

#[derive(Deserialize)]
struct GuardBody {
    enabled: bool,
}

async fn guard_status(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<crate::memory_guard::GuardStatus>> {
    let root = project_root(&s, &id).await?;
    Ok(Json(blocking(move || crate::memory_guard::status(&root)).await?))
}

async fn guard_set(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(b): Json<GuardBody>) -> ApiResult<Json<crate::memory_guard::GuardStatus>> {
    let root = project_root(&s, &id).await?;
    let st = blocking(move || {
        if b.enabled { crate::memory_guard::install(&root, &crate::memory_guard::sf_path()?) } else { crate::memory_guard::uninstall(&root) }
    })
    .await?;
    Ok(Json(st))
}

async fn audit_get(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<Option<crate::memory_audit::Audit>>> {
    project_root(&s, &id).await?;
    let dir = s.data_dir.clone();
    Ok(Json(blocking(move || Ok(crate::memory_audit::load(&dir, &id))).await?))
}

async fn audit_start(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<(StatusCode, Json<crate::memory_audit::Audit>)> {
    let root = project_root(&s, &id).await?;
    let memdir = crate::context_budget::memory_dir(&crate::context_budget::claude_home(), &root);
    let cfg = crate::memory_audit::AuditConfig::from_env();
    let (data_dir, pid, broot) = (s.data_dir.clone(), id.clone(), root.clone());
    match crate::memory_audit::start(s.data_dir.clone(), id, root, memdir, cfg).await {
        Ok(a) => {
            crate::budget_history::record_in_background(data_dir, pid, broot, crate::budget_history::Reason::AuditStart);
            Ok((StatusCode::ACCEPTED, Json(a)))
        }
        Err(e) if e.is::<crate::memory_audit::AlreadyRunning>() => Err(ApiError::conflict(e.to_string())),
        Err(e) => Err(e.into()),
    }
}

fn audit_error(e: anyhow::Error) -> ApiError {
    if e.is::<crate::memory_audit::NoAudit>() {
        ApiError::not_found(e.to_string())
    } else if e.is::<crate::memory_audit::CoverageLost>() {
        ApiError::invalid(e.to_string())
    } else {
        ApiError::new(StatusCode::BAD_REQUEST, "invalid", format!("{e:#}"))
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ApplyBody {
    accept_loss: bool,
}

async fn audit_apply(
    State(s): State<AppState>,
    UrlPath((id, pid)): UrlPath<(String, String)>,
    body: Option<Json<ApplyBody>>,
) -> ApiResult<Json<crate::memory_audit::Audit>> {
    let accept_loss = body.map(|Json(b)| b.accept_loss).unwrap_or(false);
    let root = project_root(&s, &id).await?;
    let memdir = crate::context_budget::memory_dir(&crate::context_budget::claude_home(), &root);
    let dir = s.data_dir.clone();
    let (data_dir, project_id, proposal_id, broot) = (dir.clone(), id.clone(), pid.clone(), root.clone());
    let res = tokio::task::spawn_blocking(move || crate::memory_audit::apply_proposal(&dir, &id, &memdir, &root, &pid, Utc::now(), accept_loss))
        .await
        .map_err(|e| ApiError::from(anyhow::Error::from(e)))?;
    if res.is_ok() {
        crate::budget_history::record_in_background(data_dir, project_id, broot, crate::budget_history::Reason::ProposalApplied { proposal_id });
    }
    res.map(Json).map_err(audit_error)
}

async fn eval_get(State(s): State<AppState>, UrlPath(id): UrlPath<String>) -> ApiResult<Json<crate::budget_history::EvalReport>> {
    project_root(&s, &id).await?;
    let jobs = s.jobs.list(&id).await;
    let dir = s.data_dir.clone();
    Ok(Json(blocking(move || Ok(crate::budget_history::report(&dir, &id, &jobs))).await?))
}

async fn audit_reject(State(s): State<AppState>, UrlPath((id, pid)): UrlPath<(String, String)>) -> ApiResult<Json<crate::memory_audit::Audit>> {
    project_root(&s, &id).await?;
    let dir = s.data_dir.clone();
    let res = tokio::task::spawn_blocking(move || crate::memory_audit::reject_proposal(&dir, &id, &pid))
        .await
        .map_err(|e| ApiError::from(anyhow::Error::from(e)))?;
    res.map(Json).map_err(audit_error)
}

async fn read_claude_file(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<FileQuery>,
) -> ApiResult<Json<ProjectDoc>> {
    let root = project_root(&s, &id).await?;
    let path = q.path.clone();
    let content = blocking(move || claude_files::read(&root, &path)).await?;
    Ok(Json(ProjectDoc { path: q.path, content }))
}

#[derive(Deserialize)]
struct MemoryFileQuery {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryFileInput {
    name: String,
    content: String,
    /// Content as opened in the editor; the save is rejected if the file has changed since
    original: Option<String>,
}

#[derive(Serialize)]
struct MemoryFileSaved {
    path: String,
    backup: String,
}

/// A single `.md` file in the project's auto-memory folder (Context budget card)
async fn read_memory_file(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<MemoryFileQuery>,
) -> ApiResult<Json<ProjectDoc>> {
    let root = project_root(&s, &id).await?;
    let memdir = crate::context_budget::memory_dir(&crate::context_budget::claude_home(), &root);
    let name = q.name.clone();
    let content = blocking(move || crate::memory_files::read(&memdir, &name)).await?;
    Ok(Json(ProjectDoc { path: format!("memory/{}", q.name), content }))
}

/// Writes the single file the user explicitly approved in the UI (backup under `~/.softwarefactory` first)
async fn write_memory_file(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(input): Json<MemoryFileInput>,
) -> ApiResult<Json<MemoryFileSaved>> {
    let root = project_root(&s, &id).await?;
    let memdir = crate::context_budget::memory_dir(&crate::context_budget::claude_home(), &root);
    let backup_root = crate::memory_audit::backup_root(&s.data_dir, &id);
    let path = format!("memory/{}", input.name);
    let res = tokio::task::spawn_blocking(move || {
        crate::memory_files::write(&memdir, &backup_root, &input.name, &input.content, input.original.as_deref(), Utc::now())
    })
    .await
    .map_err(|e| ApiError::from(anyhow::Error::from(e)))?;
    match res {
        Ok(backup) => Ok(Json(MemoryFileSaved { path, backup: path_str(&backup) })),
        Err(e) if e.is::<crate::memory_files::Conflict>() => Err(ApiError::conflict(e.to_string())),
        Err(e) => Err(ApiError::invalid(format!("{e:#}"))),
    }
}

#[derive(Deserialize)]
struct GlobalFileQuery {
    path: String,
}

/// Global `~/.claude/CLAUDE.md`, read only; SF does not write to the global `~/.claude`
async fn read_global_file(Query(q): Query<GlobalFileQuery>) -> ApiResult<Json<ProjectDoc>> {
    let home = crate::context_budget::claude_home();
    let path = q.path.clone();
    let content = blocking(move || crate::memory_files::read_global(&home, &path)).await?;
    Ok(Json(ProjectDoc { path: q.path, content }))
}

async fn write_claude_file(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(input): Json<WriteFileInput>,
) -> ApiResult<Json<ClaudeFile>> {
    let root = project_root(&s, &id).await?;
    let mode = if input.create { WriteMode::Create } else { WriteMode::Overwrite };
    let file = blocking(move || match input.encoding.as_deref() {
        Some("base64") => {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(input.content.trim())
                .map_err(|_| anyhow::anyhow!(tr!("Geçersiz base64 içerik", "Invalid base64 content")))?;
            claude_files::write_bytes(&root, &input.path, &bytes, mode)
        }
        None | Some("utf-8") => claude_files::write(&root, &input.path, &input.content, mode),
        Some(e) => anyhow::bail!(tr!("Desteklenmeyen kodlama: {e}", "Unsupported encoding: {e}")),
    })
    .await?;
    Ok(Json(file))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportSkillInput {
    url: String,
    name: Option<String>,
    #[serde(default)]
    overwrite: bool,
}

/// Downloads a skill from a GitHub folder or SKILL.md URL into the project's `.claude/skills/` folder.
async fn import_skill(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(input): Json<ImportSkillInput>,
) -> ApiResult<Json<crate::skill_import::ImportResult>> {
    let root = project_root(&s, &id).await?;
    let name = input.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    crate::skill_import::import(&root, &input.url, name, input.overwrite).await.map(Json).map_err(|e| {
        if e.is::<crate::skill_import::SkillExists>() {
            ApiError::conflict(e.to_string())
        } else {
            ApiError::invalid(format!("{e:#}"))
        }
    })
}

async fn delete_skill(State(s): State<AppState>, UrlPath((id, name)): UrlPath<(String, String)>) -> ApiResult<StatusCode> {
    let root = project_root(&s, &id).await?;
    blocking(move || claude_files::delete_skill(&root, &name)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_claude_file(
    State(s): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<FileQuery>,
) -> ApiResult<StatusCode> {
    let root = project_root(&s, &id).await?;
    blocking(move || claude_files::delete(&root, &q.path)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- general settings ----------

async fn get_settings(State(s): State<AppState>) -> Json<Settings> {
    Json(s.settings.get().await)
}

async fn update_settings(State(s): State<AppState>, Json(input): Json<UpdateSettings>) -> ApiResult<Json<Settings>> {
    if input.usage_hold_percent.is_some_and(|p| p != 0 && !(50..=99).contains(&p)) {
        return Err(ApiError::invalid(tr!("Kullanım sınırı 0 (kapalı) ya da 50–99 olmalı", "The usage threshold must be 0 (off) or 50–99")));
    }
    let hold = input.usage_hold_percent.is_some();
    let settings = s.settings.update(input).await?;
    if hold {
        // Jobs held by the old threshold may start now
        s.orch.kick_all().await;
    }
    Ok(Json(settings))
}

async fn get_usage(State(s): State<AppState>) -> Json<crate::usage::Usage> {
    Json(s.usage.current())
}

// ---------- live events ----------

async fn events(State(s): State<AppState>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let projects = BroadcastStream::new(s.store.events.subscribe()).filter_map(|r| async move {
        let p = r.ok()?;
        Event::default().event("project").json_data(&p).ok().map(Ok)
    });
    let jobs = BroadcastStream::new(s.jobs.events.subscribe()).filter_map(|r| async move {
        let j = r.ok()?;
        Event::default().event("job").json_data(&j).ok().map(Ok)
    });
    let transcripts = BroadcastStream::new(s.transcripts.events.subscribe()).filter_map(|r| async move {
        let (job_id, item) = r.ok()?;
        Event::default().event("transcript").json_data(serde_json::json!({ "jobId": job_id, "item": item })).ok().map(Ok)
    });
    let models = BroadcastStream::new(s.models.events.subscribe()).filter_map(|r| async move {
        let c = r.ok()?;
        Event::default().event("models").json_data(&c).ok().map(Ok)
    });
    let usage = BroadcastStream::new(s.usage.events.subscribe()).filter_map(|r| async move {
        let u = r.ok()?;
        Event::default().event("usage").json_data(&u).ok().map(Ok)
    });
    let merged = futures_util::stream::select(futures_util::stream::select(projects, jobs), futures_util::stream::select(transcripts, models));
    let merged = futures_util::stream::select(merged, usage);
    Sse::new(merged).keep_alive(KeepAlive::default())
}

#[cfg(test)]
mod tests {
    use super::slugify;


    #[test]
    fn slugify_turkish() {
        assert_eq!(slugify("Sipariş Servisi"), "siparis-servisi");
        assert_eq!(slugify("  Çok Güzel İş!! "), "cok-guzel-is");
        assert_eq!(slugify("ÖĞRENCİ ŞUBESİ"), "ogrenci-subesi");
        assert_eq!(slugify("***"), "");
    }

    #[tokio::test]
    async fn remote_config_lists_and_approves() {
        use crate::jobs::routes::tests::{call, test_app};
        use crate::chain::merge::tests::{origin_and_clone, repo_info, sh};
        use serde_json::json;
        let (app, state, d) = test_app().await;
        let (_, clone) = origin_and_clone(d.path(), "proj");
        let helper_key = "credential.https://bob:hunter2@ex.com.helper";
        sh(&clone, &["config", helper_key, "store --file=/etc/sf-token=abc"]);
        state
            .store
            .update("p1", |p| p.git = crate::model::ProjectGit { linked: true, source: None, repos: vec![repo_info(".", &clone)], scanned_at: None })
            .await
            .unwrap();
        let (st, v) = call(&app, "GET", "/api/projects/p1/remote-config", None).await;
        assert_eq!(st, 200, "{v}");
        assert!(!v.to_string().contains("hunter2"), "{v}");
        let e0 = &v[0]["entries"][0];
        // the executable value is shown in full, the password in the key is masked
        assert_eq!(e0["value"], "store --file=/etc/sf-token=abc");
        assert_eq!(e0["masked"], true);
        assert_eq!(v[0]["masked"], true);
        assert_eq!(v[0]["needsApproval"], true);
        assert_eq!(e0["approved"], false);
        let fp = e0["fingerprint"].as_str().unwrap().to_string();
        // a list that was not shown (wrong) → 409
        let (st, _) = call(&app, "POST", "/api/projects/p1/remote-config/approve", Some(json!({ "repo": ".", "fingerprints": ["x"], "revealed": true }))).await;
        assert_eq!(st, 409);
        let (st, _) = call(&app, "POST", "/api/projects/p1/remote-config/approve", Some(json!({ "repo": "nope", "fingerprints": [fp] }))).await;
        assert_eq!(st, 404);
        // a masked entry cannot be approved without seeing the full value
        let (st, _) = call(&app, "POST", "/api/projects/p1/remote-config/approve", Some(json!({ "repo": ".", "fingerprints": [fp] }))).await;
        assert_eq!(st, 422);
        let (st, r) = call(&app, "GET", "/api/projects/p1/remote-config?reveal=.", None).await;
        assert_eq!(st, 200);
        assert_eq!(r[0]["revealed"], true);
        assert_eq!(r[0]["entries"][0]["key"], helper_key);
        assert_eq!(r[0]["entries"][0]["masked"], false);
        let (st, v) = call(&app, "POST", "/api/projects/p1/remote-config/approve", Some(json!({ "repo": ".", "fingerprints": [fp], "revealed": true }))).await;
        assert_eq!(st, 200, "{v}");
        assert_eq!(v[0]["needsApproval"], false);
        assert!(!v.to_string().contains("hunter2"), "{v}");
        // no approval record/fingerprint in the project response
        let (_, p) = call(&app, "GET", "/api/projects/p1", None).await;
        assert!(p.get("remoteApprovals").is_none(), "{p}");
        assert!(!p.to_string().contains(&fp), "{p}");
        // the fingerprint is not a plain SHA-256 (HMAC with the install key)
        let plain: String = ring::digest::digest(&ring::digest::SHA256, format!("{helper_key}\0store --file=/etc/sf-token=abc").as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert_ne!(fp, plain);
        // a changed value requires approval again
        sh(&clone, &["config", helper_key, "cache"]);
        let (_, v) = call(&app, "GET", "/api/projects/p1/remote-config", None).await;
        assert_eq!(v[0]["needsApproval"], true);
    }

    #[tokio::test]
    async fn remote_config_rejects_project_paths() {
        use crate::jobs::routes::tests::{call, test_app};
        use crate::chain::merge::tests::{origin_and_clone, repo_info, sh};
        use serde_json::json;
        let (app, state, d) = test_app().await;
        let (_, clone) = origin_and_clone(d.path(), "proj");
        sh(&clone, &["config", "core.sshCommand", "ssh -i deploy_key"]);
        let path = clone.to_string_lossy().to_string();
        state
            .store
            .update("p1", |p| {
                p.path = path.clone();
                p.git = crate::model::ProjectGit { linked: true, source: None, repos: vec![repo_info(".", &clone)], scanned_at: None }
            })
            .await
            .unwrap();
        let (_, v) = call(&app, "GET", "/api/projects/p1/remote-config", None).await;
        assert!(v[0]["entries"][0]["rejected"].is_string(), "{v}");
        assert!(!v[0]["entries"][0]["rejected"].as_str().unwrap().contains("deploy_key"), "{v}");
        let fp = v[0]["entries"][0]["fingerprint"].as_str().unwrap().to_string();
        let (st, r) = call(&app, "POST", "/api/projects/p1/remote-config/approve", Some(json!({ "repo": ".", "fingerprints": [fp], "revealed": true }))).await;
        assert_eq!(st, 422, "{r}");
        let inside = format!("ssh -i {}/keys/id", clone.display());
        sh(&clone, &["config", "core.sshCommand", &inside]);
        let (_, v) = call(&app, "GET", "/api/projects/p1/remote-config", None).await;
        assert!(v[0]["entries"][0]["rejected"].is_string(), "{v}");
    }

    #[tokio::test]
    async fn repo_links_validation() {
        use crate::chain::merge::tests::repo_info;
        use crate::integrations::Provider;
        use crate::jobs::routes::tests::{add_integration, call, test_app};
        use serde_json::json;
        let (app, s, d) = test_app().await;
        s.store
            .update("p1", |p| p.git = crate::model::ProjectGit { linked: true, source: None, repos: vec![repo_info(".", d.path()), repo_info("web", d.path())], scanned_at: None })
            .await
            .unwrap();
        let gh = add_integration(&s, Provider::Github, "https://github.com", None).await;
        let gl = add_integration(&s, Provider::Gitlab, "https://gitlab.com", None).await;
        let jira = add_integration(&s, Provider::Jira, "https://acme.atlassian.net", Some("a@b")).await;
        for links in [
            json!([{"repo": "nope", "integrationId": gh, "scope": "o/r"}]),
            json!([{"repo": ".", "integrationId": jira, "scope": "o/r"}]),
            json!([{"repo": ".", "integrationId": gh, "scope": "a/b/c"}]),
            json!([{"repo": ".", "integrationId": gh, "scope": "o/r"}, {"repo": ".", "integrationId": gh, "scope": "o/s"}]),
        ] {
            let (st, v) = call(&app, "PATCH", "/api/projects/p1", Some(json!({ "repoLinks": links }))).await;
            assert_eq!(st, 422, "{links} {v}");
        }
        let (st, p) = call(&app, "PATCH", "/api/projects/p1", Some(json!({ "repoLinks": [{"repo": "web", "integrationId": gl, "scope": " grp/sub/web "}] }))).await;
        assert_eq!(st, 200, "{p}");
        assert_eq!(p["repoLinks"][0]["scope"], "grp/sub/web");
    }

    #[tokio::test]
    async fn removing_integration_drops_links() {
        use crate::integrations::Provider;
        use crate::jobs::routes::tests::{add_integration, call, test_app};
        let (app, s, _d) = test_app().await;
        let gh = add_integration(&s, Provider::Github, "https://github.com", None).await;
        s.store.update("p1", |p| p.repo_links = vec![crate::model::RepoLink { repo: ".".into(), integration_id: gh.clone(), scope: "o/r".into() }]).await.unwrap();
        let (st, p) = call(&app, "DELETE", &format!("/api/projects/p1/integrations/{gh}"), None).await;
        assert_eq!(st, 200, "{p}");
        assert_eq!(p["repoLinks"], serde_json::json!([]));
    }
}

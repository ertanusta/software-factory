//! /api/projects/{id}/integrations endpoints.
//!
//! Saving and credential changes are verified with the provider first; an integration that can't be
//! verified is not saved. The token is not returned in responses, only its last 4 characters show.

use axum::extract::{Path as UrlPath, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;

use super::*;
use crate::api::AppState;
use crate::error::ApiResult;
use crate::model::Project;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/integrations", post(create))
        .route("/api/projects/{id}/integrations/{iid}", axum::routing::patch(update).delete(remove))
        .route("/api/projects/{id}/integrations/{iid}/check", post(check))
        .route("/api/projects/{id}/integrations/{iid}/scopes", get(list_scopes))
        .route("/api/projects/{id}/integrations/{iid}/items", get(list_items))
}

fn project_not_found() -> ApiError {
    ApiError::not_found(tr!("Proje bulunamadı", "Project not found"))
}

fn integration_not_found() -> ApiError {
    ApiError::not_found(tr!("Entegrasyon bulunamadı", "Integration not found"))
}

const MAX_SCOPES: usize = 50;

fn clean_scopes(scopes: Vec<ExternalScope>) -> ApiResult<Vec<ExternalScope>> {
    if scopes.len() > MAX_SCOPES {
        return Err(ApiError::invalid(tr!("En fazla {} kapsam seçilebilir", "At most {} scopes can be selected", MAX_SCOPES)));
    }
    let mut out: Vec<ExternalScope> = vec![];
    for sc in scopes {
        check_id(&sc.id).map_err(|e| ApiError::invalid(e.message(Provider::Github)))?;
        if !out.iter().any(|o| o.id == sc.id) {
            out.push(sc);
        }
    }
    Ok(out)
}

async fn load(s: &AppState, id: &str, iid: &str) -> ApiResult<(Project, Integration, Conn)> {
    let p = s.store.get(id).await.ok_or_else(project_not_found)?;
    let provider = p.integrations.iter().find(|i| i.id == iid).map(|i| i.provider).ok_or_else(integration_not_found)?;
    let (i, conn) = conn_for(&s.secrets, &p, iid).await.map_err(|e| e.into_api(provider))?;
    Ok((p, i, conn))
}

// ---------- create ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    provider: Provider,
    name: Option<String>,
    url: Option<String>,
    account: Option<String>,
    token: String,
    #[serde(default)]
    scopes: Vec<ExternalScope>,
}

async fn create(State(s): State<AppState>, UrlPath(id): UrlPath<String>, Json(input): Json<CreateInput>) -> ApiResult<Json<Project>> {
    s.store.get(&id).await.ok_or_else(project_not_found)?;
    let provider = input.provider;
    let base = normalize_url(provider, input.url.as_deref().unwrap_or_default()).map_err(ApiError::invalid)?;
    let conn = Conn::new(provider, base.clone(), input.account, input.token).map_err(|e| e.into_api(provider))?;
    let user = conn.verify().await.map_err(|e| e.into_api(provider))?;
    let scopes = clean_scopes(input.scopes)?;

    let name = input.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| {
        let host = host_of(&base);
        if provider.default_url().is_some_and(|d| d.ends_with(&host)) { provider.label().to_string() } else { format!("{} · {}", provider.label(), host) }
    });
    let integration = Integration {
        id: uuid::Uuid::new_v4().to_string(),
        provider,
        name,
        url: base.to_string().trim_end_matches('/').to_string(),
        account: conn.account.clone(),
        scopes,
        token_hint: Some(token_hint(&conn.token)),
        insecure: is_insecure(&base),
        status: IntegrationStatus { state: CheckState::Ok, user: Some(user), checked_at: Some(Utc::now()), error: None },
        created_at: Utc::now(),
    };
    s.secrets.set(&integration.id, &conn.token).await?;
    let p = s.store.update(&id, |p| p.integrations.push(integration)).await?.ok_or_else(project_not_found)?;
    Ok(Json(p))
}

// ---------- update ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    name: Option<String>,
    url: Option<String>,
    /// Empty string clears the account
    account: Option<String>,
    /// If empty or absent the current token is kept
    token: Option<String>,
    scopes: Option<Vec<ExternalScope>>,
}

async fn update(
    State(s): State<AppState>,
    UrlPath((id, iid)): UrlPath<(String, String)>,
    Json(input): Json<UpdateInput>,
) -> ApiResult<Json<Project>> {
    let p = s.store.get(&id).await.ok_or_else(project_not_found)?;
    let cur = p.integrations.iter().find(|i| i.id == iid).cloned().ok_or_else(integration_not_found)?;
    let provider = cur.provider;

    let new_token = input.token.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    let creds_changed = new_token.is_some() || input.url.is_some() || input.account.is_some();
    let scopes = input.scopes.map(clean_scopes).transpose()?;

    // If credentials changed, verify with the new ones; if that fails nothing is saved
    let mut verified: Option<(Url, String, Option<String>, String)> = None;
    if creds_changed {
        let base = normalize_url(provider, input.url.as_deref().unwrap_or(&cur.url)).map_err(ApiError::invalid)?;
        let account = match input.account {
            Some(a) => Some(a),
            None => cur.account.clone(),
        };
        // The stored token only goes to the same address; if the address changed it must be re-entered
        let url_changed = base.as_str().trim_end_matches('/') != cur.url.trim_end_matches('/');
        let token = match new_token {
            Some(t) => t,
            None if url_changed => {
                return Err(ApiError::invalid(tr!("Adres değişince token yeniden girilmeli", "Re-enter the token when changing the URL")));
            }
            None => s.secrets.get(&iid).await.ok_or_else(|| ApiError::invalid(tr!("Token gerekli", "A token is required")))?,
        };
        let conn = Conn::new(provider, base.clone(), account, token).map_err(|e| e.into_api(provider))?;
        let user = conn.verify().await.map_err(|e| e.into_api(provider))?;
        verified = Some((base, user, conn.account.clone(), conn.token.clone()));
    }

    if let Some((_, _, _, token)) = &verified {
        s.secrets.set(&iid, token).await?;
    }
    let p = s
        .store
        .update(&id, |p| {
            let Some(i) = p.integrations.iter_mut().find(|i| i.id == iid) else { return };
            if let Some(n) = input.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                i.name = n.to_string();
            }
            if let Some(sc) = scopes {
                i.scopes = sc;
            }
            if let Some((url, user, account, token)) = verified {
                i.insecure = is_insecure(&url);
                i.url = url.to_string().trim_end_matches('/').to_string();
                i.account = account;
                i.token_hint = Some(token_hint(&token));
                i.status = IntegrationStatus { state: CheckState::Ok, user: Some(user), checked_at: Some(Utc::now()), error: None };
            }
        })
        .await?
        .ok_or_else(project_not_found)?;
    Ok(Json(p))
}

async fn remove(State(s): State<AppState>, UrlPath((id, iid)): UrlPath<(String, String)>) -> ApiResult<Json<Project>> {
    let p = s.store.get(&id).await.ok_or_else(project_not_found)?;
    if !p.integrations.iter().any(|i| i.id == iid) {
        return Err(integration_not_found());
    }
    let p = s
        .store
        .update(&id, |p| {
            p.integrations.retain(|i| i.id != iid);
            // Repo links using the deleted integration are removed too
            p.repo_links.retain(|l| l.integration_id != iid);
        })
        .await?
        .ok_or_else(project_not_found)?;
    s.secrets.remove(&iid).await?;
    Ok(Json(p))
}

// ---------- verify / list ----------

/// Retries with the stored credentials; the result (success or not) is written to the status field.
async fn check(State(s): State<AppState>, UrlPath((id, iid)): UrlPath<(String, String)>) -> ApiResult<Json<Project>> {
    let (_, i, conn) = load(&s, &id, &iid).await?;
    let status = match conn.verify().await {
        Ok(user) => IntegrationStatus { state: CheckState::Ok, user: Some(user), checked_at: Some(Utc::now()), error: None },
        Err(e) => IntegrationStatus { state: CheckState::Failed, user: i.status.user, checked_at: Some(Utc::now()), error: Some(e.message(i.provider)) },
    };
    let p = s
        .store
        .update(&id, |p| {
            if let Some(i) = p.integrations.iter_mut().find(|i| i.id == iid) {
                i.status = status;
            }
        })
        .await?
        .ok_or_else(project_not_found)?;
    Ok(Json(p))
}

async fn list_scopes(State(s): State<AppState>, UrlPath((id, iid)): UrlPath<(String, String)>) -> ApiResult<Json<Vec<ExternalScope>>> {
    let (_, i, conn) = load(&s, &id, &iid).await?;
    conn.scopes().await.map(Json).map_err(|e| e.into_api(i.provider))
}

#[derive(Deserialize)]
struct ItemsQuery {
    scope: Option<String>,
}

/// Only that scope if `?scope=` is given, otherwise all selected scopes (at most 10)
async fn list_items(
    State(s): State<AppState>,
    UrlPath((id, iid)): UrlPath<(String, String)>,
    Query(q): Query<ItemsQuery>,
) -> ApiResult<Json<Vec<ExternalItem>>> {
    let (_, i, conn) = load(&s, &id, &iid).await?;
    let targets: Vec<ExternalScope> = match q.scope {
        Some(sid) => vec![i.scopes.iter().find(|sc| sc.id == sid).cloned().ok_or_else(|| {
            ApiError::invalid(tr!("Bu kapsam entegrasyonda seçili değil", "This scope is not selected on the integration"))
        })?],
        None if i.scopes.is_empty() => {
            return Err(ApiError::invalid(tr!("Önce en az bir kapsam seç", "Select at least one scope first")));
        }
        None => i.scopes.iter().take(10).cloned().collect(),
    };
    let results = futures_util::future::join_all(targets.iter().map(|sc| conn.items(sc))).await;
    let mut all = vec![];
    for r in results {
        all.extend(r.map_err(|e| e.into_api(i.provider))?);
    }
    all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    all.truncate(100);
    Ok(Json(all))
}

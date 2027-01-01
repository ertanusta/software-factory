//! App language (Turkish / English). Chosen in General settings; server messages shown to the user and
//! the analysis agent's output language follow it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

static ENGLISH: AtomicBool = AtomicBool::new(true);

pub fn is_en() -> bool {
    #[cfg(test)]
    if TURKISH_TEST.try_with(|_| ()).is_ok() {
        return false;
    }
    ENGLISH.load(Ordering::Relaxed)
}

tokio::task_local! {
    /// Whether we are inside an agent API request (`agent_scope`)
    static AGENT_REQUEST: ();
}

#[cfg(test)]
tokio::task_local! {
    static TURKISH_TEST: ();
}

/// Runs `f` with the Turkish UI. Task-local, so parallel tests keep the English default.
#[cfg(test)]
pub async fn turkish_scope<F: std::future::Future>(f: F) -> F::Output {
    TURKISH_TEST.scope((), f).await
}

/// Runs `f` in agent request scope: error texts produced inside (`err_tr!`) are English.
/// Everything sent to Claude is written in English; user-facing texts such as job events stay on `tr!`.
pub async fn agent_scope<F: std::future::Future>(f: F) -> F::Output {
    AGENT_REQUEST.scope((), f).await
}

/// Are error texts English: the UI is English or we are in an agent request
pub fn errors_en() -> bool {
    is_en() || AGENT_REQUEST.try_with(|_| ()).is_ok()
}

/// For error texts that can go to both the UI and the agent: like `tr!`, but always English in an agent
/// request.
#[macro_export]
macro_rules! err_tr {
    ($tr:literal, $en:literal $(, $a:expr)* $(,)?) => {
        if $crate::i18n::errors_en() { format!($en $(, $a)*) } else { format!($tr $(, $a)*) }
    };
}

/// `tr!("Turkish {x}", "English {x}")`: formats in the active language.
#[macro_export]
macro_rules! tr {
    ($tr:literal, $en:literal $(, $a:expr)* $(,)?) => {
        if $crate::i18n::is_en() { format!($en $(, $a)*) } else { format!($tr $(, $a)*) }
    };
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Tr,
    #[default]
    En,
}

/// App-wide settings (`settings.json`)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub language: Language,
    /// New jobs wait while a Claude usage limit is at least this full; 0 = off
    pub usage_hold_percent: u8,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettings {
    pub language: Option<Language>,
    #[serde(default)]
    pub usage_hold_percent: Option<u8>,
}

#[derive(Clone)]
pub struct SettingsStore {
    file: PathBuf,
    inner: std::sync::Arc<tokio::sync::RwLock<Settings>>,
}

impl SettingsStore {
    pub async fn load(data_dir: &Path) -> anyhow::Result<Self> {
        let file = data_dir.join("settings.json");
        let settings: Settings = match tokio::fs::read(&file).await {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_default(),
            Err(_) => Settings::default(),
        };
        ENGLISH.store(settings.language == Language::En, Ordering::Relaxed);
        Ok(Self { file, inner: std::sync::Arc::new(tokio::sync::RwLock::new(settings)) })
    }

    pub async fn get(&self) -> Settings {
        self.inner.read().await.clone()
    }

    pub async fn update(&self, input: UpdateSettings) -> anyhow::Result<Settings> {
        let mut s = self.inner.write().await;
        if let Some(l) = input.language {
            s.language = l;
            ENGLISH.store(l == Language::En, Ordering::Relaxed);
        }
        if let Some(p) = input.usage_hold_percent {
            s.usage_hold_percent = p;
        }
        let tmp = self.file.with_extension("json.tmp");
        tokio::fs::write(&tmp, serde_json::to_vec_pretty(&*s)?).await?;
        tokio::fs::rename(&tmp, &self.file).await?;
        Ok(s.clone())
    }
}

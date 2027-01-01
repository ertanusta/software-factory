//! Integration tokens: `<data dir>/secrets.json`, readable only by the owner (0600).
//! Kept apart from the project record; never goes into API responses or SSE events.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use tokio::sync::RwLock;

#[derive(Clone)]
pub struct Secrets {
    file: PathBuf,
    inner: Arc<RwLock<HashMap<String, String>>>,
}

const HMAC_ID: &str = "__sf_remote_config_hmac";

fn approval_id(project_id: &str, repo: &str) -> String {
    format!("__sf_remote_approval:{project_id}:{repo}")
}

fn hex_decode(h: &str) -> Option<Vec<u8>> {
    (h.len() == 64).then(|| (0..32).map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).ok()).collect::<Option<Vec<u8>>>()).flatten()
}

impl Secrets {
    pub async fn load(data_dir: &Path) -> anyhow::Result<Self> {
        let file = data_dir.join("secrets.json");
        let map = match tokio::fs::read(&file).await {
            Ok(b) => serde_json::from_slice(&b).context("could not read secrets.json")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self { file, inner: Arc::new(RwLock::new(map)) })
    }

    pub async fn get(&self, id: &str) -> Option<String> {
        self.inner.read().await.get(id).cloned()
    }

    pub async fn set(&self, id: &str, token: &str) -> anyhow::Result<()> {
        let mut g = self.inner.write().await;
        g.insert(id.to_string(), token.to_string());
        self.persist(&g).await
    }

    pub async fn remove(&self, id: &str) -> anyhow::Result<()> {
        let mut g = self.inner.write().await;
        if g.remove(id).is_some() {
            self.persist(&g).await?;
        }
        Ok(())
    }

    /// HMAC key for remote settings fingerprints: 32 random bytes per installation, generated on first use
    /// and stored in this file (0600); never returned by the API.
    pub async fn hmac_key(&self) -> anyhow::Result<Vec<u8>> {
        if let Some(k) = self.inner.read().await.get(HMAC_ID).and_then(|h| hex_decode(h)) {
            return Ok(k);
        }
        let mut g = self.inner.write().await;
        if let Some(k) = g.get(HMAC_ID).and_then(|h| hex_decode(h)) {
            return Ok(k);
        }
        let mut k = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut k).map_err(|_| anyhow::anyhow!("random key generation failed"))?;
        g.insert(HMAC_ID.to_string(), k.iter().map(|b| format!("{b:02x}")).collect());
        self.persist(&g).await?;
        Ok(k.to_vec())
    }

    /// The repo's approved remote settings (empty if none)
    pub async fn remote_approval(&self, project_id: &str, repo: &str) -> Vec<crate::model::ApprovedEntry> {
        self.inner
            .read()
            .await
            .get(&approval_id(project_id, repo))
            .and_then(|v| serde_json::from_str::<crate::model::RemoteApproval>(v).ok())
            .map(|a| a.entries)
            .unwrap_or_default()
    }

    pub async fn set_remote_approval(&self, project_id: &str, repo: &str, entries: Vec<crate::model::ApprovedEntry>) -> anyhow::Result<()> {
        let v = serde_json::to_string(&crate::model::RemoteApproval { entries, approved_at: chrono::Utc::now() })?;
        self.set(&approval_id(project_id, repo), &v).await
    }

    async fn persist(&self, map: &HashMap<String, String>) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec_pretty(map)?;
        let tmp = self.file.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        let file = self.file.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &file)?;
            Ok(())
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn persists_with_owner_only_permissions() {
        let dir = std::env::temp_dir().join(format!("sf-secrets-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let s = Secrets::load(&dir).await.unwrap();
        s.set("a", "tok").await.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("secrets.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let again = Secrets::load(&dir).await.unwrap();
        assert_eq!(again.get("a").await.as_deref(), Some("tok"));
        again.remove("a").await.unwrap();
        assert_eq!(Secrets::load(&dir).await.unwrap().get("a").await, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hmac_key_and_approvals_persist() {
        let d = tempfile::tempdir().unwrap();
        let s = Secrets::load(d.path()).await.unwrap();
        let k = s.hmac_key().await.unwrap();
        assert_eq!(k.len(), 32);
        assert_eq!(s.hmac_key().await.unwrap(), k);
        let e = crate::model::ConfigEntry { key: "core.sshcommand".into(), value: "ssh".into() };
        s.set_remote_approval("p1", ".", vec![crate::model::ApprovedEntry::of(&e, &k)]).await.unwrap();
        let again = Secrets::load(d.path()).await.unwrap();
        assert_eq!(again.hmac_key().await.unwrap(), k);
        assert_eq!(again.remote_approval("p1", ".").await.len(), 1);
        assert!(again.remote_approval("p1", "web").await.is_empty());
        // a different installation has a different key
        let other = tempfile::tempdir().unwrap();
        assert_ne!(Secrets::load(other.path()).await.unwrap().hmac_key().await.unwrap(), k);
    }
}

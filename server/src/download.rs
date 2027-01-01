//! File download with size and SHA-256 verification (local models, updates).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, bail};

/// Longest wait for a response or for the next piece of data
pub const STALL: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes the response to `part`; error if its size or SHA-256 does not match. `progress` grows by the bytes
/// received. The caller removes `part` on error.
pub async fn fetch(req: reqwest::RequestBuilder, size: u64, sha256: &str, part: &Path, progress: &AtomicU64) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut resp = tokio::time::timeout(STALL, req.send()).await.context("download stalled")??.error_for_status()?;
    let mut f = tokio::fs::File::create(part).await?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut n = 0u64;
    while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk()).await.context("download stalled")?? {
        n += chunk.len() as u64;
        if n > size {
            bail!("unexpected size");
        }
        hash.update(&chunk);
        f.write_all(&chunk).await?;
        progress.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }
    f.flush().await?;
    // So a power cut does not leave a half file under the final name
    f.sync_all().await?;
    if n != size || hex(hash.finish().as_ref()) != sha256 {
        bail!("checksum mismatch");
    }
    Ok(())
}

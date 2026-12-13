//! Hugging Face release-tag updater and SHA-256 verified downloader for `KyleDerErste/federfine-0.8b`.
use feder_core::cleanup::{
    FEDERFINE_REPO, InstalledCleanupModel, federfine_file_name, load_installed_manifest,
    managed_cleanup_dir, managed_manifest_path, managed_model_path,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::Emitter;
use tokio_util::sync::CancellationToken;

static CLEANUP_DOWNLOADING: AtomicBool = AtomicBool::new(false);
static CLEANUP_DOWNLOAD_CANCEL: Mutex<Option<CancellationToken>> = Mutex::new(None);

#[derive(Debug, Clone, Serialize)]
pub struct CleanupModelStatus {
    pub repo: String,
    pub variant: String,
    pub file_name: String,
    pub path: String,
    pub downloaded: bool,
    pub installed_tag: Option<String>,
    pub installed_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanupModelUpdateInfo {
    pub variant: String,
    pub installed_tag: Option<String>,
    pub latest_tag: String,
    pub update_available: bool,
    pub file_name: String,
    pub size_bytes: Option<u64>,
    pub sha256: Option<String>,
}

pub fn cancel_download() {
    if let Ok(guard) = CLEANUP_DOWNLOAD_CANCEL.lock()
        && let Some(token) = guard.as_ref()
    {
        token.cancel();
    }
}

pub fn status(data_dir: &Path, variant: &str) -> CleanupModelStatus {
    let file_name = federfine_file_name(variant).to_string();
    let path = managed_model_path(data_dir, variant);
    let manifest = load_installed_manifest(data_dir, variant);
    let downloaded = path.is_file();
    let installed_size_bytes = std::fs::metadata(&path).ok().map(|m| m.len());
    CleanupModelStatus {
        repo: FEDERFINE_REPO.into(),
        variant: variant.into(),
        file_name,
        path: path.to_string_lossy().into_owned(),
        downloaded,
        installed_tag: manifest.map(|m| m.tag),
        installed_size_bytes,
    }
}

pub fn parse_semver_tag(tag: &str) -> Option<(u64, u64, u64)> {
    let trimmed = tag.trim().strip_prefix('v')?;
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn hf_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent("Feder/0.1.1")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())
}

async fn fetch_latest_tag(client: &reqwest::Client) -> Result<String, String> {
    #[derive(Deserialize)]
    struct RefsResponse {
        #[serde(default)]
        tags: Vec<RefEntry>,
    }
    #[derive(Deserialize)]
    struct RefEntry {
        name: String,
    }
    let url = format!("https://huggingface.co/api/models/{FEDERFINE_REPO}/refs");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to reach Hugging Face: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Hugging Face refs error: {e}"))?;
    let refs: RefsResponse = resp.json().await.map_err(|e| e.to_string())?;
    refs.tags
        .into_iter()
        .filter_map(|t| parse_semver_tag(&t.name).map(|v| (v, t.name)))
        .max_by_key(|(v, _)| *v)
        .map(|(_, name)| name)
        .ok_or_else(|| "No release tags found on Hugging Face.".into())
}

async fn fetch_file_lfs_meta(
    client: &reqwest::Client,
    tag: &str,
    file_name: &str,
) -> Result<(Option<u64>, Option<String>), String> {
    #[derive(Deserialize)]
    struct TreeEntry {
        path: String,
        #[serde(default)]
        size: Option<u64>,
        #[serde(default)]
        lfs: Option<LfsInfo>,
    }
    #[derive(Deserialize)]
    struct LfsInfo {
        oid: String,
        size: u64,
    }
    let url = format!("https://huggingface.co/api/models/{FEDERFINE_REPO}/tree/{tag}");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch Hugging Face tree for {tag}: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Hugging Face tree error: {e}"))?;
    let entries: Vec<TreeEntry> = resp.json().await.map_err(|e| e.to_string())?;
    let entry = entries
        .into_iter()
        .find(|e| e.path == file_name)
        .ok_or_else(|| format!("File {file_name} not found in release {tag}"))?;
    let (size, sha256) = match entry.lfs {
        Some(lfs) => (Some(lfs.size), Some(lfs.oid.to_ascii_lowercase())),
        None => (entry.size, None),
    };
    Ok((size, sha256))
}

pub async fn check_update(data_dir: &Path, variant: &str) -> Result<CleanupModelUpdateInfo, String> {
    let client = hf_client()?;
    let latest_tag = fetch_latest_tag(&client).await?;
    let file_name = federfine_file_name(variant).to_string();
    let (size_bytes, sha256) = fetch_file_lfs_meta(&client, &latest_tag, &file_name).await?;
    let current = status(data_dir, variant);
    let update_available = match (&current.installed_tag, current.downloaded) {
        (Some(installed), true) => {
            parse_semver_tag(&latest_tag) > parse_semver_tag(installed)
        }
        _ => true,
    };
    Ok(CleanupModelUpdateInfo {
        variant: variant.into(),
        installed_tag: current.installed_tag,
        latest_tag,
        update_available,
        file_name,
        size_bytes,
        sha256,
    })
}

pub async fn download_latest(
    app: &tauri::AppHandle,
    data_dir: &Path,
    variant: &str,
) -> Result<InstalledCleanupModel, String> {
    if CLEANUP_DOWNLOADING.swap(true, Ordering::SeqCst) {
        return Err("A cleanup model download is already running.".into());
    }
    let cancel = CancellationToken::new();
    if let Ok(mut guard) = CLEANUP_DOWNLOAD_CANCEL.lock() {
        *guard = Some(cancel.clone());
    }
    let result = download_latest_inner(app, data_dir, variant, cancel).await;
    if let Ok(mut guard) = CLEANUP_DOWNLOAD_CANCEL.lock() {
        *guard = None;
    }
    CLEANUP_DOWNLOADING.store(false, Ordering::SeqCst);
    result
}

async fn download_latest_inner(
    app: &tauri::AppHandle,
    data_dir: &Path,
    variant: &str,
    cancel: CancellationToken,
) -> Result<InstalledCleanupModel, String> {
    let info = check_update(data_dir, variant).await?;
    let dir = managed_cleanup_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let destination = dir.join(&info.file_name);
    let temporary = dir.join(format!(".{}.part", info.file_name));

    let url = format!(
        "https://huggingface.co/{FEDERFINE_REPO}/resolve/{}/{}",
        info.latest_tag, info.file_name
    );
    let client = reqwest::Client::builder()
        .user_agent("Feder/0.1.1")
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Cleanup model download failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Cleanup model download failed: {e}"))?;

    let total_bytes = info
        .size_bytes
        .or_else(|| response.content_length())
        .unwrap_or(0);

    let outcome: Result<(u64, String), String> = (async {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&temporary)
            .await
            .map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last_emit = std::time::Instant::now();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err("Cleanup model download cancelled.".into());
                }
                next = response.chunk() => {
                    next.map_err(|e| format!("Cleanup model download failed: {e}"))?
                }
            };
            let Some(chunk) = chunk else { break };
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            downloaded += chunk.len() as u64;
            if last_emit.elapsed() >= std::time::Duration::from_millis(120) {
                last_emit = std::time::Instant::now();
                let _ = app.emit(
                    "cleanup-model-download-progress",
                    serde_json::json!({
                        "variant": variant,
                        "downloaded": downloaded,
                        "total": total_bytes,
                    }),
                );
            }
        }
        file.sync_all().await.map_err(|e| e.to_string())?;
        let digest: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if let Some(expected_size) = info.size_bytes
            && downloaded != expected_size
        {
            return Err(format!(
                "Downloaded size mismatch (got {downloaded} bytes, expected {expected_size})."
            ));
        }
        if let Some(expected_sha) = &info.sha256
            && &digest != expected_sha
        {
            return Err("SHA-256 verification failed for downloaded cleanup model.".into());
        }
        Ok((downloaded, digest))
    })
    .await;

    let (size_bytes, sha256) = match outcome {
        Ok(res) => res,
        Err(err) => {
            let _ = std::fs::remove_file(&temporary);
            return Err(err);
        }
    };

    std::fs::rename(&temporary, &destination).map_err(|e| e.to_string())?;
    let manifest = InstalledCleanupModel {
        repo: FEDERFINE_REPO.into(),
        variant: variant.into(),
        file_name: info.file_name,
        tag: info.latest_tag,
        sha256,
        size_bytes,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    std::fs::write(managed_manifest_path(data_dir, variant), manifest_bytes)
        .map_err(|e| e.to_string())?;
    let _ = app.emit(
        "cleanup-model-download-progress",
        serde_json::json!({
            "variant": variant,
            "downloaded": size_bytes,
            "total": size_bytes,
        }),
    );
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_tag_parsing_and_ordering() {
        assert_eq!(parse_semver_tag("v0.4.0"), Some((0, 4, 0)));
        assert_eq!(parse_semver_tag("v0.5.0"), Some((0, 5, 0)));
        assert!(parse_semver_tag("v0.5.0") > parse_semver_tag("v0.4.0"));
        assert_eq!(parse_semver_tag("main"), None);
        assert_eq!(parse_semver_tag("0.4.0"), None);
    }
}

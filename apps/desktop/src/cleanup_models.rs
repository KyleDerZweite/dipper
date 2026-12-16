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

#[cfg(target_os = "windows")]
const LLAMA_SERVER_BIN: &str = "llama-server.exe";
#[cfg(not(target_os = "windows"))]
const LLAMA_SERVER_BIN: &str = "llama-server";

#[cfg(target_os = "windows")]
const LLAMA_RUNTIME_PARTIAL: &str = ".llama-runtime.zip.part";
#[cfg(not(target_os = "windows"))]
const LLAMA_RUNTIME_PARTIAL: &str = ".llama-runtime.tar.gz.part";

/// Whether a `ggml-org/llama.cpp` release asset is the desktop runtime archive.
#[cfg(target_os = "windows")]
fn is_llama_runtime_asset(name: &str) -> bool {
    name.starts_with("llama-")
        && (name.ends_with("-bin-win-vulkan-x64.zip") || name.ends_with("-bin-win-cpu-x64.zip"))
}
#[cfg(not(target_os = "windows"))]
fn is_llama_runtime_asset(name: &str) -> bool {
    name.starts_with("llama-") && name.ends_with("-bin-ubuntu-x64.tar.gz")
}

#[cfg(target_os = "windows")]
fn llama_runtime_asset_missing_message() -> String {
    "No Windows x64 llama.cpp runtime archive found on GitHub.".into()
}
#[cfg(not(target_os = "windows"))]
fn llama_runtime_asset_missing_message() -> String {
    "No Linux x64 llama.cpp runtime archive found on GitHub.".into()
}

#[cfg(target_os = "windows")]
async fn extract_runtime_archive(archive: &Path, staging: &Path) -> Result<(), String> {
    let script = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        archive.display(),
        staging.display()
    );
    let status = tokio::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .status()
        .await
        .map_err(|e| format!("Failed to run PowerShell Expand-Archive: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("Failed to extract llama.cpp runtime archive.".into())
    }
}

#[cfg(not(target_os = "windows"))]
async fn extract_runtime_archive(archive: &Path, staging: &Path) -> Result<(), String> {
    let status = tokio::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(staging)
        .status()
        .await
        .map_err(|e| format!("Failed to run tar: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("Failed to extract llama.cpp runtime archive.".into())
    }
}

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

pub async fn check_update(
    data_dir: &Path,
    variant: &str,
) -> Result<CleanupModelUpdateInfo, String> {
    let client = hf_client()?;
    let latest_tag = fetch_latest_tag(&client).await?;
    let file_name = federfine_file_name(variant).to_string();
    let (size_bytes, sha256) = fetch_file_lfs_meta(&client, &latest_tag, &file_name).await?;
    let current = status(data_dir, variant);
    let update_available = match (&current.installed_tag, current.downloaded) {
        (Some(installed), true) => parse_semver_tag(&latest_tag) > parse_semver_tag(installed),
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

pub fn llama_runtime_dir(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("runtime/llama")
}

pub fn llama_server_installed(data_dir: &Path) -> bool {
    if llama_runtime_dir(data_dir).join(LLAMA_SERVER_BIN).is_file()
        || data_dir
            .join("runtime/bin")
            .join(LLAMA_SERVER_BIN)
            .is_file()
    {
        return true;
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(LLAMA_SERVER_BIN).is_file() {
                return true;
            }
        }
    }
    false
}

/// Downloads and extracts the official `ggml-org/llama.cpp` x64 runtime
/// (`llama-server` + shared libs) into `data_dir/runtime/llama/` if not already present.
/// Windows uses the Vulkan (fallback CPU) `.zip` archive extracted via PowerShell
/// `Expand-Archive`; other platforms use the Linux `.tar.gz` archive via `tar`.
pub async fn ensure_llama_runtime(data_dir: &Path) -> Result<std::path::PathBuf, String> {
    let target_dir = llama_runtime_dir(data_dir);
    let target_bin = target_dir.join(LLAMA_SERVER_BIN);
    if target_bin.is_file() {
        return Ok(target_bin);
    }

    #[derive(Deserialize)]
    struct GhRelease {
        assets: Vec<GhAsset>,
    }
    #[derive(Deserialize)]
    struct GhAsset {
        name: String,
        browser_download_url: String,
    }

    let client = reqwest::Client::builder()
        .user_agent("Feder/0.1.1")
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?;
    let releases: Vec<GhRelease> = client
        .get("https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10")
        .send()
        .await
        .map_err(|e| format!("Failed to reach GitHub for llama.cpp runtime: {e}"))?
        .error_for_status()
        .map_err(|e| format!("GitHub llama.cpp releases error: {e}"))?
        .json()
        .await
        .map_err(|e| e.to_string())?;

    let asset = releases
        .into_iter()
        .flat_map(|r| r.assets)
        .find(|a| is_llama_runtime_asset(&a.name))
        .ok_or_else(llama_runtime_asset_missing_message)?;

    std::fs::create_dir_all(&target_dir).map_err(|e| e.to_string())?;
    let archive_path = target_dir.join(LLAMA_RUNTIME_PARTIAL);
    let staging_dir = target_dir.join(".staging");
    let _ = std::fs::remove_dir_all(&staging_dir);
    std::fs::create_dir_all(&staging_dir).map_err(|e| e.to_string())?;

    let download_res: Result<(), String> = (async {
        use tokio::io::AsyncWriteExt;
        let mut resp = client
            .get(&asset.browser_download_url)
            .send()
            .await
            .map_err(|e| format!("Failed to download llama.cpp runtime: {e}"))?
            .error_for_status()
            .map_err(|e| format!("llama.cpp runtime download error: {e}"))?;
        let mut file = tokio::fs::File::create(&archive_path)
            .await
            .map_err(|e| e.to_string())?;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("llama.cpp runtime download interrupted: {e}"))?
        {
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        }
        file.sync_all().await.map_err(|e| e.to_string())?;
        Ok(())
    })
    .await;

    if let Err(err) = download_res {
        let _ = std::fs::remove_file(&archive_path);
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    let extraction = extract_runtime_archive(&archive_path, &staging_dir).await;
    let _ = std::fs::remove_file(&archive_path);
    if let Err(err) = extraction {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    // Locate extracted directory containing `llama-server` and move its contents into `target_dir`.
    let mut source_dir = None;
    if staging_dir.join(LLAMA_SERVER_BIN).is_file() {
        source_dir = Some(staging_dir.clone());
    } else if let Ok(entries) = std::fs::read_dir(&staging_dir) {
        for entry in entries.flatten() {
            let candidate = entry.path();
            if candidate.join(LLAMA_SERVER_BIN).is_file() {
                source_dir = Some(candidate);
                break;
            }
        }
    }
    let Some(src) = source_dir else {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err("Extracted llama.cpp archive did not contain llama-server.".into());
    };

    for entry in std::fs::read_dir(&src)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let dest = target_dir.join(entry.file_name());
        let _ = std::fs::remove_file(&dest);
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::rename(entry.path(), &dest).map_err(|e| e.to_string())?;
    }
    let _ = std::fs::remove_dir_all(&staging_dir);

    if !target_bin.is_file() {
        return Err("llama-server binary missing after extraction.".into());
    }
    Ok(target_bin)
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
    if !llama_server_installed(data_dir) {
        ensure_llama_runtime(data_dir).await?;
    }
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

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/KyleDerZweite/feder/releases/latest";
pub const RELEASE_PUBLIC_KEY: &str = "RWTbM+4u4H1qO7AqbNdvpq4kXm9xecdNXEiVCGZUm/2GBg6QKv4Nvz4x";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateState {
    pub status: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub message: String,
}

impl UpdateState {
    pub fn idle() -> Self {
        Self {
            status: "idle".to_string(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: None,
            message: String::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PendingUpdateMetadata {
    pub version: String,
    pub archive: String,
    pub minisig: String,
    pub sha256: String,
}

#[cfg(windows)]
const AUTOSTART_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const AUTOSTART_VALUE: &str = "Feder";

#[cfg(not(windows))]
pub fn autostart_path() -> PathBuf {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    config_home
        .join("autostart")
        .join("io.github.KyleDerZweite.feder.desktop")
}

#[cfg(windows)]
pub fn autostart_path() -> PathBuf {
    // No autostart file on Windows; the Run key is managed via reg.exe.
    // Kept for a uniform call site in main.rs, which passes it through unused.
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Feder")
        .join("autostart")
}

#[cfg(not(windows))]
pub fn preferred_exec_path() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        let installed = PathBuf::from(home).join(".local/bin/feder");
        if installed.exists() {
            return installed;
        }
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("feder"))
}

#[cfg(windows)]
pub fn preferred_exec_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("feder.exe"))
}

#[cfg(not(windows))]
pub fn is_autostart_enabled(path: &Path) -> bool {
    path.is_file()
}

#[cfg(windows)]
pub fn is_autostart_enabled(_path: &Path) -> bool {
    Command::new("reg.exe")
        .args(["query", AUTOSTART_KEY, "/v", AUTOSTART_VALUE])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(windows)]
pub fn set_autostart_enabled(_path: &Path, enabled: bool, exec_path: &Path) -> Result<()> {
    if !enabled {
        let output = Command::new("reg.exe")
            .args(["delete", AUTOSTART_KEY, "/v", AUTOSTART_VALUE, "/f"])
            .output()
            .context("failed to run reg.exe to remove autostart entry")?;
        if output.status.success() || !is_autostart_enabled(_path) {
            return Ok(());
        }
        bail!(
            "failed to remove autostart entry: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let quoted = format!("\"{}\"", exec_path.display());
    let output = Command::new("reg.exe")
        .args([
            "add",
            AUTOSTART_KEY,
            "/v",
            AUTOSTART_VALUE,
            "/t",
            "REG_SZ",
            "/d",
            &quoted,
            "/f",
        ])
        .output()
        .context("failed to run reg.exe to add autostart entry")?;
    if !output.status.success() {
        bail!(
            "failed to add autostart entry: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_autostart_enabled(path: &Path, enabled: bool, exec_path: &Path) -> Result<()> {
    if !enabled {
        if path.exists() || path.is_symlink() {
            fs::remove_file(path)
                .with_context(|| format!("failed to remove autostart entry {}", path.display()))?;
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create autostart dir {}", parent.display()))?;
    }
    let exec_str = exec_path.to_string_lossy();
    let quoted = exec_str
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$");
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Feder\n\
         Comment=Local voice dictation\n\
         Exec=\"{quoted}\"\n\
         Icon=io.github.KyleDerZweite.feder\n\
         Terminal=false\n\
         Categories=Utility;\n\
         StartupWMClass=feder\n\
         X-GNOME-Autostart-enabled=true\n"
    );
    fs::write(path, content)
        .with_context(|| format!("failed to write autostart entry {}", path.display()))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn pending_update_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".local/opt/feder/pending-update")
}

#[cfg(windows)]
pub fn pending_update_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Feder")
        .join("pending-update")
}

pub fn read_pending_update(dir: &Path) -> Option<PendingUpdateMetadata> {
    let raw = fs::read_to_string(dir.join("pending.json")).ok()?;
    let meta: PendingUpdateMetadata = serde_json::from_str(&raw).ok()?;
    if dir.join(&meta.archive).is_file() && dir.join(&meta.minisig).is_file() {
        Some(meta)
    } else {
        None
    }
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (trimmed, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, pre))
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let Some((c_maj, c_min, c_pat, c_pre)) = parse_semver(current) else {
        return false;
    };
    let Some((n_maj, n_min, n_pat, n_pre)) = parse_semver(candidate) else {
        return false;
    };
    if (n_maj, n_min, n_pat) != (c_maj, c_min, c_pat) {
        return (n_maj, n_min, n_pat) > (c_maj, c_min, c_pat);
    }
    match (c_pre, n_pre) {
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => false,
        (Some(cp), Some(np)) => np > cp,
    }
}

fn verify_sha256_file(archive_path: &Path, sha256_text: &str) -> Result<()> {
    let expected = sha256_text
        .split_whitespace()
        .next()
        .ok_or_else(|| anyhow!("empty sha256 checksum file"))?
        .to_ascii_lowercase();
    let bytes = fs::read(archive_path)?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual != expected {
        bail!("SHA-256 mismatch for downloaded update (expected {expected}, got {actual})");
    }
    Ok(())
}

pub fn verify_minisign(archive_path: &Path, sig_path: &Path, public_key: &str) -> Result<()> {
    let output = Command::new("minisign")
        .args([
            "-V",
            "-q",
            "-P",
            public_key,
            "-m",
            &archive_path.to_string_lossy(),
            "-x",
            &sig_path.to_string_lossy(),
        ])
        .output()
        .context(
            "minisign is required to verify updates (install with: sudo dnf install minisign)",
        )?;
    if !output.status.success() {
        bail!("invalid minisign signature on downloaded update");
    }
    Ok(())
}

async fn download_bytes(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let resp = client
        .get(url)
        .header(
            reqwest::header::USER_AGENT,
            format!("feder/{}", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .with_context(|| format!("request failed for {url}"))?;
    if !resp.status().is_success() {
        bail!("HTTP {} fetching {url}", resp.status());
    }
    Ok(resp.bytes().await?.to_vec())
}

pub async fn check_and_stage_update(
    api_url: &str,
    pending_dir: &Path,
    public_key: &str,
) -> Result<UpdateState> {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;

    let resp = client
        .get(api_url)
        .header(reqwest::header::USER_AGENT, format!("feder/{current}"))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("failed to reach GitHub releases")?;
    if !resp.status().is_success() {
        bail!("GitHub releases returned HTTP {}", resp.status());
    }
    let body = resp.bytes().await?;
    let release: GitHubRelease =
        serde_json::from_slice(&body).context("invalid GitHub release JSON")?;
    let latest = release
        .tag_name
        .trim()
        .strip_prefix('v')
        .unwrap_or(release.tag_name.trim())
        .to_string();

    if !is_newer_version(&current, &latest) {
        return Ok(UpdateState {
            status: "up_to_date".to_string(),
            current_version: current,
            latest_version: Some(latest.clone()),
            message: format!("Feder v{latest} is up to date."),
        });
    }

    if let Some(existing) = read_pending_update(pending_dir)
        && existing.version == latest
    {
        return Ok(UpdateState {
            status: "ready".to_string(),
            current_version: current,
            latest_version: Some(latest.clone()),
            message: format!("Update v{latest} is ready. Restart Feder to apply."),
        });
    }

    let archive_asset = release
        .assets
        .iter()
        .find(|a| a.name.starts_with("feder-") && a.name.ends_with("-x86_64.tar.gz"))
        .ok_or_else(|| anyhow!("Release v{latest} has no x86_64 tarball asset."))?;
    let sig_name = format!("{}.minisig", archive_asset.name);
    let sha_name = format!("{}.sha256", archive_asset.name);
    let sig_asset = release
        .assets
        .iter()
        .find(|a| a.name == sig_name)
        .ok_or_else(|| anyhow!("Release v{latest} is not signed (missing {sig_name})."))?;
    let sha_asset = release
        .assets
        .iter()
        .find(|a| a.name == sha_name)
        .ok_or_else(|| anyhow!("Release v{latest} is missing checksum ({sha_name})."))?;

    fs::create_dir_all(pending_dir)?;
    let stage = pending_dir.join(format!(".tmp-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&stage)?;

    let stage_result: Result<()> = async {
        let archive_bytes = download_bytes(&client, &archive_asset.browser_download_url).await?;
        let sig_bytes = download_bytes(&client, &sig_asset.browser_download_url).await?;
        let sha_bytes = download_bytes(&client, &sha_asset.browser_download_url).await?;

        let archive_tmp = stage.join(&archive_asset.name);
        let sig_tmp = stage.join(&sig_name);
        let sha_tmp = stage.join(&sha_name);
        fs::File::create(&archive_tmp)?.write_all(&archive_bytes)?;
        fs::File::create(&sig_tmp)?.write_all(&sig_bytes)?;
        fs::File::create(&sha_tmp)?.write_all(&sha_bytes)?;

        let sha_text = String::from_utf8(sha_bytes).context("invalid utf-8 in sha256 file")?;
        verify_sha256_file(&archive_tmp, &sha_text)?;
        verify_minisign(&archive_tmp, &sig_tmp, public_key)?;

        // Clean old staged files before moving verified ones into place.
        if let Ok(entries) = fs::read_dir(pending_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path != stage {
                    if path.is_dir() {
                        let _ = fs::remove_dir_all(&path);
                    } else {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
        fs::rename(&archive_tmp, pending_dir.join(&archive_asset.name))?;
        fs::rename(&sig_tmp, pending_dir.join(&sig_name))?;
        fs::rename(&sha_tmp, pending_dir.join(&sha_name))?;
        let meta = PendingUpdateMetadata {
            version: latest.clone(),
            archive: archive_asset.name.clone(),
            minisig: sig_name,
            sha256: sha_name,
        };
        fs::write(
            pending_dir.join("pending.json"),
            serde_json::to_string_pretty(&meta)? + "\n",
        )?;
        Ok(())
    }
    .await;

    let _ = fs::remove_dir_all(&stage);
    stage_result?;

    Ok(UpdateState {
        status: "ready".to_string(),
        current_version: current,
        latest_version: Some(latest.clone()),
        message: format!("Update v{latest} verified and ready. Restart Feder to apply."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_stable_and_prerelease() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.0-alpha.1", "0.1.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0-alpha.1"));
    }

    #[cfg(not(windows))]
    #[test]
    fn autostart_toggle_writes_and_removes_desktop_entry() {
        let dir = std::env::temp_dir().join(format!("feder-autostart-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("autostart/io.github.KyleDerZweite.feder.desktop");
        let exec = PathBuf::from("/home/test/.local/bin/feder");

        assert!(!is_autostart_enabled(&entry));
        set_autostart_enabled(&entry, true, &exec).unwrap();
        assert!(is_autostart_enabled(&entry));
        let text = fs::read_to_string(&entry).unwrap();
        assert!(text.contains("Exec=\"/home/test/.local/bin/feder\"\n"));
        assert!(!text.contains("--show"));
        assert!(text.contains("X-GNOME-Autostart-enabled=true\n"));

        set_autostart_enabled(&entry, false, &exec).unwrap();
        assert!(!is_autostart_enabled(&entry));
        let _ = fs::remove_dir_all(&dir);
    }
}

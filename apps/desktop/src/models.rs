//! Hot-reloadable ASR model registry (`models.json`) and config file watcher.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub label: String,
    pub short_label: String,
    #[serde(default)]
    pub badge: String,
    #[serde(default)]
    pub metrics: String,
    #[serde(default)]
    pub description: String,
    /// `"transcribe_cpp"` or `"whisper_cpp"`.
    pub engine: String,
    pub default_filename: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelEntryView {
    #[serde(flatten)]
    pub entry: ModelEntry,
    pub resolved_path: String,
    pub downloaded: bool,
}

pub fn default_models() -> Vec<ModelEntry> {
    vec![
        #[cfg(not(target_os = "windows"))]
        ModelEntry {
            id: "parakeet_ultra_q8_0".into(),
            label: "Parakeet Ultra Q8_0".into(),
            short_label: "Parakeet Ultra".into(),
            badge: "Fast · Code-Switching".into(),
            metrics: "~740 MB · ~1.4 s med · ~175 MB RAM".into(),
            description: "Fastest multilingual ASR on Vulkan with strong German/English code-switching and no Whisper silence hallucinations.".into(),
            engine: "transcribe_cpp".into(),
            default_filename: "parakeet-ultra-Q8_0.gguf".into(),
            path: None,
            size_bytes: 740_363_168,
            recommended: true,
        },
        ModelEntry {
            id: "large_v3_turbo_q8_0".into(),
            label: "Whisper large-v3-turbo Q8_0".into(),
            short_label: "Turbo Q8_0".into(),
            badge: "Whisper · Efficient".into(),
            metrics: "~874 MB · ~2.2 s med · ~156 MB RAM".into(),
            description: "Near-identical accuracy to F16 on German, English & code-switching with almost half the disk footprint and faster cold load.".into(),
            engine: "whisper_cpp".into(),
            default_filename: "ggml-large-v3-turbo-q8_0.bin".into(),
            path: None,
            size_bytes: 874_188_075,
            recommended: cfg!(target_os = "windows"),
        },
    ]
}

pub fn load_models(models_json_path: &Path, models_dir: &Path) -> Vec<ModelEntryView> {
    let entries = match fs::read(models_json_path) {
        Ok(bytes) => serde_json::from_slice::<Vec<ModelEntry>>(&bytes)
            .ok()
            .filter(|list| !list.is_empty())
            .unwrap_or_else(default_models),
        Err(_) => default_models(),
    };
    entries
        .into_iter()
        .map(|entry| {
            let resolved = entry
                .path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| models_dir.join(&entry.default_filename));
            let downloaded = resolved.is_file()
                && fs::metadata(&resolved)
                    .map(|m| m.len() > 0)
                    .unwrap_or(false);
            ModelEntryView {
                entry,
                resolved_path: resolved.display().to_string(),
                downloaded,
            }
        })
        .collect()
}

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// Polls `settings.json`, `dictionary.json`, and `models.json` for external edits
/// (immune to atomic rename replacement) and invokes `on_change(kind)` on updates.
pub fn spawn_config_watcher<F>(data_dir: PathBuf, on_change: F)
where
    F: Fn(&'static str) + Send + 'static,
{
    std::thread::Builder::new()
        .name("feder-config-watcher".into())
        .spawn(move || {
            let watched: [(&'static str, PathBuf); 3] = [
                ("settings", data_dir.join("settings.json")),
                ("dictionary", data_dir.join("dictionary.json")),
                ("models", data_dir.join("models.json")),
            ];
            let mut stamps: [Option<(u64, SystemTime)>; 3] = [
                file_stamp(&watched[0].1),
                file_stamp(&watched[1].1),
                file_stamp(&watched[2].1),
            ];
            loop {
                std::thread::sleep(Duration::from_secs(1));
                for (i, (kind, path)) in watched.iter().enumerate() {
                    let current = file_stamp(path);
                    if current != stamps[i] {
                        stamps[i] = current;
                        on_change(kind);
                    }
                }
            }
        })
        .ok();
}

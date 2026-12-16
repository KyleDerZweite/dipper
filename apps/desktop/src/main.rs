#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cleanup_models;
mod models;
#[cfg(target_os = "linux")]
mod overlay;
#[cfg(not(target_os = "linux"))]
mod overlay {
    use feder_core::dictation::DictationSnapshot;
    use tokio::sync::watch;

    pub fn listen(_state: watch::Receiver<DictationSnapshot>, _levels: watch::Receiver<f32>) {}
}
mod paths;
#[cfg(target_os = "linux")]
mod quick_panel;
#[cfg(not(target_os = "linux"))]
mod quick_panel {
    use anyhow::Result;
    use tokio_util::sync::CancellationToken;

    pub async fn place(_x: f64, _y: f64, _cancel: CancellationToken) -> Result<()> {
        Ok(())
    }
}
mod updater;
use anyhow::Result;
use async_trait::async_trait;
use feder_core::{
    audio,
    capture::{Capture, CaptureDiagnostics, InputDevice},
    dictation::{Dictation, DictationSnapshot},
    dictionary,
    journal::Journal,
    protocol::{self, RecognitionModel},
    settings::Settings,
    target::{DeliveryStatus, DispatchStage, Insertion, InsertionOutcome, TargetPermit},
};
use feder_desktop::{DesktopAdapter, DesktopEvent};
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tauri::{
    Emitter, Manager, State,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

struct AppState {
    _session_lock: std::fs::File,
    models_dir: PathBuf,
    dictation: Arc<Dictation>,
    desktop: Option<Arc<DesktopAdapter>>,
    desktop_error: Option<String>,
    shutting_down: AtomicBool,
    exit_ready: AtomicBool,
    quick_generation: AtomicU64,
    quick_request: std::sync::Mutex<Option<tokio_util::sync::CancellationToken>>,
    quick_placement_gate: tokio::sync::Mutex<()>,
    quick_cancel: tokio_util::sync::CancellationToken,
    quick_tasks: tokio_util::task::TaskTracker,
    update_state: std::sync::Mutex<updater::UpdateState>,
}
struct UnavailableInsertion(String);
#[async_trait]
impl Insertion for UnavailableInsertion {
    fn reserve(&self) -> Result<TargetPermit> {
        anyhow::bail!(self.0.clone())
    }
    async fn arm(&self, _permit: TargetPermit) -> Result<TargetPermit> {
        anyhow::bail!(self.0.clone())
    }
    async fn dispatch(&self, _permit: &TargetPermit, _text: &str) -> InsertionOutcome {
        InsertionOutcome {
            stage: DispatchStage::Unchanged,
            status: DeliveryStatus::Suppressed,
            detail: self.0.clone(),
        }
    }
    async fn copy_explicit(&self, _text: &str) -> Result<()> {
        anyhow::bail!(self.0.clone())
    }
}
fn desktop(state: &AppState) -> Result<&Arc<DesktopAdapter>, String> {
    state.desktop.as_ref().ok_or_else(|| {
        state
            .desktop_error
            .clone()
            .unwrap_or_else(|| "Desktop adapter unavailable".into())
    })
}
#[tauri::command]
fn get_snapshot(state: State<'_, AppState>) -> DictationSnapshot {
    state.dictation.snapshot()
}
#[tauri::command]
fn dictionary_suggestions() -> Vec<String> {
    dictionary::suggestions()
}
#[tauri::command]
fn get_models(state: State<'_, AppState>) -> Vec<models::ModelEntryView> {
    let models_json = state
        .models_dir
        .parent()
        .map(|p| p.join("models.json"))
        .unwrap_or_else(|| state.models_dir.join("models.json"));
    models::load_models(&models_json, &state.models_dir)
}

#[tauri::command]
fn get_dictionary(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    state.dictation.dictionary().map_err(|e| e.to_string())
}
#[tauri::command]
fn save_dictionary(state: State<'_, AppState>, terms: Vec<String>) -> Result<(), String> {
    state
        .dictation
        .save_dictionary(&terms)
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Settings {
    state.dictation.settings()
}
#[tauri::command]
fn save_settings(state: State<'_, AppState>, settings: Settings) -> Result<(), String> {
    state
        .dictation
        .save_settings(settings)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_cleanup_model_status(
    state: State<'_, AppState>,
    variant: String,
) -> cleanup_models::CleanupModelStatus {
    cleanup_models::status(state.dictation.journal().data_dir(), &variant)
}

#[tauri::command]
async fn check_cleanup_model_update(
    state: State<'_, AppState>,
    variant: String,
) -> Result<cleanup_models::CleanupModelUpdateInfo, String> {
    let data_dir = state.dictation.journal().data_dir().to_path_buf();
    cleanup_models::check_update(&data_dir, &variant).await
}

#[tauri::command]
async fn download_cleanup_model(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    variant: String,
) -> Result<feder_core::cleanup::InstalledCleanupModel, String> {
    let data_dir = state.dictation.journal().data_dir().to_path_buf();
    let manifest = cleanup_models::download_latest(&app, &data_dir, &variant).await?;
    state.dictation.cleanup_runtime().shutdown().await;
    Ok(manifest)
}

#[tauri::command]
fn cancel_cleanup_model_download() {
    cleanup_models::cancel_download();
}

#[tauri::command]
async fn list_ollama_models(base_url: String) -> Result<Vec<String>, String> {
    feder_core::cleanup::list_ollama_models(&base_url)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn check_cleanup_health(
    state: State<'_, AppState>,
    cleanup: feder_core::settings::CleanupSettings,
) -> Result<String, String> {
    cleanup.validate().map_err(|e| e.to_string())?;
    state
        .dictation
        .cleanup_runtime()
        .health_check(&cleanup)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn ensure_cleanup_runtime(state: State<'_, AppState>) -> Result<String, String> {
    let data_dir = state.dictation.journal().data_dir().to_path_buf();
    let path = cleanup_models::ensure_llama_runtime(&data_dir).await?;
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
async fn test_cleanup(
    state: State<'_, AppState>,
    cleanup: feder_core::settings::CleanupSettings,
    text: String,
) -> Result<feder_core::cleanup::CleanupResult, String> {
    cleanup.validate().map_err(|e| e.to_string())?;
    if cleanup.provider == feder_core::settings::CleanupProviderKind::ManagedFederfine {
        let data_dir = state.dictation.journal().data_dir().to_path_buf();
        if !cleanup_models::llama_server_installed(&data_dir) {
            cleanup_models::ensure_llama_runtime(&data_dir).await?;
        }
    }
    let is_local = !matches!(
        cleanup.provider,
        feder_core::settings::CleanupProviderKind::OpenAiCompat
    );
    let terms = if is_local {
        state.dictation.dictionary().unwrap_or_default()
    } else {
        Vec::new()
    };
    state
        .dictation
        .cleanup_runtime()
        .cleanup(
            &cleanup,
            &text,
            terms,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .map_err(|e| format!("{e:#}"))
}
#[derive(Clone, Serialize)]
struct ModelDownload {
    profile: &'static str,
    file_name: &'static str,
    size_bytes: u64,
}

#[derive(Serialize)]
struct ModelDownloadInfo {
    profile: String,
    file_name: String,
    size_bytes: u64,
    downloaded: bool,
    path: String,
}

static DOWNLOADING: AtomicBool = AtomicBool::new(false);
static DOWNLOAD_CANCELLED: AtomicBool = AtomicBool::new(false);

// Default models are fetched on demand from the official whisper.cpp
// Hugging Face repository; releases ship without any model file.
const MODEL_CATALOG: &[ModelDownload] = &[
    #[cfg(not(target_os = "windows"))]
    ModelDownload {
        profile: "parakeet_ultra_q8_0",
        file_name: "parakeet-ultra-Q8_0.gguf",
        size_bytes: 740_363_168,
    },
    ModelDownload {
        profile: "large_v3_turbo_q8_0",
        file_name: "ggml-large-v3-turbo-q8_0.bin",
        size_bytes: 874_188_075,
    },
];

fn model_download_url(file_name: &str) -> String {
    if file_name.starts_with("parakeet-ultra-") {
        format!(
            "https://huggingface.co/handy-computer/parakeet-ultra-gguf/resolve/main/{file_name}"
        )
    } else {
        format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{file_name}")
    }
}

fn catalog_entry(profile: &str) -> Result<&'static ModelDownload, String> {
    MODEL_CATALOG
        .iter()
        .find(|entry| entry.profile == profile)
        .ok_or_else(|| format!("Unknown model profile: {profile}"))
}

fn model_info(state: &AppState, entry: &ModelDownload) -> ModelDownloadInfo {
    let path = state.models_dir.join(entry.file_name);
    let downloaded = path.is_file()
        && std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() == entry.size_bytes);
    ModelDownloadInfo {
        profile: entry.profile.to_string(),
        file_name: entry.file_name.to_string(),
        size_bytes: entry.size_bytes,
        downloaded,
        path: path.to_string_lossy().into_owned(),
    }
}

#[tauri::command]
fn get_model_download(
    state: State<'_, AppState>,
    profile: String,
) -> Result<ModelDownloadInfo, String> {
    Ok(model_info(&state, catalog_entry(&profile)?))
}

#[tauri::command]
fn cancel_model_download() {
    DOWNLOAD_CANCELLED.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn download_model(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    profile: String,
) -> Result<String, String> {
    let entry = (*catalog_entry(&profile)?).clone();
    if DOWNLOADING.swap(true, Ordering::SeqCst) {
        return Err("A model download is already running.".into());
    }
    DOWNLOAD_CANCELLED.store(false, Ordering::SeqCst);
    let result = download_model_inner(&app, &state.models_dir, &entry).await;
    DOWNLOADING.store(false, Ordering::SeqCst);
    result.map(|path| path.to_string_lossy().into_owned())
}

async fn download_model_inner(
    app: &tauri::AppHandle,
    models_dir: &std::path::Path,
    entry: &ModelDownload,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(models_dir).map_err(|e| e.to_string())?;
    let destination = models_dir.join(entry.file_name);
    if destination.is_file()
        && std::fs::metadata(&destination).is_ok_and(|m| m.len() == entry.size_bytes)
    {
        return Ok(destination);
    }
    let url = model_download_url(entry.file_name);
    let client = reqwest::Client::builder()
        .user_agent("Feder/0.1.0")
        .build()
        .map_err(|e| e.to_string())?;
    // Hugging Face serves LFS files with their SHA-256 as the ETag when available.
    let expected_sha = match client.head(&url).send().await {
        Ok(response) if response.status().is_success() => response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.trim().trim_matches('"').trim_start_matches("W/"))
            .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|value| value.to_ascii_lowercase()),
        _ => None,
    };
    let mut response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Model download failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Model download failed: {e}"))?;
    let temporary = models_dir.join(format!(".{}.part", entry.file_name));
    let outcome = (async {
        use sha2::{Digest, Sha256};
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&temporary)
            .await
            .map_err(|e| e.to_string())?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("Model download failed: {e}"))?
        {
            if DOWNLOAD_CANCELLED.load(Ordering::SeqCst) {
                return Err("Model download cancelled.".to_string());
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await.map_err(|e| e.to_string())?;
            downloaded += chunk.len() as u64;
            let _ = app.emit(
                "model-download-progress",
                serde_json::json!({
                    "profile": entry.profile,
                    "downloaded": downloaded,
                    "total": entry.size_bytes,
                }),
            );
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);
        if downloaded != entry.size_bytes {
            return Err(format!(
                "Downloaded model has unexpected size ({downloaded} bytes, expected {}).",
                entry.size_bytes
            ));
        }
        if let Some(expected) = &expected_sha {
            let actual = hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            if &actual != expected {
                return Err("Downloaded model checksum does not match the source.".into());
            }
        }
        tokio::fs::rename(&temporary, &destination)
            .await
            .map_err(|e| e.to_string())?;
        Ok(destination)
    })
    .await;
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    outcome
}

#[tauri::command]
async fn list_inputs() -> Result<serde_json::Value, String> {
    let catalog = tauri::async_runtime::spawn_blocking(Capture::inputs)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(
        serde_json::json!({"default_name":catalog.default, "devices":catalog.devices.into_iter().map(|d| serde_json::json!({"node_name":d.name,"description":d.description})).collect::<Vec<_>>()}),
    )
}
#[tauri::command]
async fn configure_hold(state: State<'_, AppState>, preferred: String) -> Result<String, String> {
    if state.dictation.snapshot().busy {
        return Err("Wait until dictation and cleanup finish before changing the Hold key.".into());
    }
    desktop(&state)?
        .setup_hold(&preferred)
        .await
        .map_err(|e| format!("{e:#}"))
}
#[tauri::command]
async fn effective_binding(state: State<'_, AppState>) -> Result<Option<String>, String> {
    Ok(match &state.desktop {
        Some(desktop) => desktop.effective_binding().await,
        None => None,
    })
}
#[tauri::command]
async fn open_shortcut_settings(state: State<'_, AppState>) -> Result<(), String> {
    if state.dictation.snapshot().busy {
        return Err("Wait until dictation finishes before opening shortcut settings.".into());
    }
    desktop(&state)?
        .open_shortcut_settings()
        .await
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn cancel_dictation(state: State<'_, AppState>) {
    state.dictation.cancel();
}
#[derive(Serialize)]
struct AttemptSummary {
    id: uuid::Uuid,
    state: String,
    raw_text: Option<String>,
    processed_text: Option<String>,
    error: Option<String>,
    model_profile: Option<String>,
    inference_ms: Option<u64>,
    preparation_ms: Option<u64>,
    retry_from_journal: bool,
}
#[derive(Serialize)]
struct JournalRow {
    id: uuid::Uuid,
    started_at: String,
    ended_at: Option<String>,
    state: String,
    audio_state: String,
    recognition_state: Option<String>,
    insertion_state: Option<String>,
    duration_ms: u64,
    accepted_frames: u64,
    available_frames: u64,
    synced_frames: u64,
    availability: String,
    input_device: Option<InputDevice>,
    model_profile: Option<String>,
    inference_ms: Option<u64>,
    preparation_ms: Option<u64>,
    release_to_result_ms: Option<u64>,
    capture_diagnostics: Option<CaptureDiagnostics>,
    failure_category: Option<String>,
    failure_hint: Option<String>,
    can_recover: bool,
    has_audio: bool,
    raw_text: Option<String>,
    processed_text: Option<String>,
    detail: String,
    attempts: Vec<AttemptSummary>,
}
#[derive(Serialize)]
struct AudioPreview {
    wav_base64: String,
    sample_rate: u32,
    duration_ms: u64,
    recovered: bool,
    truncated: bool,
}
#[derive(Serialize)]
struct SetupStatus {
    platform: String,
    model_exists: bool,
    model_size_bytes: Option<u64>,
    model_issue: Option<String>,
    runtime_exists: bool,
    compute_device: Option<String>,
    compute_backend: Option<String>,
    desktop_ready: bool,
    desktop_error: Option<String>,
    effective_binding: Option<String>,
    recovery_unpersisted: bool,
    ready: bool,
    issue: Option<String>,
}
fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[b2 & 0x3f] as char
        } else {
            '='
        });
    }
    out
}
#[tauri::command]
fn delete_recording(state: State<'_, AppState>, recording_id: String) -> Result<bool, String> {
    state
        .dictation
        .delete_recording(&recording_id)
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn recent_recordings(state: State<'_, AppState>) -> Result<Vec<JournalRow>, String> {
    let journal = state.dictation.journal();
    let recordings = tauri::async_runtime::spawn_blocking(move || journal.recent(30))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    Ok(recordings
        .into_iter()
        .map(|recording| {
            let text_attempt = recording.attempts.iter().rev().find(|attempt| {
                attempt
                    .raw_text
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
            });
            let text = text_attempt.and_then(|attempt| attempt.raw_text.clone());
            let last_attempt = recording.attempts.last();
            // Insertion, model and timings describe the attempt whose text is
            // shown, so a Journal-only retry never inherits an older paste.
            let shown_attempt = text_attempt.or(last_attempt);
            let last_insertion = shown_attempt.and_then(|attempt| {
                recording
                    .insertions
                    .iter()
                    .rev()
                    .find(|insertion| insertion.attempt_id == attempt.id)
            });
            let mut outcomes = vec![format!("Audio {}", recording.state)];
            if let Some(attempt) = last_attempt {
                outcomes.push(format!("Recognition {}", attempt.state.replace('_', " ")));
            }
            if let Some(insertion) = last_insertion {
                outcomes.push(format!("Insertion {}", insertion.state));
            }
            let detail = recording
                .error
                .clone()
                .or_else(|| {
                    last_attempt.and_then(|attempt| {
                        attempt
                            .details
                            .get("error")
                            .filter(|value| !value.is_null())
                            .or_else(|| attempt.details.get("dictionary_error"))
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                })
                .or_else(|| {
                    last_attempt.and_then(|attempt| {
                        attempt.diagnostic_error.clone().or_else(|| {
                            attempt
                                .details
                                .get("diagnostic_error")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        })
                    })
                })
                .or_else(|| {
                    last_insertion.and_then(|insertion| {
                        insertion
                            .details
                            .get("detail")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                })
                .unwrap_or_else(|| {
                    format!(
                        "{} frames available, {} synchronized. Audio {}.",
                        recording.available_frames, recording.synced_frames, recording.availability
                    )
                });
            let duration_ms = recording
                .capture_diagnostics
                .as_ref()
                .map(|d| d.duration_ms)
                .filter(|&ms| ms > 0)
                .unwrap_or_else(|| {
                    recording.available_frames.saturating_mul(1000) / audio::SAMPLE_RATE as u64
                });
            let failure_category = recording
                .capture_diagnostics
                .as_ref()
                .and_then(|d| d.failure_category.clone());
            let failure_hint = recording
                .capture_diagnostics
                .as_ref()
                .and_then(|d| d.failure_hint.clone());
            let model_profile = shown_attempt.and_then(|attempt| {
                attempt
                    .configuration
                    .get("model_profile")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
            let inference_ms = shown_attempt.and_then(|attempt| {
                attempt
                    .details
                    .get("timings")
                    .and_then(|t| t.get("inference_ms"))
                    .and_then(serde_json::Value::as_u64)
            });
            let preparation_ms = shown_attempt.and_then(|attempt| {
                attempt
                    .details
                    .get("timings")
                    .and_then(|t| t.get("preparation_ms"))
                    .and_then(serde_json::Value::as_u64)
            });
            let release_to_result_ms = shown_attempt.and_then(|attempt| {
                attempt
                    .details
                    .get("release_to_result_ms")
                    .and_then(serde_json::Value::as_u64)
            });
            let attempts = recording
                .attempts
                .iter()
                .rev()
                .map(|attempt| AttemptSummary {
                    id: attempt.id,
                    state: attempt.state.clone(),
                    raw_text: attempt.raw_text.clone(),
                    processed_text: attempt.processed_text().map(str::to_owned),
                    error: attempt
                        .details
                        .get("error")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| attempt.diagnostic_error.clone()),
                    model_profile: attempt
                        .configuration
                        .get("model_profile")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                    inference_ms: attempt
                        .details
                        .get("timings")
                        .and_then(|t| t.get("inference_ms"))
                        .and_then(serde_json::Value::as_u64),
                    preparation_ms: attempt
                        .details
                        .get("timings")
                        .and_then(|t| t.get("preparation_ms"))
                        .and_then(serde_json::Value::as_u64),
                    retry_from_journal: attempt
                        .configuration
                        .get("retry_from_journal")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                })
                .collect();
            JournalRow {
                id: recording.recording_id,
                started_at: recording.started_at,
                ended_at: recording.ended_at,
                state: outcomes.join(" · "),
                audio_state: recording.state,
                recognition_state: last_attempt.map(|attempt| attempt.state.clone()),
                insertion_state: last_insertion.map(|insertion| insertion.state.clone()),
                duration_ms,
                accepted_frames: recording.accepted_frames,
                available_frames: recording.available_frames,
                synced_frames: recording.synced_frames,
                availability: recording.availability,
                input_device: recording.input_device,
                model_profile,
                inference_ms,
                preparation_ms,
                release_to_result_ms,
                capture_diagnostics: recording.capture_diagnostics,
                failure_category,
                failure_hint,
                can_recover: recording.recoverable,
                has_audio: recording.audio.is_some() && recording.available_frames > 0,
                raw_text: text,
                processed_text: text_attempt.and_then(|a| a.processed_text().map(str::to_owned)),
                detail,
                attempts,
            }
        })
        .collect())
}
#[tauri::command]
async fn retry_recovery(state: State<'_, AppState>) -> Result<(), String> {
    let engine = state.dictation.clone();
    let report = tauri::async_runtime::spawn_blocking(move || engine.reconcile_journal())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if report.unpersisted {
        return Err(report
            .error
            .unwrap_or_else(|| "Recovery remains unpersisted".into()));
    }
    Ok(())
}
#[tauri::command]
async fn retry_recognition(
    state: State<'_, AppState>,
    recording_id: String,
) -> Result<String, String> {
    let id = uuid::Uuid::parse_str(&recording_id).map_err(|e| e.to_string())?;
    state
        .dictation
        .retry_recognition(id)
        .await
        .map_err(|e| format!("{e:#}"))
}
#[tauri::command]
async fn get_recording_audio(
    state: State<'_, AppState>,
    recording_id: String,
) -> Result<AudioPreview, String> {
    const MAX_WAV_BYTES: usize = 24 * 1024 * 1024;
    let id = uuid::Uuid::parse_str(&recording_id).map_err(|e| e.to_string())?;
    let journal = state.dictation.journal();
    tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<AudioPreview> {
        let artifact = journal.open_audio(id)?;
        let max_samples_48k = ((MAX_WAV_BYTES - 44) / 2) * 3;
        let truncated = artifact.frames > max_samples_48k as u64;
        let samples = if artifact.recovered {
            audio::read_recovered_prefix_f32(&artifact, max_samples_48k as u64)?
        } else {
            audio::read_f32_prefix(&artifact, max_samples_48k as u64)?
        };
        let duration_ms = (samples.len() as u64).saturating_mul(1000) / audio::SAMPLE_RATE as u64;
        let wav = audio::to_16k_mono_pcm16_wav(&samples, MAX_WAV_BYTES)?;
        Ok(AudioPreview {
            wav_base64: encode_base64(&wav),
            sample_rate: 16_000,
            duration_ms,
            recovered: artifact.recovered,
            truncated,
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}
#[tauri::command]
async fn check_setup_paths(
    state: State<'_, AppState>,
    model_profile: Option<RecognitionModel>,
    model_path: Option<String>,
    native_lib_dir: Option<String>,
) -> Result<SetupStatus, String> {
    let mut settings = state.dictation.settings();
    if let Some(profile) = model_profile {
        settings.model_profile = profile;
    }
    if let Some(path) = model_path {
        settings.model_path = PathBuf::from(path.trim());
    }
    if let Some(dir) = native_lib_dir {
        settings.native_lib_dir = PathBuf::from(dir.trim());
    }
    let effective_binding = match &state.desktop {
        Some(desktop) => desktop.effective_binding().await,
        None => None,
    };
    let desktop_ready = state.desktop.is_some();
    let desktop_error = state.desktop_error.clone();
    let recovery_unpersisted = state.dictation.journal().recovery_report().unpersisted;
    let (model_exists, model_size_bytes, model_issue, runtime_exists, validation) =
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(err) = settings.validate() {
                return (false, None, None, false, Err(err));
            }
            let model_meta = std::fs::metadata(&settings.model_path).ok();
            let model_exists = model_meta.as_ref().is_some_and(|m| m.is_file());
            let model_size_bytes = model_meta.filter(|m| m.is_file()).map(|m| m.len());
            let model_issue = model_exists
                .then(|| model_header_issue(&settings.model_path, settings.model_profile))
                .flatten();
            let runtime_exists = cfg!(target_os = "windows")
                || settings.native_lib_dir.join("libwhisper.so").is_file();
            let validation = settings.ready_for_recognition();
            (
                model_exists,
                model_size_bytes,
                model_issue,
                runtime_exists,
                validation,
            )
        })
        .await
        .map_err(|e| e.to_string())?;
    let issue = match validation {
        Err(err) => Some(err.to_string()),
        Ok(()) if model_issue.is_some() => model_issue.clone(),
        Ok(()) if recovery_unpersisted => {
            Some("Journal recovery is unpersisted. Retry recovery first.".into())
        }
        Ok(()) if !desktop_ready => desktop_error.clone(),
        Ok(()) if effective_binding.is_none() => {
            Some("Configure a global Hold key in Settings.".into())
        }
        Ok(()) => None,
    };
    let ready = model_exists
        && runtime_exists
        && desktop_ready
        && effective_binding.is_some()
        && !recovery_unpersisted
        && issue.is_none();
    #[cfg(target_os = "windows")]
    let (compute_device, compute_backend) = {
        // Probing devices can be slow (Vulkan enumeration); cache for process life.
        static COMPUTE_DEVICES: std::sync::OnceLock<Vec<feder_core::protocol::GpuIdentity>> =
            std::sync::OnceLock::new();
        let devices = COMPUTE_DEVICES.get_or_init(feder_worker::list_compute_devices);
        match devices.first() {
            Some(dev) => (Some(dev.description.clone()), Some(dev.backend.clone())),
            None => (Some("CPU (Fallback)".into()), Some("CPU".into())),
        }
    };
    #[cfg(not(target_os = "windows"))]
    let (compute_device, compute_backend): (Option<String>, Option<String>) = (None, None);
    Ok(SetupStatus {
        platform: std::env::consts::OS.to_string(),
        model_exists,
        model_size_bytes,
        model_issue,
        runtime_exists,
        compute_device,
        compute_backend,
        desktop_ready,
        desktop_error,
        effective_binding,
        recovery_unpersisted,
        ready,
        issue,
    })
}
/// Explain why the configured file cannot serve the selected profile, if it cannot.
fn model_header_issue(path: &std::path::Path, profile: RecognitionModel) -> Option<String> {
    if profile.is_transcribe_cpp() {
        return match protocol::is_gguf_model(path) {
            Ok(true) => None,
            Ok(false) => Some("The model file is not a GGUF model.".into()),
            Err(error) => Some(format!("Could not read the model file header: {error}")),
        };
    }
    match protocol::ggml_model_ftype(path) {
        Ok(Some(ftype)) if ftype == profile.expected_ftype() => None,
        Ok(Some(ftype)) => {
            let found = match ftype {
                1 => "F16",
                7 => "Q8_0",
                8 => "Q5_0",
                _ => "other",
            };
            Some(format!(
                "The model file contains {found} weights, not {}. Select the matching profile or another file.",
                profile.label()
            ))
        }
        Ok(None) => Some("The model file is not a whisper.cpp ggml model.".into()),
        Err(error) => Some(format!("Could not read the model file header: {error}")),
    }
}
#[tauri::command]
async fn copy_transcript(state: State<'_, AppState>, recording_id: String) -> Result<(), String> {
    let id = uuid::Uuid::parse_str(&recording_id).map_err(|e| e.to_string())?;
    let journal = state.dictation.journal();
    let recording = tauri::async_runtime::spawn_blocking(move || journal.recording(id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?
        .ok_or("Recording not found")?;
    let text = recording
        .attempts
        .iter()
        .rev()
        .find_map(|attempt| attempt.output_text())
        .map(str::to_owned)
        .ok_or("No transcript retained")?;
    desktop(&state)?
        .copy_explicit(&text)
        .await
        .map_err(|e| e.to_string())
}
// Downsample the canonical embedded logo once. Alpha-weighted box averaging
// keeps thin strokes readable without adding an image runtime dependency.
fn small_logo(source: &tauri::image::Image<'_>) -> tauri::image::Image<'static> {
    let mut pixels = vec![0u8; 32 * 32 * 4];
    let width = source.width() as usize;
    let height = source.height() as usize;
    for y in 0..32 {
        for x in 0..32 {
            let mut sums = [0u64; 4];
            let mut count = 0;
            for sy in y * height / 32..((y + 1) * height / 32).max(y * height / 32 + 1).min(height)
            {
                for sx in x * width / 32..((x + 1) * width / 32).max(x * width / 32 + 1).min(width)
                {
                    let rgba = &source.rgba()[(sy * width + sx) * 4..][..4];
                    for channel in 0..3 {
                        sums[channel] += u64::from(rgba[channel]) * u64::from(rgba[3]);
                    }
                    sums[3] += u64::from(rgba[3]);
                    count += 1;
                }
            }
            let offset = (y * 32 + x) * 4;
            for channel in 0..3 {
                pixels[offset + channel] = sums[channel].checked_div(sums[3]).unwrap_or(0) as u8;
            }
            pixels[offset + 3] = sums[3].checked_div(count).unwrap_or(0) as u8;
        }
    }
    tauri::image::Image::new_owned(pixels, 32, 32)
}
fn tray_icon(
    logo: &tauri::image::Image<'_>,
    recording: bool,
    busy: bool,
    error: bool,
) -> tauri::image::Image<'static> {
    let mut pixels = logo.rgba().to_vec();
    let color = if recording {
        Some([226, 87, 87])
    } else if error {
        Some([222, 168, 65])
    } else if busy {
        Some([168, 206, 183])
    } else {
        None
    };
    if let Some(color) = color {
        for y in 20..32 {
            for x in 20..32 {
                let dx = x as i32 - 26;
                let dy = y as i32 - 26;
                if dx * dx + dy * dy <= 25 {
                    let offset = (y * 32 + x) * 4;
                    pixels[offset..offset + 3].copy_from_slice(&color);
                    pixels[offset + 3] = 255;
                }
            }
        }
    }
    tauri::image::Image::new_owned(pixels, 32, 32)
}
fn hide_quick_window(app: &tauri::AppHandle) {
    if let Some(request) = app.state::<AppState>().quick_request.lock().unwrap().take() {
        request.cancel();
    }
    app.state::<AppState>()
        .quick_generation
        .fetch_add(1, Ordering::SeqCst);
    if let Some(window) = app.get_webview_window("quick") {
        let _ = window.set_focusable(false);
        let _ = window.hide();
    }
}
#[tauri::command]
fn hide_quick(app: tauri::AppHandle) {
    hide_quick_window(&app);
}
#[tauri::command]
fn open_main(app: tauri::AppHandle, view: Option<String>) -> Result<(), String> {
    show_main(&app, view.as_deref()).map_err(|error| error.to_string())
}
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    request_quit(&app);
}
fn show_main(app: &tauri::AppHandle, view: Option<&str>) -> Result<()> {
    let state = app.state::<AppState>();
    state.dictation.with_idle(|| {
        hide_quick_window(app);
        if let Some(window) = app.get_webview_window("main") {
            if let Some(view) = view {
                let _ = window.emit("navigate-view", view);
            }
            window.show()?;
            window.set_focus()?;
        }
        Ok(())
    })
}
fn show_window(app: &tauri::AppHandle) {
    let _ = show_main(app, None);
}
fn toggle_quick(app: &tauri::AppHandle, x: f64, y: f64) {
    let state = app.state::<AppState>();
    if state.dictation.snapshot().busy || state.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    if app
        .get_webview_window("quick")
        .is_some_and(|w| w.is_visible().unwrap_or(false))
    {
        hide_quick_window(app);
        return;
    }
    let quick = match app.get_webview_window("quick") {
        Some(window) => window,
        None => {
            let window = match tauri::WebviewWindowBuilder::new(
                app,
                "quick",
                tauri::WebviewUrl::App("quick.html".into()),
            )
            .title("Feder Quick Panel")
            .inner_size(320.0, 360.0)
            .decorations(false)
            .resizable(false)
            .skip_taskbar(true)
            .visible(false)
            .focused(false)
            .focusable(false)
            .build()
            {
                Ok(window) => window,
                Err(error) => {
                    eprintln!("Feder quick panel: {error}");
                    return;
                }
            };
            let handle = app.clone();
            let seen_focus = AtomicBool::new(false);
            window.on_window_event(move |event| match event {
                tauri::WindowEvent::Focused(true) => {
                    seen_focus.store(true, Ordering::SeqCst);
                }
                tauri::WindowEvent::Focused(false) if seen_focus.swap(false, Ordering::SeqCst) => {
                    hide_quick_window(&handle)
                }
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    hide_quick_window(&handle);
                }
                _ => (),
            });
            window
        }
    };
    let generation = state.quick_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let handle = app.clone();
    let canceled = state.quick_cancel.child_token();
    if let Some(previous) = state
        .quick_request
        .lock()
        .unwrap()
        .replace(canceled.clone())
    {
        previous.cancel();
    }
    state.quick_tasks.spawn_on(
        async move {
            let state = handle.state::<AppState>();
            let gate = tokio::select! {
                _ = canceled.cancelled() => return,
                gate = state.quick_placement_gate.lock() => gate,
            };
            if canceled.is_cancelled()
                || state.quick_generation.load(Ordering::SeqCst) != generation
            {
                return;
            }
            if state
                .dictation
                .with_idle(|| {
                    quick.show()?;
                    Ok(())
                })
                .is_err()
            {
                return;
            }
            if let Err(error) = quick_panel::place(x, y, canceled).await {
                eprintln!("Feder quick placement: {error:#}");
            }
            drop(gate);
            let _ = state.dictation.with_idle(|| {
                if !state.shutting_down.load(Ordering::SeqCst)
                    && state.quick_generation.load(Ordering::SeqCst) == generation
                    && quick.is_visible()?
                {
                    quick.set_focusable(true)?;
                    quick.set_focus()?;
                    let _ = quick.emit("quick-opened", ());
                }
                Ok(())
            });
        },
        tauri::async_runtime::handle().inner(),
    );
}
#[tauri::command]
fn get_autostart() -> bool {
    updater::is_autostart_enabled(&updater::autostart_path())
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<bool, String> {
    let path = updater::autostart_path();
    let exec = updater::preferred_exec_path();
    updater::set_autostart_enabled(&path, enabled, &exec).map_err(|e| format!("{e:#}"))?;
    Ok(updater::is_autostart_enabled(&path))
}

#[tauri::command]
fn get_update_status(state: State<'_, AppState>) -> updater::UpdateState {
    state
        .update_state
        .lock()
        .map(|s| s.clone())
        .unwrap_or_else(|_| updater::UpdateState::idle())
}

async fn run_update_check(app: &tauri::AppHandle) -> updater::UpdateState {
    {
        let state = app.state::<AppState>();
        if let Ok(mut guard) = state.update_state.lock() {
            guard.status = "checking".to_string();
            guard.message = "Checking GitHub releases…".to_string();
            let _ = app.emit("feder:update", guard.clone());
        }
    }
    let pending_dir = updater::pending_update_dir();
    let next = match updater::check_and_stage_update(
        updater::GITHUB_LATEST_RELEASE_URL,
        &pending_dir,
        updater::RELEASE_PUBLIC_KEY,
    )
    .await
    {
        Ok(s) => s,
        Err(error) => updater::UpdateState {
            status: "error".to_string(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_version: None,
            message: format!("Update check failed: {error:#}"),
        },
    };
    {
        let state = app.state::<AppState>();
        if let Ok(mut guard) = state.update_state.lock() {
            *guard = next.clone();
        }
    }
    let _ = app.emit("feder:update", next.clone());
    next
}

#[tauri::command]
async fn check_for_updates(app: tauri::AppHandle) -> Result<updater::UpdateState, String> {
    Ok(run_update_check(&app).await)
}

#[tauri::command]
fn restart_to_update(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let _ = &app;
        return Err(
            "Automatic updates are not supported on Windows yet. Install the new version manually."
                .into(),
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        let exec = updater::preferred_exec_path();
        std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 1; exec \"$1\" --show")
            .arg("feder-restart")
            .arg(&exec)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to schedule restart: {e}"))?;
        request_quit(&app);
        Ok(())
    }
}

fn request_quit(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    if state.shutting_down.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        state.quick_cancel.cancel();
        state.quick_tasks.close();
        state.dictation.shutdown().await;
        state.dictation.cleanup_runtime().shutdown().await;
        state.quick_tasks.wait().await;
        if let Some(desktop) = &state.desktop
            && let Err(error) = desktop.stop().await
        {
            eprintln!("Feder desktop cleanup: {error:#}");
        }
        state.exit_ready.store(true, Ordering::SeqCst);
        app.exit(0);
    });
}
fn main() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some("--worker") {
            let encoded = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("missing worker launch frame"))?;
            feder_worker::runner::run_worker_frame(&encoded);
        }
    }
    if std::env::args().any(|arg| arg == "--version") {
        println!(
            "Feder {} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("FEDER_BUILD_REVISION")
        );
        return Ok(());
    }
    #[cfg(unix)]
    unsafe {
        libc::umask(0o077);
    }
    // GTK can contact portals during startup. Make the host desktop identity
    // available before GTK initializes, including on the very first run.
    let paths = paths::AppPaths::resolve()?;
    let session_lock = paths.lock_session()?;
    paths.private_directories()?;
    paths.ensure_desktop_identity()?;
    let settings = Settings::load(&paths.settings, &paths.data)?;
    let journal = Arc::new(Journal::open(&paths.data, &paths.state)?);
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![dictionary_suggestions, get_dictionary, save_dictionary, get_models, get_snapshot, get_settings, save_settings, get_cleanup_model_status, check_cleanup_model_update, download_cleanup_model, cancel_cleanup_model_download, ensure_cleanup_runtime, list_ollama_models, check_cleanup_health, test_cleanup, get_model_download, download_model, cancel_model_download, get_autostart, set_autostart, get_update_status, check_for_updates, restart_to_update, list_inputs, configure_hold, effective_binding, open_shortcut_settings, cancel_dictation, recent_recordings, delete_recording, retry_recovery, retry_recognition, get_recording_audio, check_setup_paths, copy_transcript, open_main, hide_quick, quit_app])
        .setup(move |app| {
            let brand = app.default_window_icon().ok_or_else(|| anyhow::anyhow!("Embedded Feder logo missing"))?.clone();
            let tray_logo = small_logo(&brand);
            let recovery = journal.recovery_report();
            let native = tauri::async_runtime::block_on(DesktopAdapter::new(paths.clipboard_helper));
            let (native, desktop_error): (Option<Arc<DesktopAdapter>>, Option<String>) = match native {
                Ok(native) => (Some(Arc::new(native)), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            let insertion: Arc<dyn Insertion> = match &native {
                Some(native) => native.clone(),
                None => Arc::new(UnavailableInsertion(desktop_error.clone().unwrap_or_default())),
            };
            if let Some(native) = &native
                && let Err(error) =
                    tauri::async_runtime::block_on(native.restore_hold(Some(&settings.preferred_hold))) { eprintln!("Feder shortcut restore: {error:#}"); }
            let models_dir = paths.data.join("models");
            let dictation = Dictation::new(journal, insertion, paths.worker, paths.settings.clone(), settings);
            {
                let watch_handle = app.handle().clone();
                let watch_dictation = dictation.clone();
                let watch_settings = paths.settings.clone();
                let watch_data = paths.data.clone();
                models::spawn_config_watcher(paths.data.clone(), move |kind| {
                    if kind == "settings"
                        && let Ok(reloaded) = Settings::load(&watch_settings, &watch_data)
                    {
                        let _ = watch_dictation.save_settings(reloaded);
                    }
                    let _ = watch_handle.emit("config-reloaded", kind);
                });
            }
            if let Some(error) = &desktop_error { dictation.session_lost(error); }
            if recovery.unpersisted { dictation.session_lost("Journal recovery could not persist. Existing data was preserved; check available storage."); }
            let initial_update = match updater::read_pending_update(&updater::pending_update_dir()) {
                Some(meta) if updater::is_newer_version(env!("CARGO_PKG_VERSION"), &meta.version) => updater::UpdateState {
                    status: "ready".to_string(),
                    current_version: env!("CARGO_PKG_VERSION").to_string(),
                    latest_version: Some(meta.version.clone()),
                    message: format!("Update v{} is ready. Restart Feder to apply.", meta.version),
                },
                _ => updater::UpdateState::idle(),
            };
            app.manage(AppState {
                _session_lock: session_lock, models_dir, dictation: dictation.clone(), desktop: native.clone(), desktop_error, shutting_down: AtomicBool::new(false), exit_ready: AtomicBool::new(false), quick_generation: AtomicU64::new(0), quick_request: std::sync::Mutex::new(None), quick_placement_gate: tokio::sync::Mutex::new(()), quick_cancel: tokio_util::sync::CancellationToken::new(), quick_tasks: tokio_util::task::TaskTracker::new(), update_state: std::sync::Mutex::new(initial_update) });
            // The signed tar.gz/minisign auto-update flow is Linux-only for now.
            #[cfg(not(target_os = "windows"))]
            {
                let update_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    let _ = run_update_check(&update_handle).await;
                });
            }
            let status = MenuItem::with_id(app, "status", "Feder: Ready", false, None::<&str>)?;
            let settings_item = MenuItem::with_id(app, "settings", "Open Feder", true, None::<&str>)?;
            let cancel = MenuItem::with_id(app, "cancel", "Cancel dictation", false, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Feder", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&status, &settings_item, &cancel, &quit])?;
            TrayIconBuilder::with_id("feder").icon(tray_icon(&tray_logo, false, false, false)).tooltip("Feder: Ready").menu(&menu)
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, position, .. } = event {
                        toggle_quick(tray.app_handle(), position.x, position.y);
                    }
                })
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "settings" => show_window(app),
                    "cancel" => app.state::<AppState>().dictation.cancel(),
                    "quit" => request_quit(app),
                    _ => (),
                }).build(app)?;
            if let Some(window) = app.get_webview_window("main") {
                window.set_icon(brand)?;
                let handle = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event { api.prevent_close(); let _ = handle.hide(); }
                });
            }
            let mut snapshot = dictation.subscribe();
            overlay::listen(dictation.subscribe(), dictation.subscribe_audio_level());
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let value = snapshot.borrow().clone();
                    let _ = handle.emit("dictation-state", &value);
                    let _ = status.set_text(format!("Feder: {}", value.phase));
                    let _ = cancel.set_enabled(value.busy);
                    let _ = settings_item.set_enabled(!value.busy);
                    if let Some(tray) = handle.tray_by_id("feder") {
                        let _ = tray.set_tooltip(Some(format!("Feder: {}. {}", value.phase, value.detail)));
                        let _ = tray.set_icon(Some(tray_icon(&tray_logo, value.recording, value.busy, value.error)));
                    }
                    if snapshot.changed().await.is_err() { break; }
                }
            });
            let mut level = dictation.subscribe_audio_level();
            let level_handle = app.handle().clone();
            let level_engine = dictation.clone();
            tauri::async_runtime::spawn(async move {
                let mut last_emit = std::time::Instant::now()
                    .checked_sub(std::time::Duration::from_secs(1))
                    .unwrap_or_else(std::time::Instant::now);
                loop {
                    if level.changed().await.is_err() {
                        break;
                    }
                    let value = *level.borrow();
                    if level_engine.snapshot().recording
                        && last_emit.elapsed() >= std::time::Duration::from_millis(45)
                    {
                        last_emit = std::time::Instant::now();
                        let _ = level_handle.emit("dictation-level", value);
                    }
                }
            });
            if let Some(native) = native {
                let mut events = native.subscribe();
                let engine = dictation.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        match events.recv().await {
                            Ok(DesktopEvent::HoldPressed) => { if let Err(error) = engine.begin() { eprintln!("Feder admission: {error:#}"); } }
                            Ok(DesktopEvent::HoldReleased) => engine.release(),
                            Ok(DesktopEvent::SessionLost(reason)) => engine.session_lost(&reason),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => engine.session_lost("Desktop event queue overflowed."),
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
            }
            if std::env::args().any(|arg| arg == "--show") || !dictation.settings().model_path.is_file() { show_window(app.handle()); }
            Ok(())
        })
        .build(tauri::generate_context!())?;
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event
            && !app.state::<AppState>().exit_ready.load(Ordering::SeqCst)
        {
            api.prevent_exit();
            request_quit(app);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_catalog_matches_builtin_profiles() {
        for entry_model in MODEL_CATALOG {
            let entry = catalog_entry(entry_model.profile).expect("profile is in the catalog");
            assert!(entry.size_bytes > 0);
            assert!(entry.file_name.starts_with("ggml-") || entry.file_name.ends_with(".gguf"));
            assert!(model_download_url(entry.file_name).starts_with("https://huggingface.co/"));
        }
        assert!(catalog_entry("large_v3_turbo_q8_0").is_ok());
        #[cfg(not(target_os = "windows"))]
        assert!(catalog_entry("parakeet_ultra_q8_0").is_ok());
        #[cfg(target_os = "windows")]
        assert!(catalog_entry("parakeet_ultra_q8_0").is_err());
        assert!(catalog_entry("unknown").is_err());
    }
}

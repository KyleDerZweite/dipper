use crate::protocol::RecognitionModel;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupProviderKind {
    #[default]
    ManagedFederfine,
    Ollama,
    CustomGguf,
    OpenAiCompat,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptContract {
    #[default]
    FederfineJson,
    StandardChat,
}

fn default_cleanup_timeout_ms() -> u64 {
    8_000
}

fn default_federfine_variant() -> String {
    "q4_k_m".into()
}

fn default_true() -> bool {
    true
}

fn default_ollama_url() -> String {
    "http://127.0.0.1:11434".into()
}

fn default_standard_chat() -> PromptContract {
    PromptContract::StandardChat
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManagedCleanupConfig {
    #[serde(default = "default_federfine_variant")]
    pub variant: String,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub runtime_bin: Option<PathBuf>,
}

impl Default for ManagedCleanupConfig {
    fn default() -> Self {
        Self {
            variant: default_federfine_variant(),
            auto_check_updates: true,
            runtime_bin: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OllamaCleanupConfig {
    #[serde(default = "default_ollama_url")]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_standard_chat")]
    pub contract: PromptContract,
}

impl Default for OllamaCleanupConfig {
    fn default() -> Self {
        Self {
            base_url: default_ollama_url(),
            model: String::new(),
            contract: PromptContract::StandardChat,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CustomGgufConfig {
    #[serde(default)]
    pub model_path: Option<PathBuf>,
    #[serde(default)]
    pub contract: PromptContract,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OpenAiCompatConfig {
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_standard_chat")]
    pub contract: PromptContract,
    /// Name of an environment variable holding the API key (never store secrets in settings.json).
    #[serde(default)]
    pub api_key_env: Option<String>,
}

impl Default for OpenAiCompatConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            contract: PromptContract::StandardChat,
            api_key_env: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CleanupSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub provider: CleanupProviderKind,
    #[serde(default = "default_cleanup_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub managed: ManagedCleanupConfig,
    #[serde(default)]
    pub ollama: OllamaCleanupConfig,
    #[serde(default)]
    pub custom_gguf: CustomGgufConfig,
    #[serde(default)]
    pub openai_compat: OpenAiCompatConfig,
}

impl Default for CleanupSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: CleanupProviderKind::ManagedFederfine,
            timeout_ms: default_cleanup_timeout_ms(),
            managed: ManagedCleanupConfig::default(),
            ollama: OllamaCleanupConfig::default(),
            custom_gguf: CustomGgufConfig::default(),
            openai_compat: OpenAiCompatConfig::default(),
        }
    }
}

impl CleanupSettings {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (500..=120_000).contains(&self.timeout_ms),
            "cleanup timeout must be between 500 ms and 120000 ms"
        );
        ensure!(
            matches!(self.managed.variant.as_str(), "q4_k_m" | "q8_0"),
            "managed cleanup variant must be q4_k_m or q8_0"
        );
        if let Some(bin) = &self.managed.runtime_bin {
            ensure!(
                bin.is_absolute(),
                "cleanup runtime binary path must be absolute"
            );
        }
        if !self.ollama.base_url.trim().is_empty() {
            ensure!(
                self.ollama.base_url.starts_with("http://")
                    || self.ollama.base_url.starts_with("https://"),
                "Ollama base URL must start with http:// or https://"
            );
        }
        if let Some(path) = &self.custom_gguf.model_path {
            ensure!(
                path.is_absolute(),
                "custom cleanup GGUF path must be absolute"
            );
        }
        if !self.openai_compat.base_url.trim().is_empty() {
            ensure!(
                self.openai_compat.base_url.starts_with("http://")
                    || self.openai_compat.base_url.starts_with("https://"),
                "OpenAI-compatible base URL must start with http:// or https://"
            );
        }
        if let Some(env_name) = &self.openai_compat.api_key_env {
            let trimmed = env_name.trim();
            if !trimmed.is_empty() {
                ensure!(
                    trimmed.len() <= 128
                        && trimmed
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_'),
                    "API key environment variable name must contain only ASCII letters, digits, or underscores"
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub model_profile: RecognitionModel,
    pub input_name: Option<String>,
    pub model_path: PathBuf,
    pub native_lib_dir: PathBuf,
    pub preferred_hold: String,
    #[serde(default)]
    pub cleanup: CleanupSettings,
}

impl Settings {
    pub fn defaults(data_dir: &Path) -> Self {
        let default_model_file = if cfg!(target_os = "windows") {
            "models/ggml-large-v3-turbo-q8_0.bin"
        } else {
            "models/ggml-large-v3-turbo.bin"
        };
        let model_path = std::env::var_os("FEDER_MODEL_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join(default_model_file));
        let native_lib_dir = std::env::var_os("FEDER_WHISPER_DIR")
            .map(|dir| PathBuf::from(dir).join("build/bin"))
            .unwrap_or_else(|| data_dir.join("runtime/lib"));
        Self {
            model_profile: if cfg!(target_os = "windows") {
                RecognitionModel::LargeV3TurboQ8_0
            } else {
                RecognitionModel::LargeV3Turbo
            },
            input_name: None,
            model_path,
            native_lib_dir,
            preferred_hold: "F2".into(),
            cleanup: CleanupSettings::default(),
        }
    }

    pub fn load(path: &Path, data_dir: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => {
                ensure!(bytes.len() <= 64 * 1024, "settings file exceeds size limit");
                let settings: Self = serde_json::from_slice(&bytes).context("read settings")?;
                settings.validate()?;
                Ok(settings)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(Self::defaults(data_dir))
            }
            Err(error) => Err(error).context("read settings"),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.model_path.is_absolute(), "model path must be absolute");
        ensure!(
            self.native_lib_dir.is_absolute(),
            "runtime library path must be absolute"
        );
        ensure!(
            !self.preferred_hold.trim().is_empty() && self.preferred_hold.len() <= 128,
            "enter a preferred Hold key"
        );
        ensure!(
            self.input_name
                .as_ref()
                .is_none_or(|name| !name.is_empty() && name.len() <= 1024),
            "invalid input name"
        );
        self.cleanup.validate()?;
        Ok(())
    }

    pub fn ready_for_recognition(&self) -> Result<()> {
        self.validate()?;
        ensure!(
            self.model_path.is_file(),
            "Whisper model is unavailable. Set its path in Settings."
        );
        #[cfg(not(target_os = "windows"))]
        ensure!(
            self.native_lib_dir.join("libwhisper.so").is_file(),
            "Whisper runtime is unavailable. Set its library directory in Settings."
        );
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        save_json(path, &serde_json::to_vec_pretty(self)?)
    }
}

pub(crate) fn save_json(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("settings parent directory")?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    let temporary = parent.join(format!("settings-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut file = opts.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

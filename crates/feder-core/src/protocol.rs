//! Versioned, single-job transport shared by Recognition and its native worker.
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const PROTOCOL_VERSION: u32 = 1;
pub const REQUEST_LIMIT: usize = 64 * 1024;
pub const EVENT_LIMIT: usize = 8 * 1024 * 1024;
pub const TRANSCRIPT_LIMIT: usize = 1024 * 1024;
pub const DIAGNOSTIC_TAIL_LIMIT: usize = 128 * 1024;
pub const WHISPER_REVISION: &str = "0c7be696371069e0baa2515ed7aa08d5a5473aa6";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobIdentity {
    pub generation: u64,
    pub recording_id: Uuid,
    pub attempt_id: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSource {
    pub path: PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub data_offset: u64,
    #[serde(default)]
    pub recovered: bool,
}

/// Explicit model architecture. Missing fields retain the original large-v3 contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecognitionModel {
    #[default]
    LargeV3,
    LargeV3Turbo,
    #[serde(rename = "large_v3_turbo_q8_0")]
    LargeV3TurboQ8_0,
    #[serde(rename = "large_v3_turbo_q5_0")]
    LargeV3TurboQ5_0,
    #[serde(rename = "parakeet_ultra_q8_0")]
    ParakeetUltraQ8_0,
}

impl RecognitionModel {
    pub fn is_transcribe_cpp(self) -> bool {
        matches!(self, Self::ParakeetUltraQ8_0)
    }

    pub fn decoder_layers(self) -> i32 {
        match self {
            Self::LargeV3 => 32,
            Self::LargeV3Turbo | Self::LargeV3TurboQ8_0 | Self::LargeV3TurboQ5_0 => 4,
            Self::ParakeetUltraQ8_0 => 0,
        }
    }

    pub fn expected_ftype(self) -> i32 {
        match self {
            Self::LargeV3 | Self::LargeV3Turbo => 1,
            Self::LargeV3TurboQ8_0 => 7,
            Self::LargeV3TurboQ5_0 => 8,
            Self::ParakeetUltraQ8_0 => 0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LargeV3 => "Whisper large-v3",
            Self::LargeV3Turbo => "Whisper large-v3-turbo",
            Self::LargeV3TurboQ8_0 => "Whisper large-v3-turbo Q8_0",
            Self::LargeV3TurboQ5_0 => "Whisper large-v3-turbo Q5_0",
            Self::ParakeetUltraQ8_0 => "Parakeet Ultra Q8_0",
        }
    }
}

/// Returns `true` when the file starts with the 4-byte `"GGUF"` magic header.
pub fn is_gguf_model(path: &Path) -> std::io::Result<bool> {
    let mut magic = [0u8; 4];
    std::fs::File::open(path)?.read_exact(&mut magic)?;
    Ok(&magic == b"GGUF")
}

/// Weight type from a whisper.cpp ggml header, without the quantization
/// version factor. Returns `None` when the file is not a ggml model.
pub fn ggml_model_ftype(path: &Path) -> std::io::Result<Option<i32>> {
    const GGML_MAGIC: u32 = 0x6767_6d6c;
    const QNT_VERSION_FACTOR: i32 = 1000;
    let mut header = [0; 48];
    std::fs::File::open(path)?.read_exact(&mut header)?;
    if u32::from_le_bytes(header[0..4].try_into().unwrap()) != GGML_MAGIC {
        return Ok(None);
    }
    // Magic, then ten hyperparameters, then ftype.
    let ftype = i32::from_le_bytes(header[44..48].try_into().unwrap());
    Ok(Some(ftype % QNT_VERSION_FACTOR))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecognitionSettings {
    #[serde(default)]
    pub model_profile: RecognitionModel,
    pub model_path: PathBuf,
    pub language: String,
    pub beam_size: u32,
    pub cpu_threads: u32,
    pub required_gpu: String,
    pub runtime_revision: String,
}

impl RecognitionSettings {
    pub fn large_v3(model_path: PathBuf) -> Self {
        Self::for_model(RecognitionModel::LargeV3, model_path)
    }

    pub fn for_model(model_profile: RecognitionModel, model_path: PathBuf) -> Self {
        let beam_size = match model_profile {
            RecognitionModel::LargeV3 => 5,
            _ => 1,
        };
        Self {
            model_profile,
            model_path,
            language: "auto".into(),
            beam_size,
            cpu_threads: 8,
            required_gpu: if cfg!(target_os = "windows") {
                String::new()
            } else {
                "AMD Radeon RX 7700S".into()
            },
            runtime_revision: WHISPER_REVISION.into(),
        }
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.runtime_revision == WHISPER_REVISION,
            "unsupported native runtime revision"
        );
        anyhow::ensure!(
            matches!(self.language.as_str(), "auto" | "de"),
            "recognition language must be auto or the legacy German replay setting"
        );
        anyhow::ensure!(
            (1..=5).contains(&self.beam_size) && self.cpu_threads == 8,
            "recognition settings must use beam size 1..=5 and eight threads"
        );
        #[cfg(not(target_os = "windows"))]
        anyhow::ensure!(
            self.required_gpu.contains("RX 7700S"),
            "first-slice GPU must be RX 7700S"
        );
        anyhow::ensure!(self.model_path.is_absolute(), "model path must be absolute");
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchRequest {
    pub version: u32,
    pub identity: JobIdentity,
    pub settings: RecognitionSettings,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestFrame {
    pub version: u32,
    pub identity: JobIdentity,
    pub audio: AudioSource,
}

impl RequestFrame {
    pub fn validate(&self, identity: &JobIdentity) -> anyhow::Result<()> {
        anyhow::ensure!(self.version == PROTOCOL_VERSION, "unknown protocol version");
        anyhow::ensure!(&self.identity == identity, "request identity mismatch");
        anyhow::ensure!(self.audio.path.is_absolute(), "audio path must be absolute");
        anyhow::ensure!(
            self.audio.sample_rate == 48_000 && self.audio.channels == 1,
            "model input source must be 48 kHz mono"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuIdentity {
    pub backend: String,
    pub name: String,
    pub description: String,
    pub pci_id: Option<String>,
    pub gpu_index: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecognitionTimings {
    pub preparation_ms: u64,
    pub input_preparation_ms: u64,
    pub inference_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactFingerprint {
    pub path: PathBuf,
    pub size_bytes: Option<u64>,
    pub modified_unix_ns: Option<u64>,
    pub sha256: Option<String>,
    pub unavailable_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeProvenance {
    /// Source-declared version. Native binary identity is established by artifact hashes.
    pub engine_version: String,
    pub source_revision: String,
    pub model: ArtifactFingerprint,
    pub native_artifacts: Vec<ArtifactFingerprint>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInputProvenance {
    pub source_frames: u64,
    pub model_frames: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub resampler: String,
    pub input_padding_frames: u64,
    pub removed_output_delay_frames: u64,
    pub runtime: Option<RuntimeProvenance>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerEvent {
    Ready {
        gpu: GpuIdentity,
        preparation_ms: u64,
        runtime: RuntimeProvenance,
    },
    Started,
    Result {
        raw_transcript: String,
        provenance: ModelInputProvenance,
        timings: RecognitionTimings,
    },
    Failed {
        error: String,
        runtime: Option<RuntimeProvenance>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventFrame {
    pub version: u32,
    pub identity: JobIdentity,
    pub event: WorkerEvent,
}

impl EventFrame {
    pub fn new(identity: JobIdentity, event: WorkerEvent) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            identity,
            event,
        }
    }
}

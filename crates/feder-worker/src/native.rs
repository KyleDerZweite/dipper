use anyhow::{Context, Result, ensure};
use feder_core::protocol::{GpuIdentity, RecognitionSettings, TRANSCRIPT_LIMIT};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

#[repr(C)]
struct NativeGpu {
    backend: [c_char; 64],
    name: [c_char; 128],
    description: [c_char; 512],
    pci_id: [c_char; 128],
    gpu_index: u32,
}

unsafe extern "C" {
    fn feder_whisper_prepare(
        model: *const c_char,
        required_gpu: *const c_char,
        expected_decoder_layers: i32,
        expected_ftype: i32,
        gpu: *mut NativeGpu,
        error: *mut c_char,
        error_size: usize,
    ) -> *mut c_void;
    fn feder_whisper_recognize(
        context: *mut c_void,
        samples: *const f32,
        count: i32,
        language: *const c_char,
        threads: i32,
        beam: i32,
        text: *mut c_char,
        text_size: usize,
        error: *mut c_char,
        error_size: usize,
    ) -> i32;
    fn feder_whisper_free(context: *mut c_void);
    fn feder_whisper_list_devices(out: *mut NativeGpu, max_count: usize) -> usize;
}

pub fn list_compute_devices() -> Vec<GpuIdentity> {
    let mut raw = Vec::with_capacity(16);
    for _ in 0..16 {
        raw.push(NativeGpu {
            backend: [0; 64],
            name: [0; 128],
            description: [0; 512],
            pci_id: [0; 128],
            gpu_index: 0,
        });
    }
    let count = unsafe { feder_whisper_list_devices(raw.as_mut_ptr(), raw.len()) };
    raw.into_iter()
        .take(count)
        .map(|gpu| {
            let pci = native_text(&gpu.pci_id).unwrap_or_default();
            GpuIdentity {
                backend: native_text(&gpu.backend).unwrap_or_default(),
                name: native_text(&gpu.name).unwrap_or_default(),
                description: native_text(&gpu.description).unwrap_or_default(),
                pci_id: (!pci.is_empty()).then_some(pci),
                gpu_index: gpu.gpu_index,
            }
        })
        .collect()
}

pub enum NativeRecognition {
    Whisper { context: *mut c_void },
    TranscribeCpp { binary: PathBuf, lib_dir: PathBuf },
}

fn default_transcribe_paths() -> Result<(PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME").context("HOME environment variable not set")?;
    let base = PathBuf::from(home).join(".local/share/feder/model-comparison/asr-runtime");
    let binary = std::env::var_os("FEDER_TRANSCRIBE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| base.join("replay-v042"));
    let lib_dir = std::env::var_os("FEDER_TRANSCRIBE_LIB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| base.join("release-v0.4.2/transcribe-native-linux-x86_64-cpu-vulkan"));
    ensure!(
        binary.is_file(),
        "transcribe.cpp helper binary not found at {}",
        binary.display()
    );
    ensure!(
        lib_dir.join("libtranscribe.so").is_file(),
        "libtranscribe.so not found in {}",
        lib_dir.display()
    );
    Ok((binary, lib_dir))
}

fn write_wav16_pcm(path: &Path, samples: &[f32]) -> Result<()> {
    let data_len = u32::try_from(samples.len().checked_mul(2).context("audio too large")?)
        .context("audio exceeds WAV size limit")?;
    let mut file = File::create(path).context("create temporary WAV for transcribe.cpp")?;
    file.write_all(b"RIFF")?;
    file.write_all(&(36u32 + data_len).to_le_bytes())?;
    file.write_all(b"WAVE")?;
    file.write_all(b"fmt ")?;
    file.write_all(&16u32.to_le_bytes())?; // PCM chunk size
    file.write_all(&1u16.to_le_bytes())?; // PCM format
    file.write_all(&1u16.to_le_bytes())?; // mono
    file.write_all(&16000u32.to_le_bytes())?; // 16 kHz
    file.write_all(&(16000u32 * 2).to_le_bytes())?; // byte rate
    file.write_all(&2u16.to_le_bytes())?; // block align
    file.write_all(&16u16.to_le_bytes())?; // bits per sample
    file.write_all(b"data")?;
    file.write_all(&data_len.to_le_bytes())?;
    let mut buf = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let pcm = (clamped * 32767.0).round() as i16;
        buf.extend_from_slice(&pcm.to_le_bytes());
    }
    file.write_all(&buf)?;
    file.flush()?;
    Ok(())
}

fn native_text(bytes: &[c_char]) -> Result<String> {
    // Bridge guarantees NUL termination within each provided buffer.
    let value = unsafe { CStr::from_ptr(bytes.as_ptr()) };
    Ok(value
        .to_str()
        .context("native text is not UTF-8")?
        .to_owned())
}

impl NativeRecognition {
    pub fn prepare(settings: &RecognitionSettings) -> Result<(Self, GpuIdentity)> {
        settings.validate()?;
        if settings.model_profile.is_transcribe_cpp() {
            return Self::prepare_transcribe_cpp(settings);
        }
        #[cfg(unix)]
        let model = {
            use std::os::unix::ffi::OsStrExt;
            CString::new(settings.model_path.as_os_str().as_bytes())?
        };
        #[cfg(not(unix))]
        let model = CString::new(settings.model_path.to_string_lossy().as_bytes())?;
        let gpu_required = CString::new(settings.required_gpu.as_str())?;
        let mut gpu = NativeGpu {
            backend: [0; 64],
            name: [0; 128],
            description: [0; 512],
            pci_id: [0; 128],
            gpu_index: 0,
        };
        let mut error = [0; 4096];
        // One worker owns one context and invokes it synchronously on this thread.
        let context = unsafe {
            feder_whisper_prepare(
                model.as_ptr(),
                gpu_required.as_ptr(),
                settings.model_profile.decoder_layers(),
                settings.model_profile.expected_ftype(),
                &mut gpu,
                error.as_mut_ptr(),
                error.len(),
            )
        };
        ensure!(!context.is_null(), "{}", native_text(&error)?);
        let recognition = Self::Whisper { context };
        let pci_id = native_text(&gpu.pci_id)?;
        let identity = GpuIdentity {
            backend: native_text(&gpu.backend)?,
            name: native_text(&gpu.name)?,
            description: native_text(&gpu.description)?,
            pci_id: if pci_id.is_empty() {
                None
            } else {
                Some(pci_id)
            },
            gpu_index: gpu.gpu_index,
        };
        Ok((recognition, identity))
    }

    fn prepare_transcribe_cpp(settings: &RecognitionSettings) -> Result<(Self, GpuIdentity)> {
        let (binary, lib_dir) = default_transcribe_paths()?;
        let output = Command::new(&binary)
            .arg("--devices")
            .env("LD_LIBRARY_PATH", &lib_dir)
            .env("DIPPER_TRANSCRIBE_LIBDIR", &lib_dir)
            .output()
            .with_context(|| format!("run {} --devices", binary.display()))?;
        ensure!(
            output.status.success(),
            "transcribe.cpp device probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let json_line = stdout
            .lines()
            .rev()
            .find(|line| line.trim_start().starts_with('['))
            .context("transcribe.cpp --devices did not emit JSON device list")?;
        let devices: Vec<serde_json::Value> =
            serde_json::from_str(json_line).context("parse transcribe.cpp device list")?;
        let selected = devices
            .iter()
            .enumerate()
            .find(|(_, dev)| {
                dev.get("kind").and_then(|v| v.as_str()) == Some("vulkan")
                    && dev
                        .get("description")
                        .and_then(|v| v.as_str())
                        .is_some_and(|desc| desc.contains(&settings.required_gpu))
            })
            .with_context(|| {
                format!(
                    "required Vulkan GPU '{}' not found in transcribe.cpp device list",
                    settings.required_gpu
                )
            })?;
        let (idx, dev) = selected;
        let identity = GpuIdentity {
            backend: "Vulkan".into(),
            name: dev
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Vulkan1")
                .into(),
            description: dev
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or(&settings.required_gpu)
                .into(),
            pci_id: dev
                .get("device_id")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned),
            gpu_index: idx as u32,
        };
        Ok((Self::TranscribeCpp { binary, lib_dir }, identity))
    }

    pub fn recognize(&mut self, samples: &[f32], settings: &RecognitionSettings) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        match self {
            Self::Whisper { context } => {
                let count = i32::try_from(samples.len())
                    .context("model sample count exceeds Whisper integer limit")?;
                let language = CString::new(settings.language.as_str())?;
                let mut text = vec![0; TRANSCRIPT_LIMIT + 1];
                let mut error = [0; 4096];
                let status = unsafe {
                    feder_whisper_recognize(
                        *context,
                        samples.as_ptr(),
                        count,
                        language.as_ptr(),
                        i32::try_from(settings.cpu_threads)?,
                        i32::try_from(settings.beam_size)?,
                        text.as_mut_ptr(),
                        text.len(),
                        error.as_mut_ptr(),
                        error.len(),
                    )
                };
                ensure!(status == 0, "{}", native_text(&error)?);
                native_text(&text)
            }
            Self::TranscribeCpp { binary, lib_dir } => {
                let tmp_wav = std::env::temp_dir()
                    .join(format!("feder-transcribe-{}.wav", std::process::id()));
                write_wav16_pcm(&tmp_wav, samples)?;
                let lang = if settings.language.trim().is_empty() {
                    "auto"
                } else {
                    settings.language.as_str()
                };
                let output = Command::new(&*binary)
                    .arg(&settings.model_path)
                    .arg(&tmp_wav)
                    .arg(lang)
                    .env("LD_LIBRARY_PATH", &*lib_dir)
                    .env("DIPPER_TRANSCRIBE_LIBDIR", &*lib_dir)
                    .output()
                    .with_context(|| format!("run {}", binary.display()));
                let _ = std::fs::remove_file(&tmp_wav);
                let output = output?;
                if !output.stderr.is_empty() {
                    let _ = std::io::stderr().write_all(&output.stderr);
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                let json_line = stdout
                    .lines()
                    .rev()
                    .find(|line| line.trim_start().starts_with('{'))
                    .with_context(|| {
                        format!(
                            "transcribe.cpp exited ({}) without JSON result",
                            output.status
                        )
                    })?;
                let parsed: serde_json::Value =
                    serde_json::from_str(json_line).context("parse transcribe.cpp JSON output")?;
                ensure!(
                    parsed.get("success").and_then(|v| v.as_bool()) == Some(true),
                    "transcribe.cpp failed: {}",
                    parsed
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown error")
                );
                let text = parsed
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                ensure!(
                    text.len() <= TRANSCRIPT_LIMIT,
                    "transcribe.cpp transcript exceeds protocol limit"
                );
                Ok(text)
            }
        }
    }
}

impl Drop for NativeRecognition {
    fn drop(&mut self) {
        if let Self::Whisper { context } = self {
            unsafe { feder_whisper_free(*context) };
        }
    }
}

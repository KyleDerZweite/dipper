//! Windows WASAPI audio capture backend via cpal, matching the Linux PipeWire capture contract.
use crate::audio::SAMPLE_RATE;
use crate::capture::{CaptureDiagnostics, CaptureProgress, CaptureStop, InputCatalog, InputDevice};
use crate::journal::{CaptureOutcome, CaptureTicket};
use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    collections::VecDeque,
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering},
    },
    time::Instant,
};

struct RingState {
    buf: VecDeque<f32>,
    capacity: usize,
}

pub(crate) struct SampleRing {
    state: Mutex<RingState>,
    capacity: u64,
    accepted: AtomicU64,
    high_water: AtomicU64,
    fault: AtomicI32,
    level_milli: AtomicU32,
    pub written: AtomicU64,
}

impl SampleRing {
    pub(crate) fn new(capacity: u64) -> Result<Arc<Self>> {
        let cap = usize::try_from(capacity).context("capture ring capacity overflow")?;
        Ok(Arc::new(Self {
            state: Mutex::new(RingState {
                buf: VecDeque::with_capacity(cap.min(SAMPLE_RATE as usize * 10)),
                capacity: cap,
            }),
            capacity,
            accepted: AtomicU64::new(0),
            high_water: AtomicU64::new(0),
            fault: AtomicI32::new(0),
            level_milli: AtomicU32::new(0),
            written: AtomicU64::new(0),
        }))
    }

    pub(crate) fn capacity(&self) -> u64 {
        self.capacity
    }

    pub(crate) fn read(&self, samples: &mut [f32]) -> usize {
        let mut guard = self.state.lock().unwrap();
        let count = samples.len().min(guard.buf.len());
        for slot in samples.iter_mut().take(count) {
            *slot = guard.buf.pop_front().unwrap_or(0.0);
        }
        count
    }

    pub(crate) fn fault(&self) -> Option<String> {
        match self.fault.load(Ordering::Acquire) {
            0 => None,
            1 => Some("capture queue overflow".into()),
            2 => Some("input device disappeared".into()),
            3 => Some("WASAPI stream or connection failed".into()),
            4 => Some("invalid capture sample layout".into()),
            5 => Some("capture audio discontinuity".into()),
            6 => Some("capture abandoned".into()),
            _ => Some("capture storage failed".into()),
        }
    }

    pub(crate) fn fail_storage(&self) {
        let _ = self
            .fault
            .compare_exchange(0, 7, Ordering::AcqRel, Ordering::Acquire);
    }

    pub(crate) fn accepted(&self) -> u64 {
        self.accepted.load(Ordering::Acquire)
    }

    pub(crate) fn high_water(&self) -> u64 {
        self.high_water.load(Ordering::Acquire)
    }

    pub(crate) fn take_audio_level(&self) -> f32 {
        let milli = self.level_milli.swap(0, Ordering::AcqRel);
        ((milli as f32) / 1000.0).sqrt().clamp(0.0, 1.0)
    }

    pub(crate) fn push_synthetic(&self, samples: &[f32]) -> bool {
        if samples.is_empty() {
            return true;
        }
        let mut guard = self.state.lock().unwrap();
        if guard.buf.len() + samples.len() > guard.capacity {
            let _ = self
                .fault
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
            return false;
        }
        let mut sum_sq = 0.0_f32;
        for &s in samples {
            guard.buf.push_back(s);
            sum_sq += s * s;
        }
        let len = guard.buf.len() as u64;
        drop(guard);

        self.accepted
            .fetch_add(samples.len() as u64, Ordering::AcqRel);
        let mut prev_hw = self.high_water.load(Ordering::Acquire);
        while len > prev_hw {
            match self.high_water.compare_exchange_weak(
                prev_hw,
                len,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => prev_hw = actual,
            }
        }
        let mean_sq = (sum_sq / samples.len() as f32).clamp(0.0, 1.0);
        let milli = (mean_sq * 1000.0).round() as u32;
        self.level_milli.fetch_max(milli, Ordering::AcqRel);
        true
    }

    fn record_fault(&self, code: i32) {
        let _ = self
            .fault
            .compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire);
    }
}

fn device_serial(name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish().max(1)
}

pub struct Capture;

impl Capture {
    pub fn backend_version() -> String {
        "WASAPI (cpal)".into()
    }

    pub fn inputs() -> Result<InputCatalog> {
        let host = cpal::default_host();
        let default_name = host.default_input_device().and_then(|d| d.name().ok());
        let mut devices = Vec::new();
        if let Ok(iter) = host.input_devices() {
            for device in iter {
                if let Ok(name) = device.name() {
                    devices.push(InputDevice {
                        serial: device_serial(&name),
                        description: name.clone(),
                        name,
                    });
                }
            }
        }
        devices.sort_by(|a, b| a.description.cmp(&b.description).then(a.name.cmp(&b.name)));
        Ok(InputCatalog {
            default: default_name,
            devices,
        })
    }

    pub fn parse_inventory(_value: &serde_json::Value) -> Result<InputCatalog> {
        Self::inputs()
    }
}

struct StreamStats {
    callbacks: AtomicU64,
    empty_buffers: AtomicU64,
    negotiated_rate: u32,
    negotiated_channels: u32,
    stream_error: Mutex<Option<String>>,
}

struct ResamplerState {
    src_rate: u32,
    pos: f64,
    prev: f32,
    has_prev: bool,
}

impl ResamplerState {
    fn new(src_rate: u32) -> Self {
        Self {
            src_rate,
            pos: 0.0,
            prev: 0.0,
            has_prev: false,
        }
    }

    fn process(&mut self, mono: &[f32], out: &mut Vec<f32>) {
        out.clear();
        if mono.is_empty() {
            return;
        }
        if self.src_rate == SAMPLE_RATE {
            out.extend_from_slice(mono);
            return;
        }
        let step = self.src_rate as f64 / SAMPLE_RATE as f64;
        let len = mono.len();
        while self.pos < len as f64 {
            let idx = self.pos.floor() as isize;
            let frac = (self.pos - idx as f64) as f32;
            let s0 = if idx < 0 {
                if self.has_prev { self.prev } else { mono[0] }
            } else {
                mono[idx as usize]
            };
            let s1 = if (idx + 1) as usize >= len {
                mono[len - 1]
            } else {
                mono[(idx + 1) as usize]
            };
            out.push(s0 + (s1 - s0) * frac);
            self.pos += step;
        }
        self.pos -= len as f64;
        self.prev = mono[len - 1];
        self.has_prev = true;
    }
}

fn push_interleaved<T, F>(
    data: &[T],
    channels: usize,
    to_f32: F,
    ring: &SampleRing,
    stats: &StreamStats,
    resampler: &Mutex<ResamplerState>,
) where
    F: Fn(T) -> f32,
    T: Copy,
{
    stats.callbacks.fetch_add(1, Ordering::Relaxed);
    if data.is_empty() || channels == 0 {
        stats.empty_buffers.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let frames = data.len() / channels;
    if frames == 0 {
        stats.empty_buffers.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut mono = Vec::with_capacity(frames);
    let inv_ch = 1.0 / channels as f32;
    for chunk in data.chunks_exact(channels) {
        let mut sum = 0.0_f32;
        for &sample in chunk {
            sum += to_f32(sample);
        }
        mono.push(sum * inv_ch);
    }
    let mut out = Vec::with_capacity(frames);
    {
        let mut guard = resampler.lock().unwrap();
        guard.process(&mono, &mut out);
    }
    if !out.is_empty() {
        let _ = ring.push_synthetic(&out);
    }
}

pub struct CaptureSession {
    stream: Option<cpal::Stream>,
    ticket: Option<CaptureTicket>,
    stats: Arc<StreamStats>,
    started_at: Instant,
    first_frame_ms: AtomicU64,
}

// cpal::Stream on Windows (WASAPI) is not marked Send because of COM pointers,
// but we only drop/stop it from the owning CaptureSession under serialized access.
unsafe impl Send for CaptureSession {}

impl CaptureSession {
    pub fn start(ticket: CaptureTicket, input: &InputDevice) -> Result<Self> {
        ensure!(
            ticket.input.serial == input.serial && ticket.input.name == input.name,
            "capture input differs from its durable identity"
        );
        let started_at = Instant::now();
        let host = cpal::default_host();
        let device = host
            .input_devices()
            .ok()
            .and_then(|mut iter| iter.find(|d| d.name().ok().as_deref() == Some(&input.name)))
            .or_else(|| host.default_input_device());

        let Some(device) = device else {
            let msg = "no Windows audio input device available".to_string();
            let ring_capacity_frames = ticket.ring.capacity();
            let _ = ticket.finish_with_diagnostics(
                CaptureStop::Failed(msg.clone()),
                Some(CaptureDiagnostics {
                    duration_ms: started_at.elapsed().as_millis().min(u64::MAX as u128) as u64,
                    ring_capacity_frames,
                    pipewire_error: Some(msg.clone()),
                    ..Default::default()
                }),
            );
            bail!(msg);
        };

        let config = match device.default_input_config() {
            Ok(cfg) => cfg,
            Err(err) => {
                let msg = format!("cannot query Windows input config: {err}");
                let ring_capacity_frames = ticket.ring.capacity();
                let _ = ticket.finish_with_diagnostics(
                    CaptureStop::Failed(msg.clone()),
                    Some(CaptureDiagnostics {
                        duration_ms: started_at.elapsed().as_millis().min(u64::MAX as u128) as u64,
                        ring_capacity_frames,
                        pipewire_error: Some(msg.clone()),
                        ..Default::default()
                    }),
                );
                bail!(msg);
            }
        };

        let sample_format = config.sample_format();
        let stream_config: cpal::StreamConfig = config.into();
        let channels = stream_config.channels as usize;
        let rate = stream_config.sample_rate.0;

        let stats = Arc::new(StreamStats {
            callbacks: AtomicU64::new(0),
            empty_buffers: AtomicU64::new(0),
            negotiated_rate: rate,
            negotiated_channels: stream_config.channels as u32,
            stream_error: Mutex::new(None),
        });
        let ring = ticket.ring.clone();
        let resampler = Arc::new(Mutex::new(ResamplerState::new(rate)));

        let err_ring = ring.clone();
        let err_stats = stats.clone();
        let err_fn = move |err: cpal::StreamError| {
            *err_stats.stream_error.lock().unwrap() = Some(err.to_string());
            err_ring.record_fault(3);
        };

        let data_ring = ring.clone();
        let data_stats = stats.clone();
        let data_resampler = resampler.clone();

        let stream_result = match sample_format {
            cpal::SampleFormat::F32 => device.build_input_stream(
                &stream_config,
                move |data: &[f32], _| {
                    push_interleaved(
                        data,
                        channels,
                        |s| s,
                        &data_ring,
                        &data_stats,
                        &data_resampler,
                    );
                },
                err_fn,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_input_stream(
                &stream_config,
                move |data: &[i16], _| {
                    push_interleaved(
                        data,
                        channels,
                        |s| s as f32 / i16::MAX as f32,
                        &data_ring,
                        &data_stats,
                        &data_resampler,
                    );
                },
                err_fn,
                None,
            ),
            cpal::SampleFormat::U16 => device.build_input_stream(
                &stream_config,
                move |data: &[u16], _| {
                    push_interleaved(
                        data,
                        channels,
                        |s| (s as f32 / u16::MAX as f32) * 2.0 - 1.0,
                        &data_ring,
                        &data_stats,
                        &data_resampler,
                    );
                },
                err_fn,
                None,
            ),
            other => {
                let msg = format!("unsupported Windows sample format: {other:?}");
                let _ = ticket.finish_with_diagnostics(CaptureStop::Failed(msg.clone()), None);
                bail!(msg);
            }
        };

        let stream = match stream_result {
            Ok(s) => s,
            Err(err) => {
                let msg = format!("cannot open WASAPI input stream: {err}");
                let _ = ticket.finish_with_diagnostics(CaptureStop::Failed(msg.clone()), None);
                bail!(msg);
            }
        };

        if let Err(err) = stream.play() {
            let msg = format!("cannot start WASAPI input stream: {err}");
            let _ = ticket.finish_with_diagnostics(CaptureStop::Failed(msg.clone()), None);
            bail!(msg);
        }

        Ok(Self {
            stream: Some(stream),
            ticket: Some(ticket),
            stats,
            started_at,
            first_frame_ms: AtomicU64::new(u64::MAX),
        })
    }

    pub fn recording_id(&self) -> uuid::Uuid {
        self.ticket
            .as_ref()
            .expect("live capture ticket")
            .recording_id
    }

    pub fn progress(&self) -> CaptureProgress {
        let ring = &self.ticket.as_ref().expect("live capture ticket").ring;
        let accepted = ring.accepted();
        let ready = accepted > 0;
        if ready {
            let elapsed = self
                .started_at
                .elapsed()
                .as_millis()
                .min(u64::MAX as u128 - 1) as u64;
            let _ = self.first_frame_ms.compare_exchange(
                u64::MAX,
                elapsed,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
        CaptureProgress {
            ready,
            accepted_frames: accepted,
            written_frames: ring.written.load(Ordering::Acquire),
            audio_level: if ready { ring.take_audio_level() } else { 0.0 },
            error: ring.fault(),
        }
    }

    pub fn ready(&self) -> bool {
        self.progress().ready
    }

    fn build_diagnostics(&self, ring: &SampleRing) -> CaptureDiagnostics {
        let first_frame_ms = match self.first_frame_ms.load(Ordering::Acquire) {
            u64::MAX => None,
            v => Some(v),
        };
        CaptureDiagnostics {
            duration_ms: self.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64,
            first_frame_ms,
            callbacks: self.stats.callbacks.load(Ordering::Relaxed),
            empty_buffers: self.stats.empty_buffers.load(Ordering::Relaxed),
            ring_capacity_frames: ring.capacity(),
            ring_high_water_frames: ring.high_water(),
            stream_states: vec!["streaming".into()],
            negotiated_rate: Some(self.stats.negotiated_rate),
            negotiated_channels: Some(self.stats.negotiated_channels),
            discontinuity_flags: 0,
            pipewire_error: self.stats.stream_error.lock().unwrap().clone(),
            failure_category: None,
            failure_hint: None,
        }
    }

    pub fn stop(mut self, reason: CaptureStop) -> Result<CaptureOutcome> {
        drop(self.stream.take());
        let ticket = self.ticket.take().expect("live capture ticket");
        let diag = self.build_diagnostics(&ticket.ring);
        ticket.finish_with_diagnostics(reason, Some(diag))
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        drop(self.stream.take());
        if let Some(ticket) = self.ticket.take() {
            let diag = self.build_diagnostics(&ticket.ring);
            let _ = ticket.finish_with_diagnostics(
                CaptureStop::Failed("capture session abandoned".into()),
                Some(diag),
            );
        }
    }
}

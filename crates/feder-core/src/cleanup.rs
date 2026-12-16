//! Pluggable transcript cleanup layer (managed federfine GGUF, Ollama, custom GGUF, OpenAI-compat).
use crate::settings::{CleanupProviderKind, CleanupSettings, PromptContract};
use anyhow::{Context, Result, anyhow, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const LLAMA_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
use tokio::{process::Child, sync::Mutex};
use tokio_util::sync::CancellationToken;

pub const FEDERFINE_REPO: &str = "KyleDerErste/federfine-0.8b";

pub const STANDARD_CLEANUP_SYSTEM_PROMPT: &str = "\
You clean up raw voice dictation transcripts (German, English, or mixed technical speech). \
Fix punctuation, capitalization, and obvious filler words, and resolve clear spoken self-corrections. \
Never invent facts, never answer questions, never translate, and preserve all technical terms. \
Output ONLY the cleaned transcript text with no explanations or quotes.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledCleanupModel {
    pub repo: String,
    pub variant: String,
    pub file_name: String,
    pub tag: String,
    pub sha256: String,
    pub size_bytes: u64,
}

pub fn federfine_file_name(variant: &str) -> &'static str {
    match variant {
        "q8_0" => "federfine-0.8b-q8_0.gguf",
        _ => "federfine-0.8b-q4_k_m.gguf",
    }
}

pub fn managed_cleanup_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("models/cleanup/federfine-0.8b")
}

pub fn managed_manifest_path(data_dir: &Path, variant: &str) -> PathBuf {
    managed_cleanup_dir(data_dir).join(format!("installed-{variant}.json"))
}

pub fn load_installed_manifest(data_dir: &Path, variant: &str) -> Option<InstalledCleanupModel> {
    let bytes = std::fs::read(managed_manifest_path(data_dir, variant)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn managed_model_path(data_dir: &Path, variant: &str) -> PathBuf {
    managed_cleanup_dir(data_dir).join(federfine_file_name(variant))
}

/// Formats the exact single-line sorted JSON prompt contract for `federfine-0.8b`:
/// `{"raw":"<transcript>","terms":["<term>"]}\n`
pub fn format_federfine_prompt(raw: &str, terms: &[String]) -> String {
    #[derive(Serialize)]
    struct FederfineInput<'a> {
        raw: &'a str,
        terms: &'a [String],
    }
    let mut line = serde_json::to_string(&FederfineInput { raw, terms })
        .expect("serializing FederfineInput cannot fail");
    line.push('\n');
    line
}

pub fn format_standard_user_message(raw: &str, terms: &[String]) -> String {
    if terms.is_empty() {
        raw.to_string()
    } else {
        format!(
            "Preferred terms: {}\n\nTranscript:\n{}",
            terms.join(", "),
            raw
        )
    }
}

fn max_predict_tokens(raw: &str) -> usize {
    let words = raw.split_whitespace().count();
    (words.saturating_mul(3)).clamp(128, 2048)
}

#[derive(Debug, Clone)]
pub struct CleanupRequest {
    pub raw_text: String,
    pub terms: Vec<String>,
    pub contract: PromptContract,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupResult {
    pub text: String,
    pub provider: CleanupProviderKind,
    pub model: String,
    pub version: Option<String>,
    pub elapsed_ms: u64,
}

#[async_trait]
pub trait CleanupProvider: Send + Sync {
    fn kind(&self) -> CleanupProviderKind;
    fn model_label(&self) -> String;
    async fn health_check(&self) -> Result<String>;
    async fn cleanup(
        &self,
        req: &CleanupRequest,
        cancel: CancellationToken,
    ) -> Result<CleanupResult>;
}

fn build_http_client(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .context("build HTTP client")
}

/// Lists locally available Ollama models via `GET /api/tags`.
pub async fn list_ollama_models(base_url: &str) -> Result<Vec<String>> {
    let base = base_url.trim().trim_end_matches('/');
    ensure!(
        base.starts_with("http://") || base.starts_with("https://"),
        "Ollama base URL must start with http:// or https://"
    );
    let client = build_http_client(Duration::from_secs(5))?;
    let resp = client
        .get(format!("{base}/api/tags"))
        .send()
        .await
        .context("reach Ollama server")?;
    ensure!(
        resp.status().is_success(),
        "Ollama returned HTTP {}",
        resp.status()
    );
    #[derive(Deserialize)]
    struct TagsResponse {
        #[serde(default)]
        models: Vec<TagEntry>,
    }
    #[derive(Deserialize)]
    struct TagEntry {
        name: String,
    }
    let body: TagsResponse = resp.json().await.context("decode Ollama /api/tags")?;
    let mut names: Vec<String> = body.models.into_iter().map(|m| m.name).collect();
    names.sort();
    names.dedup();
    Ok(names)
}

pub struct OllamaProvider {
    base_url: String,
    model: String,
    timeout: Duration,
}

impl OllamaProvider {
    pub fn new(base_url: String, model: String, timeout: Duration) -> Self {
        Self {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            model: model.trim().to_string(),
            timeout,
        }
    }
}

#[async_trait]
impl CleanupProvider for OllamaProvider {
    fn kind(&self) -> CleanupProviderKind {
        CleanupProviderKind::Ollama
    }

    fn model_label(&self) -> String {
        if self.model.is_empty() {
            "ollama (no model selected)".into()
        } else {
            self.model.clone()
        }
    }

    async fn health_check(&self) -> Result<String> {
        ensure!(
            !self.model.is_empty(),
            "Select an Ollama model in Settings."
        );
        let models = list_ollama_models(&self.base_url).await?;
        if models.iter().any(|m| m == &self.model) {
            Ok(format!("Ollama ready ({})", self.model))
        } else {
            anyhow::bail!(
                "Ollama is reachable, but model '{}' is not installed.",
                self.model
            )
        }
    }

    async fn cleanup(
        &self,
        req: &CleanupRequest,
        cancel: CancellationToken,
    ) -> Result<CleanupResult> {
        ensure!(!self.model.is_empty(), "No Ollama model selected.");
        let started = Instant::now();
        let client = build_http_client(self.timeout)?;
        let num_predict = max_predict_tokens(&req.raw_text);

        let fut = async {
            let text = match req.contract {
                PromptContract::FederfineJson => {
                    let prompt = format_federfine_prompt(&req.raw_text, &req.terms);
                    let resp = client
                        .post(format!("{}/api/generate", self.base_url))
                        .json(&json!({
                            "model": self.model,
                            "prompt": prompt,
                            "raw": true,
                            "stream": false,
                            "options": {
                                "temperature": 0.0,
                                "num_predict": num_predict,
                            }
                        }))
                        .send()
                        .await
                        .context("call Ollama /api/generate")?;
                    ensure!(
                        resp.status().is_success(),
                        "Ollama /api/generate failed with HTTP {}",
                        resp.status()
                    );
                    let body: serde_json::Value =
                        resp.json().await.context("decode Ollama /api/generate")?;
                    ensure!(
                        body.get("done_reason").and_then(|v| v.as_str()) != Some("length"),
                        "Ollama cleanup output was truncated at token limit"
                    );
                    body.get("response")
                        .and_then(|v| v.as_str())
                        .context("missing response field from Ollama")?
                        .trim()
                        .to_string()
                }
                PromptContract::StandardChat => {
                    let user_msg = format_standard_user_message(&req.raw_text, &req.terms);
                    let resp = client
                        .post(format!("{}/api/chat", self.base_url))
                        .json(&json!({
                            "model": self.model,
                            "stream": false,
                            "think": false,
                            "messages": [
                                { "role": "system", "content": STANDARD_CLEANUP_SYSTEM_PROMPT },
                                { "role": "user", "content": user_msg }
                            ],
                            "options": {
                                "temperature": 0.0,
                                "num_predict": num_predict,
                            }
                        }))
                        .send()
                        .await
                        .context("call Ollama /api/chat")?;
                    ensure!(
                        resp.status().is_success(),
                        "Ollama /api/chat failed with HTTP {}",
                        resp.status()
                    );
                    let body: serde_json::Value =
                        resp.json().await.context("decode Ollama /api/chat")?;
                    ensure!(
                        body.get("done_reason").and_then(|v| v.as_str()) != Some("length"),
                        "Ollama cleanup output was truncated at token limit"
                    );
                    body.pointer("/message/content")
                        .and_then(|v| v.as_str())
                        .context("missing message.content from Ollama")?
                        .trim()
                        .to_string()
                }
            };
            ensure!(!text.is_empty(), "Ollama returned empty cleanup output");
            Ok::<String, anyhow::Error>(text)
        };

        let text = tokio::select! {
            _ = cancel.cancelled() => anyhow::bail!("cleanup canceled"),
            res = fut => res?,
        };

        Ok(CleanupResult {
            text,
            provider: CleanupProviderKind::Ollama,
            model: self.model.clone(),
            version: None,
            elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        })
    }
}

pub struct OpenAiCompatProvider {
    base_url: String,
    model: String,
    api_key_env: Option<String>,
    timeout: Duration,
}

impl OpenAiCompatProvider {
    pub fn new(
        base_url: String,
        model: String,
        api_key_env: Option<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            model: model.trim().to_string(),
            api_key_env: api_key_env
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            timeout,
        }
    }

    fn resolve_api_key(&self) -> Result<Option<String>> {
        let Some(env_name) = &self.api_key_env else {
            return Ok(None);
        };
        let value = std::env::var(env_name)
            .with_context(|| format!("environment variable '{env_name}' is not set"))?;
        ensure!(
            !value.trim().is_empty(),
            "environment variable '{env_name}' is empty"
        );
        Ok(Some(value))
    }
}

#[async_trait]
impl CleanupProvider for OpenAiCompatProvider {
    fn kind(&self) -> CleanupProviderKind {
        CleanupProviderKind::OpenAiCompat
    }

    fn model_label(&self) -> String {
        if self.model.is_empty() {
            "openai-compat (no model)".into()
        } else {
            self.model.clone()
        }
    }

    async fn health_check(&self) -> Result<String> {
        ensure!(
            !self.base_url.is_empty(),
            "Set an OpenAI-compatible base URL."
        );
        ensure!(!self.model.is_empty(), "Set a model name.");
        let api_key = self.resolve_api_key()?;
        let client = build_http_client(Duration::from_secs(5))?;
        let mut req = client.get(format!("{}/models", self.base_url));
        if let Some(key) = api_key {
            req = req.bearer_auth(key);
        }
        let resp = req
            .send()
            .await
            .context("reach OpenAI-compatible endpoint")?;
        ensure!(
            resp.status().is_success(),
            "Endpoint /models returned HTTP {}",
            resp.status()
        );
        Ok(format!("Endpoint ready ({})", self.model))
    }

    async fn cleanup(
        &self,
        req: &CleanupRequest,
        cancel: CancellationToken,
    ) -> Result<CleanupResult> {
        ensure!(
            !self.base_url.is_empty(),
            "No OpenAI-compatible base URL set."
        );
        ensure!(!self.model.is_empty(), "No OpenAI-compatible model set.");
        let started = Instant::now();
        let api_key = self.resolve_api_key()?;
        let client = build_http_client(self.timeout)?;
        let max_tokens = max_predict_tokens(&req.raw_text);

        let fut = async {
            let text = match req.contract {
                PromptContract::FederfineJson => {
                    let prompt = format_federfine_prompt(&req.raw_text, &req.terms);
                    let mut http_req =
                        client
                            .post(format!("{}/completions", self.base_url))
                            .json(&json!({
                                "model": self.model,
                                "prompt": prompt,
                                "temperature": 0.0,
                                "max_tokens": max_tokens,
                                "stream": false,
                            }));
                    if let Some(key) = &api_key {
                        http_req = http_req.bearer_auth(key);
                    }
                    let resp = http_req.send().await.context("call /completions")?;
                    ensure!(
                        resp.status().is_success(),
                        "Endpoint /completions failed with HTTP {}",
                        resp.status()
                    );
                    let body: serde_json::Value =
                        resp.json().await.context("decode /completions")?;
                    ensure!(
                        body.pointer("/choices/0/finish_reason")
                            .and_then(|v| v.as_str())
                            != Some("length"),
                        "Endpoint cleanup output was truncated at token limit"
                    );
                    body.pointer("/choices/0/text")
                        .and_then(|v| v.as_str())
                        .context("missing choices[0].text")?
                        .trim()
                        .to_string()
                }
                PromptContract::StandardChat => {
                    let user_msg = format_standard_user_message(&req.raw_text, &req.terms);
                    let mut http_req = client
                        .post(format!("{}/chat/completions", self.base_url))
                        .json(&json!({
                            "model": self.model,
                            "temperature": 0.0,
                            "max_tokens": max_tokens,
                            "stream": false,
                            "messages": [
                                { "role": "system", "content": STANDARD_CLEANUP_SYSTEM_PROMPT },
                                { "role": "user", "content": user_msg }
                            ]
                        }));
                    if let Some(key) = &api_key {
                        http_req = http_req.bearer_auth(key);
                    }
                    let resp = http_req.send().await.context("call /chat/completions")?;
                    ensure!(
                        resp.status().is_success(),
                        "Endpoint /chat/completions failed with HTTP {}",
                        resp.status()
                    );
                    let body: serde_json::Value =
                        resp.json().await.context("decode /chat/completions")?;
                    ensure!(
                        body.pointer("/choices/0/finish_reason")
                            .and_then(|v| v.as_str())
                            != Some("length"),
                        "Endpoint cleanup output was truncated at token limit"
                    );
                    body.pointer("/choices/0/message/content")
                        .and_then(|v| v.as_str())
                        .context("missing choices[0].message.content")?
                        .trim()
                        .to_string()
                }
            };
            ensure!(!text.is_empty(), "Endpoint returned empty cleanup output");
            Ok::<String, anyhow::Error>(text)
        };

        let text = tokio::select! {
            _ = cancel.cancelled() => anyhow::bail!("cleanup canceled"),
            res = fut => res?,
        };

        Ok(CleanupResult {
            text,
            provider: CleanupProviderKind::OpenAiCompat,
            model: self.model.clone(),
            version: None,
            elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        })
    }
}

struct RunningLlamaServer {
    child: Child,
    port: u16,
    model_path: PathBuf,
    runtime_bin: PathBuf,
}

impl Drop for RunningLlamaServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Manages a local `llama-server` child process bound exclusively to `127.0.0.1`
/// for both `ManagedFederfine` and `CustomGguf` providers.
pub struct CleanupRuntime {
    data_dir: PathBuf,
    llama_server: Arc<Mutex<Option<RunningLlamaServer>>>,
    idle_gen: Arc<AtomicU64>,
}

struct LlamaServerTarget<'a> {
    provider_kind: CleanupProviderKind,
    runtime_bin: &'a Path,
    model_path: &'a Path,
    model_label: String,
    version: Option<String>,
}

impl CleanupRuntime {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            llama_server: Arc::new(Mutex::new(None)),
            idle_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    fn schedule_idle_unload(&self) {
        let generation = self.idle_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let slot = Arc::clone(&self.llama_server);
        let idle_gen = Arc::clone(&self.idle_gen);
        tokio::spawn(async move {
            tokio::time::sleep(LLAMA_IDLE_TIMEOUT).await;
            let mut guard = slot.lock().await;
            if idle_gen.load(Ordering::SeqCst) == generation
                && let Some(mut server) = guard.take()
            {
                let _ = server.child.kill().await;
            }
        });
    }

    pub async fn shutdown(&self) {
        let mut slot = self.llama_server.lock().await;
        if let Some(mut server) = slot.take() {
            let _ = server.child.kill().await;
        }
    }

    fn resolve_llama_server_bin(&self, explicit: Option<&Path>) -> Result<PathBuf> {
        if let Some(bin) = explicit {
            ensure!(
                bin.is_file(),
                "Configured llama-server binary not found: {}",
                bin.display()
            );
            return Ok(bin.to_path_buf());
        }
        let bin_name = if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        };
        for rel in [
            format!("runtime/llama/{bin_name}"),
            format!("runtime/bin/{bin_name}"),
        ] {
            let local_bin = self.data_dir.join(rel);
            if local_bin.is_file() {
                return Ok(local_bin);
            }
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        anyhow::bail!(
            "llama-server not found. Install llama.cpp (llama-server in PATH) or set its path in Settings."
        )
    }

    pub async fn prewarm(&self, settings: &CleanupSettings) {
        if !settings.enabled {
            return;
        }
        let target = match settings.provider {
            CleanupProviderKind::ManagedFederfine => {
                let model_path = managed_model_path(&self.data_dir, &settings.managed.variant);
                if !model_path.is_file() {
                    return;
                }
                let Ok(bin) =
                    self.resolve_llama_server_bin(settings.managed.runtime_bin.as_deref())
                else {
                    return;
                };
                Some((bin, model_path))
            }
            CleanupProviderKind::CustomGguf => {
                let Some(model_path) = settings.custom_gguf.model_path.as_deref() else {
                    return;
                };
                if !model_path.is_file() {
                    return;
                }
                let Ok(bin) =
                    self.resolve_llama_server_bin(settings.managed.runtime_bin.as_deref())
                else {
                    return;
                };
                Some((bin, model_path.to_path_buf()))
            }
            CleanupProviderKind::Ollama | CleanupProviderKind::OpenAiCompat => None,
        };
        if let Some((bin, model_path)) = target
            && self.ensure_llama_server(&bin, &model_path).await.is_ok()
        {
            self.schedule_idle_unload();
        }
    }

    async fn ensure_llama_server(&self, runtime_bin: &Path, model_path: &Path) -> Result<u16> {
        // Cancel any pending idle unload while a caller is activating or using the server.
        self.idle_gen.fetch_add(1, Ordering::SeqCst);
        let mut slot = self.llama_server.lock().await;
        if let Some(existing) = slot.as_mut() {
            let alive = existing.child.try_wait().ok().flatten().is_none();
            if alive && existing.model_path == model_path && existing.runtime_bin == runtime_bin {
                return Ok(existing.port);
            }
            let _ = existing.child.kill().await;
            *slot = None;
        }

        let listener = TcpListener::bind("127.0.0.1:0").context("reserve loopback port")?;
        let port = listener.local_addr()?.port();
        drop(listener);

        let mut cmd = tokio::process::Command::new(runtime_bin);
        if let Some(parent) = runtime_bin.parent() {
            let mut paths = vec![parent.to_path_buf()];
            if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                cmd.env("LD_LIBRARY_PATH", joined);
            }
        }
        let mut child = cmd
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("--model")
            .arg(model_path)
            .arg("--ctx-size")
            .arg("2048")
            .arg("--no-webui")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawn {}", runtime_bin.display()))?;

        let client = build_http_client(Duration::from_secs(2))?;
        let health_url = format!("http://127.0.0.1:{port}/health");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut ready = false;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                anyhow::bail!("llama-server exited prematurely ({status})");
            }
            if let Ok(resp) = client.get(&health_url).send().await
                && resp.status().is_success()
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if !ready {
            let _ = child.kill().await;
            anyhow::bail!("llama-server did not become healthy within 20s");
        }

        *slot = Some(RunningLlamaServer {
            child,
            port,
            model_path: model_path.to_path_buf(),
            runtime_bin: runtime_bin.to_path_buf(),
        });
        Ok(port)
    }

    async fn run_llama_server_cleanup(
        &self,
        target: LlamaServerTarget<'_>,
        req: &CleanupRequest,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<CleanupResult> {
        let started = Instant::now();
        let port = self
            .ensure_llama_server(target.runtime_bin, target.model_path)
            .await?;
        struct IdleUnloadGuard<'a>(&'a CleanupRuntime);
        impl Drop for IdleUnloadGuard<'_> {
            fn drop(&mut self) {
                self.0.schedule_idle_unload();
            }
        }
        let _idle_guard = IdleUnloadGuard(self);
        let client = build_http_client(timeout)?;
        let n_predict = max_predict_tokens(&req.raw_text);

        let fut = async {
            let text = match req.contract {
                PromptContract::FederfineJson => {
                    let prompt = format_federfine_prompt(&req.raw_text, &req.terms);
                    let resp = client
                        .post(format!("http://127.0.0.1:{port}/completion"))
                        .json(&json!({
                            "prompt": prompt,
                            "temperature": 0.0,
                            "n_predict": n_predict,
                            "stream": false,
                            "cache_prompt": false,
                        }))
                        .send()
                        .await
                        .context("call llama-server /completion")?;
                    ensure!(
                        resp.status().is_success(),
                        "llama-server /completion failed with HTTP {}",
                        resp.status()
                    );
                    let body: serde_json::Value = resp
                        .json()
                        .await
                        .context("decode llama-server /completion")?;
                    ensure!(
                        body.get("truncated").and_then(|v| v.as_bool()) != Some(true)
                            && body.get("stopped_limit").and_then(|v| v.as_bool()) != Some(true),
                        "llama-server cleanup output was truncated at token limit"
                    );
                    body.get("content")
                        .and_then(|v| v.as_str())
                        .context("missing content field from llama-server")?
                        .trim()
                        .to_string()
                }
                PromptContract::StandardChat => {
                    let user_msg = format_standard_user_message(&req.raw_text, &req.terms);
                    let resp = client
                        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
                        .json(&json!({
                            "temperature": 0.0,
                            "max_tokens": n_predict,
                            "stream": false,
                            "messages": [
                                { "role": "system", "content": STANDARD_CLEANUP_SYSTEM_PROMPT },
                                { "role": "user", "content": user_msg }
                            ]
                        }))
                        .send()
                        .await
                        .context("call llama-server /v1/chat/completions")?;
                    ensure!(
                        resp.status().is_success(),
                        "llama-server /v1/chat/completions failed with HTTP {}",
                        resp.status()
                    );
                    let body: serde_json::Value = resp
                        .json()
                        .await
                        .context("decode llama-server /v1/chat/completions")?;
                    ensure!(
                        body.pointer("/choices/0/finish_reason")
                            .and_then(|v| v.as_str())
                            != Some("length"),
                        "llama-server cleanup output was truncated at token limit"
                    );
                    body.pointer("/choices/0/message/content")
                        .and_then(|v| v.as_str())
                        .context("missing choices[0].message.content from llama-server")?
                        .trim()
                        .to_string()
                }
            };
            ensure!(
                !text.is_empty(),
                "llama-server returned empty cleanup output"
            );
            Ok::<String, anyhow::Error>(text)
        };

        let text = tokio::select! {
            _ = cancel.cancelled() => anyhow::bail!("cleanup canceled"),
            res = fut => res?,
        };

        Ok(CleanupResult {
            text,
            provider: target.provider_kind,
            model: target.model_label,
            version: target.version,
            elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        })
    }

    pub async fn health_check(&self, settings: &CleanupSettings) -> Result<String> {
        if !settings.enabled {
            return Ok("Disabled (raw transcript)".into());
        }
        let timeout = Duration::from_millis(settings.timeout_ms);
        match settings.provider {
            CleanupProviderKind::ManagedFederfine => {
                let model_path = managed_model_path(&self.data_dir, &settings.managed.variant);
                ensure!(
                    model_path.is_file(),
                    "Recommended model federfine-0.8b ({}) is not downloaded yet.",
                    settings.managed.variant
                );
                let _bin =
                    self.resolve_llama_server_bin(settings.managed.runtime_bin.as_deref())?;
                let tag = load_installed_manifest(&self.data_dir, &settings.managed.variant)
                    .map(|m| m.tag)
                    .unwrap_or_else(|| "local".into());
                Ok(format!(
                    "federfine-0.8b ({}, {tag}) ready",
                    settings.managed.variant
                ))
            }
            CleanupProviderKind::Ollama => {
                let provider = OllamaProvider::new(
                    settings.ollama.base_url.clone(),
                    settings.ollama.model.clone(),
                    timeout,
                );
                provider.health_check().await
            }
            CleanupProviderKind::CustomGguf => {
                let path = settings
                    .custom_gguf
                    .model_path
                    .as_deref()
                    .ok_or_else(|| anyhow!("Set a custom GGUF model path in Settings."))?;
                ensure!(
                    path.is_file(),
                    "Custom GGUF model file not found: {}",
                    path.display()
                );
                let _bin =
                    self.resolve_llama_server_bin(settings.managed.runtime_bin.as_deref())?;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("custom.gguf");
                Ok(format!("Custom GGUF ready ({name})"))
            }
            CleanupProviderKind::OpenAiCompat => {
                let provider = OpenAiCompatProvider::new(
                    settings.openai_compat.base_url.clone(),
                    settings.openai_compat.model.clone(),
                    settings.openai_compat.api_key_env.clone(),
                    timeout,
                );
                provider.health_check().await
            }
        }
    }

    pub async fn cleanup(
        &self,
        settings: &CleanupSettings,
        raw_text: &str,
        terms: Vec<String>,
        cancel: CancellationToken,
    ) -> Result<CleanupResult> {
        let timeout = Duration::from_millis(settings.timeout_ms);
        let fut = async {
            match settings.provider {
                CleanupProviderKind::ManagedFederfine => {
                    let model_path = managed_model_path(&self.data_dir, &settings.managed.variant);
                    ensure!(
                        model_path.is_file(),
                        "federfine-0.8b ({}) is not downloaded",
                        settings.managed.variant
                    );
                    let bin =
                        self.resolve_llama_server_bin(settings.managed.runtime_bin.as_deref())?;
                    let version =
                        load_installed_manifest(&self.data_dir, &settings.managed.variant)
                            .map(|m| m.tag);
                    let req = CleanupRequest {
                        raw_text: raw_text.to_string(),
                        terms,
                        contract: PromptContract::FederfineJson,
                    };
                    self.run_llama_server_cleanup(
                        LlamaServerTarget {
                            provider_kind: CleanupProviderKind::ManagedFederfine,
                            runtime_bin: &bin,
                            model_path: &model_path,
                            model_label: format!("federfine-0.8b-{}", settings.managed.variant),
                            version,
                        },
                        &req,
                        timeout,
                        cancel.clone(),
                    )
                    .await
                }
                CleanupProviderKind::Ollama => {
                    let provider = OllamaProvider::new(
                        settings.ollama.base_url.clone(),
                        settings.ollama.model.clone(),
                        timeout,
                    );
                    let req = CleanupRequest {
                        raw_text: raw_text.to_string(),
                        terms,
                        contract: settings.ollama.contract,
                    };
                    provider.cleanup(&req, cancel.clone()).await
                }
                CleanupProviderKind::CustomGguf => {
                    let model_path = settings
                        .custom_gguf
                        .model_path
                        .as_deref()
                        .ok_or_else(|| anyhow!("custom GGUF model path not set"))?;
                    ensure!(model_path.is_file(), "custom GGUF model file not found");
                    let bin =
                        self.resolve_llama_server_bin(settings.managed.runtime_bin.as_deref())?;
                    let label = model_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("custom.gguf")
                        .to_string();
                    let req = CleanupRequest {
                        raw_text: raw_text.to_string(),
                        terms,
                        contract: settings.custom_gguf.contract,
                    };
                    self.run_llama_server_cleanup(
                        LlamaServerTarget {
                            provider_kind: CleanupProviderKind::CustomGguf,
                            runtime_bin: &bin,
                            model_path,
                            model_label: label,
                            version: None,
                        },
                        &req,
                        timeout,
                        cancel.clone(),
                    )
                    .await
                }
                CleanupProviderKind::OpenAiCompat => {
                    let provider = OpenAiCompatProvider::new(
                        settings.openai_compat.base_url.clone(),
                        settings.openai_compat.model.clone(),
                        settings.openai_compat.api_key_env.clone(),
                        timeout,
                    );
                    let req = CleanupRequest {
                        raw_text: raw_text.to_string(),
                        terms,
                        contract: settings.openai_compat.contract,
                    };
                    provider.cleanup(&req, cancel.clone()).await
                }
            }
        };

        tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| anyhow!("cleanup timed out after {} ms", settings.timeout_ms))?
    }
}

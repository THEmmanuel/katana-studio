use crate::db::ProviderRow;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct ModelCache {
    inner: Mutex<HashMap<String, (Instant, Vec<String>)>>,
}

impl ModelCache {
    pub fn get(&self, key: &str, ttl: Duration) -> Option<Vec<String>> {
        let g = self.inner.lock().ok()?;
        let (t, v) = g.get(key)?;
        if t.elapsed() < ttl {
            Some(v.clone())
        } else {
            None
        }
    }
    pub fn put(&self, key: &str, v: Vec<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.insert(key.to_string(), (Instant::now(), v));
        }
    }
}

pub struct Providers {
    pub http: Client,
    pub cache: ModelCache,
}

impl Providers {
    pub fn new() -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .expect("http client");
        Self {
            http,
            cache: ModelCache::default(),
        }
    }

    fn auth_header(key: &str) -> String {
        if key.is_empty() {
            "Bearer local".to_string()
        } else {
            format!("Bearer {}", key)
        }
    }

    /// Per-provider timeout. Local Strata gets a short TTFT budget so a hung worker
    /// fails over quickly; cloud providers get a generous budget. Streaming requests
    /// get a longer total (with a read-timeout for stall detection) so long generations
    /// aren't cut off.
    pub fn timeout_for(name: &str, streaming: bool) -> Duration {
        let local = std::env::var("ORCH_LOCAL_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(25u64);
        let cloud = std::env::var("ORCH_CLOUD_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(120u64);
        let base = if name == "strata" { local } else { cloud };
        if streaming {
            // Total budget for a stream; read_timeout (set separately) catches stalls.
            Duration::from_secs(if name == "strata" { 120 } else { 600 })
        } else {
            Duration::from_secs(base)
        }
    }

    /// Mid-stream stall watchdog: max time to wait for the NEXT chunk once headers have
    /// arrived. If a model stalls mid-generation (after sending the first token), this
    /// aborts the stream cleanly instead of hanging indefinitely.
    pub fn chunk_stall_for(name: &str) -> Duration {
        let local = std::env::var("ORCH_LOCAL_STALL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(30u64);
        let cloud = std::env::var("ORCH_CLOUD_STALL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(90u64);
        Duration::from_secs(if name == "strata" { local } else { cloud })
    }

    /// GET /models with a 60s in-memory cache. Returns model slugs.
    pub async fn list_models(&self, p: &ProviderRow) -> Result<Vec<String>, String> {
        let cache_key = format!("{}:{}", p.name, p.base_url);
        if let Some(c) = self.cache.get(&cache_key, Duration::from_secs(60)) {
            return Ok(c);
        }
        let url = format!("{}/models", p.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .get(&url)
            .header("Authorization", Self::auth_header(&p.api_key))
            .send()
            .await
            .map_err(|e| format!("{}: {}", p.name, e))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("{}: HTTP {}", p.name, status));
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| format!("{}: bad json: {}", p.name, e))?;
        let ids = v
            .get("data")
            .and_then(|d| d.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(String::from))
                    .collect::<Vec<String>>()
            })
            .unwrap_or_default();
        self.cache.put(&cache_key, ids.clone());
        Ok(ids)
    }

    /// TTFT budget: time allowed to receive the first response header/token.
    /// A hung local model must fail over fast instead of consuming the full stream budget.
    pub fn ttft_for(name: &str) -> Duration {
        let local = std::env::var("ORCH_LOCAL_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(25u64);
        let cloud = std::env::var("ORCH_CLOUD_TTFT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60u64);
        Duration::from_secs(if name == "strata" { local } else { cloud })
    }

    fn norm_err(name: &str, e: &reqwest::Error, budget: Duration) -> String {
        let msg = e.to_string();
        if msg.to_lowercase().contains("timed out") || msg.to_lowercase().contains("timeout") {
            format!("{}: timed out after {:?}", name, budget)
        } else {
            format!("{}: {}", name, e)
        }
    }

    /// POST /chat/completions. Returns the raw response so the caller can either
    /// .json() it (non-stream) or stream the SSE body.
    ///
    /// Streaming requests get a TTFT watchdog: `send()` (which resolves once response
    /// headers arrive) is wrapped in `tokio::time::timeout(ttft)`, so a hung local model
    /// fails over immediately. The body then streams without a total cap.
    pub async fn chat_raw(
        &self,
        p: &ProviderRow,
        body: &Value,
    ) -> Result<reqwest::Response, String> {
        let url = format!("{}/chat/completions", p.base_url.trim_end_matches('/'));
        let streaming = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
        let req = self
            .http
            .post(&url)
            .header("Authorization", Self::auth_header(&p.api_key))
            .header("Content-Type", "application/json")
            .json(body);

        let resp = if streaming {
            let ttft = Self::ttft_for(&p.name);
            match tokio::time::timeout(ttft, req.send()).await {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => return Err(Self::norm_err(&p.name, &e, ttft)),
                Err(_) => return Err(format!("{}: timed out waiting for first token ({:?})", p.name, ttft)),
            }
        } else {
            let total = Self::timeout_for(&p.name, false);
            req.timeout(total)
                .send()
                .await
                .map_err(|e| Self::norm_err(&p.name, &e, total))?
        };
        Ok(resp)
    }

    /// Non-streaming chat completion. Returns the parsed JSON response.
    pub async fn chat(&self, p: &ProviderRow, body: &Value) -> Result<Value, String> {
        let resp = self.chat_raw(p, body).await?;
        let status = resp.status();
        let v: Value = resp.json().await.map_err(|e| format!("{}: bad json: {}", p.name, e))?;
        if !status.is_success() {
            let msg = v
                .pointer("/error/message")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown error")
                .to_string();
            return Err(format!("{}: HTTP {} - {}", p.name, status.as_u16(), msg));
        }
        Ok(v)
    }

    /// Health ping: GET /models with a short timeout. True if reachable.
    pub async fn health(&self, p: &ProviderRow) -> bool {
        let url = format!("{}/models", p.base_url.trim_end_matches('/'));
        let client = Client::builder()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap_or_else(|_| Client::new());
        matches!(
            client
                .get(&url)
                .header("Authorization", Self::auth_header(&p.api_key))
                .send()
                .await,
            Ok(r) if r.status().is_success()
        )
    }

    /// Build a standard chat-completions request body.
    /// Step 12: speculative TTFT racing for interactive `auto` requests. If the
    /// local Strata future does not produce its first valid response within
    /// `ms` (ORCH_HEDGE_MS, default 1500), the cloud fallback fires
    /// concurrently; we stream whichever produces the first valid response and
    /// the losing HTTP future is aborted immediately (dropped future = cancel).
    /// Returns (response, is_cloud_winner).
    pub async fn hedge_response(
        local: impl std::future::Future<Output = Result<reqwest::Response, String>> + Unpin,
        cloud: impl std::future::Future<Output = Result<reqwest::Response, String>> + Unpin,
        ms: u64,
    ) -> Result<(reqwest::Response, bool), String> {
        tokio::pin!(local);
        tokio::pin!(cloud);
        let mut cloud_started = false;
        loop {
            let branch: Select = tokio::select! {
                r = &mut local, if !cloud_started => Select::Local(r),
                r = &mut cloud, if cloud_started => Select::Cloud(r),
                _ = tokio::time::sleep(std::time::Duration::from_millis(ms)), if !cloud_started => Select::Timeout,
            };
            match branch {
                Select::Timeout => cloud_started = true,
                Select::Local(Ok(resp)) if resp.status().is_success() => {
                    return Ok((resp, false))
                }
                Select::Local(Ok(_resp)) => {
                    cloud_started = true;
                }
                Select::Local(Err(_e)) => {
                    cloud_started = true;
                }
                Select::Cloud(Ok(resp)) if resp.status().is_success() => {
                    return Ok((resp, true))
                }
                Select::Cloud(Ok(resp)) => {
                    return Err(format!("cloud HTTP {}", resp.status()))
                }
                Select::Cloud(Err(e)) => return Err(e),
            }
        }
    }
}

enum Select {
    Local(Result<reqwest::Response, String>),
    Cloud(Result<reqwest::Response, String>),
    Timeout,
}

impl Providers {
    pub fn build_body(
        model: &str,
        messages: Value,
        stream: bool,
        extra: &Value,
    ) -> Value {
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": stream,
        });
        if let Some(obj) = body.as_object_mut() {
            if let Some(extra_obj) = extra.as_object() {
                for (k, v) in extra_obj {
                    // Don't let caller override model/messages/stream.
                    if !matches!(k.as_str(), "model" | "messages" | "stream") {
                        obj.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        body
    }
}

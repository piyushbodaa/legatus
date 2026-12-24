use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::Instant;

/// Local Ollama `/api/chat` provider.
pub struct OllamaBackend {
    name: String,
    config: ProviderConfig,
    client: reqwest::Client,
}

impl OllamaBackend {
    pub fn new(name: String, config: ProviderConfig, client: reqwest::Client) -> Self {
        Self {
            name,
            config,
            client,
        }
    }

    fn base_url(&self) -> &str {
        self.config
            .base_url
            .as_deref()
            .unwrap_or("http://127.0.0.1:11434")
            .trim_end_matches('/')
    }
}

#[async_trait]
impl ModelBackend for OllamaBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Ollama
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    fn check_ready(&self) -> (bool, String) {
        if self.config.enabled {
            (true, format!("configured at {}", self.base_url()))
        } else {
            (false, "disabled in config (set OLLAMA_HOST or enable in legatus.toml)".to_string())
        }
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let start = Instant::now();
        let model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref())
            .unwrap_or("qwen2.5-coder:14b")
            .to_string();

        let mut messages = Vec::new();
        if let Some(sys) = &req.system_prompt
            && !sys.trim().is_empty() {
                messages.push(json!({"role": "system", "content": sys}));
            }
        messages.push(json!({"role": "user", "content": req.prompt}));

        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": false,
        });
        if req.json_schema.is_some() {
            body["format"] = json!("json");
        }

        let url = format!("{}/api/chat", self.base_url());
        let resp = tokio::select! {
            _ = req.cancel.cancelled() => {
                return Err(LegatusError::Cancelled(format!("ollama worker '{}' cancelled", req.agent_name)));
            }
            res = self.client.post(&url).json(&body).send() => {
                res.map_err(|e| LegatusError::provider_err(&self.name, format!("HTTP error: {e}"), true))?
            }
        };

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(LegatusError::provider_err(
                &self.name,
                format!("HTTP {status}: {text}"),
                status.is_server_error(),
            ));
        }

        let parsed: Value = serde_json::from_str(&text).map_err(|e| {
            LegatusError::provider_err(&self.name, format!("invalid JSON: {e}"), false)
        })?;

        let content = parsed
            .pointer("/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        if let Some(sink) = &req.stream_sink
            && !content.is_empty() {
                sink(StreamSignal::TextDelta(content.clone()));
            }

        let input_tokens = parsed
            .get("prompt_eval_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = parsed
            .get("eval_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        Ok(BackendResponse {
            provider: self.name.clone(),
            model,
            content,
            session_id: None,
            usage: UsageStats {
                input_tokens,
                output_tokens,
                cached_tokens: 0,
                cost_usd: 0.0,
                num_turns: 1,
            },
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({"endpoint": url}),
        })
    }
}

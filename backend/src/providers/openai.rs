use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal, estimate_cost_usd};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::Instant;

/// Universal OpenAI & OpenAI-compatible HTTP provider
/// (supports OpenAI, OpenRouter, Groq, Together, DeepSeek, vLLM, LM Studio).
pub struct OpenAiBackend {
    name: String,
    config: ProviderConfig,
    client: reqwest::Client,
}

impl OpenAiBackend {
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
            .unwrap_or("https://api.openai.com/v1")
            .trim_end_matches('/')
    }
}

#[async_trait]
impl ModelBackend for OpenAiBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAi
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    fn check_ready(&self) -> (bool, String) {
        if self.config.resolve_api_key().is_some() {
            (true, format!("API key configured ({})", self.base_url()))
        } else {
            let env_hint = self
                .config
                .api_key_env
                .as_deref()
                .unwrap_or("OPENAI_API_KEY");
            (false, format!("missing API key (set {env_hint})"))
        }
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        let start = Instant::now();
        let api_key = self.config.resolve_api_key().ok_or_else(|| {
            let env_hint = self
                .config
                .api_key_env
                .as_deref()
                .unwrap_or("OPENAI_API_KEY");
            LegatusError::provider_err(&self.name, format!("missing API key ({env_hint})"), false)
        })?;

        let model = req
            .model_override
            .as_deref()
            .or(self.config.model.as_deref())
            .unwrap_or("gpt-4.1")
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
        });

        if let Some(max_tok) = req.max_tokens {
            body["max_tokens"] = json!(max_tok);
        }
        if let Some(temp) = req.temperature {
            body["temperature"] = json!(temp);
        }
        if req.json_schema.is_some() {
            body["response_format"] = json!({"type": "json_object"});
        }

        let url = format!("{}/chat/completions", self.base_url());
        let mut http_req = self
            .client
            .post(&url)
            .bearer_auth(api_key)
            .json(&body);

        for (k, v) in &self.config.headers {
            http_req = http_req.header(k, v);
        }

        let resp = tokio::select! {
            _ = req.cancel.cancelled() => {
                return Err(LegatusError::Cancelled(format!("openai worker '{}' cancelled", req.agent_name)));
            }
            res = http_req.send() => {
                res.map_err(|e| LegatusError::provider_err(&self.name, format!("HTTP error: {e}"), true))?
            }
        };

        let status = resp.status();
        let payload_text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let retryable = matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504);
            return Err(LegatusError::provider_err(
                &self.name,
                format!("HTTP {status}: {payload_text}"),
                retryable,
            ));
        }

        let parsed: Value = serde_json::from_str(&payload_text).map_err(|e| {
            LegatusError::provider_err(&self.name, format!("invalid JSON response: {e}"), false)
        })?;

        let content = parsed
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        if let Some(sink) = &req.stream_sink
            && !content.is_empty() {
                sink(StreamSignal::TextDelta(content.clone()));
            }

        let input_tokens = parsed
            .pointer("/usage/prompt_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let output_tokens = parsed
            .pointer("/usage/completion_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cached_tokens = parsed
            .pointer("/usage/prompt_tokens_details/cached_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let cost_usd = estimate_cost_usd(
            input_tokens,
            output_tokens,
            self.config.input_cost_per_million,
            self.config.output_cost_per_million,
        );

        let resolved_model = parsed
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or(&model)
            .to_string();

        Ok(BackendResponse {
            provider: self.name.clone(),
            model: resolved_model,
            content,
            session_id: parsed.get("id").and_then(|v| v.as_str()).map(String::from),
            usage: UsageStats {
                input_tokens,
                output_tokens,
                cached_tokens,
                cost_usd,
                num_turns: 1,
            },
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({"endpoint": url}),
        })
    }
}

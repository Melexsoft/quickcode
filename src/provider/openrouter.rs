use std::sync::Arc;

use async_trait::async_trait;
use dashmap::DashMap;
use futures::stream;
use reqwest::Client;
use serde_json::{json, Value};
use tokio_stream::Stream;

use crate::errors::{QuickcodeError, Result};

use super::{LlmProvider, ModelInfo, StreamEvent, StreamInput};

pub struct OpenRouterProvider {
    api_key: Option<String>,
    runtime_keys: Arc<DashMap<String, String>>,
    client: Client,
}

impl OpenRouterProvider {
    pub fn new(config: &crate::config::Config, runtime_keys: Arc<DashMap<String, String>>) -> Self {
        let api_key = config
            .provider
            .as_ref()
            .and_then(|p| p.get("openrouter"))
            .and_then(|p| p.api_key.clone())
            .or_else(|| std::env::var("OPENROUTER_API_KEY").ok());

        Self {
            api_key,
            runtime_keys,
            client: Client::new(),
        }
    }

    fn effective_api_key(&self) -> Result<String> {
        if let Some(key) = self.runtime_keys.get("openrouter") {
            let k = key.clone();
            if !k.is_empty() {
                return Ok(k);
            }
        }
        self.api_key
            .as_deref()
            .filter(|k| !k.is_empty())
            .map(|k| k.to_string())
            .ok_or_else(|| {
                QuickcodeError::Provider(
                    "OpenRouter API key not set. Set OPENROUTER_API_KEY environment variable."
                        .to_string(),
                )
            })
    }
}

#[async_trait]
impl LlmProvider for OpenRouterProvider {
    fn id(&self) -> &str {
        "openrouter"
    }

    fn name(&self) -> &str {
        "OpenRouter"
    }

    fn is_authenticated(&self) -> bool {
        if let Some(key) = self.runtime_keys.get("openrouter") {
            if !key.is_empty() {
                return true;
            }
        }
        self.api_key.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        // Try models.dev cache first
        let cached = crate::provider::models_cache::get_cached_models("openrouter").await;
        if !cached.is_empty() {
            return Ok(cached);
        }
        // Fall back to common OpenRouter models
        Ok(vec![
            ModelInfo {
                id: "openrouter/auto".to_string(),
                name: "OpenRouter Auto".to_string(),
                context_length: Some(200_000),
                max_tokens: None,
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: None,
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "meta-llama/llama-3.1-405b-instruct".to_string(),
                name: "Meta Llama 3.1 405B Instruct".to_string(),
                context_length: Some(131_072),
                max_tokens: None,
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: None,
                supports_images: Some(false),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "mistralai/mistral-large".to_string(),
                name: "Mistral Large".to_string(),
                context_length: Some(131_072),
                max_tokens: None,
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: None,
                supports_images: Some(false),
                supports_tools: Some(true),
                variants: None,
            },
        ])
    }

    async fn stream(
        &self,
        input: StreamInput,
    ) -> Result<Box<dyn Stream<Item = Result<StreamEvent>> + Send + Unpin>> {
        let api_key = self.effective_api_key()?;

        // Build messages: system prompts become a system message
        let mut messages: Vec<Value> = Vec::new();

        if !input.system_prompts.is_empty() {
            let system_text = input.system_prompts.join("\n\n");
            messages.push(json!({ "role": "system", "content": system_text }));
        }

        for m in &input.messages {
            let content = build_openrouter_content(&m.content);
            messages.push(json!({ "role": m.role, "content": content }));
        }

        // Build tools array (OpenAI-compatible format)
        let tools: Vec<Value> = input
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();

        let mut body = json!({
            "model": input.model_id,
            "stream": true,
            "messages": messages,
        });

        if let Some(max_tokens) = input.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(temp) = input.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(top_p) = input.top_p {
            body["top_p"] = json!(top_p);
        }

        let url = "https://openrouter.ai/api/v1/chat/completions";

        let response = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("content-type", "application/json")
            .header("HTTP-Referer", "https://github.com/quickcode-ai/quickcode")
            .header("X-Title", "quickcode")
            .json(&body)
            .send()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        if !response.status().is_success() {
            let status = response.status().as_u16();
            let text = response
                .text()
                .await
                .unwrap_or_else(|_| "unknown error".to_string());
            return Err(QuickcodeError::Provider(format!(
                "OpenRouter API error {status}: {text}"
            )));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        // Reuse the OpenAI SSE parser since OpenRouter is OpenAI-compatible
        let events = super::openai::parse_openai_sse(&bytes);
        Ok(Box::new(stream::iter(events)))
    }
}

fn build_openrouter_content(content: &[super::LlmContent]) -> Value {
    // If it's a single text item, return a plain string for simplicity
    if content.len() == 1 {
        if let super::LlmContent::Text { text } = &content[0] {
            return json!(text);
        }
    }

    let parts: Vec<Value> = content
        .iter()
        .map(|c| match c {
            super::LlmContent::Text { text } => json!({ "type": "text", "text": text }),
            super::LlmContent::Image { media_type, data } => json!({
                "type": "image_url",
                "image_url": {
                    "url": format!("data:{};base64,{}", media_type, data)
                }
            }),
            super::LlmContent::ToolUse { id, name, input } => json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input,
            }),
            super::LlmContent::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                let result_text = content
                    .iter()
                    .filter_map(|c| {
                        if let super::LlmContent::Text { text } = c {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("");
                json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": result_text,
                    "is_error": is_error.unwrap_or(false),
                })
            }
        })
        .collect();

    Value::Array(parts)
}

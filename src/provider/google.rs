use std::sync::Arc;

use async_trait::async_trait;
use dashmap::DashMap;
use futures::stream;
use reqwest::Client;
use serde_json::{json, Value};
use tokio_stream::Stream;

use crate::errors::{QuickcodeError, Result};
use crate::models::{FinishReason, TokenUsage};

use super::{LlmProvider, ModelInfo, StreamEvent, StreamInput};

pub struct GoogleProvider {
    api_key: Option<String>,
    runtime_keys: Arc<DashMap<String, String>>,
    client: Client,
}

impl GoogleProvider {
    pub fn new(config: &crate::config::Config, runtime_keys: Arc<DashMap<String, String>>) -> Self {
        let api_key = config
            .provider
            .as_ref()
            .and_then(|p| p.get("google"))
            .and_then(|p| p.api_key.clone())
            .or_else(|| std::env::var("GOOGLE_API_KEY").ok())
            .or_else(|| std::env::var("GEMINI_API_KEY").ok());

        Self {
            api_key,
            runtime_keys,
            client: Client::new(),
        }
    }

    fn effective_api_key(&self) -> Result<String> {
        // Runtime override takes precedence
        if let Some(key) = self.runtime_keys.get("google") {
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
                    "Google API key not set. Set GOOGLE_API_KEY or GEMINI_API_KEY environment variable."
                        .to_string(),
                )
            })
    }
}

#[async_trait]
impl LlmProvider for GoogleProvider {
    fn id(&self) -> &str {
        "google"
    }

    fn name(&self) -> &str {
        "Google"
    }

    fn is_authenticated(&self) -> bool {
        // Check runtime override first
        if let Some(key) = self.runtime_keys.get("google") {
            if !key.is_empty() {
                return true;
            }
        }
        self.api_key
            .as_deref()
            .map(|k| !k.is_empty())
            .unwrap_or(false)
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        // Try models.dev cache first (has pricing data)
        let cached = crate::provider::models_cache::get_cached_models("google").await;
        if !cached.is_empty() {
            return Ok(cached);
        }
        // Fall back to hardcoded list
        Ok(vec![
            ModelInfo {
                id: "gemini-2.0-flash".to_string(),
                name: "Gemini 2.0 Flash".to_string(),
                context_length: Some(1_048_576),
                max_tokens: Some(8_192),
                input_cost: Some(0.075),
                output_cost: Some(0.3),
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "gemini-1.5-pro".to_string(),
                name: "Gemini 1.5 Pro".to_string(),
                context_length: Some(2_097_152),
                max_tokens: Some(8_192),
                input_cost: Some(1.25),
                output_cost: Some(5.0),
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "gemini-1.5-flash".to_string(),
                name: "Gemini 1.5 Flash".to_string(),
                context_length: Some(1_048_576),
                max_tokens: Some(8_192),
                input_cost: Some(0.075),
                output_cost: Some(0.3),
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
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

        // Convert messages to Gemini format
        let contents: Vec<Value> = input
            .messages
            .iter()
            .map(|m| {
                let role = if m.role == "assistant" {
                    "model"
                } else {
                    "user"
                };
                let parts = convert_to_gemini_parts(&m.content);
                json!({ "role": role, "parts": parts })
            })
            .collect();

        // Build system instruction
        let system_instruction = if input.system_prompts.is_empty() {
            None
        } else {
            let text = input.system_prompts.join("\n\n");
            Some(json!({ "parts": [{ "text": text }] }))
        };

        // Build tools
        let function_declarations: Vec<Value> = input
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();

        let mut body = json!({
            "contents": contents,
        });

        if let Some(si) = system_instruction {
            body["systemInstruction"] = si;
        }

        if !function_declarations.is_empty() {
            body["tools"] = json!([{ "functionDeclarations": function_declarations }]);
        }

        let mut generation_config = json!({});
        if let Some(max_tokens) = input.max_tokens {
            generation_config["maxOutputTokens"] = json!(max_tokens);
        }
        if let Some(temp) = input.temperature {
            generation_config["temperature"] = json!(temp);
        }
        if let Some(top_p) = input.top_p {
            generation_config["topP"] = json!(top_p);
        }
        if generation_config.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
            body["generationConfig"] = generation_config;
        }

        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
            input.model_id, api_key
        );

        let response = self
            .client
            .post(&url)
            .header("content-type", "application/json")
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
                "Google API error {status}: {text}"
            )));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        let events = parse_google_response(&bytes);
        Ok(Box::new(stream::iter(events)))
    }
}

/// Convert `LlmContent` to Gemini parts format.
fn convert_to_gemini_parts(content: &[super::LlmContent]) -> Vec<Value> {
    content
        .iter()
        .flat_map(|c| match c {
            super::LlmContent::Text { text } => vec![json!({ "text": text })],
            super::LlmContent::Image { media_type, data } => vec![json!({
                "inlineData": {
                    "mimeType": media_type,
                    "data": data,
                }
            })],
            super::LlmContent::ToolUse { name, input, .. } => vec![json!({
                "functionCall": {
                    "name": name,
                    "args": input,
                }
            })],
            super::LlmContent::ToolResult {
                tool_use_id,
                content,
                ..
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
                vec![json!({
                    "functionResponse": {
                        "name": tool_use_id,
                        "response": { "content": result_text },
                    }
                })]
            }
        })
        .collect()
}

/// Parse a non-streaming JSON response from Google Gemini.
fn parse_google_response(bytes: &[u8]) -> Vec<Result<StreamEvent>> {
    let mut events: Vec<Result<StreamEvent>> = Vec::new();

    let val: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(e) => {
            events.push(Err(QuickcodeError::Provider(format!(
                "Failed to parse Google response: {e}"
            ))));
            return events;
        }
    };

    // Check for error
    if let Some(err) = val.get("error") {
        let msg = err["message"].as_str().unwrap_or("unknown error");
        events.push(Ok(StreamEvent::Error(msg.to_string())));
        return events;
    }

    events.push(Ok(StreamEvent::Start));
    events.push(Ok(StreamEvent::StartStep));

    let candidates = val["candidates"].as_array();
    if let Some(candidates) = candidates {
        for candidate in candidates {
            let content = &candidate["content"];
            let parts = content["parts"].as_array();

            let mut text_id_counter = 0usize;
            let mut tool_id_counter = 0usize;

            if let Some(parts) = parts {
                for part in parts {
                    if let Some(text) = part["text"].as_str() {
                        let id = format!("text_{text_id_counter}");
                        text_id_counter += 1;
                        events.push(Ok(StreamEvent::TextStart { id: id.clone() }));
                        events.push(Ok(StreamEvent::TextDelta {
                            id: id.clone(),
                            text: text.to_string(),
                        }));
                        events.push(Ok(StreamEvent::TextEnd { id }));
                    } else if let Some(fc) = part.get("functionCall") {
                        let tool_name = fc["name"].as_str().unwrap_or("").to_string();
                        let tool_id = format!("tool_{tool_id_counter}");
                        tool_id_counter += 1;
                        let input = fc["args"].clone();

                        events.push(Ok(StreamEvent::ToolInputStart {
                            id: tool_id.clone(),
                            tool_name: tool_name.clone(),
                        }));
                        events.push(Ok(StreamEvent::ToolInputEnd { id: tool_id.clone() }));
                        events.push(Ok(StreamEvent::ToolCall {
                            tool_call_id: tool_id,
                            tool_name,
                            input,
                        }));
                    }
                }
            }

            // Finish reason
            let finish_reason_str = candidate["finishReason"].as_str().unwrap_or("STOP");
            let finish_reason = parse_google_finish_reason(finish_reason_str);

            // Usage metadata
            let usage_meta = &val["usageMetadata"];
            let input_tokens = usage_meta["promptTokenCount"].as_i64().unwrap_or(0);
            let output_tokens = usage_meta["candidatesTokenCount"].as_i64().unwrap_or(0);

            events.push(Ok(StreamEvent::FinishStep {
                finish_reason: finish_reason.clone(),
                usage: TokenUsage {
                    input: input_tokens,
                    output: output_tokens,
                    cache_read: None,
                    cache_write: None,
                    reasoning: None,
                },
            }));
            events.push(Ok(StreamEvent::Finish { finish_reason }));
        }
    }

    events
}

fn parse_google_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "STOP" => FinishReason::EndTurn,
        "MAX_TOKENS" => FinishReason::MaxTokens,
        "SAFETY" | "RECITATION" | "OTHER" => FinishReason::StopSequence,
        _ => FinishReason::EndTurn,
    }
}

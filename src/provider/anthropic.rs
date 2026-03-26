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

pub struct AnthropicProvider {
    api_key: Option<String>,
    runtime_keys: Arc<DashMap<String, String>>,
    client: Client,
}

impl AnthropicProvider {
    pub fn new(config: &crate::config::Config, runtime_keys: Arc<DashMap<String, String>>) -> Self {
        let api_key = config
            .provider
            .as_ref()
            .and_then(|p| p.get("anthropic"))
            .and_then(|p| p.api_key.clone())
            .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok());

        Self {
            api_key,
            runtime_keys,
            client: Client::new(),
        }
    }

    fn effective_api_key(&self) -> Result<String> {
        // Runtime override takes precedence
        if let Some(key) = self.runtime_keys.get("anthropic") {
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
                    "Anthropic API key not set. Set ANTHROPIC_API_KEY environment variable."
                        .to_string(),
                )
            })
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn id(&self) -> &str {
        "anthropic"
    }

    fn name(&self) -> &str {
        "Anthropic"
    }

    fn is_authenticated(&self) -> bool {
        // Check runtime override first
        if let Some(key) = self.runtime_keys.get("anthropic") {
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
        let cached = crate::provider::models_cache::get_cached_models("anthropic").await;
        if !cached.is_empty() {
            return Ok(cached);
        }
        // Fall back to hardcoded list
        Ok(vec![
            ModelInfo {
                id: "claude-opus-4-6".to_string(),
                name: "Claude Opus 4.6".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(32_000),
                input_cost: Some(15.0),
                output_cost: Some(75.0),
                cache_read_cost: Some(1.5),
                cache_write_cost: Some(18.75),
                reasoning: None,
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "claude-sonnet-4-6".to_string(),
                name: "Claude Sonnet 4.6".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(16_000),
                input_cost: Some(3.0),
                output_cost: Some(15.0),
                cache_read_cost: Some(0.3),
                cache_write_cost: Some(3.75),
                reasoning: None,
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "claude-haiku-4-5-20251001".to_string(),
                name: "Claude Haiku 4.5".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(8_192),
                input_cost: Some(0.8),
                output_cost: Some(4.0),
                cache_read_cost: Some(0.08),
                cache_write_cost: Some(1.0),
                reasoning: None,
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "claude-3-5-sonnet-20241022".to_string(),
                name: "Claude 3.5 Sonnet".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(8_192),
                input_cost: Some(3.0),
                output_cost: Some(15.0),
                cache_read_cost: Some(0.3),
                cache_write_cost: Some(3.75),
                reasoning: None,
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "claude-3-5-haiku-20241022".to_string(),
                name: "Claude 3.5 Haiku".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(8_192),
                input_cost: Some(0.8),
                output_cost: Some(4.0),
                cache_read_cost: Some(0.08),
                cache_write_cost: Some(1.0),
                reasoning: None,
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

        // Build system array
        let system: Vec<Value> = input
            .system_prompts
            .iter()
            .map(|s| json!({ "type": "text", "text": s }))
            .collect();

        // Build messages array
        let messages: Vec<Value> = input
            .messages
            .iter()
            .map(|m| {
                let content: Vec<Value> = m
                    .content
                    .iter()
                    .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
                    .collect();
                json!({ "role": m.role, "content": content })
            })
            .collect();

        // Build tools array
        let tools: Vec<Value> = input
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();

        let max_tokens = input.max_tokens.unwrap_or(8192);

        let mut body = json!({
            "model": input.model_id,
            "max_tokens": max_tokens,
            "stream": true,
            "messages": messages,
        });

        if !system.is_empty() {
            body["system"] = Value::Array(system);
        }
        if let Some(schema) = &input.response_format {
            // Use tool_use to force structured output via Anthropic's tool API
            let structured_tool = json!({
                "name": "structured_output",
                "description": "Return structured data",
                "input_schema": schema
            });
            let mut tools_for_body = tools.clone();
            tools_for_body.push(structured_tool);
            body["tools"] = Value::Array(tools_for_body);
            body["tool_choice"] = json!({ "type": "tool", "name": "structured_output" });
        } else if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(temp) = input.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(top_p) = input.top_p {
            body["top_p"] = json!(top_p);
        }

        let response = self
            .client
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", &api_key)
            .header("anthropic-version", "2023-06-01")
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
                "Anthropic API error {status}: {text}"
            )));
        }

        // Read the body as bytes and parse SSE manually
        let bytes = response
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        let events = parse_anthropic_sse(&bytes);
        let stream = stream::iter(events);

        Ok(Box::new(stream))
    }
}

/// Parse raw SSE bytes from Anthropic into a list of `Result<StreamEvent>`.
fn parse_anthropic_sse(bytes: &[u8]) -> Vec<Result<StreamEvent>> {
    let text = String::from_utf8_lossy(bytes);
    let mut events: Vec<Result<StreamEvent>> = Vec::new();

    // State for accumulating tool input JSON
    let mut current_tool_id: Option<String> = None;
    let mut current_tool_name: Option<String> = None;
    let mut tool_input_buffer: String = String::new();

    // State for tracking block indices to content types
    let mut block_types: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
    let mut block_tool_ids: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
    let mut block_tool_names: std::collections::HashMap<u64, String> =
        std::collections::HashMap::new();

    let mut event_type = String::new();
    let mut data_line = String::new();

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("event: ") {
            event_type = rest.trim().to_string();
            data_line.clear();
        } else if let Some(rest) = line.strip_prefix("data: ") {
            data_line = rest.trim().to_string();
        } else if line.is_empty() && !data_line.is_empty() {
            // Process the accumulated event
            if let Ok(val) = serde_json::from_str::<Value>(&data_line) {
                let parsed = process_anthropic_event(
                    &event_type,
                    &val,
                    &mut current_tool_id,
                    &mut current_tool_name,
                    &mut tool_input_buffer,
                    &mut block_types,
                    &mut block_tool_ids,
                    &mut block_tool_names,
                );
                events.extend(parsed);
            }
            event_type.clear();
            data_line.clear();
        }
    }

    // Process any remaining data
    if !data_line.is_empty() {
        if let Ok(val) = serde_json::from_str::<Value>(&data_line) {
            let parsed = process_anthropic_event(
                &event_type,
                &val,
                &mut current_tool_id,
                &mut current_tool_name,
                &mut tool_input_buffer,
                &mut block_types,
                &mut block_tool_ids,
                &mut block_tool_names,
            );
            events.extend(parsed);
        }
    }

    events
}

#[allow(clippy::too_many_arguments)]
fn process_anthropic_event(
    event_type: &str,
    val: &Value,
    current_tool_id: &mut Option<String>,
    current_tool_name: &mut Option<String>,
    tool_input_buffer: &mut String,
    block_types: &mut std::collections::HashMap<u64, String>,
    block_tool_ids: &mut std::collections::HashMap<u64, String>,
    block_tool_names: &mut std::collections::HashMap<u64, String>,
) -> Vec<Result<StreamEvent>> {
    let mut out: Vec<Result<StreamEvent>> = Vec::new();

    match event_type {
        "message_start" => {
            out.push(Ok(StreamEvent::Start));
            out.push(Ok(StreamEvent::StartStep));
        }

        "content_block_start" => {
            let index = val["index"].as_u64().unwrap_or(0);
            let block = &val["content_block"];
            let block_type = block["type"].as_str().unwrap_or("").to_string();

            block_types.insert(index, block_type.clone());

            match block_type.as_str() {
                "text" => {
                    let id = index.to_string();
                    out.push(Ok(StreamEvent::TextStart { id }));
                }
                "thinking" => {
                    let id = index.to_string();
                    out.push(Ok(StreamEvent::ReasoningStart { id }));
                }
                "tool_use" => {
                    let tool_id = block["id"].as_str().unwrap_or("").to_string();
                    let tool_name = block["name"].as_str().unwrap_or("").to_string();
                    block_tool_ids.insert(index, tool_id.clone());
                    block_tool_names.insert(index, tool_name.clone());
                    *current_tool_id = Some(tool_id.clone());
                    *current_tool_name = Some(tool_name.clone());
                    tool_input_buffer.clear();
                    out.push(Ok(StreamEvent::ToolInputStart {
                        id: tool_id,
                        tool_name,
                    }));
                }
                _ => {}
            }
        }

        "content_block_delta" => {
            let index = val["index"].as_u64().unwrap_or(0);
            let delta = &val["delta"];
            let delta_type = delta["type"].as_str().unwrap_or("");

            match delta_type {
                "text_delta" => {
                    let id = index.to_string();
                    let text = delta["text"].as_str().unwrap_or("").to_string();
                    out.push(Ok(StreamEvent::TextDelta { id, text }));
                }
                "thinking_delta" => {
                    let id = index.to_string();
                    let text = delta["thinking"].as_str().unwrap_or("").to_string();
                    out.push(Ok(StreamEvent::ReasoningDelta { id, text }));
                }
                "input_json_delta" => {
                    let partial = delta["partial_json"].as_str().unwrap_or("");
                    tool_input_buffer.push_str(partial);
                    if let Some(ref tid) = current_tool_id {
                        out.push(Ok(StreamEvent::ToolInputDelta {
                            id: tid.clone(),
                            delta: partial.to_string(),
                        }));
                    }
                }
                _ => {}
            }
        }

        "content_block_stop" => {
            let index = val["index"].as_u64().unwrap_or(0);
            let block_type = block_types.get(&index).cloned().unwrap_or_default();

            match block_type.as_str() {
                "text" => {
                    out.push(Ok(StreamEvent::TextEnd {
                        id: index.to_string(),
                    }));
                }
                "thinking" => {
                    out.push(Ok(StreamEvent::ReasoningEnd {
                        id: index.to_string(),
                    }));
                }
                "tool_use" => {
                    let tool_id = block_tool_ids
                        .get(&index)
                        .cloned()
                        .unwrap_or_else(|| index.to_string());
                    let tool_name = block_tool_names
                        .get(&index)
                        .cloned()
                        .unwrap_or_default();

                    out.push(Ok(StreamEvent::ToolInputEnd { id: tool_id.clone() }));

                    // Parse accumulated JSON
                    let input_json: Value = if tool_input_buffer.is_empty() {
                        Value::Object(serde_json::Map::new())
                    } else {
                        serde_json::from_str(tool_input_buffer).unwrap_or(Value::Null)
                    };
                    tool_input_buffer.clear();
                    *current_tool_id = None;
                    *current_tool_name = None;

                    out.push(Ok(StreamEvent::ToolCall {
                        tool_call_id: tool_id,
                        tool_name,
                        input: input_json,
                    }));
                }
                _ => {}
            }
        }

        "message_delta" => {
            let usage = &val["usage"];
            let output_tokens = usage["output_tokens"].as_i64().unwrap_or(0);
            let stop_reason = val["delta"]["stop_reason"].as_str().unwrap_or("end_turn");
            let finish_reason = parse_anthropic_finish_reason(stop_reason);
            out.push(Ok(StreamEvent::FinishStep {
                finish_reason,
                usage: TokenUsage {
                    input: 0,
                    output: output_tokens,
                    cache_read: None,
                    cache_write: None,
                    reasoning: None,
                },
            }));
        }

        "message_stop" => {
            out.push(Ok(StreamEvent::Finish {
                finish_reason: FinishReason::EndTurn,
            }));
        }

        "error" => {
            let msg = val["error"]["message"]
                .as_str()
                .unwrap_or("unknown error")
                .to_string();
            out.push(Ok(StreamEvent::Error(msg)));
        }

        _ => {}
    }

    out
}

fn parse_anthropic_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" => FinishReason::EndTurn,
        "max_tokens" => FinishReason::MaxTokens,
        "stop_sequence" => FinishReason::StopSequence,
        "tool_use" => FinishReason::ToolUse,
        _ => FinishReason::EndTurn,
    }
}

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

pub struct OpenAiProvider {
    api_key: Option<String>,
    base_url: String,
    runtime_keys: Arc<DashMap<String, String>>,
    client: Client,
}

impl OpenAiProvider {
    pub fn new(config: &crate::config::Config, runtime_keys: Arc<DashMap<String, String>>) -> Self {
        let api_key = config
            .provider
            .as_ref()
            .and_then(|p| p.get("openai"))
            .and_then(|p| p.api_key.clone())
            .or_else(|| std::env::var("OPENAI_API_KEY").ok());

        let base_url = config
            .provider
            .as_ref()
            .and_then(|p| p.get("openai"))
            .and_then(|p| p.base_url.clone())
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());

        Self {
            api_key,
            base_url,
            runtime_keys,
            client: Client::new(),
        }
    }

    fn effective_api_key(&self) -> Result<String> {
        // Runtime override takes precedence
        if let Some(key) = self.runtime_keys.get("openai") {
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
                    "OpenAI API key not set. Set OPENAI_API_KEY environment variable.".to_string(),
                )
            })
    }
}

/// Returns true for model IDs that are known to require `/v1/responses`.
/// These get routed directly to `stream_responses_api()` without a round-trip
/// to chat/completions.  Unknown new models are caught by the automatic fallback
/// in `stream()`.
fn is_responses_only_model(id: &str) -> bool {
    // computer-use-preview is the only truly Responses-exclusive family
    // per the OpenAI API reference.  o1-pro and codex- are also responses-only.
    id.starts_with("computer-use-preview")
        || id.starts_with("codex-")
        || id.starts_with("o1-pro")
}

/// Parse raw SSE bytes from OpenAI into `StreamEvent` list (pub for reuse by openrouter).
pub fn parse_openai_sse(bytes: &[u8]) -> Vec<Result<StreamEvent>> {
    parse_openai_sse_internal(bytes)
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    fn id(&self) -> &str {
        "openai"
    }

    fn name(&self) -> &str {
        "OpenAI"
    }

    fn is_authenticated(&self) -> bool {
        // Check runtime override first
        if let Some(key) = self.runtime_keys.get("openai") {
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
        let cached = crate::provider::models_cache::get_cached_models("openai").await;
        if !cached.is_empty() {
            // Filter out models that require the Responses API AND don't support
            // tool use (so they can't be used as a coding agent).
            // Models that require /v1/responses but DO support tools (codex, o1-pro)
            // are kept — we route them to stream_responses_api() automatically.
            let compatible = cached
                .into_iter()
                .filter(|m| {
                    // Only exclude computer-use-preview; it requires a different
                    // input/output schema (screenshots) incompatible with our tool loop.
                    !m.id.starts_with("computer-use-preview")
                })
                .collect::<Vec<_>>();
            return Ok(compatible);
        }
        // Fall back to hardcoded list
        Ok(vec![
            ModelInfo {
                id: "gpt-4o".to_string(),
                name: "GPT-4o".to_string(),
                context_length: Some(128_000),
                max_tokens: Some(16_384),
                input_cost: Some(2.5),
                output_cost: Some(10.0),
                cache_read_cost: Some(1.25),
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "gpt-4o-mini".to_string(),
                name: "GPT-4o Mini".to_string(),
                context_length: Some(128_000),
                max_tokens: Some(16_384),
                input_cost: Some(0.15),
                output_cost: Some(0.6),
                cache_read_cost: Some(0.075),
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "o1".to_string(),
                name: "OpenAI o1".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(100_000),
                input_cost: Some(15.0),
                output_cost: Some(60.0),
                cache_read_cost: Some(7.5),
                cache_write_cost: None,
                reasoning: Some(true),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "o3-mini".to_string(),
                name: "OpenAI o3 Mini".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(100_000),
                input_cost: Some(1.1),
                output_cost: Some(4.4),
                cache_read_cost: Some(0.55),
                cache_write_cost: None,
                reasoning: Some(true),
                supports_images: Some(false),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "codex-mini-latest".to_string(),
                name: "Codex Mini (latest)".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(100_000),
                input_cost: Some(1.5),
                output_cost: Some(6.0),
                cache_read_cost: Some(0.375),
                cache_write_cost: None,
                reasoning: Some(true),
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
        // Known Responses-only families → skip chat/completions entirely.
        if is_responses_only_model(&input.model_id) {
            return self.stream_responses_api(input).await;
        }

        // For all other models try chat/completions first.  If OpenAI tells us
        // the model requires /v1/responses, transparently retry there.
        match self.stream_chat_completions(input.clone()).await {
            Err(QuickcodeError::Provider(ref msg)) if msg.contains("v1/responses") => {
                tracing::debug!(
                    model = %input.model_id,
                    "chat/completions rejected model — retrying with /v1/responses"
                );
                self.stream_responses_api(input).await
            }
            other => other,
        }
    }
}

// Private helpers that are not part of the trait.
impl OpenAiProvider {
    // -----------------------------------------------------------------------
    // /v1/chat/completions streaming (standard models)
    // -----------------------------------------------------------------------

    async fn stream_chat_completions(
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
            let content = build_openai_content(&m.content);
            messages.push(json!({ "role": m.role, "content": content }));
        }

        // LiteLLM requires at least one tool when tools are used.
        let is_litellm = input.provider_id.contains("litellm")
            || std::env::var("LITELLM_PROXY").is_ok();

        let effective_tools: Vec<crate::tools::ToolDefinition> =
            if is_litellm && input.tools.is_empty() {
                vec![crate::tools::ToolDefinition {
                    name: "_noop".to_string(),
                    description: "No-op placeholder. Do not call this.".to_string(),
                    parameters: serde_json::json!({
                        "type": "object", "properties": {}, "required": []
                    }),
                }]
            } else {
                input.tools.clone()
            };

        let tools: Vec<Value> = effective_tools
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
        if let Some(schema) = &input.response_format {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": { "name": "output", "schema": schema, "strict": true }
            });
        }
        if let Some(temp) = input.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(top_p) = input.top_p {
            body["top_p"] = json!(top_p);
        }

        let url = format!("{}/chat/completions", self.base_url);
        let response = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {api_key}"))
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
                "OpenAI API error {status}: {text}"
            )));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        let events = parse_openai_sse_internal(&bytes);
        Ok(Box::new(stream::iter(events)))
    }

    // -----------------------------------------------------------------------
    // /v1/responses streaming (codex / o1-pro / computer-use-preview)
    // -----------------------------------------------------------------------

    async fn stream_responses_api(
        &self,
        input: StreamInput,
    ) -> Result<Box<dyn Stream<Item = Result<StreamEvent>> + Send + Unpin>> {
        let api_key = self.effective_api_key()?;

        // Build `input` array for the Responses API.
        // System prompts go into the top-level `instructions` field.
        let responses_input = build_responses_input(&input.messages);

        let tools: Vec<Value> = input
            .tools
            .iter()
            .map(|t| {
                // Responses API uses a flat tool object (no nested "function" key).
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();

        let mut body = json!({
            "model": input.model_id,
            "stream": true,
            "input": responses_input,
        });

        if !input.system_prompts.is_empty() {
            body["instructions"] = json!(input.system_prompts.join("\n\n"));
        }
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(max_tokens) = input.max_tokens {
            body["max_output_tokens"] = json!(max_tokens);
        }
        if let Some(temp) = input.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(top_p) = input.top_p {
            body["top_p"] = json!(top_p);
        }

        let url = format!("{}/responses", self.base_url);
        let response = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {api_key}"))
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
                "OpenAI Responses API error {status}: {text}"
            )));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        let events = parse_responses_sse(&bytes);
        Ok(Box::new(stream::iter(events)))
    }
}

// ---------------------------------------------------------------------------
// Responses API helpers
// ---------------------------------------------------------------------------

/// Convert `LlmMessage` slice to the Responses API `input` array format.
///
/// Per the OpenAI Responses API spec:
/// - Plain text messages: `{"role": "user"|"assistant", "content": "text"}`
/// - Past tool calls (assistant): top-level `{"type":"function_call","call_id":"...","name":"...","arguments":"<json string>"}`
/// - Tool results (user): top-level `{"type":"function_call_output","call_id":"...","output":"<string>"}`
///
/// Function call and function_call_output items are emitted as bare top-level
/// objects (no wrapping `role`/`content` envelope) — they carry implicit roles.
fn build_responses_input(messages: &[super::LlmMessage]) -> Value {
    let mut out: Vec<Value> = Vec::new();

    for msg in messages {
        let mut text_parts: Vec<&str> = Vec::new();

        for c in &msg.content {
            match c {
                super::LlmContent::Text { text } => {
                    text_parts.push(text);
                }
                super::LlmContent::ToolUse { id, name, input } => {
                    // Flush any accumulated text first so ordering is preserved.
                    let combined = text_parts.join("\n");
                    if !combined.is_empty() {
                        out.push(json!({ "role": msg.role, "content": combined }));
                        text_parts.clear();
                    }
                    let args = serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string());
                    out.push(json!({
                        "type": "function_call",
                        "call_id": id,
                        "name": name,
                        "arguments": args,
                    }));
                }
                super::LlmContent::ToolResult { tool_use_id, content, .. } => {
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
                    out.push(json!({
                        "type": "function_call_output",
                        "call_id": tool_use_id,
                        "output": result_text,
                    }));
                }
                super::LlmContent::Image { .. } => {} // not supported by codex/responses models
            }
        }

        // Flush remaining text.
        let combined = text_parts.join("\n");
        if !combined.is_empty() {
            out.push(json!({ "role": msg.role, "content": combined }));
        }
    }

    Value::Array(out)
}

/// Parse SSE bytes from the OpenAI Responses API into `StreamEvent`s.
///
/// The Responses API uses named events (`event: response.output_text.delta` etc.)
/// rather than unnamed `data:` chunks, and has a different payload structure.
fn parse_responses_sse(bytes: &[u8]) -> Vec<Result<StreamEvent>> {
    let text = String::from_utf8_lossy(bytes);
    let mut events: Vec<Result<StreamEvent>> = Vec::new();
    let mut started = false;

    // Track per-output-index tool call state
    let mut tool_calls: std::collections::HashMap<u64, ToolCallState> =
        std::collections::HashMap::new();

    let mut current_event_type = String::new();

    for line in text.lines() {
        if let Some(ev) = line.strip_prefix("event: ") {
            current_event_type = ev.trim().to_string();
            continue;
        }

        if let Some(data) = line.strip_prefix("data: ") {
            let data = data.trim();
            if data == "[DONE]" {
                break;
            }
            let Ok(val) = serde_json::from_str::<Value>(data) else {
                continue;
            };

            if !started {
                events.push(Ok(StreamEvent::Start));
                events.push(Ok(StreamEvent::StartStep));
                started = true;
            }

            // The `type` field inside the payload is the canonical event name;
            // the SSE `event:` header is the same value but we match on `type`
            // so we work even if the `event:` header is absent.
            let event_type = val["type"].as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| current_event_type.clone());

            match event_type.as_str() {
                // ── Text streaming ─────────────────────────────────────────
                "response.output_text.delta" => {
                    if let Some(delta) = val["delta"].as_str() {
                        if !delta.is_empty() {
                            events.push(Ok(StreamEvent::TextDelta {
                                id: "text_0".to_string(),
                                text: delta.to_string(),
                            }));
                        }
                    }
                }

                // ── Reasoning streaming (o-series) ─────────────────────────
                "response.reasoning_text.delta"
                | "response.reasoning_summary_text.delta" => {
                    if let Some(delta) = val["delta"].as_str() {
                        if !delta.is_empty() {
                            events.push(Ok(StreamEvent::ReasoningDelta {
                                id: "reasoning_0".to_string(),
                                text: delta.to_string(),
                            }));
                        }
                    }
                }

                // ── Function call item added → ToolInputStart ──────────────
                // Per spec: response.output_item.added carries item.type,
                // item.call_id, and item.name for function_call items.
                "response.output_item.added" => {
                    let item = &val["item"];
                    if item["type"].as_str() == Some("function_call") {
                        let idx = val["output_index"].as_u64().unwrap_or(0);
                        let call_id = item["call_id"].as_str().unwrap_or("").to_string();
                        let name = item["name"].as_str().unwrap_or("").to_string();
                        let entry = tool_calls.entry(idx).or_insert_with(|| ToolCallState {
                            id: call_id.clone(),
                            name: name.clone(),
                            arguments: String::new(),
                        });
                        if entry.id.is_empty() { entry.id = call_id.clone(); }
                        if entry.name.is_empty() { entry.name = name.clone(); }
                        if !name.is_empty() {
                            events.push(Ok(StreamEvent::ToolInputStart {
                                id: call_id,
                                tool_name: name,
                            }));
                        }
                    }
                }

                // ── Tool call argument delta ────────────────────────────────
                "response.function_call_arguments.delta" => {
                    let idx = val["output_index"].as_u64().unwrap_or(0);
                    if let Some(delta) = val["delta"].as_str() {
                        let entry = tool_calls.entry(idx).or_insert_with(|| ToolCallState {
                            id: String::new(),
                            name: String::new(),
                            arguments: String::new(),
                        });
                        entry.arguments.push_str(delta);
                        if !entry.id.is_empty() {
                            events.push(Ok(StreamEvent::ToolInputDelta {
                                id: entry.id.clone(),
                                delta: delta.to_string(),
                            }));
                        }
                    }
                }

                // ── Function call argument streaming done ───────────────────
                "response.function_call_arguments.done" => {
                    let idx = val["output_index"].as_u64().unwrap_or(0);
                    if let Some(entry) = tool_calls.get_mut(&idx) {
                        // Override with the authoritative final value from the spec.
                        if let Some(args) = val["arguments"].as_str() {
                            entry.arguments = args.to_string();
                        }
                    }
                }

                // ── Output item done → ToolCall ────────────────────────────
                "response.output_item.done" => {
                    let item = &val["item"];
                    if item["type"].as_str() == Some("function_call") {
                        let idx = val["output_index"].as_u64().unwrap_or(0);
                        let call_id = item["call_id"].as_str().unwrap_or("").to_string();
                        let name = item["name"].as_str().unwrap_or("").to_string();
                        // Use the final arguments from the item (authoritative per spec).
                        let args_str = item["arguments"].as_str().unwrap_or("{}");
                        let parsed_input: Value = serde_json::from_str(args_str)
                            .unwrap_or(Value::Object(serde_json::Map::new()));
                        tool_calls.remove(&idx);
                        events.push(Ok(StreamEvent::ToolCall {
                            tool_call_id: call_id,
                            tool_name: name,
                            input: parsed_input,
                        }));
                    }
                }

                // ── Response failed ────────────────────────────────────────
                "response.failed" => {
                    let msg = val["response"]["error"]["message"]
                        .as_str()
                        .unwrap_or("unknown error")
                        .to_string();
                    events.push(Err(QuickcodeError::Provider(msg)));
                }

                // ── Response completed (usage) ─────────────────────────────
                "response.completed" => {
                    let usage = &val["response"]["usage"];
                    let input_tokens = usage["input_tokens"].as_i64().unwrap_or(0);
                    let output_tokens = usage["output_tokens"].as_i64().unwrap_or(0);
                    let reasoning_tokens = usage["output_tokens_details"]["reasoning_tokens"]
                        .as_i64();
                    events.push(Ok(StreamEvent::FinishStep {
                        finish_reason: FinishReason::EndTurn,
                        usage: TokenUsage {
                            input: input_tokens,
                            output: output_tokens,
                            cache_read: None,
                            cache_write: None,
                            reasoning: reasoning_tokens,
                        },
                    }));
                    events.push(Ok(StreamEvent::Finish {
                        finish_reason: FinishReason::EndTurn,
                    }));
                }

                // ── Incomplete (e.g. max_output_tokens hit) ────────────────
                "response.incomplete" => {
                    let reason = val["response"]["incomplete_details"]["reason"]
                        .as_str()
                        .unwrap_or("max_tokens");
                    let finish = if reason.contains("max") {
                        FinishReason::MaxTokens
                    } else {
                        FinishReason::EndTurn
                    };
                    events.push(Ok(StreamEvent::Finish { finish_reason: finish }));
                }

                _ => {}
            }
        }
    }

    events
}

// ---------------------------------------------------------------------------
// Chat completions helpers
// ---------------------------------------------------------------------------

/// Convert `LlmContent` slice to OpenAI-compatible content (string or array).
pub fn build_openai_content(content: &[super::LlmContent]) -> Value {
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

/// Parse raw SSE bytes from OpenAI into `StreamEvent` list (internal).
fn parse_openai_sse_internal(bytes: &[u8]) -> Vec<Result<StreamEvent>> {
    let text = String::from_utf8_lossy(bytes);
    let mut events: Vec<Result<StreamEvent>> = Vec::new();

    // Tool call accumulation state
    let mut tool_calls: std::collections::HashMap<u64, ToolCallState> =
        std::collections::HashMap::new();

    let mut started = false;
    let mut finish_reason_str: Option<String> = None;

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("data: ") {
            let rest = rest.trim();
            if rest == "[DONE]" {
                // Emit any accumulated tool calls
                for (_, tc) in &tool_calls {
                    let input: Value = serde_json::from_str(&tc.arguments)
                        .unwrap_or(Value::Object(serde_json::Map::new()));
                    events.push(Ok(StreamEvent::ToolCall {
                        tool_call_id: tc.id.clone(),
                        tool_name: tc.name.clone(),
                        input,
                    }));
                }
                tool_calls.clear();

                let finish_reason = finish_reason_str
                    .as_deref()
                    .map(parse_openai_finish_reason)
                    .unwrap_or(FinishReason::EndTurn);
                events.push(Ok(StreamEvent::Finish { finish_reason }));
                break;
            }

            if let Ok(val) = serde_json::from_str::<Value>(rest) {
                // Emit start on first chunk
                if !started {
                    events.push(Ok(StreamEvent::Start));
                    events.push(Ok(StreamEvent::StartStep));
                    started = true;
                }

                let choices = val["choices"].as_array();
                if let Some(choices) = choices {
                    for choice in choices {
                        let delta = &choice["delta"];

                        // Capture finish_reason
                        if let Some(fr) = choice["finish_reason"].as_str() {
                            if fr != "null" {
                                finish_reason_str = Some(fr.to_string());
                            }
                        }

                        // Text content
                        if let Some(text) = delta["content"].as_str() {
                            if !text.is_empty() {
                                // Use a fixed id for OpenAI text blocks
                                events.push(Ok(StreamEvent::TextDelta {
                                    id: "text_0".to_string(),
                                    text: text.to_string(),
                                }));
                            }
                        }

                        // Reasoning content (o1 models)
                        if let Some(reasoning) = delta["reasoning_content"].as_str() {
                            if !reasoning.is_empty() {
                                events.push(Ok(StreamEvent::ReasoningDelta {
                                    id: "reasoning_0".to_string(),
                                    text: reasoning.to_string(),
                                }));
                            }
                        }

                        // Tool calls
                        if let Some(tc_array) = delta["tool_calls"].as_array() {
                            for tc in tc_array {
                                let index = tc["index"].as_u64().unwrap_or(0);
                                let entry = tool_calls.entry(index).or_insert_with(|| ToolCallState {
                                    id: String::new(),
                                    name: String::new(),
                                    arguments: String::new(),
                                });

                                if let Some(id) = tc["id"].as_str() {
                                    if !id.is_empty() {
                                        entry.id = id.to_string();
                                    }
                                }
                                if let Some(name) = tc["function"]["name"].as_str() {
                                    if !name.is_empty() {
                                        entry.name = name.to_string();
                                        events.push(Ok(StreamEvent::ToolInputStart {
                                            id: entry.id.clone(),
                                            tool_name: name.to_string(),
                                        }));
                                    }
                                }
                                if let Some(args_delta) = tc["function"]["arguments"].as_str() {
                                    entry.arguments.push_str(args_delta);
                                    events.push(Ok(StreamEvent::ToolInputDelta {
                                        id: entry.id.clone(),
                                        delta: args_delta.to_string(),
                                    }));
                                }
                            }
                        }

                        // Usage information (present on last chunk with stream_options)
                        let usage = &val["usage"];
                        if !usage.is_null() {
                            let input_tokens = usage["prompt_tokens"].as_i64().unwrap_or(0);
                            let output_tokens = usage["completion_tokens"].as_i64().unwrap_or(0);
                            let finish = finish_reason_str
                                .as_deref()
                                .map(parse_openai_finish_reason)
                                .unwrap_or(FinishReason::EndTurn);
                            events.push(Ok(StreamEvent::FinishStep {
                                finish_reason: finish,
                                usage: TokenUsage {
                                    input: input_tokens,
                                    output: output_tokens,
                                    cache_read: None,
                                    cache_write: None,
                                    reasoning: None,
                                },
                            }));
                        }
                    }
                }
            }
        }
    }

    events
}

struct ToolCallState {
    id: String,
    name: String,
    arguments: String,
}

fn parse_openai_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "stop" => FinishReason::EndTurn,
        "length" => FinishReason::MaxTokens,
        "tool_calls" => FinishReason::ToolUse,
        "content_filter" => FinishReason::StopSequence,
        _ => FinishReason::EndTurn,
    }
}

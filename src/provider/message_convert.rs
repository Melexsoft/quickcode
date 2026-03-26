use serde_json::Value;
use crate::models::{Message, Part, ToolState};
use super::{LlmContent, LlmMessage};

/// Convert a list of storage Messages to LLM messages format.
///
/// For `UserMessage`: role "user" with text parts as `LlmContent::Text` and
/// file parts as `LlmContent::Image`.
///
/// For `AssistantMessage`: emit a single assistant message containing all text
/// and tool-use blocks, followed by a user message containing all tool results.
pub fn messages_to_llm(messages: &[Message]) -> Vec<LlmMessage> {
    let mut result: Vec<LlmMessage> = Vec::new();

    for message in messages {
        match message {
            Message::User(user_msg) => {
                let mut content: Vec<LlmContent> = Vec::new();
                for part in &user_msg.parts {
                    match part {
                        Part::Text(t) => {
                            if !t.text.is_empty() {
                                content.push(LlmContent::Text { text: t.text.clone() });
                            }
                        }
                        Part::File(f) => {
                            // Attempt to extract base64 data from a data URI or use the url as-is.
                            let data = extract_base64_from_url(&f.url);
                            content.push(LlmContent::Image {
                                media_type: f.media_type.clone(),
                                data,
                            });
                        }
                        // Skip all other part types in user messages
                        _ => {}
                    }
                }
                if !content.is_empty() {
                    result.push(LlmMessage { role: "user".to_string(), content });
                }
            }

            Message::Assistant(asst_msg) => {
                let mut assistant_content: Vec<LlmContent> = Vec::new();
                let mut tool_results: Vec<LlmContent> = Vec::new();

                for part in &asst_msg.parts {
                    match part {
                        Part::Text(t) => {
                            if !t.text.is_empty() {
                                assistant_content.push(LlmContent::Text { text: t.text.clone() });
                            }
                        }
                        Part::Tool(tool_part) => {
                            match &tool_part.state {
                                ToolState::Completed { input, output, .. } => {
                                    let call_id = tool_part.call_id.clone();
                                    assistant_content.push(LlmContent::ToolUse {
                                        id: call_id.clone(),
                                        name: tool_part.tool.clone(),
                                        input: input.clone(),
                                    });
                                    tool_results.push(LlmContent::ToolResult {
                                        tool_use_id: call_id,
                                        content: vec![LlmContent::Text { text: output.clone() }],
                                        is_error: None,
                                    });
                                }
                                ToolState::Error { input, error, .. } => {
                                    let call_id = tool_part.call_id.clone();
                                    assistant_content.push(LlmContent::ToolUse {
                                        id: call_id.clone(),
                                        name: tool_part.tool.clone(),
                                        input: input.clone(),
                                    });
                                    tool_results.push(LlmContent::ToolResult {
                                        tool_use_id: call_id,
                                        content: vec![LlmContent::Text { text: error.clone() }],
                                        is_error: Some(true),
                                    });
                                }
                                // Pending / Running states: tool hasn't completed, skip
                                ToolState::Pending { .. } | ToolState::Running { .. } => {}
                            }
                        }
                        // Skip metadata/control parts
                        Part::Snapshot(_)
                        | Part::Patch(_)
                        | Part::StepStart(_)
                        | Part::StepFinish(_)
                        | Part::Compaction(_)
                        | Part::Subtask(_)
                        | Part::Agent(_)
                        | Part::Retry(_)
                        | Part::Reasoning(_) => {}
                        // File parts in assistant messages are uncommon; skip
                        Part::File(_) => {}
                    }
                }

                if !assistant_content.is_empty() {
                    result.push(LlmMessage {
                        role: "assistant".to_string(),
                        content: assistant_content,
                    });
                }

                // Tool results go in a subsequent user message (Anthropic-style interleaving)
                if !tool_results.is_empty() {
                    result.push(LlmMessage {
                        role: "user".to_string(),
                        content: tool_results,
                    });
                }
            }
        }
    }

    result
}

/// Extract base64 payload from a `data:<mime>;base64,<data>` URI.
/// If not a data URI, returns the raw string unchanged.
fn extract_base64_from_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("data:") {
        // rest = "<mime>;base64,<data>"
        if let Some(comma_pos) = rest.find(',') {
            return rest[comma_pos + 1..].to_string();
        }
    }
    url.to_string()
}

/// Build a JSON `Value` representation of an `LlmContent` slice suitable for
/// embedding inside a provider request body. This is a convenience used by the
/// Anthropic and OpenAI provider implementations.
pub fn llm_content_to_value(content: &[LlmContent]) -> Vec<Value> {
    content
        .iter()
        .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
        .collect()
}

//! GitLab AI gateway provider.
//!
//! Uses GITLAB_TOKEN or CI_JOB_TOKEN to authenticate against the
//! GitLab AI gateway (OpenAI-compatible API).

use async_trait::async_trait;
use futures::stream;
use serde_json::json;
use tokio_stream::Stream;

use crate::errors::{QuickcodeError, Result};
use crate::provider::{LlmProvider, ModelInfo, StreamEvent, StreamInput};

pub struct GitLabProvider {
    client: reqwest::Client,
    token: String,
    base_url: String,
}

impl GitLabProvider {
    pub fn new(token: String) -> Self {
        let base_url = std::env::var("GITLAB_AI_BASE_URL")
            .unwrap_or_else(|_| "https://cloud.gitlab.com/llm/v1".to_string());
        Self {
            client: reqwest::Client::new(),
            token,
            base_url,
        }
    }

    pub fn detect() -> Option<Self> {
        std::env::var("GITLAB_TOKEN")
            .ok()
            .or_else(|| std::env::var("CI_JOB_TOKEN").ok())
            .filter(|t| !t.is_empty())
            .map(Self::new)
    }
}

#[async_trait]
impl LlmProvider for GitLabProvider {
    fn id(&self) -> &str {
        "gitlab"
    }

    fn name(&self) -> &str {
        "GitLab AI"
    }

    fn is_authenticated(&self) -> bool {
        !self.token.is_empty()
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        Ok(vec![
            ModelInfo {
                id: "claude-3-5-sonnet-20241022".to_string(),
                name: "Claude 3.5 Sonnet (GitLab)".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(8192),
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
                id: "claude-3-haiku-20240307".to_string(),
                name: "Claude 3 Haiku (GitLab)".to_string(),
                context_length: Some(200_000),
                max_tokens: Some(4096),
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
                id: "mistral-7b-instruct".to_string(),
                name: "Mistral 7B Instruct (GitLab)".to_string(),
                context_length: Some(32_000),
                max_tokens: Some(4096),
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: None,
                supports_images: Some(false),
                supports_tools: Some(false),
                variants: None,
            },
        ])
    }

    async fn stream(
        &self,
        input: StreamInput,
    ) -> Result<Box<dyn Stream<Item = Result<StreamEvent>> + Send + Unpin>> {
        // GitLab AI gateway is OpenAI-compatible; build messages the same way.
        let mut messages: Vec<serde_json::Value> = Vec::new();

        if !input.system_prompts.is_empty() {
            let system_text = input.system_prompts.join("\n\n");
            messages.push(json!({ "role": "system", "content": system_text }));
        }

        for m in &input.messages {
            let content = crate::provider::openai::build_openai_content(&m.content);
            messages.push(json!({ "role": m.role, "content": content }));
        }

        let tools_json: Option<Vec<serde_json::Value>> = if input.tools.is_empty() {
            None
        } else {
            Some(
                input
                    .tools
                    .iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": t.name,
                                "description": t.description,
                                "parameters": t.parameters
                            }
                        })
                    })
                    .collect(),
            )
        };

        let mut body = json!({
            "model": input.model_id,
            "messages": messages,
            "stream": true,
            "max_tokens": input.max_tokens.unwrap_or(4096),
        });

        if let Some(temp) = input.temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(tools) = tools_json {
            body["tools"] = json!(tools);
        }

        let resp = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| QuickcodeError::Http(format!("GitLab AI request failed: {}", e)))?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body_text = resp.text().await.unwrap_or_default();
            return Err(QuickcodeError::Provider(format!(
                "GitLab AI error {}: {}",
                status, body_text
            )));
        }

        let bytes = resp
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        let events = crate::provider::openai::parse_openai_sse(&bytes);
        Ok(Box::new(stream::iter(events)))
    }
}

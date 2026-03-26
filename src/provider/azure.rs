use std::sync::Arc;

use async_trait::async_trait;
use dashmap::DashMap;
use futures::stream;
use reqwest::Client;
use serde_json::{json, Value};
use tokio_stream::Stream;

use crate::errors::{QuickcodeError, Result};

use super::{LlmProvider, ModelInfo, StreamEvent, StreamInput};
use super::openai::{build_openai_content, parse_openai_sse};

const AZURE_API_VERSION: &str = "2024-02-01";

pub struct AzureProvider {
    api_key: Option<String>,
    resource_name: Option<String>,
    deployment_id: Option<String>,
    runtime_keys: Arc<DashMap<String, String>>,
    client: Client,
}

impl AzureProvider {
    pub fn new(config: &crate::config::Config, runtime_keys: Arc<DashMap<String, String>>) -> Self {
        let azure_cfg = config
            .provider
            .as_ref()
            .and_then(|p| p.get("azure"));

        let api_key = azure_cfg
            .and_then(|p| p.api_key.clone())
            .or_else(|| std::env::var("AZURE_OPENAI_API_KEY").ok());

        let resource_name = azure_cfg
            .and_then(|p| p.resource_name.clone())
            .or_else(|| std::env::var("AZURE_OPENAI_RESOURCE_NAME").ok());

        let deployment_id = azure_cfg
            .and_then(|p| p.deployment_id.clone())
            .or_else(|| std::env::var("AZURE_OPENAI_DEPLOYMENT_ID").ok());

        Self {
            api_key,
            resource_name,
            deployment_id,
            runtime_keys,
            client: Client::new(),
        }
    }

    fn effective_api_key(&self) -> Result<String> {
        if let Some(key) = self.runtime_keys.get("azure") {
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
                    "Azure OpenAI API key not set. Set AZURE_OPENAI_API_KEY environment variable.".to_string(),
                )
            })
    }

    fn effective_resource_name(&self) -> Result<String> {
        self.resource_name
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(|r| r.to_string())
            .ok_or_else(|| {
                QuickcodeError::Provider(
                    "Azure OpenAI resource name not set. Set AZURE_OPENAI_RESOURCE_NAME environment variable.".to_string(),
                )
            })
    }

    fn effective_deployment_id(&self) -> Result<String> {
        self.deployment_id
            .as_deref()
            .filter(|d| !d.is_empty())
            .map(|d| d.to_string())
            .ok_or_else(|| {
                QuickcodeError::Provider(
                    "Azure OpenAI deployment ID not set. Set AZURE_OPENAI_DEPLOYMENT_ID environment variable.".to_string(),
                )
            })
    }
}

#[async_trait]
impl LlmProvider for AzureProvider {
    fn id(&self) -> &str {
        "azure"
    }

    fn name(&self) -> &str {
        "Azure OpenAI"
    }

    fn is_authenticated(&self) -> bool {
        // Check runtime override first
        let has_key = if let Some(key) = self.runtime_keys.get("azure") {
            !key.is_empty()
        } else {
            self.api_key.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
        };
        let has_resource = self.resource_name.as_deref().map(|r| !r.is_empty()).unwrap_or(false);
        let has_deployment = self.deployment_id.as_deref().map(|d| !d.is_empty()).unwrap_or(false);
        has_key && has_resource && has_deployment
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        let cached = crate::provider::models_cache::get_cached_models("azure").await;
        if !cached.is_empty() {
            return Ok(cached);
        }
        Ok(vec![
            ModelInfo {
                id: "gpt-4o".to_string(),
                name: "GPT-4o".to_string(),
                context_length: Some(128_000),
                max_tokens: Some(16_384),
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "gpt-4-turbo".to_string(),
                name: "GPT-4 Turbo".to_string(),
                context_length: Some(128_000),
                max_tokens: Some(4_096),
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
                supports_images: Some(true),
                supports_tools: Some(true),
                variants: None,
            },
            ModelInfo {
                id: "gpt-35-turbo".to_string(),
                name: "GPT-3.5 Turbo".to_string(),
                context_length: Some(16_385),
                max_tokens: Some(4_096),
                input_cost: None,
                output_cost: None,
                cache_read_cost: None,
                cache_write_cost: None,
                reasoning: Some(false),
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
        let resource_name = self.effective_resource_name()?;
        let deployment_id = self.effective_deployment_id()?;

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

        // Build tools array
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

        // Azure doesn't need the model field — the deployment IS the model
        let mut body = json!({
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

        let url = format!(
            "https://{}.openai.azure.com/openai/deployments/{}/chat/completions?api-version={}",
            resource_name, deployment_id, AZURE_API_VERSION
        );

        let response = self
            .client
            .post(&url)
            .header("api-key", &api_key)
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
                "Azure OpenAI API error {status}: {text}"
            )));
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Http(e.to_string()))?;

        let events = parse_openai_sse(&bytes);
        Ok(Box::new(stream::iter(events)))
    }
}

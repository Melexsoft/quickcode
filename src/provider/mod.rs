use async_trait::async_trait;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use crate::models::*;
use crate::errors::*;
use tokio_stream::Stream;

/// Named variant of a model (e.g. different context window sizes)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModelVariant {
    /// Context window size for this variant
    pub context_window: Option<i64>,
    /// If set, use this model ID instead of the parent model ID
    pub model_id_override: Option<String>,
}

/// A model from the models.dev catalog
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub context_length: Option<i64>,
    pub max_tokens: Option<i64>,
    pub input_cost: Option<f64>,
    pub output_cost: Option<f64>,
    pub cache_read_cost: Option<f64>,
    pub cache_write_cost: Option<f64>,
    pub reasoning: Option<bool>,
    pub supports_images: Option<bool>,
    pub supports_tools: Option<bool>,
    /// Named variants of this model (e.g. different context windows)
    #[serde(default)]
    pub variants: Option<HashMap<String, ModelVariant>>,
}

/// A provider definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub env_keys: Vec<String>,
    pub models: Vec<ModelInfo>,
    pub auth_type: AuthType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AuthType {
    ApiKey,
    OAuth,
    AwsCredentials,
    None,
}

/// Input for LLM streaming
#[derive(Debug, Clone)]
pub struct StreamInput {
    pub session_id: SessionId,
    pub model_id: String,
    pub provider_id: String,
    pub system_prompts: Vec<String>,
    pub messages: Vec<LlmMessage>,
    pub tools: Vec<crate::tools::ToolDefinition>,
    pub cancel: tokio_util::sync::CancellationToken,
    pub max_tokens: Option<i32>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    /// If Some, request structured JSON output matching this schema
    pub response_format: Option<serde_json::Value>,
}

/// LLM message format (different from storage Message)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmMessage {
    pub role: String,
    pub content: Vec<LlmContent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LlmContent {
    Text { text: String },
    Image { media_type: String, data: String },
    ToolUse { id: String, name: String, input: Value },
    ToolResult { tool_use_id: String, content: Vec<LlmContent>, is_error: Option<bool> },
}

/// Events emitted during LLM streaming
#[derive(Debug, Clone)]
pub enum StreamEvent {
    Start,
    TextStart { id: String },
    TextDelta { id: String, text: String },
    TextEnd { id: String },
    ReasoningStart { id: String },
    ReasoningDelta { id: String, text: String },
    ReasoningEnd { id: String },
    ToolInputStart { id: String, tool_name: String },
    ToolInputDelta { id: String, delta: String },
    ToolInputEnd { id: String },
    ToolCall { tool_call_id: String, tool_name: String, input: Value },
    StartStep,
    FinishStep { finish_reason: FinishReason, usage: TokenUsage },
    Finish { finish_reason: FinishReason },
    Error(String),
}

/// Trait for LLM providers
#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn is_authenticated(&self) -> bool;
    async fn models(&self) -> Result<Vec<ModelInfo>>;
    async fn stream(&self, input: StreamInput) -> Result<Box<dyn Stream<Item = Result<StreamEvent>> + Send + Unpin>>;
}

/// Provider registry — holds all configured providers
pub struct ProviderRegistry {
    providers: HashMap<String, Box<dyn LlmProvider>>,
    /// Runtime key overrides: provider_id -> api_key (None means key removed)
    runtime_keys: Arc<DashMap<String, String>>,
}

impl ProviderRegistry {
    pub fn new(config: &crate::config::Config) -> Self {
        let runtime_keys: Arc<DashMap<String, String>> = Arc::new(DashMap::new());
        let mut registry = Self {
            providers: HashMap::new(),
            runtime_keys: Arc::clone(&runtime_keys),
        };
        registry.register(Box::new(anthropic::AnthropicProvider::new(config, Arc::clone(&runtime_keys))));
        registry.register(Box::new(openai::OpenAiProvider::new(config, Arc::clone(&runtime_keys))));
        registry.register(Box::new(google::GoogleProvider::new(config, Arc::clone(&runtime_keys))));
        registry.register(Box::new(openrouter::OpenRouterProvider::new(config, Arc::clone(&runtime_keys))));
        registry.register(Box::new(azure::AzureProvider::new(config, Arc::clone(&runtime_keys))));
        registry.register(Box::new(bedrock::BedrockProvider::new(config)));
        // GitHub Copilot — auto-detect from gh CLI / GITHUB_TOKEN
        if let Some(copilot) = crate::provider::copilot::CopilotProvider::detect() {
            registry.register(Box::new(copilot));
        }
        // GitLab AI gateway
        if let Some(gitlab) = crate::provider::gitlab::GitLabProvider::detect() {
            registry.register(Box::new(gitlab));
        }
        registry
    }

    /// Create a registry with no providers (for testing).
    pub fn new_empty() -> Self {
        Self {
            providers: HashMap::new(),
            runtime_keys: Arc::new(DashMap::new()),
        }
    }

    /// Create a registry pre-loaded with the given providers (for testing).
    pub fn new_with_providers(providers: Vec<Box<dyn LlmProvider>>) -> Self {
        let mut registry = Self::new_empty();
        for p in providers {
            registry.providers.insert(p.id().to_string(), p);
        }
        registry
    }

    /// Get ModelInfo for a specific provider+model combination.
    /// Uses the models_cache when available, falls back to the provider's own list.
    pub fn get_model_info(&self, provider_id: &str, model_id: &str) -> Option<ModelInfo> {
        // Try the cache first (sync, fast path)
        let cached = futures::executor::block_on(
            crate::provider::models_cache::get_cached_models(provider_id)
        );
        let models = if !cached.is_empty() {
            cached
        } else {
            let provider = self.providers.get(provider_id)?;
            futures::executor::block_on(provider.models()).ok()?
        };
        models.into_iter().find(|m| m.id == model_id)
    }

    fn register(&mut self, provider: Box<dyn LlmProvider>) {
        self.providers.insert(provider.id().to_string(), provider);
    }

    pub fn get(&self, id: &str) -> Option<&Box<dyn LlmProvider>> {
        self.providers.get(id)
    }

    pub fn list(&self) -> Vec<&Box<dyn LlmProvider>> {
        self.providers.values().collect()
    }

    /// Set (or remove) a runtime API key override for a provider.
    /// Passing `None` removes the override.
    pub fn set_key(&self, provider_id: &str, key: Option<String>) {
        match key {
            Some(k) => { self.runtime_keys.insert(provider_id.to_string(), k); }
            None => { self.runtime_keys.remove(provider_id); }
        }
    }

    /// Get the runtime key override for a provider, if one exists.
    pub fn get_runtime_key(&self, provider_id: &str) -> Option<String> {
        self.runtime_keys.get(provider_id).map(|v| v.clone())
    }
}

pub mod anthropic;
pub mod azure;
pub mod bedrock;
pub mod copilot;
pub mod gitlab;
pub mod google;
pub mod message_convert;
pub mod mock;
pub mod models_cache;
pub mod openai;
pub mod openrouter;

//! GitHub Copilot LLM provider.
//!
//! Uses the GitHub OAuth token from the GitHub CLI to obtain a short-lived
//! Copilot API token, then calls the OpenAI-compatible Copilot API.

use async_trait::async_trait;
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_stream::Stream;

use crate::errors::{QuickcodeError, Result};
use crate::models::FinishReason;
use crate::provider::{LlmProvider, ModelInfo, StreamInput};

#[derive(Debug, Deserialize)]
struct CopilotTokenResponse {
    token: String,
    expires_at: i64,
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    expires_at: i64,
}

pub struct CopilotProvider {
    client: reqwest::Client,
    github_token: String,
    cached: Arc<RwLock<Option<CachedToken>>>,
}

impl CopilotProvider {
    pub fn new(github_token: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            github_token,
            cached: Arc::new(RwLock::new(None)),
        }
    }

    /// Detect GitHub OAuth token from environment, gh CLI config, or `gh auth token`.
    pub fn detect() -> Option<Self> {
        // 1. GITHUB_TOKEN env var
        if let Ok(t) = std::env::var("GITHUB_TOKEN") {
            if !t.is_empty() {
                return Some(Self::new(t));
            }
        }
        // 2. gh CLI config file
        if let Some(home) = dirs::home_dir() {
            let hosts_path = home.join(".config").join("github-copilot").join("hosts.json");
            if let Ok(content) = std::fs::read_to_string(&hosts_path) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(token) = v["github.com"]["oauth_token"].as_str() {
                        if !token.is_empty() {
                            return Some(Self::new(token.to_string()));
                        }
                    }
                }
            }
        }
        // 3. `gh auth token` command
        if let Ok(out) = std::process::Command::new("gh").args(["auth", "token"]).output() {
            let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !token.is_empty() && out.status.success() {
                return Some(Self::new(token));
            }
        }
        None
    }

    async fn get_api_token(&self) -> Result<String> {
        // Check cache
        {
            let lock = self.cached.read().await;
            if let Some(ref c) = *lock {
                if c.expires_at > chrono::Utc::now().timestamp() + 60 {
                    return Ok(c.token.clone());
                }
            }
        }
        // Refresh
        let resp = self
            .client
            .get("https://api.github.com/copilot_internal/v2/token")
            .header("Authorization", format!("token {}", self.github_token))
            .header("Editor-Version", "quickcode/0.1")
            .header("Editor-Plugin-Version", "quickcode-agent/0.1")
            .header("User-Agent", "quickcode/0.1")
            .send()
            .await
            .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("Copilot token request failed: {}", e)))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(QuickcodeError::Other(anyhow::anyhow!(
                "Copilot token exchange failed: {} — {}",
                status,
                body
            )));
        }

        let token_resp: CopilotTokenResponse = resp
            .json()
            .await
            .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("Failed to parse Copilot token response: {}", e)))?;

        let cached = CachedToken {
            token: token_resp.token.clone(),
            expires_at: token_resp.expires_at,
        };
        *self.cached.write().await = Some(cached);
        Ok(token_resp.token)
    }
}

#[async_trait]
impl LlmProvider for CopilotProvider {
    fn id(&self) -> &str {
        "copilot"
    }

    fn name(&self) -> &str {
        "GitHub Copilot"
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        Ok(vec![
            ModelInfo {
                id: "gpt-4o".to_string(),
                name: "GPT-4o (Copilot)".to_string(),
                context_length: Some(128_000),
                max_tokens: Some(4096),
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
                id: "gpt-4o-mini".to_string(),
                name: "GPT-4o mini (Copilot)".to_string(),
                context_length: Some(128_000),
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
                id: "claude-3.5-sonnet".to_string(),
                name: "Claude 3.5 Sonnet (Copilot)".to_string(),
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
        ])
    }

    fn is_authenticated(&self) -> bool {
        !self.github_token.is_empty()
    }

    async fn stream(
        &self,
        input: StreamInput,
    ) -> Result<Box<dyn Stream<Item = Result<crate::provider::StreamEvent>> + Send + Unpin>> {
        let api_token = self.get_api_token().await?;

        // Build OpenAI-compatible messages
        let mut messages: Vec<serde_json::Value> = Vec::new();

        if !input.system_prompts.is_empty() {
            let system_text = input.system_prompts.join("\n\n");
            messages.push(serde_json::json!({ "role": "system", "content": system_text }));
        }

        for m in &input.messages {
            let content = crate::provider::openai::build_openai_content(&m.content);
            messages.push(serde_json::json!({ "role": m.role, "content": content }));
        }

        // Build tools array
        let tools: Vec<serde_json::Value> = input
            .tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters
                    }
                })
            })
            .collect();

        let mut body = serde_json::json!({
            "model": input.model_id,
            "messages": messages,
            "stream": true,
            "max_tokens": input.max_tokens.unwrap_or(4096),
        });

        if let Some(temp) = input.temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !tools.is_empty() {
            body["tools"] = serde_json::json!(tools);
        }

        let resp = self
            .client
            .post("https://api.githubcopilot.com/chat/completions")
            .header("Authorization", format!("Bearer {}", api_token))
            .header("Content-Type", "application/json")
            .header("Copilot-Integration-Id", "vscode-chat")
            .header("Editor-Version", "quickcode/0.1")
            .header("Editor-Plugin-Version", "quickcode-agent/0.1")
            .json(&body)
            .send()
            .await
            .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("Copilot API request failed: {}", e)))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp.text().await.unwrap_or_default();
            return Err(QuickcodeError::Provider(format!(
                "Copilot API error {}: {}",
                status, body_text
            )));
        }

        // Read all bytes and parse SSE
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("Failed to read Copilot response: {}", e)))?;

        let events = crate::provider::openai::parse_openai_sse(&bytes);
        Ok(Box::new(futures::stream::iter(events)))
    }
}

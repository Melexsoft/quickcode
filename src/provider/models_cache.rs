//! Fetches and caches the model catalog from models.dev
//!
//! On startup: load from disk cache, then refresh in background.
//! Cache location: $QUICKCODE_HOME/cache/models.json
//! Env vars: QUICKCODE_MODELS_URL, QUICKCODE_MODELS_PATH, QUICKCODE_DISABLE_MODELS_FETCH

use std::collections::HashMap;
use std::path::Path;
use serde::{Deserialize, Serialize};
use once_cell::sync::Lazy;
use tokio::sync::RwLock;

use super::ModelInfo;

/// The models.dev API response structure.
/// Stored on disk in normalised form; the raw API may use a different layout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsDevResponse {
    pub providers: HashMap<String, ModelsDevProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsDevProvider {
    pub id: Option<String>,
    pub name: Option<String>,
    pub models: Option<Vec<ModelsDevModel>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsDevModel {
    pub id: String,
    pub name: Option<String>,
    pub context_length: Option<i64>,
    pub max_tokens: Option<i64>,
    pub input_cost: Option<f64>,
    pub output_cost: Option<f64>,
    pub cache_read_cost: Option<f64>,
    pub cache_write_cost: Option<f64>,
    pub reasoning: Option<bool>,
    pub supports_images: Option<bool>,
    pub supports_tools: Option<bool>,
}

impl From<ModelsDevModel> for ModelInfo {
    fn from(m: ModelsDevModel) -> Self {
        ModelInfo {
            id: m.id,
            name: m.name.unwrap_or_default(),
            context_length: m.context_length,
            max_tokens: m.max_tokens,
            input_cost: m.input_cost,
            output_cost: m.output_cost,
            cache_read_cost: m.cache_read_cost,
            cache_write_cost: m.cache_write_cost,
            reasoning: m.reasoning,
            supports_images: m.supports_images,
            supports_tools: m.supports_tools,
            variants: None,
        }
    }
}

/// Global in-memory model cache: provider_id → Vec<ModelInfo>
static MODEL_CACHE: Lazy<RwLock<HashMap<String, Vec<ModelInfo>>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));

/// Load models from disk cache or models.dev, populate in-memory cache.
/// Should be called once at startup. Returns quickly (uses cached data).
pub async fn init_model_cache(home_dir: &Path) {
    // Check if fetch is disabled
    if std::env::var("QUICKCODE_DISABLE_MODELS_FETCH").is_ok() {
        tracing::debug!("QUICKCODE_DISABLE_MODELS_FETCH set, skipping model catalog fetch");
        return;
    }

    // Check for local override file
    if let Ok(path) = std::env::var("QUICKCODE_MODELS_PATH") {
        if let Ok(data) = tokio::fs::read_to_string(&path).await {
            if let Ok(response) = serde_json::from_str::<ModelsDevResponse>(&data) {
                populate_cache(response).await;
                tracing::info!("Loaded model catalog from QUICKCODE_MODELS_PATH: {}", path);
                return;
            }
        }
    }

    let cache_path = home_dir.join("cache").join("models.json");

    // 1. Load from disk cache immediately (non-blocking for startup)
    if let Ok(data) = tokio::fs::read_to_string(&cache_path).await {
        if let Ok(response) = parse_models_response(&data) {
            populate_cache(response).await;
            tracing::debug!("Loaded model catalog from disk cache");
        }
    }

    // 2. Refresh in background
    let cache_path_clone = cache_path.clone();
    tokio::spawn(async move {
        match fetch_models_dev().await {
            Ok(response) => {
                populate_cache(response.clone()).await;
                // Save to disk
                if let Ok(json) = serde_json::to_string_pretty(&response) {
                    if let Some(parent) = cache_path_clone.parent() {
                        let _ = tokio::fs::create_dir_all(parent).await;
                    }
                    let _ = tokio::fs::write(&cache_path_clone, json).await;
                }
                tracing::info!("Model catalog refreshed from models.dev");
            }
            Err(e) => {
                tracing::warn!("Failed to refresh model catalog: {}", e);
            }
        }
    });
}

/// Get cached models for a provider. Returns empty vec if not cached.
pub async fn get_cached_models(provider_id: &str) -> Vec<ModelInfo> {
    let cache = MODEL_CACHE.read().await;
    cache.get(provider_id).cloned().unwrap_or_default()
}

async fn populate_cache(response: ModelsDevResponse) {
    let mut cache = MODEL_CACHE.write().await;
    for (provider_id, provider) in response.providers {
        let models: Vec<ModelInfo> = provider
            .models
            .unwrap_or_default()
            .into_iter()
            .map(ModelInfo::from)
            .collect();
        if !models.is_empty() {
            cache.insert(provider_id, models);
        }
    }
}

async fn fetch_models_dev() -> Result<ModelsDevResponse, String> {
    let base_url = std::env::var("QUICKCODE_MODELS_URL")
        .unwrap_or_else(|_| "https://models.dev".to_string());
    let url = format!("{}/api.json", base_url.trim_end_matches('/'));

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("quickcode/0.1.0")
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {} from models.dev", resp.status()));
    }

    let body = resp.text().await.map_err(|e| e.to_string())?;
    parse_models_response(&body)
}

/// Parse a models.dev API response that may use one of two layouts:
///
/// Layout A (expected): `{ "providers": { "anthropic": { ... }, ... } }`
/// Layout B (actual):   `{ "anthropic": { ... }, "openai": { ... }, ... }`
///
/// Within each provider, `models` may be an array **or** a JSON object
/// (keyed by model slug) — both are handled.
fn parse_models_response(body: &str) -> Result<ModelsDevResponse, String> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;

    // Determine which object contains the per-provider data.
    let providers_value = match value.get("providers") {
        Some(p) if p.is_object() => p.clone(),
        _ => value.clone(), // flat layout: root IS the providers map
    };

    let obj = providers_value
        .as_object()
        .ok_or_else(|| "models.dev response: expected a JSON object".to_string())?;

    let mut providers = HashMap::new();
    for (key, provider_val) in obj {
        let Some(provider_obj) = provider_val.as_object() else {
            continue; // skip non-object top-level values (e.g. version strings)
        };

        // `models` can be an array or an object (map of slug → model).
        let models: Vec<ModelsDevModel> = match provider_obj.get("models") {
            Some(serde_json::Value::Array(arr)) => arr
                .iter()
                .filter_map(|m| serde_json::from_value(m.clone()).ok())
                .collect(),
            Some(serde_json::Value::Object(map)) => map
                .values()
                .filter_map(|m| serde_json::from_value(m.clone()).ok())
                .collect(),
            _ => vec![],
        };

        providers.insert(
            key.clone(),
            ModelsDevProvider {
                id: provider_obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                name: provider_obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                models: Some(models),
            },
        );
    }

    Ok(ModelsDevResponse { providers })
}

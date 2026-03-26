use axum::{
    extract::{Path, State},
    Json,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::server::AppState;

#[derive(Deserialize)]
pub struct PutAuthBody {
    pub key: String,
    #[allow(dead_code)]
    #[serde(rename = "type")]
    pub auth_type: Option<String>,
}

/// PUT /auth/:provider_id — store API key in memory and persist to global config
pub async fn put_auth(
    State(state): State<Arc<AppState>>,
    Path(provider_id): Path<String>,
    Json(body): Json<PutAuthBody>,
) -> Json<bool> {
    state.providers.set_key(&provider_id, Some(body.key.clone()));

    // Persist to ~/.config/quickcode/config.jsonc so the key survives restarts
    // and is visible to session/mod.rs which reads config from disk.
    let partial = serde_json::json!({
        "provider": {
            &provider_id: { "api_key": &body.key }
        }
    });
    if let Err(e) = crate::config::upsert_global_config(partial) {
        tracing::warn!("Failed to persist API key for {}: {}", provider_id, e);
    }

    Json(true)
}

/// DELETE /auth/:provider_id — remove API key from memory and global config
pub async fn delete_auth(
    State(state): State<Arc<AppState>>,
    Path(provider_id): Path<String>,
) -> Json<bool> {
    state.providers.set_key(&provider_id, None);

    // Remove the api_key field from the provider entry in the global config.
    // We do this by upserting a null api_key, which causes the key to be removed
    // (or set to null) on the next load.
    let partial = serde_json::json!({
        "provider": {
            &provider_id: { "api_key": serde_json::Value::Null }
        }
    });
    if let Err(e) = crate::config::upsert_global_config(partial) {
        tracing::warn!("Failed to remove API key for {} from config: {}", provider_id, e);
    }

    Json(true)
}

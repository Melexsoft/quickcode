use axum::{extract::State, http::StatusCode, Json};
use std::sync::Arc;

use crate::config::Config;
use crate::errors::QuickcodeError;
use crate::server::AppState;

/// GET /config — return current config as JSON
pub async fn get_config(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Config>, QuickcodeError> {
    let config = state.config.read().await;
    Ok(Json(config.clone()))
}

/// PATCH /config — update config fields at runtime and persist to global config
pub async fn patch_config(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<axum::Json<bool>, QuickcodeError> {
    let mut partial = serde_json::Map::new();

    {
        let mut config = state.config.write().await;
        if let Some(model) = body.get("model").and_then(|v| v.as_str()) {
            config.model = Some(model.to_string());
            partial.insert("model".to_string(), serde_json::Value::String(model.to_string()));
        }
    }

    // Persist changed fields to ~/.config/quickcode/config.jsonc
    if !partial.is_empty() {
        if let Err(e) = crate::config::upsert_global_config(serde_json::Value::Object(partial)) {
            tracing::warn!("Failed to persist config: {}", e);
        }
    }

    Ok(axum::Json(true))
}

/// DELETE /config — delete the global config file (full reset)
pub async fn delete_config(
    State(state): State<Arc<AppState>>,
) -> Result<(StatusCode, Json<bool>), QuickcodeError> {
    let path = crate::config::global_config_path();

    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|e| QuickcodeError::Io(e))?;
        tracing::info!("Global config reset: deleted {}", path.display());
    }

    // Reset in-memory config to defaults
    {
        let mut config = state.config.write().await;
        *config = Config::default();
    }

    Ok((StatusCode::OK, axum::Json(true)))
}

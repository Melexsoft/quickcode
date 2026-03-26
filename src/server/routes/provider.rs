use axum::{
    extract::{Path, State},
    Json,
};
use serde::Serialize;
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::provider::ModelInfo;
use crate::server::AppState;

#[derive(Serialize)]
pub struct ProviderListItem {
    pub id: String,
    pub name: String,
    pub authenticated: bool,
}

/// GET /provider — list all configured providers
pub async fn list_providers(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<ProviderListItem>>, QuickcodeError> {
    let providers: Vec<ProviderListItem> = state
        .providers
        .list()
        .iter()
        .map(|p| ProviderListItem {
            id: p.id().to_string(),
            name: p.name().to_string(),
            authenticated: p.is_authenticated(),
        })
        .collect();
    Ok(Json(providers))
}

/// GET /provider/:id/models — list models for a provider
pub async fn get_models(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Vec<ModelInfo>>, QuickcodeError> {
    let provider = state
        .providers
        .get(&id)
        .ok_or_else(|| QuickcodeError::NotFound {
            message: format!("provider {}", id),
        })?;

    let models = provider.models().await?;
    Ok(Json(models))
}

/// POST /provider/:id/validate — validate provider authentication
pub async fn validate_provider(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(_body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, QuickcodeError> {
    let provider = state
        .providers
        .get(&id)
        .ok_or_else(|| QuickcodeError::NotFound {
            message: format!("provider {}", id),
        })?;

    let authenticated = provider.is_authenticated();
    Ok(Json(serde_json::json!({
        "valid": authenticated,
        "provider": id,
    })))
}

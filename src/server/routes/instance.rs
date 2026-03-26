use axum::{
    extract::{Query, State},
    Json,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::server::AppState;

#[derive(Deserialize)]
pub struct DirectoryParam {
    pub directory: Option<String>,
}

fn cwd() -> String {
    std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

/// POST /instance/dispose — dispose the instance for the given directory
pub async fn dispose_instance(
    State(state): State<Arc<AppState>>,
    Query(params): Query<DirectoryParam>,
) -> Result<Json<bool>, QuickcodeError> {
    let directory = params.directory.unwrap_or_else(cwd);

    state.instances.remove(&directory);
    state
        .bus
        .publish(crate::bus::BusEvent::InstanceDisposed { directory });

    Ok(Json(true))
}

use axum::{extract::State, Json};
use serde::Serialize;
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::server::AppState;

#[derive(Serialize)]
pub struct PathInfo {
    pub home: Option<String>,
    pub state: Option<String>,
    pub config: Option<String>,
    pub worktree: Option<String>,
    pub directory: String,
}

/// GET /path — return relevant filesystem paths
pub async fn get_path(
    State(_state): State<Arc<AppState>>,
) -> Result<Json<PathInfo>, QuickcodeError> {
    let home = dirs::home_dir().map(|p| p.to_string_lossy().to_string());
    let state_dir = dirs::data_local_dir()
        .map(|p| p.join("quickcode").to_string_lossy().to_string());
    let config_dir = dirs::config_dir()
        .map(|p| p.join("quickcode").to_string_lossy().to_string());
    let directory = std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    // Detect git worktree for the cwd
    let worktree = tokio::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&directory)
        .output()
        .await
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        });

    Ok(Json(PathInfo {
        home,
        state: state_dir,
        config: config_dir,
        worktree,
        directory,
    }))
}

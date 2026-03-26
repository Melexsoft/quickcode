use axum::{
    extract::{Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::models::FileDiff;
use crate::server::AppState;
use crate::vcs::{DiffMode, Vcs};

#[derive(Deserialize)]
pub struct VcsParams {
    pub directory: Option<String>,
}

#[derive(Serialize)]
pub struct VcsInfo {
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    pub is_git: bool,
}

fn cwd() -> String {
    std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

/// GET /vcs — return VCS info for the given directory
pub async fn get_vcs(
    State(_state): State<Arc<AppState>>,
    Query(params): Query<VcsParams>,
) -> Result<Json<VcsInfo>, QuickcodeError> {
    let directory = params.directory.unwrap_or_else(cwd);
    let vcs = Vcs::new(&directory);

    let is_git = vcs.is_git_async().await;
    if !is_git {
        return Ok(Json(VcsInfo {
            branch: None,
            default_branch: None,
            is_git: false,
        }));
    }

    let branch = vcs.branch().await.ok();
    let default_branch = vcs.default_branch().await.ok();

    Ok(Json(VcsInfo {
        branch,
        default_branch,
        is_git: true,
    }))
}

/// GET /vcs/diff — return diff for the given directory
#[derive(Deserialize)]
pub struct DiffParams {
    pub directory: Option<String>,
    pub mode: Option<String>,
}

pub async fn get_diff(
    State(_state): State<Arc<AppState>>,
    Query(params): Query<DiffParams>,
) -> Result<Json<Vec<FileDiff>>, QuickcodeError> {
    let directory = params.directory.unwrap_or_else(cwd);
    let vcs = Vcs::new(&directory);

    let mode = match params.mode.as_deref() {
        Some("default_branch") => DiffMode::DefaultBranch,
        _ => DiffMode::WorkingTree,
    };

    let diffs = vcs.diff(mode).await?;
    Ok(Json(diffs))
}

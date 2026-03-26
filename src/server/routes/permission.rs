use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::models::{Permission, PermissionRequest, ProjectId, Rule};
use crate::server::AppState;
use crate::storage;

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

fn project_id_from_dir(directory: &str) -> ProjectId {
    let path = std::path::Path::new(directory);
    ProjectId::from_directory(path)
}

/// GET /permission — list all permission rules for the current project
pub async fn list_permissions(
    State(state): State<Arc<AppState>>,
    Query(params): Query<DirectoryParam>,
) -> Result<Json<Vec<Rule>>, QuickcodeError> {
    let directory = params.directory.unwrap_or_else(cwd);
    let project_id = project_id_from_dir(&directory);

    let permission = storage::permission_get(&state.db, &project_id).await?;
    Ok(Json(permission.map(|p| p.data).unwrap_or_default()))
}

/// POST /permission — add a permission rule
#[derive(Deserialize)]
pub struct AddPermissionBody {
    pub rule: Rule,
    pub directory: Option<String>,
}

pub async fn add_permission(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AddPermissionBody>,
) -> Result<Json<Vec<Rule>>, QuickcodeError> {
    let directory = body.directory.unwrap_or_else(cwd);
    let project_id = project_id_from_dir(&directory);
    let now = chrono::Utc::now().timestamp_millis();

    let mut rules = storage::permission_get(&state.db, &project_id)
        .await?
        .map(|p| p.data)
        .unwrap_or_default();

    rules.push(body.rule);

    let permission = Permission {
        project_id,
        data: rules.clone(),
        time_created: now,
        time_updated: now,
    };
    storage::permission_upsert(&state.db, &permission).await?;

    Ok(Json(rules))
}

/// DELETE /permission/:id — remove a permission rule by index
pub async fn delete_permission(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<DirectoryParam>,
) -> Result<Json<bool>, QuickcodeError> {
    let directory = params.directory.unwrap_or_else(cwd);
    let project_id = project_id_from_dir(&directory);
    let now = chrono::Utc::now().timestamp_millis();

    // id is treated as a rule index
    let index: usize = id.parse().map_err(|_| QuickcodeError::NotFound {
        message: format!("permission rule {}", id),
    })?;

    let mut perm = storage::permission_get(&state.db, &project_id)
        .await?
        .ok_or_else(|| QuickcodeError::NotFound {
            message: format!("permission for project {}", project_id),
        })?;

    if index >= perm.data.len() {
        return Err(QuickcodeError::NotFound {
            message: format!("permission rule {}", id),
        });
    }

    perm.data.remove(index);
    perm.time_updated = now;
    storage::permission_upsert(&state.db, &perm).await?;

    Ok(Json(true))
}

/// GET /permission/request — list pending permission requests
pub async fn list_requests(
    State(state): State<Arc<AppState>>,
    Query(_params): Query<DirectoryParam>,
) -> Result<Json<Vec<PermissionRequest>>, QuickcodeError> {
    // The PermissionManager lives on the instances; we don't have a global one here.
    // Return empty list as a stub — full impl would aggregate from all instances.
    let _ = &state;
    Ok(Json(vec![]))
}

/// POST /permission/request/:id — respond to a pending permission request
#[derive(Deserialize)]
pub struct RespondBody {
    pub allow: bool,
}

pub async fn respond_request(
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
    Json(_body): Json<RespondBody>,
) -> Result<Json<bool>, QuickcodeError> {
    // Stub: full impl would call state.instances.get(directory).permission_manager.respond(id, allow)
    Ok(Json(true))
}

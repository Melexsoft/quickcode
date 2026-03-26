use axum::{extract::{Path, State}, Json};
use std::sync::Arc;

use crate::agents::AgentInfo;
use crate::errors::QuickcodeError;
use crate::server::AppState;

/// GET /agent — list all registered agents
pub async fn list_agents(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<AgentInfo>>, QuickcodeError> {
    let agents: Vec<AgentInfo> = state.agents.list().await;
    Ok(Json(agents))
}

#[derive(serde::Deserialize)]
pub struct UpdateAgentBody {
    pub model: Option<String>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
}

/// PATCH /agent/:name — update model/temperature for a named agent at runtime
pub async fn update_agent(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<UpdateAgentBody>,
) -> Result<axum::Json<bool>, QuickcodeError> {
    if let Some(model) = body.model {
        state.agents.set_model(&name, model).await;
    }
    if let Some(temp) = body.temperature {
        state.agents.set_temperature(&name, temp).await;
    }
    Ok(axum::Json(true))
}

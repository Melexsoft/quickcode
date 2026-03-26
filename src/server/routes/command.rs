use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::server::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    pub description: Option<String>,
    pub run: String,
}

/// GET /command — list all configured commands from config
pub async fn list_commands(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<Command>> {
    let config = state.config.read().await;
    let commands: Vec<Command> = config
        .command
        .as_ref()
        .map(|cmds| {
            cmds.iter()
                .map(|(name, cfg)| Command {
                    name: name.clone(),
                    description: cfg.description.clone(),
                    run: cfg.run.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    Json(commands)
}

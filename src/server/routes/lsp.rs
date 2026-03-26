use axum::{
    extract::{Query, State},
    Json,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::lsp::LspStatus;
use crate::server::AppState;

#[derive(Deserialize)]
pub struct DirectoryParam {
    pub directory: Option<String>,
}

/// GET /lsp — return LSP status list
pub async fn list_lsp(
    State(_state): State<Arc<AppState>>,
    Query(_params): Query<DirectoryParam>,
) -> Result<Json<Vec<LspStatus>>, QuickcodeError> {
    // In a full implementation, we'd query the LspManager for the instance.
    // For now, return the known LSP server list with running=false.
    let servers = crate::lsp::default_lsp_servers();
    let statuses: Vec<LspStatus> = servers
        .into_iter()
        .map(|(lang, cmd)| LspStatus {
            language: lang.to_string(),
            command: cmd.to_string(),
            running: false,
            error: None,
        })
        .collect();
    Ok(Json(statuses))
}

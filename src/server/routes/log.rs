use axum::Json;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct LogBody {
    pub service: String,
    pub level: String,
    pub message: String,
    pub extra: Option<serde_json::Value>,
}

/// POST /log — log a message from the client
pub async fn post_log(Json(body): Json<LogBody>) -> Json<bool> {
    match body.level.to_lowercase().as_str() {
        "error" => tracing::error!(
            service = %body.service,
            extra = ?body.extra,
            "{}",
            body.message
        ),
        "warn" | "warning" => tracing::warn!(
            service = %body.service,
            extra = ?body.extra,
            "{}",
            body.message
        ),
        "debug" => tracing::debug!(
            service = %body.service,
            extra = ?body.extra,
            "{}",
            body.message
        ),
        _ => tracing::info!(
            service = %body.service,
            extra = ?body.extra,
            "{}",
            body.message
        ),
    }
    Json(true)
}

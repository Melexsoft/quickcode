use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum QuickcodeError {
    #[error("Not found: {message}")]
    NotFound { message: String },

    #[error("Permission rejected: {permission} for {pattern}")]
    PermissionRejected { permission: String, pattern: String },

    #[error("Permission denied: {permission} for {pattern}")]
    PermissionDenied { permission: String, pattern: String },

    #[error("Worktree error: {message}")]
    Worktree { message: String },

    #[error("Model not found: {model_id} for provider {provider_id}")]
    ModelNotFound { model_id: String, provider_id: String },

    #[error("Provider auth validation failed for {provider_id}: {message}")]
    ProviderAuthValidationFailed { provider_id: String, message: String },

    #[error("Config JSON error at {path}: {message}")]
    ConfigJson { path: String, message: String },

    #[error("Config invalid at {path}: {message}")]
    ConfigInvalid { path: String, message: String },

    #[error("Tool error: {0}")]
    Tool(String),

    #[error("Question rejected")]
    QuestionRejected,

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("Provider error: {0}")]
    Provider(String),

    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, QuickcodeError>;

impl IntoResponse for QuickcodeError {
    fn into_response(self) -> Response {
        let (status, error_type) = match &self {
            QuickcodeError::NotFound { .. } => (StatusCode::NOT_FOUND, "not_found"),
            QuickcodeError::ModelNotFound { .. } => (StatusCode::BAD_REQUEST, "model_not_found"),
            QuickcodeError::ProviderAuthValidationFailed { .. } => {
                (StatusCode::BAD_REQUEST, "provider_auth_validation_failed")
            }
            QuickcodeError::Worktree { .. } => (StatusCode::BAD_REQUEST, "worktree_error"),
            QuickcodeError::ConfigJson { .. } => (StatusCode::BAD_REQUEST, "config_json_error"),
            QuickcodeError::ConfigInvalid { .. } => {
                (StatusCode::BAD_REQUEST, "config_invalid_error")
            }
            QuickcodeError::PermissionRejected { .. } => {
                (StatusCode::INTERNAL_SERVER_ERROR, "permission_rejected")
            }
            QuickcodeError::PermissionDenied { .. } => {
                (StatusCode::INTERNAL_SERVER_ERROR, "permission_denied")
            }
            QuickcodeError::Tool(_) => (StatusCode::INTERNAL_SERVER_ERROR, "tool_error"),
            QuickcodeError::QuestionRejected => {
                (StatusCode::INTERNAL_SERVER_ERROR, "question_rejected")
            }
            QuickcodeError::Database(_) => (StatusCode::INTERNAL_SERVER_ERROR, "database_error"),
            QuickcodeError::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "io_error"),
            QuickcodeError::Json(_) => (StatusCode::INTERNAL_SERVER_ERROR, "json_error"),
            QuickcodeError::Http(_) => (StatusCode::INTERNAL_SERVER_ERROR, "http_error"),
            QuickcodeError::Provider(_) => (StatusCode::INTERNAL_SERVER_ERROR, "provider_error"),
            QuickcodeError::Other(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
        };

        // Return safe user-facing messages; suppress internal details for server errors
        let error_message = match &self {
            QuickcodeError::NotFound { message } => message.clone(),
            QuickcodeError::ModelNotFound { model_id, provider_id } => {
                format!("Model '{}' not found for provider '{}'", model_id, provider_id)
            }
            QuickcodeError::ProviderAuthValidationFailed { provider_id, message } => {
                format!("Auth validation failed for provider '{}': {}", provider_id, message)
            }
            QuickcodeError::Worktree { message } => message.clone(),
            QuickcodeError::ConfigJson { path, message } => {
                format!("Config error in '{}': {}", path, message)
            }
            QuickcodeError::ConfigInvalid { path, message } => {
                format!("Invalid config in '{}': {}", path, message)
            }
            QuickcodeError::PermissionRejected { permission, pattern } => {
                format!("Permission '{}' rejected for '{}'", permission, pattern)
            }
            QuickcodeError::PermissionDenied { permission, pattern } => {
                format!("Permission '{}' denied for '{}'", permission, pattern)
            }
            QuickcodeError::Tool(msg) => msg.clone(),
            QuickcodeError::QuestionRejected => "Question rejected by user".into(),
            // Suppress internal details for infrastructure errors
            QuickcodeError::Database(_) => "A database error occurred".into(),
            QuickcodeError::Io(_) => "An I/O error occurred".into(),
            QuickcodeError::Json(_) => "A JSON serialization error occurred".into(),
            QuickcodeError::Http(_) => "An HTTP request error occurred".into(),
            QuickcodeError::Provider(msg) => msg.clone(),
            QuickcodeError::Other(_) => "An internal error occurred".into(),
        };

        let body = Json(json!({
            "error": error_message,
            "type": error_type,
        }));

        (status, body).into_response()
    }
}

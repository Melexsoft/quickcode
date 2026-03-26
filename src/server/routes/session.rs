use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::sse::Event,
    response::{Json, Sse},
};
use futures::StreamExt;
use serde::Deserialize;
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::models::{Message, MessageId, ProjectId, Rule, Session, SessionId, TokenSummary};
use crate::server::AppState;
use crate::storage;

/// Resolve the working directory from, in priority order:
/// 1. `query_dir` (from `?directory=` query param)
/// 2. `X-quickcode-Directory` request header
/// 3. `default` (usually `AppState.default_dir`)
fn resolve_directory(query_dir: Option<String>, headers: &HeaderMap, default: &str) -> String {
    if let Some(d) = query_dir {
        return d;
    }
    if let Some(hdr) = headers.get("x-quickcode-directory") {
        if let Ok(s) = hdr.to_str() {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    default.to_string()
}

/// Resolve workspace ID from, in priority order (spec §5.1):
/// 1. `?workspace=<id>` query param
/// 2. `X-quickcode-Workspace` request header
fn resolve_workspace(query_ws: Option<String>, headers: &HeaderMap) -> Option<crate::models::WorkspaceId> {
    if let Some(ws) = query_ws {
        if !ws.is_empty() {
            return Some(crate::models::WorkspaceId(ws));
        }
    }
    if let Some(hdr) = headers.get("x-quickcode-workspace") {
        if let Ok(s) = hdr.to_str() {
            if !s.is_empty() {
                return Some(crate::models::WorkspaceId(s.to_string()));
            }
        }
    }
    None
}

/// POST /session/:id/revert  body: { message_id: String }
#[derive(Deserialize)]
pub struct RevertBody {
    pub message_id: String,
}

pub async fn revert_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<DirectoryParam>,
    headers: HeaderMap,
    Json(body): Json<RevertBody>,
) -> Result<Json<bool>, QuickcodeError> {
    let session_id = SessionId(id);
    let session = storage::session_get(&state.db, &session_id).await?;
    let directory = resolve_directory(params.directory, &headers, &state.default_dir);

    let svc = crate::session::SessionService::new(
        Arc::clone(&state.db),
        Arc::clone(&state.bus),
        Arc::clone(&state.providers),
        Arc::clone(&state.tools),
        Arc::clone(&state.permission),
        Arc::clone(&state.agents),
        Arc::clone(&state.questions),
        directory,
        session.directory.clone(),
        session.project_id,
    );

    Ok(Json(svc.revert(&session_id, &MessageId(body.message_id)).await?))
}

#[derive(Deserialize)]
pub struct DirectoryParam {
    pub directory: Option<String>,
}

#[derive(Deserialize)]
pub struct WorkspaceParam {
    pub workspace: Option<String>,
}

fn cwd() -> String {
    std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

/// GET /session?projectId=...&archived=...
#[derive(Deserialize)]
pub struct ListSessionsParams {
    pub project_id: Option<String>,
    pub archived: Option<bool>,
    pub directory: Option<String>,
    pub workspace: Option<String>,
}

pub async fn list_sessions(
    State(state): State<Arc<AppState>>,
    Query(params): Query<ListSessionsParams>,
    headers: HeaderMap,
) -> Result<Json<Vec<Session>>, QuickcodeError> {
    let directory = resolve_directory(params.directory.clone(), &headers, &cwd());
    let project_id = if let Some(pid) = params.project_id {
        ProjectId(pid)
    } else {
        let path = std::path::Path::new(&directory);
        ProjectId::from_directory(path)
    };
    let archived = params.archived.unwrap_or(false);
    let workspace_filter = resolve_workspace(params.workspace, &headers);

    let mut sessions = storage::session_list(&state.db, &project_id, archived).await?;

    // Filter by workspace if specified (spec §5.1)
    if let Some(ref ws_id) = workspace_filter {
        sessions.retain(|s| s.workspace_id.as_ref() == Some(ws_id));
    }

    Ok(Json(sessions))
}

/// POST /session
#[derive(Deserialize)]
pub struct CreateSessionBody {
    pub project_id: Option<String>,
    pub parent_id: Option<String>,
    pub title: Option<String>,
    pub directory: Option<String>,
    /// Optional workspace ID (spec §5.1)
    pub workspace: Option<String>,
}

pub async fn create_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<WorkspaceParam>,
    Json(body): Json<CreateSessionBody>,
) -> Result<Json<Session>, QuickcodeError> {
    let directory = body.directory.clone().unwrap_or_else(cwd);
    let path = std::path::Path::new(&directory);
    let project_id = if let Some(pid) = body.project_id {
        ProjectId(pid)
    } else {
        ProjectId::from_directory(path)
    };

    // Workspace: body field takes priority, then header/query (spec §5.1)
    let workspace_id = body.workspace.as_ref()
        .filter(|w| !w.is_empty())
        .map(|w| crate::models::WorkspaceId(w.clone()))
        .or_else(|| resolve_workspace(params.workspace, &headers));

    let now = chrono::Utc::now().timestamp_millis();
    let session_id = SessionId::new();
    let slug = session_id.0.to_lowercase().replace('_', "-");

    let session = Session {
        id: session_id,
        project_id,
        workspace_id,
        parent_id: body.parent_id.map(SessionId),
        slug,
        directory,
        title: body.title.unwrap_or_default(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        share_url: None,
        summary: None,
        revert: None,
        permission: None,
        time_created: now,
        time_updated: now,
        time_compacting: None,
        time_archived: None,
        total_input_tokens: 0,
        total_output_tokens: 0,
        total_cost_usd: 0.0,
        token_by_agent: "{}".to_string(),
    };

    let created = storage::session_create(&state.db, &session).await?;

    state
        .bus
        .publish(crate::bus::BusEvent::SessionCreated { session: created.clone() });

    Ok(Json(created))
}

/// GET /session/:id
pub async fn get_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(_params): Query<DirectoryParam>,
) -> Result<Json<Session>, QuickcodeError> {
    let session = storage::session_get(&state.db, &SessionId(id)).await?;
    Ok(Json(session))
}

/// DELETE /session/:id
pub async fn delete_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(_params): Query<DirectoryParam>,
) -> Result<Json<bool>, QuickcodeError> {
    let session_id = SessionId(id);
    let deleted = storage::session_delete(&state.db, &session_id).await?;
    if deleted {
        state
            .bus
            .publish(crate::bus::BusEvent::SessionDeleted { session_id });
    }
    Ok(Json(deleted))
}

/// PATCH /session/:id
#[derive(Deserialize)]
pub struct UpdateSessionBody {
    pub title: Option<String>,
    pub permission: Option<Vec<Rule>>,
}

pub async fn update_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(_params): Query<DirectoryParam>,
    Json(body): Json<UpdateSessionBody>,
) -> Result<Json<Session>, QuickcodeError> {
    let mut session = storage::session_get(&state.db, &SessionId(id)).await?;
    let now = chrono::Utc::now().timestamp_millis();

    if let Some(title) = body.title {
        session.title = title;
    }
    if let Some(permission) = body.permission {
        session.permission = Some(permission);
    }
    session.time_updated = now;

    let updated = storage::session_update(&state.db, &session).await?;

    state
        .bus
        .publish(crate::bus::BusEvent::SessionUpdated { session: updated.clone() });

    Ok(Json(updated))
}

/// POST /session/:id/compact
pub async fn compact_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<DirectoryParam>,
    headers: HeaderMap,
) -> Result<Json<bool>, QuickcodeError> {
    let session_id = SessionId(id);
    let session = storage::session_get(&state.db, &session_id).await?;
    let directory = resolve_directory(params.directory, &headers, &state.default_dir);

    let svc = crate::session::SessionService::new(
        Arc::clone(&state.db),
        Arc::clone(&state.bus),
        Arc::clone(&state.providers),
        Arc::clone(&state.tools),
        Arc::clone(&state.permission),
        Arc::clone(&state.agents),
        Arc::clone(&state.questions),
        directory,
        session.directory.clone(),
        session.project_id.clone(),
    );

    Ok(Json(svc.compact(&session_id).await?))
}

/// POST /session/:id/abort
pub async fn abort_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<DirectoryParam>,
    headers: HeaderMap,
) -> Result<Json<bool>, QuickcodeError> {
    let session_id = SessionId(id);
    let session = storage::session_get(&state.db, &session_id).await?;
    let directory = resolve_directory(params.directory, &headers, &state.default_dir);

    let svc = crate::session::SessionService::new(
        Arc::clone(&state.db),
        Arc::clone(&state.bus),
        Arc::clone(&state.providers),
        Arc::clone(&state.tools),
        Arc::clone(&state.permission),
        Arc::clone(&state.agents),
        Arc::clone(&state.questions),
        directory,
        session.directory.clone(),
        session.project_id.clone(),
    );

    Ok(Json(svc.abort(&session_id).await?))
}

/// POST /session/:id/fork
pub async fn fork_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<DirectoryParam>,
    headers: HeaderMap,
) -> Result<Json<Session>, QuickcodeError> {
    let session_id = SessionId(id);
    let session = storage::session_get(&state.db, &session_id).await?;
    let directory = resolve_directory(params.directory, &headers, &state.default_dir);

    let svc = crate::session::SessionService::new(
        Arc::clone(&state.db),
        Arc::clone(&state.bus),
        Arc::clone(&state.providers),
        Arc::clone(&state.tools),
        Arc::clone(&state.permission),
        Arc::clone(&state.agents),
        Arc::clone(&state.questions),
        directory,
        session.directory.clone(),
        session.project_id,
    );

    Ok(Json(svc.fork(&session_id).await?))
}

/// GET /session/:id/message?cursor=...
#[derive(Deserialize)]
pub struct MessageParams {
    pub cursor: Option<String>,
    pub directory: Option<String>,
}

pub async fn list_messages(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<MessageParams>,
) -> Result<Json<Vec<Message>>, QuickcodeError> {
    let session_id = SessionId(id);
    let cursor = params.cursor.map(MessageId);
    let messages = storage::message_list(&state.db, &session_id, cursor.as_ref()).await?;
    Ok(Json(messages))
}

/// POST /session/:id/chat  (SSE)
#[derive(Deserialize)]
pub struct ChatBody {
    pub parts: Option<Vec<serde_json::Value>>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub text: Option<String>,
}

pub async fn chat(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(params): Query<DirectoryParam>,
    headers: HeaderMap,
    Json(body): Json<ChatBody>,
) -> Result<
    Sse<impl futures::Stream<Item = Result<Event, std::convert::Infallible>>>,
    QuickcodeError,
> {
    let session_id = SessionId(id);

    // Resolve working directory for this session
    let directory = resolve_directory(params.directory, &headers, &state.default_dir);

    // Verify session exists and get project info
    let session = storage::session_get(&state.db, &session_id).await?;

    // Build a SessionService to handle LLM interaction
    let svc = crate::session::SessionService::new(
        Arc::clone(&state.db),
        Arc::clone(&state.bus),
        Arc::clone(&state.providers),
        Arc::clone(&state.tools),
        Arc::clone(&state.permission),
        Arc::clone(&state.agents),
        Arc::clone(&state.questions),
        directory,
        session.directory.clone(), // use session dir as worktree approximation
        session.project_id.clone(),
    );

    // Extract the user text (from `text` field or first text part in `parts`)
    let text = body.text
        .filter(|t| !t.is_empty())
        .or_else(|| {
            body.parts.as_ref().and_then(|parts| {
                parts.iter().find_map(|p| p.get("text").and_then(|v| v.as_str()).map(|s| s.to_string()))
            })
        });

    // Validate at least one LLM provider is available before kicking off
    let has_provider = state.providers.list().iter().any(|p| p.is_authenticated());
    if !has_provider {
        // Surface a clear error through the bus so the TUI picks it up
        state.bus.publish(crate::bus::BusEvent::SessionError {
            session_id: session_id.clone(),
            error: "No LLM provider configured. Set ANTHROPIC_API_KEY, OPENAI_API_KEY, or GOOGLE_API_KEY and restart.".into(),
        });
    }

    // If we have text, dispatch to the SessionService (async, non-blocking)
    if let Some(user_text) = text {
        let svc = Arc::new(svc);
        let sid = session_id.clone();
        let model = body.model.clone();
        let agent = body.agent.clone();

        tokio::spawn(async move {
            if let Err(e) = svc.send_message(&sid, user_text, model, agent).await {
                tracing::error!("send_message error: {}", e);
            }
        });
    }

    // Subscribe to bus events and stream them as SSE for this client
    let bus_stream = state.bus.subscribe_stream();
    let sse_stream = bus_stream.map(|event| {
        let data = serde_json::to_string(&event).unwrap_or_default();
        Ok::<Event, std::convert::Infallible>(Event::default().data(data))
    });

    Ok(Sse::new(sse_stream).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(std::time::Duration::from_secs(15))
            .text("keep-alive"),
    ))
}

/// GET /session/:id/stats — return token usage summary for a session
pub async fn get_session_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<TokenSummary>, QuickcodeError> {
    let summary = storage::session_get_token_summary(&state.db, &SessionId(id)).await?;
    Ok(Json(summary))
}

/// POST /session/:id/share
///
/// Generates a stable share URL for the session and persists it (spec §5.1).
/// The URL is deterministic: `https://share.quickcode.dev/s/<session_id>`.
/// Idempotent — returns the same URL on repeated calls.
pub async fn share_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(_params): Query<DirectoryParam>,
) -> Result<Json<serde_json::Value>, QuickcodeError> {
    let session_id = SessionId(id);
    let mut session = storage::session_get(&state.db, &session_id).await?;

    // Generate URL if not already stored
    if session.share_url.is_none() {
        let share_url = format!("https://share.quickcode.dev/s/{}", session_id.0.to_lowercase());
        session.share_url = Some(share_url);
        session.time_updated = chrono::Utc::now().timestamp_millis();
        storage::session_update(&state.db, &session).await?;
        state.bus.publish(crate::bus::BusEvent::SessionUpdated { session: session.clone() });
    }

    Ok(Json(serde_json::json!({
        "url": session.share_url,
    })))
}

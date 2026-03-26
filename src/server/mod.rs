use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use std::sync::Arc;

pub mod routes;

pub struct AppState {
    pub db: Arc<sqlx::SqlitePool>,
    pub bus: Arc<crate::bus::Bus>,
    pub instances: Arc<crate::instance::InstanceRegistry>,
    pub config: Arc<tokio::sync::RwLock<crate::config::Config>>,
    pub server_password: Option<String>,
    pub providers: Arc<crate::provider::ProviderRegistry>,
    pub agents: Arc<crate::agents::AgentRegistry>,
    pub tools: Arc<crate::tools::ToolRegistry>,
    pub permission: Arc<crate::permission::PermissionManager>,
    pub questions: Arc<crate::question::QuestionManager>,
    pub mcp: Arc<crate::mcp::McpManager>,
    /// Default working directory (used when no directory header/param is present)
    pub default_dir: String,
    /// Additional CORS origins allowed (from --cors CLI flag)
    pub additional_cors: Vec<String>,
}

/// HTTP Basic Auth middleware.
///
/// If `AppState.server_password` is `Some`, every request must carry a valid
/// `Authorization: Basic <base64(username:password)>` header.  The username is
/// read from the `QUICKCODE_SERVER_USERNAME` env var (default `"quickcode"`).
///
/// The following paths are **exempt** from auth so that the TUI and OpenAPI
/// clients can always reach them without credentials:
/// - `/event`  – SSE stream consumed by the TUI
/// - `/doc`    – OpenAPI spec / discovery
async fn basic_auth_middleware(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;

    // If no password is configured, pass through unconditionally.
    let Some(ref required_password) = state.server_password else {
        return next.run(req).await;
    };

    // Paths exempt from authentication.
    let path = req.uri().path();
    if path == "/event" || path == "/doc" {
        return next.run(req).await;
    }

    // Expected username from env var (spec §9.3)
    let required_username = std::env::var("QUICKCODE_SERVER_USERNAME")
        .unwrap_or_else(|_| "quickcode".to_string());

    // Read the Authorization header.
    let auth_header = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());

    let authenticated = if let Some(auth_value) = auth_header {
        if let Some(encoded) = auth_value.strip_prefix("Basic ") {
            // Decode base64 → "username:password"
            use base64::Engine as _;
            if let Ok(decoded_bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) {
                if let Ok(decoded_str) = std::str::from_utf8(&decoded_bytes) {
                    // Split on the first colon only; password may contain colons.
                    if let Some(colon_pos) = decoded_str.find(':') {
                        let username = &decoded_str[..colon_pos];
                        let password = &decoded_str[colon_pos + 1..];
                        username == required_username.as_str()
                            && password == required_password.as_str()
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    if authenticated {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                "Basic realm=\"quickcode\"",
            )],
            "Unauthorized",
        )
            .into_response()
    }
}

pub async fn create_router(state: Arc<AppState>) -> Router {
    let additional_cors = state.additional_cors.clone();
    Router::new()
        // Auth routes
        .route(
            "/auth/:provider_id",
            put(routes::auth::put_auth).delete(routes::auth::delete_auth),
        )
        // Project routes
        .route("/project", get(routes::project::list_projects))
        .route(
            "/project/current",
            get(routes::project::get_current_project),
        )
        .route("/project/git/init", post(routes::project::git_init))
        .route("/project/init", post(routes::project::init_project))
        .route(
            "/project/:project_id",
            patch(routes::project::update_project),
        )
        // Session routes
        .route(
            "/session",
            get(routes::session::list_sessions).post(routes::session::create_session),
        )
        .route(
            "/session/:id",
            get(routes::session::get_session)
                .delete(routes::session::delete_session)
                .patch(routes::session::update_session),
        )
        .route(
            "/session/:id/share",
            post(routes::session::share_session),
        )
        .route(
            "/session/:id/compact",
            post(routes::session::compact_session),
        )
        .route("/session/:id/abort", post(routes::session::abort_session))
        .route(
            "/session/:id/message",
            get(routes::session::list_messages),
        )
        .route("/session/:id/chat", post(routes::session::chat))
        .route(
            "/session/:id/fork",
            post(routes::session::fork_session),
        )
        .route(
            "/session/:id/revert",
            post(routes::session::revert_session),
        )
        .route(
            "/session/:id/stats",
            get(routes::session::get_session_stats),
        )
        // Permission routes
        .route(
            "/permission",
            get(routes::permission::list_permissions)
                .post(routes::permission::add_permission),
        )
        .route(
            "/permission/request",
            get(routes::permission::list_requests),
        )
        .route(
            "/permission/request/:id",
            post(routes::permission::respond_request),
        )
        .route(
            "/permission/:id",
            delete(routes::permission::delete_permission),
        )
        // Provider routes
        .route("/provider", get(routes::provider::list_providers))
        .route(
            "/provider/:id/models",
            get(routes::provider::get_models),
        )
        .route(
            "/provider/:id/validate",
            post(routes::provider::validate_provider),
        )
        // Config
        .route("/config", get(routes::config::get_config).patch(routes::config::patch_config).delete(routes::config::delete_config))
        // Agent
        .route("/agent", get(routes::agent::list_agents))
        .route("/agent/:name", patch(routes::agent::update_agent))
        // Command
        .route("/command", get(routes::command::list_commands))
        // Skill
        .route("/skill", get(routes::skill::list_skills))
        // Question
        .route("/question", get(routes::question::list_questions))
        .route(
            "/question/:id",
            post(routes::question::answer_question),
        )
        // Events SSE
        .route("/event", get(routes::event::sse_events))
        // Events WebSocket
        .route("/ws", get(routes::ws::ws_events))
        // Path info
        .route("/path", get(routes::path_info::get_path))
        // VCS
        .route("/vcs", get(routes::vcs::get_vcs))
        .route("/vcs/diff", get(routes::vcs::get_diff))
        // LSP
        .route("/lsp", get(routes::lsp::list_lsp))
        // Instance
        .route(
            "/instance/dispose",
            post(routes::instance::dispose_instance),
        )
        // Tasks
        .route("/tasks", get(routes::tasks::list_tasks))
        // Log
        .route("/log", post(routes::log::post_log))
        // OpenAPI spec
        .route(
            "/doc",
            get(|| async {
                axum::Json(serde_json::json!({
                    "openapi": "3.1.1",
                    "info": { "title": "quickcode API", "version": "0.1.0" },
                    "paths": {}
                }))
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            basic_auth_middleware,
        ))
        .layer(build_cors_layer(&additional_cors))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt; // for `oneshot`

    async fn make_test_app() -> (Router, tempfile::TempDir) {
        let tmp_dir = tempfile::tempdir().unwrap();
        let db_path = tmp_dir.path().join("test.db");
        let db = crate::storage::init_db(&db_path).await.unwrap();
        let bus = Arc::new(crate::bus::Bus::new());
        let config = Arc::new(tokio::sync::RwLock::new(crate::config::Config::default()));
        let config_snap = config.read().await.clone();
        let providers = Arc::new(crate::provider::ProviderRegistry::new(&config_snap));
        let agents = Arc::new(crate::agents::AgentRegistry::new(&config_snap));
        let tools = Arc::new(crate::tools::ToolRegistry::new());
        let permission = Arc::new(crate::permission::PermissionManager::new(bus.clone()));
        let instances = Arc::new(crate::instance::InstanceRegistry::new());
        let questions = Arc::new(crate::question::QuestionManager::new());
        let mcp = Arc::new(crate::mcp::McpManager::new_empty());

        let state = Arc::new(AppState {
            db,
            bus,
            instances,
            config,
            server_password: None,
            providers,
            agents,
            tools,
            permission,
            default_dir: "/tmp".into(),
            additional_cors: vec![],
            questions,
            mcp,
        });

        let router = create_router(state).await;
        (router, tmp_dir)
    }

    #[tokio::test]
    async fn test_get_config_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/config")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_sessions_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/session")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_providers_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/provider")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_get_nonexistent_session_returns_404() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/session/nonexistent_id")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_create_session() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title": "Test Session"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_delete_session() {
        let (app, _tmp) = make_test_app().await;
        // First create a session
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Delete Me"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(create_resp.into_body(), usize::MAX).await.unwrap();
        let session: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let id = session["id"].as_str().unwrap().to_string();

        // Now delete it
        let delete_resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/session/{}", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(delete_resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_update_session_title() {
        let (app, _tmp) = make_test_app().await;
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Original Title"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(create_resp.into_body(), usize::MAX).await.unwrap();
        let session: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let id = session["id"].as_str().unwrap().to_string();

        let update_resp = app
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/session/{}", id))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Updated Title"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(update_resp.status(), StatusCode::OK);
        let bytes2 = axum::body::to_bytes(update_resp.into_body(), usize::MAX).await.unwrap();
        let updated: serde_json::Value = serde_json::from_slice(&bytes2).unwrap();
        assert_eq!(updated["title"].as_str().unwrap(), "Updated Title");
    }

    #[tokio::test]
    async fn test_list_messages_empty() {
        let (app, _tmp) = make_test_app().await;
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Msg Test"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(create_resp.into_body(), usize::MAX).await.unwrap();
        let session: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let id = session["id"].as_str().unwrap().to_string();

        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/session/{}/message", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes2 = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let msgs: serde_json::Value = serde_json::from_slice(&bytes2).unwrap();
        assert!(msgs.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_session_stats() {
        let (app, _tmp) = make_test_app().await;
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/session")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Stats Test"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(create_resp.into_body(), usize::MAX).await.unwrap();
        let session: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let id = session["id"].as_str().unwrap().to_string();

        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/session/{}/stats", id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_agents_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/agent")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let agents: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(agents.as_array().is_some());
    }

    #[tokio::test]
    async fn test_patch_agent_model() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/agent/build")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"model":"anthropic/claude-3-5-sonnet-20241022"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_permissions_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/permission")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_tasks_returns_14() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/tasks")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let tasks: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(tasks.as_array().unwrap().len(), 14);
    }

    #[tokio::test]
    async fn test_get_path_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/path")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_questions_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/question")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_skills_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/skill")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_list_commands_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/command")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_patch_config_model() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/config")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"model":"anthropic/claude-3-5-sonnet-20241022"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_get_vcs_returns_200() {
        let (app, _tmp) = make_test_app().await;
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/vcs")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // VCS may return 200 or 404 depending on whether the tmp dir is a git repo
        // Just verify it does not panic (any 2xx or 4xx is fine)
        assert!(response.status().is_client_error() || response.status().is_success());
    }
}

fn build_cors_layer(additional_origins: &[String]) -> tower_http::cors::CorsLayer {
    use http::HeaderValue;
    use tower_http::cors::{AllowOrigin, Any, CorsLayer};

    // Pre-parse the additional origins into HeaderValues so the closure can
    // own them without borrowing `additional_origins`.
    let extra: Vec<String> = additional_origins.to_vec();

    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            let s = origin.to_str().unwrap_or("");
            if s.starts_with("http://localhost:")
                || s.starts_with("http://127.0.0.1:")
                || s == "tauri://localhost"
                || s == "http://tauri.localhost"
                || s == "https://tauri.localhost"
                || s.ends_with(".quickcode.ai")
            {
                return true;
            }
            extra.iter().any(|allowed| allowed == s)
        }))
        .allow_methods(Any)
        .allow_headers(Any)
        .allow_credentials(false)
}

/// Start the HTTP server, trying port 4096 first then random.
pub async fn start_server(
    state: Arc<AppState>,
    port: Option<u16>,
) -> Result<(tokio::task::JoinHandle<()>, u16), Box<dyn std::error::Error>> {
    let port = port.unwrap_or(4096);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));

    let router = create_router(state).await;

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(_) => {
            let fallback = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
            tokio::net::TcpListener::bind(fallback).await?
        }
    };

    let actual_port = listener.local_addr()?.port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    Ok((handle, actual_port))
}

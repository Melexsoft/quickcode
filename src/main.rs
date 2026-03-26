use clap::{Parser, Subcommand};
use std::sync::Arc;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

mod agents;
mod bus;
mod config;
mod errors;
mod instance;
mod lsp;
mod mcp;
mod models;
mod permission;
mod plugin;
mod provider;
mod question;
mod server;
mod session;
mod snapshot;
mod storage;
mod tools;
mod tui;
mod vcs;

#[derive(Parser, Debug)]
#[command(name = "quickcode", about = "AI-powered coding agent", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Working directory (defaults to current directory)
    #[arg(short, long, global = true)]
    dir: Option<String>,

    /// Port for the HTTP server
    #[arg(short, long, default_value = "4096", global = true)]
    port: u16,

    /// Log level (trace, debug, info, warn, error)
    #[arg(long, default_value = "info", global = true)]
    log_level: String,

    /// Additional CORS origins
    #[arg(long, global = true)]
    cors: Vec<String>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Start in TUI mode (default)
    Run,
    /// Start HTTP server only (headless mode)
    Serve,
    /// Start in web mode (proxy to browser UI)
    Web,
    /// Start as an MCP server (serves quickcode tools over stdio)
    McpServer,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Load .env if present
    let _ = dotenvy::dotenv();

    let cli = Cli::parse();

    // Set up logging
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(&cli.log_level)),
        )
        .init();

    // Determine working directory
    let working_dir = match &cli.dir {
        Some(d) => std::fs::canonicalize(d)
            .unwrap_or_else(|_| std::path::PathBuf::from(d))
            .to_string_lossy()
            .to_string(),
        None => std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .to_string_lossy()
            .to_string(),
    };

    info!("Starting quickcode in directory: {}", working_dir);

    // Determine data directory ($QUICKCODE_HOME or ~/.local/share/quickcode)
    let home_dir = std::env::var("QUICKCODE_HOME").unwrap_or_else(|_| {
        dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("quickcode")
            .to_string_lossy()
            .to_string()
    });
    let db_path = std::path::Path::new(&home_dir).join("quickcode.db");

    // Initialize database
    let db = storage::init_db(&db_path).await?;

    // Initialize model catalog (load from cache, refresh in background)
    provider::models_cache::init_model_cache(std::path::Path::new(&home_dir)).await;

    // Load configuration
    let config = config::load_config(std::path::Path::new(&working_dir))
        .unwrap_or_else(|e| {
            warn!("Failed to load config: {}", e);
            config::Config::default()
        });
    let config = Arc::new(tokio::sync::RwLock::new(config));

    // Initialize the event bus
    let bus = Arc::new(bus::Bus::new());

    // Initialize registries
    let config_snapshot = config.read().await.clone();
    let providers = Arc::new(provider::ProviderRegistry::new(&config_snapshot));
    let agents_registry = Arc::new(agents::AgentRegistry::new(&config_snapshot));

    // Initialize MCP manager
    let mcp_manager = Arc::new(mcp::McpManager::new(&config_snapshot).await);

    // Build ToolRegistry, then bridge MCP tools into it
    let mut tools_registry_inner = tools::ToolRegistry::new();
    mcp_manager.register_tools_in_registry(&mut tools_registry_inner, Arc::clone(&mcp_manager));

    // Load user plugins from $QUICKCODE_HOME/plugin/
    plugin::load_plugins(&home_dir, &mut tools_registry_inner).await;

    let tools_registry = Arc::new(tools_registry_inner);

    // Initialize permission manager
    let permission_manager = Arc::new(permission::PermissionManager::new(bus.clone()));

    // Initialize question manager
    let question_manager = Arc::new(question::QuestionManager::new());

    // Initialize instance registry
    let instances = Arc::new(instance::InstanceRegistry::new());

    // Build MCP server (used by McpServer subcommand)
    let mcp_server = Arc::new(mcp::McpServer::with_session_support(
        Arc::clone(&tools_registry),
        db.clone(),
        bus.clone(),
        permission_manager.clone(),
        question_manager.clone(),
        providers.clone(),
        agents_registry.clone(),
    ));

    // Build app state for the server
    let app_state = Arc::new(server::AppState {
        db: db.clone(),
        bus: bus.clone(),
        instances: instances.clone(),
        config: config.clone(),
        server_password: std::env::var("QUICKCODE_SERVER_PASSWORD").ok(),
        providers: providers.clone(),
        agents: agents_registry.clone(),
        tools: tools_registry.clone(),
        permission: permission_manager.clone(),
        questions: question_manager.clone(),
        mcp: mcp_manager.clone(),
        default_dir: working_dir.clone(),
        additional_cors: cli.cors.clone(),
    });

    // Start HTTP server
    let (server_handle, actual_port) = server::start_server(app_state.clone(), Some(cli.port))
        .await
        .map_err(|e| anyhow::anyhow!("Failed to start server: {}", e))?;

    let server_url = format!("http://127.0.0.1:{}", actual_port);
    info!("Server listening on {}", server_url);

    // Hot-reload skills when files in $QUICKCODE_HOME/skill/ change
    {
        let skill_dir = format!("{}/skill", home_dir);
        let skill_path = std::path::PathBuf::from(&skill_dir);
        if skill_path.exists() {
            let bus_clone = bus.clone();
            tokio::spawn(async move {
                use notify::{Event, RecursiveMode, Watcher, recommended_watcher};

                let (tx, mut rx) = tokio::sync::mpsc::channel::<notify::Result<Event>>(32);

                let tx_blocking = tx.clone();
                let mut watcher = match recommended_watcher(move |res| {
                    let _ = tx_blocking.blocking_send(res);
                }) {
                    Ok(w) => w,
                    Err(e) => {
                        tracing::warn!("Failed to create skill directory watcher: {}", e);
                        return;
                    }
                };

                if let Err(e) = watcher.watch(&skill_path, RecursiveMode::NonRecursive) {
                    tracing::warn!("Failed to watch skill directory {}: {}", skill_path.display(), e);
                    return;
                }

                tracing::info!("Watching skill directory for changes: {}", skill_path.display());
                let mut last_reload = std::time::Instant::now();

                while let Some(event) = rx.recv().await {
                    match event {
                        Ok(_) => {
                            // Debounce: only reload if 500ms have passed since last reload
                            let now = std::time::Instant::now();
                            if now.duration_since(last_reload).as_millis() > 500 {
                                last_reload = now;
                                tracing::info!("Skill directory changed, publishing SkillsReloaded");
                                bus_clone.publish(crate::bus::BusEvent::SkillsReloaded);
                            }
                        }
                        Err(e) => {
                            tracing::warn!("Skill watcher error: {}", e);
                        }
                    }
                }
            });
        }
    }

    // Dispatch to mode
    match cli.command.unwrap_or(Commands::Run) {
        Commands::McpServer => {
            // Serve quickcode tools over stdio as an MCP server
            server_handle.abort();
            mcp_server.serve_stdio().await;
            return Ok(());
        }
        Commands::Run => {
            // TUI mode: start the terminal UI
            println!("quickcode started. Server at {}", server_url);
            println!("Starting TUI...");

            // Initialize the instance for the working directory
            let _instance = instances
                .get_or_create(&working_dir, db.clone())
                .await
                .map_err(|e| anyhow::anyhow!("Failed to initialize instance: {}", e))?;

            // Run TUI
            tui::run_tui(server_url, permission_manager.clone())
                .await
                .map_err(|e| anyhow::anyhow!("TUI error: {}", e))?;
        }
        Commands::Serve => {
            // Headless server mode
            println!("quickcode server running at {}", server_url);
            println!("Press Ctrl+C to stop.");
            tokio::signal::ctrl_c().await?;
        }
        Commands::Web => {
            // Web mode — serve and open browser
            println!("quickcode web mode at {}", server_url);
            println!("Press Ctrl+C to stop.");
            tokio::signal::ctrl_c().await?;
        }
    }

    // Graceful shutdown
    server_handle.abort();
    info!("quickcode stopped.");

    Ok(())
}

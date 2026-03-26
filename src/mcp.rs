use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use dashmap::DashMap;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::errors::QuickcodeError;

// ---------------------------------------------------------------------------
// McpTool
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub schema: serde_json::Value,
}

// ---------------------------------------------------------------------------
// McpClient
// ---------------------------------------------------------------------------

pub struct McpClient {
    pub name: String,
    pub tools: Vec<McpTool>,
    sender: tokio::sync::mpsc::UnboundedSender<String>,
    pending: Arc<DashMap<u64, tokio::sync::oneshot::Sender<serde_json::Value>>>,
    next_id: AtomicU64,
}

impl McpClient {
    /// Spawn an MCP server process and perform initialization + tools discovery.
    pub async fn new(
        server_name: &str,
        config: &crate::config::McpServerConfig,
    ) -> Result<Self, QuickcodeError> {
        // Build command: first element of config.command is the binary
        let command_parts = &config.command;
        if command_parts.is_empty() {
            return Err(QuickcodeError::Other(anyhow::anyhow!(
                "MCP server '{}' has empty command",
                server_name
            )));
        }

        let binary = &command_parts[0];
        let cmd_args: Vec<&str> = command_parts[1..].iter().map(|s| s.as_str()).collect();

        // Append additional args from config
        let extra_args: Vec<String> = config.args.clone().unwrap_or_default();
        let extra_refs: Vec<&str> = extra_args.iter().map(|s| s.as_str()).collect();
        let all_args: Vec<&str> = cmd_args.into_iter().chain(extra_refs.into_iter()).collect();

        let mut cmd = tokio::process::Command::new(binary);
        cmd.args(&all_args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());

        // Apply environment variables
        if let Some(env_map) = &config.env {
            for (k, v) in env_map {
                cmd.env(k, v);
            }
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(QuickcodeError::Other(anyhow::anyhow!(
                    "MCP server binary '{}' not found. Please install it.",
                    binary
                )));
            }
            Err(e) => return Err(QuickcodeError::Io(e)),
        };

        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let pending: Arc<DashMap<u64, tokio::sync::oneshot::Sender<serde_json::Value>>> =
            Arc::new(DashMap::new());

        // Writer task
        let mut stdin_writer = tokio::io::BufWriter::new(stdin);
        tokio::spawn(async move {
            let mut rx = rx;
            while let Some(line) = rx.recv().await {
                let msg = format!("{}\n", line);
                if stdin_writer.write_all(msg.as_bytes()).await.is_err() {
                    break;
                }
                let _ = stdin_writer.flush().await;
            }
        });

        // Reader task
        let pending_reader = Arc::clone(&pending);
        tokio::spawn(async move {
            let reader = BufReader::new(stdout);
            let mut lines = reader.lines();

            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                            if let Some(id_val) = val.get("id") {
                                let id = if let Some(n) = id_val.as_u64() {
                                    Some(n)
                                } else if let Some(s) = id_val.as_str() {
                                    s.parse::<u64>().ok()
                                } else {
                                    None
                                };
                                if let Some(id) = id {
                                    if let Some((_, sender)) = pending_reader.remove(&id) {
                                        let result = val
                                            .get("result")
                                            .cloned()
                                            .unwrap_or(serde_json::Value::Null);
                                        let _ = sender.send(result);
                                    }
                                }
                            }
                        }
                    }
                    _ => break,
                }
            }
        });

        let client = McpClient {
            name: server_name.to_string(),
            tools: Vec::new(),
            sender: tx,
            pending,
            next_id: AtomicU64::new(1),
        };

        // Send initialize
        let _init = client
            .send_request(
                "initialize",
                serde_json::json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {
                        "name": "quickcode",
                        "version": "0.1.0"
                    }
                }),
            )
            .await
            .unwrap_or(serde_json::Value::Null);

        // Send initialized notification
        let notif = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });
        let notif_str = serde_json::to_string(&notif).unwrap_or_default();
        let _ = client.sender.send(notif_str);

        // Discover tools
        let tools_result = client
            .send_request("tools/list", serde_json::json!({}))
            .await
            .unwrap_or(serde_json::Value::Null);

        let tools = parse_tools(&tools_result);

        Ok(McpClient {
            name: client.name,
            tools,
            sender: client.sender,
            pending: client.pending,
            next_id: AtomicU64::new(client.next_id.load(Ordering::SeqCst)),
        })
    }

    /// Send a JSON-RPC 2.0 request (newline-delimited, no Content-Length header).
    async fn send_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, QuickcodeError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let content = serde_json::to_string(&msg)?;

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.insert(id, tx);

        self.sender
            .send(content)
            .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("MCP send error: {}", e)))?;

        let result = tokio::time::timeout(std::time::Duration::from_secs(15), rx)
            .await
            .map_err(|_| {
                QuickcodeError::Other(anyhow::anyhow!("MCP request timed out: {}", method))
            })?
            .map_err(|_| {
                QuickcodeError::Other(anyhow::anyhow!("MCP response channel closed"))
            })?;

        Ok(result)
    }

    /// Call a tool by name with the given arguments.
    pub async fn call_tool(
        &self,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<String, QuickcodeError> {
        let result = self
            .send_request(
                "tools/call",
                serde_json::json!({
                    "name": tool_name,
                    "arguments": args
                }),
            )
            .await?;

        // Extract text content from the result
        if let Some(content) = result.get("content") {
            if let Some(arr) = content.as_array() {
                let text_parts: Vec<String> = arr
                    .iter()
                    .filter_map(|item| {
                        if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                            item.get("text").and_then(|t| t.as_str()).map(|s| s.to_string())
                        } else {
                            None
                        }
                    })
                    .collect();
                return Ok(text_parts.join("\n"));
            }
        }

        Ok(serde_json::to_string(&result).unwrap_or_default())
    }
}

/// Parse the tools/list response into a Vec<McpTool>.
fn parse_tools(result: &serde_json::Value) -> Vec<McpTool> {
    let tools_arr = match result.get("tools").and_then(|t| t.as_array()) {
        Some(arr) => arr,
        None => return Vec::new(),
    };

    tools_arr
        .iter()
        .filter_map(|tool| {
            let name = tool.get("name")?.as_str()?.to_string();
            let description = tool
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .to_string();
            let schema = tool
                .get("inputSchema")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            Some(McpTool {
                name,
                description,
                schema,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// McpManager
// ---------------------------------------------------------------------------

pub struct McpManager {
    clients: Vec<McpClient>,
}

impl McpManager {
    /// Create an empty manager with no clients (useful for tests).
    pub fn new_empty() -> Self {
        McpManager { clients: vec![] }
    }

    pub async fn new(config: &crate::config::Config) -> Self {
        let mut clients = Vec::new();

        if let Some(mcp_servers) = &config.mcp {
            for (name, server_config) in mcp_servers {
                match McpClient::new(name, server_config).await {
                    Ok(client) => {
                        tracing::info!("MCP server '{}' started with {} tools", name, client.tools.len());
                        clients.push(client);
                    }
                    Err(e) => {
                        tracing::warn!("Failed to start MCP server '{}': {}", name, e);
                    }
                }
            }
        }

        McpManager { clients }
    }

    /// List all tools from all MCP clients.
    pub fn tools(&self) -> Vec<&McpTool> {
        self.clients.iter().flat_map(|c| c.tools.iter()).collect()
    }

    /// Call a tool by name. Searches all clients for one that has the tool.
    pub async fn call_tool(
        &self,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<String, QuickcodeError> {
        for client in &self.clients {
            if client.tools.iter().any(|t| t.name == tool_name) {
                return client.call_tool(tool_name, args).await;
            }
        }
        Err(QuickcodeError::Other(anyhow::anyhow!(
            "MCP tool '{}' not found in any connected server",
            tool_name
        )))
    }

    /// Register all MCP tools into a ToolRegistry as dynamic tool wrappers.
    pub fn register_tools_in_registry(
        &self,
        registry: &mut crate::tools::ToolRegistry,
        manager: Arc<McpManager>,
    ) {
        for client in &self.clients {
            for tool in &client.tools {
                registry.register_pub(Arc::new(McpDynamicTool {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    schema: tool.schema.clone(),
                    manager: Arc::clone(&manager),
                }));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// McpDynamicTool — bridges an MCP tool into the ToolRegistry
// ---------------------------------------------------------------------------

pub struct McpDynamicTool {
    name: String,
    description: String,
    schema: serde_json::Value,
    manager: Arc<McpManager>,
}

#[async_trait::async_trait]
impl crate::tools::Tool for McpDynamicTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.schema.clone()
    }

    async fn execute(
        &self,
        args: serde_json::Value,
        _ctx: &crate::tools::ToolContext,
    ) -> std::result::Result<crate::tools::ToolOutput, QuickcodeError> {
        let result = self.manager.call_tool(&self.name, args).await?;
        Ok(crate::tools::ToolOutput::text(result))
    }
}

// ---------------------------------------------------------------------------
// McpServer — exposes quickcode tools as an MCP server over stdio
// ---------------------------------------------------------------------------

pub struct McpServer {
    tools: Arc<crate::tools::ToolRegistry>,
    db: Option<Arc<sqlx::SqlitePool>>,
    bus: Option<Arc<crate::bus::Bus>>,
    permission: Option<Arc<crate::permission::PermissionManager>>,
    questions: Option<Arc<crate::question::QuestionManager>>,
    providers: Option<Arc<crate::provider::ProviderRegistry>>,
    agents: Option<Arc<crate::agents::AgentRegistry>>,
}

impl McpServer {
    pub fn new(tools: Arc<crate::tools::ToolRegistry>) -> Self {
        McpServer { tools, db: None, bus: None, permission: None, questions: None, providers: None, agents: None }
    }

    pub fn with_session_support(
        tools: Arc<crate::tools::ToolRegistry>,
        db: Arc<sqlx::SqlitePool>,
        bus: Arc<crate::bus::Bus>,
        permission: Arc<crate::permission::PermissionManager>,
        questions: Arc<crate::question::QuestionManager>,
        providers: Arc<crate::provider::ProviderRegistry>,
        agents: Arc<crate::agents::AgentRegistry>,
    ) -> Self {
        McpServer {
            tools,
            db: Some(db),
            bus: Some(bus),
            permission: Some(permission),
            questions: Some(questions),
            providers: Some(providers),
            agents: Some(agents),
        }
    }

    /// Handle a single MCP JSON-RPC request and return the response.
    pub async fn handle_request(&self, request: serde_json::Value) -> serde_json::Value {
        let method = request["method"].as_str().unwrap_or("");
        let id = request["id"].clone();
        match method {
            "initialize" => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "quickcode",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "tools/list" => {
                let tools: Vec<_> = self.tools.list().iter().map(|t| serde_json::json!({
                    "name": t.name(),
                    "description": t.description(),
                    "inputSchema": t.parameters_schema()
                })).collect();
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tools": tools }
                })
            }
            "tools/call" => {
                let name = request["params"]["name"].as_str().unwrap_or("").to_string();
                let args = request["params"]["arguments"].clone();
                match self.tools.get(&name) {
                    None => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": format!("Tool '{}' not found", name) }
                    }),
                    Some(_) => {
                        // Build a minimal ToolContext — use ephemeral IDs
                        let ctx_result = self.build_tool_context();
                        match ctx_result {
                            Err(e) => serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": format!("MCP context error: {}", e) }],
                                    "isError": true
                                }
                            }),
                            Ok(ctx) => {
                                // Execute synchronously by blocking (we're already in async context)
                                let tool = self.tools.get(&name).unwrap();
                                match tool.execute(args, &ctx).await {
                                    Ok(output) => {
                                        let text = output.output;
                                        serde_json::json!({
                                            "jsonrpc": "2.0",
                                            "id": id,
                                            "result": {
                                                "content": [{ "type": "text", "text": text }],
                                                "isError": false
                                            }
                                        })
                                    }
                                    Err(e) => serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "content": [{ "type": "text", "text": format!("Tool error: {}", e) }],
                                            "isError": true
                                        }
                                    }),
                                }
                            }
                        }
                    }
                }
            }
            _ => serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "Method not found" }
            }),
        }
    }

    fn build_tool_context(&self) -> Result<crate::tools::ToolContext, crate::errors::QuickcodeError> {
        let db = self.db.clone().ok_or_else(|| {
            crate::errors::QuickcodeError::Other(anyhow::anyhow!("MCP server has no DB context"))
        })?;
        let bus = self.bus.clone().ok_or_else(|| {
            crate::errors::QuickcodeError::Other(anyhow::anyhow!("MCP server has no bus context"))
        })?;
        let permission = self.permission.clone().ok_or_else(|| {
            crate::errors::QuickcodeError::Other(anyhow::anyhow!("MCP server has no permission manager"))
        })?;
        let questions = self.questions.clone().ok_or_else(|| {
            crate::errors::QuickcodeError::Other(anyhow::anyhow!("MCP server has no question manager"))
        })?;
        let providers = self.providers.clone().ok_or_else(|| {
            crate::errors::QuickcodeError::Other(anyhow::anyhow!("MCP server has no provider registry"))
        })?;
        let agents = self.agents.clone().ok_or_else(|| {
            crate::errors::QuickcodeError::Other(anyhow::anyhow!("MCP server has no agent registry"))
        })?;

        let cancel = tokio_util::sync::CancellationToken::new();
        let worktree = std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .to_string_lossy()
            .to_string();
        let project_id = crate::models::ProjectId::from_directory(
            std::path::Path::new(&worktree),
        );

        Ok(crate::tools::ToolContext {
            session_id: crate::models::SessionId::new(),
            message_id: crate::models::MessageId::new(),
            call_id: ulid::Ulid::new().to_string(),
            cancel,
            instance_dir: worktree.clone(),
            worktree,
            project_id,
            permission,
            permission_rules: vec![],
            db,
            bus,
            questions,
            providers,
            agents,
            lsp: None,
        })
    }

    /// Start serving over stdio (for use as an MCP server binary).
    pub async fn serve_stdio(self: Arc<Self>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let stdin = tokio::io::stdin();
        let mut stdout = tokio::io::stdout();
        let mut reader = BufReader::new(stdin);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(req) = serde_json::from_str::<serde_json::Value>(trimmed) {
                let resp = self.handle_request(req).await;
                let _ = stdout
                    .write_all(format!("{}\n", resp).as_bytes())
                    .await;
                let _ = stdout.flush().await;
            }
        }
    }
}

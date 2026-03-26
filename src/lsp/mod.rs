use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::RwLock;

use dashmap::DashMap;

use crate::errors::*;

// ---------------------------------------------------------------------------
// LspStatus
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LspStatus {
    pub language: String,
    pub command: String,
    pub running: bool,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Default server map
// ---------------------------------------------------------------------------

/// Returns a mapping of language identifier → LSP server launch command.
pub fn default_lsp_servers() -> HashMap<&'static str, &'static str> {
    let mut m = HashMap::new();
    m.insert("typescript", "typescript-language-server --stdio");
    m.insert("javascript", "typescript-language-server --stdio");
    m.insert("python", "pylsp");
    m.insert("rust", "rust-analyzer");
    m.insert("go", "gopls");
    m.insert("java", "jdtls");
    m.insert("c", "clangd");
    m.insert("cpp", "clangd");
    m
}

// ---------------------------------------------------------------------------
// Language server detection by file extension
// ---------------------------------------------------------------------------

fn language_server_for_ext(ext: &str) -> Option<(&'static str, &'static [&'static str])> {
    match ext {
        "rs" => Some(("rust-analyzer", &[])),
        "ts" | "tsx" | "js" | "jsx" => Some(("typescript-language-server", &["--stdio"])),
        "py" => Some(("pylsp", &[])),
        "go" => Some(("gopls", &[])),
        _ => None,
    }
}

fn ext_to_language(ext: &str) -> &'static str {
    match ext {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" => "javascript",
        "py" => "python",
        "go" => "go",
        _ => "unknown",
    }
}

// ---------------------------------------------------------------------------
// LspClient
// ---------------------------------------------------------------------------

pub struct LspClient {
    pub language: String,
    pub command: String,
    pub status: LspStatus,
    next_id: Arc<AtomicU64>,
    sender: tokio::sync::mpsc::UnboundedSender<String>,
    pending: Arc<DashMap<u64, tokio::sync::oneshot::Sender<serde_json::Value>>>,
    /// Diagnostics received via `textDocument/publishDiagnostics` notifications.
    /// Keyed by file URI.
    diagnostics: Arc<DashMap<String, Vec<serde_json::Value>>>,
}

impl LspClient {
    /// Spawn a language server process and initialize the JSON-RPC connection.
    pub async fn new(
        worktree: &str,
        ext: &str,
    ) -> Result<Self> {
        let (binary, args) = language_server_for_ext(ext)
            .ok_or_else(|| QuickcodeError::Other(anyhow::anyhow!(
                "No language server configured for extension: {}",
                ext
            )))?;

        let language = ext_to_language(ext).to_string();
        let command_str = format!("{} {}", binary, args.join(" "));

        let mut cmd = tokio::process::Command::new(binary);
        cmd.args(args)
            .current_dir(worktree)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(QuickcodeError::Other(anyhow::anyhow!(
                    "Language server '{}' not found. Please install it and ensure it is on PATH.",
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
        let diagnostics: Arc<DashMap<String, Vec<serde_json::Value>>> = Arc::new(DashMap::new());

        // Writer task: receives framed messages and writes to stdin
        let mut stdin_writer = tokio::io::BufWriter::new(stdin);
        tokio::spawn(async move {
            let mut rx = rx;
            while let Some(frame) = rx.recv().await {
                if stdin_writer.write_all(frame.as_bytes()).await.is_err() {
                    break;
                }
                let _ = stdin_writer.flush().await;
            }
        });

        // Reader task: reads LSP messages from stdout, dispatches to pending
        // and stores publishDiagnostics notifications.
        let pending_reader = Arc::clone(&pending);
        let diagnostics_reader = Arc::clone(&diagnostics);
        tokio::spawn(async move {
            let reader = BufReader::new(stdout);
            let mut lines = reader.lines();
            let mut content_length: Option<usize> = None;

            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            // Blank line → body follows
                            if let Some(_len) = content_length.take() {
                                match lines.next_line().await {
                                    Ok(Some(body)) => {
                                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body) {
                                            // Response: has "id" field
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
                                                        let result = val.get("result")
                                                            .cloned()
                                                            .unwrap_or(serde_json::Value::Null);
                                                        let _ = sender.send(result);
                                                    }
                                                }
                                            }
                                            // Notification: textDocument/publishDiagnostics
                                            if val.get("method").and_then(|m| m.as_str()) == Some("textDocument/publishDiagnostics") {
                                                if let Some(params) = val.get("params") {
                                                    if let (Some(uri), Some(diags)) = (
                                                        params.get("uri").and_then(|u| u.as_str()),
                                                        params.get("diagnostics").and_then(|d| d.as_array()),
                                                    ) {
                                                        diagnostics_reader.insert(uri.to_string(), diags.clone());
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    _ => break,
                                }
                            }
                        } else if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                            if let Ok(n) = rest.trim().parse::<usize>() {
                                content_length = Some(n);
                            }
                        }
                        // Other headers (e.g. Content-Type) are silently ignored
                    }
                    _ => break,
                }
            }
        });

        let client = LspClient {
            language: language.clone(),
            command: command_str.clone(),
            status: LspStatus {
                language: language.clone(),
                command: command_str,
                running: true,
                error: None,
            },
            next_id: Arc::new(AtomicU64::new(1)),
            sender: tx,
            pending,
            diagnostics,
        };

        // Send initialize request
        let worktree_uri = format!("file://{}", worktree);
        let init_result = client.send_request(
            "initialize",
            serde_json::json!({
                "processId": std::process::id(),
                "rootUri": worktree_uri,
                "capabilities": {
                    "textDocument": {
                        "hover": { "contentFormat": ["plaintext"] },
                        "definition": {},
                        "references": {},
                        "documentSymbol": {},
                        "implementation": {}
                    },
                    "workspace": {
                        "symbol": {}
                    }
                }
            }),
        ).await;

        // Send initialized notification (fire-and-forget)
        if init_result.is_ok() {
            let notif = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "initialized",
                "params": {}
            });
            let content = serde_json::to_string(&notif).unwrap_or_default();
            let frame = format!("Content-Length: {}\r\n\r\n{}", content.len(), content);
            let _ = client.sender.send(frame);
        }

        Ok(client)
    }

    /// Send a JSON-RPC request and await the response.
    async fn send_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let content = serde_json::to_string(&msg)?;
        let frame = format!("Content-Length: {}\r\n\r\n{}", content.len(), content);

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.insert(id, tx);

        self.sender
            .send(frame)
            .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("LSP send error: {}", e)))?;

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            rx,
        )
        .await
        .map_err(|_| QuickcodeError::Other(anyhow::anyhow!("LSP request timed out: {}", method)))?
        .map_err(|_| QuickcodeError::Other(anyhow::anyhow!("LSP response channel closed")))?;

        Ok(result)
    }

    /// Send `textDocument/didOpen` notification so the server starts tracking the file.
    pub fn notify_open(&self, file_path: &str, language_id: &str, content: &str) {
        let uri = format!("file://{}", file_path);
        let notif = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": language_id,
                    "version": 1,
                    "text": content
                }
            }
        });
        let content_str = serde_json::to_string(&notif).unwrap_or_default();
        let frame = format!("Content-Length: {}\r\n\r\n{}", content_str.len(), content_str);
        let _ = self.sender.send(frame);
    }

    /// Return stored diagnostics for a file URI (populated via publishDiagnostics notifications).
    pub fn get_stored_diagnostics(&self, file_path: &str) -> Vec<serde_json::Value> {
        let uri = format!("file://{}", file_path);
        self.diagnostics.get(&uri).map(|d| d.clone()).unwrap_or_default()
    }

    async fn go_to_definition(&self, file: &str, line: u32, col: u32) -> Result<LspResult> {
        let uri = format!("file://{}", file);
        let result = self.send_request(
            "textDocument/definition",
            serde_json::json!({
                "textDocument": { "uri": uri },
                "position": { "line": line.saturating_sub(1), "character": col.saturating_sub(1) }
            }),
        ).await?;
        Ok(LspResult { data: result })
    }

    async fn find_references(&self, file: &str, line: u32, col: u32) -> Result<LspResult> {
        let uri = format!("file://{}", file);
        let result = self.send_request(
            "textDocument/references",
            serde_json::json!({
                "textDocument": { "uri": uri },
                "position": { "line": line.saturating_sub(1), "character": col.saturating_sub(1) },
                "context": { "includeDeclaration": true }
            }),
        ).await?;
        Ok(LspResult { data: result })
    }

    async fn hover(&self, file: &str, line: u32, col: u32) -> Result<LspResult> {
        let uri = format!("file://{}", file);
        let result = self.send_request(
            "textDocument/hover",
            serde_json::json!({
                "textDocument": { "uri": uri },
                "position": { "line": line.saturating_sub(1), "character": col.saturating_sub(1) }
            }),
        ).await?;
        Ok(LspResult { data: result })
    }

    async fn document_symbol(&self, file: &str) -> Result<LspResult> {
        let uri = format!("file://{}", file);
        let result = self.send_request(
            "textDocument/documentSymbol",
            serde_json::json!({
                "textDocument": { "uri": uri }
            }),
        ).await?;
        Ok(LspResult { data: result })
    }

    async fn workspace_symbol(&self, query: &str) -> Result<LspResult> {
        let result = self.send_request(
            "workspace/symbol",
            serde_json::json!({ "query": query }),
        ).await?;
        Ok(LspResult { data: result })
    }

    async fn go_to_implementation(&self, file: &str, line: u32, col: u32) -> Result<LspResult> {
        let uri = format!("file://{}", file);
        let result = self.send_request(
            "textDocument/implementation",
            serde_json::json!({
                "textDocument": { "uri": uri },
                "position": { "line": line.saturating_sub(1), "character": col.saturating_sub(1) }
            }),
        ).await?;
        Ok(LspResult { data: result })
    }
}

// ---------------------------------------------------------------------------
// LspManager
// ---------------------------------------------------------------------------

pub struct LspManager {
    clients: Arc<RwLock<HashMap<String, LspClient>>>,
    worktree: String,
}

impl LspManager {
    pub fn new(worktree: &str) -> Self {
        Self {
            clients: Arc::new(RwLock::new(HashMap::new())),
            worktree: worktree.to_string(),
        }
    }

    /// Return the status of all tracked LSP clients.
    pub async fn status(&self) -> Vec<LspStatus> {
        let clients = self.clients.read().await;
        clients.values().map(|c| c.status.clone()).collect()
    }

    /// Get or lazily create an LspClient for the given file extension.
    async fn get_or_create_client(&self, ext: &str) -> Result<()> {
        {
            let clients = self.clients.read().await;
            if clients.contains_key(ext) {
                return Ok(());
            }
        }
        let client = LspClient::new(&self.worktree, ext).await?;
        let mut clients = self.clients.write().await;
        clients.entry(ext.to_string()).or_insert(client);
        Ok(())
    }

    /// Open a file on the language server and collect diagnostics (spec §7.10).
    ///
    /// Sends `textDocument/didOpen`, waits up to `timeout_ms` for the server to publish
    /// diagnostics, then returns up to `max_count` error/warning diagnostics.
    /// Returns an empty vec if the language is unsupported or the server is unavailable.
    pub async fn get_file_diagnostics(
        &self,
        file_path: &str,
        content: &str,
        timeout_ms: u64,
        max_count: usize,
    ) -> Vec<serde_json::Value> {
        let ext = Path::new(file_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");

        // Try to get or create a client; silently ignore unsupported languages.
        if self.get_or_create_client(ext).await.is_err() {
            return vec![];
        }

        let language_id = ext_to_language(ext);
        let clients = self.clients.read().await;
        let Some(client) = clients.get(ext) else {
            return vec![];
        };

        // Notify the server about the file
        client.notify_open(file_path, language_id, content);

        // Wait for diagnostics to arrive (servers push them asynchronously)
        drop(clients);
        tokio::time::sleep(std::time::Duration::from_millis(timeout_ms)).await;

        let clients = self.clients.read().await;
        let Some(client) = clients.get(ext) else {
            return vec![];
        };
        let all_diags = client.get_stored_diagnostics(file_path);

        // Return up to max_count entries, prioritising errors then warnings
        let mut diags = all_diags;
        diags.sort_by_key(|d| {
            // severity: 1=Error, 2=Warning, 3=Info, 4=Hint — lower is more important
            d.get("severity").and_then(|s| s.as_u64()).unwrap_or(4)
        });
        diags.truncate(max_count);
        diags
    }

    /// Execute an LSP operation, routing to the appropriate language server.
    pub async fn execute(&self, op: LspOperation) -> Result<LspResult> {
        let _file_and_ext = match &op {
            LspOperation::GoToDefinition { file, .. }
            | LspOperation::FindReferences { file, .. }
            | LspOperation::Hover { file, .. }
            | LspOperation::DocumentSymbol { file }
            | LspOperation::GoToImplementation { file, .. } => {
                let ext = Path::new(file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_string();
                Some((file.clone(), ext))
            }
            LspOperation::WorkspaceSymbol { .. } => None,
        };

        match op {
            LspOperation::GoToDefinition { file, line, col } => {
                let ext = Path::new(&file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_string();
                self.get_or_create_client(&ext).await?;
                let clients = self.clients.read().await;
                let client = clients.get(&ext).ok_or_else(|| {
                    QuickcodeError::Other(anyhow::anyhow!("No LSP client for extension: {}", ext))
                })?;
                client.go_to_definition(&file, line, col).await
            }
            LspOperation::FindReferences { file, line, col } => {
                let ext = Path::new(&file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_string();
                self.get_or_create_client(&ext).await?;
                let clients = self.clients.read().await;
                let client = clients.get(&ext).ok_or_else(|| {
                    QuickcodeError::Other(anyhow::anyhow!("No LSP client for extension: {}", ext))
                })?;
                client.find_references(&file, line, col).await
            }
            LspOperation::Hover { file, line, col } => {
                let ext = Path::new(&file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_string();
                self.get_or_create_client(&ext).await?;
                let clients = self.clients.read().await;
                let client = clients.get(&ext).ok_or_else(|| {
                    QuickcodeError::Other(anyhow::anyhow!("No LSP client for extension: {}", ext))
                })?;
                client.hover(&file, line, col).await
            }
            LspOperation::DocumentSymbol { file } => {
                let ext = Path::new(&file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_string();
                self.get_or_create_client(&ext).await?;
                let clients = self.clients.read().await;
                let client = clients.get(&ext).ok_or_else(|| {
                    QuickcodeError::Other(anyhow::anyhow!("No LSP client for extension: {}", ext))
                })?;
                client.document_symbol(&file).await
            }
            LspOperation::WorkspaceSymbol { query } => {
                // Use any available client, or try "rs" as default
                let clients = self.clients.read().await;
                if let Some(client) = clients.values().next() {
                    client.workspace_symbol(&query).await
                } else {
                    drop(clients);
                    // Try to spin up rust-analyzer as a default
                    match self.get_or_create_client("rs").await {
                        Ok(()) => {
                            let clients = self.clients.read().await;
                            let client = clients.values().next().ok_or_else(|| {
                                QuickcodeError::Other(anyhow::anyhow!("No LSP clients available"))
                            })?;
                            client.workspace_symbol(&query).await
                        }
                        Err(_) => Ok(LspResult {
                            data: serde_json::json!({ "symbols": [] }),
                        }),
                    }
                }
            }
            LspOperation::GoToImplementation { file, line, col } => {
                let ext = Path::new(&file)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_string();
                self.get_or_create_client(&ext).await?;
                let clients = self.clients.read().await;
                let client = clients.get(&ext).ok_or_else(|| {
                    QuickcodeError::Other(anyhow::anyhow!("No LSP client for extension: {}", ext))
                })?;
                client.go_to_implementation(&file, line, col).await
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LspOperation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LspOperation {
    GoToDefinition { file: String, line: u32, col: u32 },
    FindReferences { file: String, line: u32, col: u32 },
    Hover { file: String, line: u32, col: u32 },
    DocumentSymbol { file: String },
    WorkspaceSymbol { query: String },
    GoToImplementation { file: String, line: u32, col: u32 },
}

// ---------------------------------------------------------------------------
// LspResult
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LspResult {
    pub data: serde_json::Value,
}

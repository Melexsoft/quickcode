use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::errors::*;
use crate::models::*;

/// Output from a tool execution
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolOutput {
    pub output: String,
    pub title: Option<String>,
    pub metadata: Option<Value>,
    pub attachments: Vec<Attachment>,
}

impl ToolOutput {
    pub fn text(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            title: None,
            metadata: None,
            attachments: vec![],
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
}

/// Context passed to each tool execution
#[derive(Clone)]
pub struct ToolContext {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub call_id: String,
    pub cancel: CancellationToken,
    pub instance_dir: String,
    pub worktree: String,
    pub project_id: ProjectId,
    pub permission: Arc<crate::permission::PermissionManager>,
    pub permission_rules: Vec<Rule>,
    pub db: Arc<sqlx::SqlitePool>,
    pub bus: Arc<crate::bus::Bus>,
    pub questions: Arc<crate::question::QuestionManager>,
    pub providers: Arc<crate::provider::ProviderRegistry>,
    pub agents: Arc<crate::agents::AgentRegistry>,
    /// Optional LSP manager for diagnostics (spec §7.10)
    pub lsp: Option<Arc<crate::lsp::LspManager>>,
}

/// Trait all tools must implement
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters_schema(&self) -> Value;
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput>;
}

/// Registry of all available tools
pub struct ToolRegistry {
    tools: std::collections::HashMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        let mut registry = Self {
            tools: std::collections::HashMap::new(),
        };
        registry.register(Arc::new(read::ReadTool));
        registry.register(Arc::new(write::WriteTool));
        registry.register(Arc::new(edit::EditTool));
        registry.register(Arc::new(bash::BashTool));
        registry.register(Arc::new(glob_tool::GlobTool));
        registry.register(Arc::new(grep_tool::GrepTool));
        registry.register(Arc::new(todo_tool::TodoReadTool));
        registry.register(Arc::new(todo_tool::TodoWriteTool));
        registry.register(Arc::new(web_fetch::WebFetchTool));
        registry.register(Arc::new(web_search::WebSearchTool));
        registry.register(Arc::new(apply_patch::ApplyPatchTool));
        registry.register(Arc::new(ask_user::AskUserTool));
        registry.register(Arc::new(subtask::SubtaskTool));
        registry.register(Arc::new(lsp_tool::LspTool::new()));
        registry.register(Arc::new(memory::MemoryWriteTool));
        registry.register(Arc::new(memory::MemoryReadTool));
        registry.register(Arc::new(memory::MemoryDeleteTool));
        registry.register(Arc::new(memory::MemoryListTool));
        registry
    }

    fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    /// Publicly register an additional tool (used e.g. by MCP bridge).
    pub fn register_pub(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name)
    }

    pub fn list(&self) -> Vec<&Arc<dyn Tool>> {
        self.tools.values().collect()
    }

    /// Get tool definitions for LLM (name, description, schema)
    pub fn get_definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .values()
            .map(|t| ToolDefinition {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.parameters_schema(),
            })
            .collect()
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub mod apply_patch;
pub mod ask_user;
pub mod bash;
pub mod edit;
pub mod glob_tool;
pub mod grep_tool;
pub mod lsp_tool;
pub mod memory;
pub mod read;
pub mod subtask;
pub mod todo_tool;
pub mod web_fetch;
pub mod web_search;
pub mod write;

#[cfg(test)]
mod exec_tests {
    use super::*;
    use std::sync::Arc;

    async fn make_ctx() -> ToolContext {
        let db = crate::storage::init_db(std::path::Path::new(":memory:"))
            .await
            .unwrap();

        // Allow all permissions
        let allow_all = crate::models::Rule {
            permission: "**".to_string(),
            pattern: "**".to_string(),
            action: crate::models::Action::Allow,
            always: false,
        };

        let bus = Arc::new(crate::bus::Bus::new());
        ToolContext {
            session_id: crate::models::SessionId("test_session".into()),
            message_id: crate::models::MessageId("test_msg".into()),
            call_id: "test_call".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            instance_dir: std::env::temp_dir().to_string_lossy().to_string(),
            worktree: "/".into(),
            project_id: crate::models::ProjectId("test_project".into()),
            permission: Arc::new(crate::permission::PermissionManager::new(bus.clone())),
            permission_rules: vec![allow_all],
            db,
            bus,
            questions: Arc::new(crate::question::QuestionManager::new()),
            providers: Arc::new(crate::provider::ProviderRegistry::new(
                &crate::config::Config::default(),
            )),
            agents: Arc::new(crate::agents::AgentRegistry::new(
                &crate::config::Config::default(),
            )),
            lsp: None,
        }
    }

    #[tokio::test]
    async fn test_bash_tool_simple_command() {
        let tool = bash::BashTool;
        let ctx = make_ctx().await;
        let result = tool
            .execute(serde_json::json!({"command": "echo hello"}), &ctx)
            .await
            .unwrap();
        assert!(result.output.contains("hello"));
    }

    #[tokio::test]
    async fn test_read_tool_nonexistent_file() {
        let tool = read::ReadTool;
        let ctx = make_ctx().await;
        let result = tool
            .execute(
                serde_json::json!({"path": "/nonexistent/file_quickcode_test.txt"}),
                &ctx,
            )
            .await;
        // Should either return error or "file not found" message
        match result {
            Err(_) => {} // error is acceptable
            Ok(output) => assert!(
                output.output.contains("not found")
                    || output.output.contains("No such")
                    || output.output.contains("error")
                    || output.output.contains("Error")
            ),
        }
    }

    #[tokio::test]
    async fn test_write_then_read_tool() {
        let tool_write = write::WriteTool;
        let tool_read = read::ReadTool;
        let ctx = make_ctx().await;

        let tmp_file = std::env::temp_dir().join("quickcode_test_rw_tools.txt");
        let path_str = tmp_file.to_string_lossy().to_string();

        // Write
        tool_write
            .execute(
                serde_json::json!({"path": path_str, "content": "hello world\n"}),
                &ctx,
            )
            .await
            .unwrap();

        // Read back
        let result = tool_read
            .execute(serde_json::json!({"path": path_str}), &ctx)
            .await
            .unwrap();

        assert!(result.output.contains("hello world"));

        // Cleanup
        let _ = std::fs::remove_file(&tmp_file);
    }

    #[tokio::test]
    async fn test_glob_tool() {
        let tool = glob_tool::GlobTool;
        let ctx = make_ctx().await;
        let result = tool
            .execute(
                serde_json::json!({"pattern": "Cargo.toml", "path": env!("CARGO_MANIFEST_DIR")}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(result.output.contains("Cargo.toml"));
    }

    #[tokio::test]
    async fn test_grep_tool() {
        let tool = grep_tool::GrepTool;
        let ctx = make_ctx().await;
        let result = tool
            .execute(
                serde_json::json!({
                    "pattern": "fn main",
                    "path": env!("CARGO_MANIFEST_DIR")
                }),
                &ctx,
            )
            .await
            .unwrap();
        // Should find main.rs
        assert!(!result.output.is_empty());
    }

    /// gap-14: write tool creates a real file on disk that can be stat'd.
    #[tokio::test]
    async fn test_write_tool_on_disk_verify() {
        let tool = write::WriteTool;
        let ctx = make_ctx().await;
        let tmp = std::env::temp_dir().join("quickcode_test_ondisk.txt");
        let path_str = tmp.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&tmp);

        tool.execute(
            serde_json::json!({"path": path_str, "content": "ondisk content"}),
            &ctx,
        )
        .await
        .unwrap();

        assert!(tmp.exists(), "file should exist after write");
        let on_disk = std::fs::read_to_string(&tmp).unwrap();
        assert_eq!(on_disk, "ondisk content");
        let _ = std::fs::remove_file(&tmp);
    }

    /// gap-14: edit tool performs in-place string replacement.
    #[tokio::test]
    async fn test_edit_tool_basic_replace() {
        let tool_write = write::WriteTool;
        let tool_edit = edit::EditTool;
        let ctx = make_ctx().await;
        let tmp = std::env::temp_dir().join("quickcode_test_edit.txt");
        let path_str = tmp.to_string_lossy().to_string();

        tool_write
            .execute(
                serde_json::json!({"path": path_str, "content": "hello world\n"}),
                &ctx,
            )
            .await
            .unwrap();

        tool_edit
            .execute(
                serde_json::json!({
                    "path": path_str,
                    "old_string": "hello",
                    "new_string": "goodbye"
                }),
                &ctx,
            )
            .await
            .unwrap();

        let on_disk = std::fs::read_to_string(&tmp).unwrap();
        assert_eq!(on_disk, "goodbye world\n");
        let _ = std::fs::remove_file(&tmp);
    }

    /// gap-14: permission deny — bash is blocked when the rule denies it.
    #[tokio::test]
    async fn test_bash_tool_permission_denied() {
        let db = crate::storage::init_db(std::path::Path::new(":memory:"))
            .await
            .unwrap();
        let deny_rule = crate::models::Rule {
            permission: "bash".to_string(),
            pattern: "**".to_string(),
            action: crate::models::Action::Deny,
            always: false,
        };
        let bus = Arc::new(crate::bus::Bus::new());
        let ctx = ToolContext {
            session_id: crate::models::SessionId("test_session".into()),
            message_id: crate::models::MessageId("test_msg".into()),
            call_id: "test_call".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            instance_dir: std::env::temp_dir().to_string_lossy().to_string(),
            worktree: "/".into(),
            project_id: crate::models::ProjectId("test_project".into()),
            permission: Arc::new(crate::permission::PermissionManager::new(bus.clone())),
            permission_rules: vec![deny_rule],
            db,
            bus,
            questions: Arc::new(crate::question::QuestionManager::new()),
            providers: Arc::new(crate::provider::ProviderRegistry::new(
                &crate::config::Config::default(),
            )),
            agents: Arc::new(crate::agents::AgentRegistry::new(
                &crate::config::Config::default(),
            )),
            lsp: None,
        };

        let tool = bash::BashTool;
        let result = tool
            .execute(serde_json::json!({"command": "echo secret"}), &ctx)
            .await;
        assert!(result.is_err(), "bash should be denied by permission rule");
    }

    /// gap-14: glob result cap — never returns more than 100 results.
    #[tokio::test]
    async fn test_glob_result_cap() {
        let tool = glob_tool::GlobTool;
        let ctx = make_ctx().await;
        let result = tool
            .execute(
                serde_json::json!({"pattern": "**/*", "path": env!("CARGO_MANIFEST_DIR")}),
                &ctx,
            )
            .await
            .unwrap();
        let lines: Vec<&str> = result.output.lines().filter(|l| !l.starts_with('[')).collect();
        assert!(lines.len() <= 100, "glob must cap at 100 results, got {}", lines.len());
    }

    /// gap-14: grep result cap — never returns more than 100 matches.
    #[tokio::test]
    async fn test_grep_result_cap() {
        let tool = grep_tool::GrepTool;
        let ctx = make_ctx().await;
        let result = tool
            .execute(
                serde_json::json!({
                    "pattern": "pub ",
                    "path": env!("CARGO_MANIFEST_DIR")
                }),
                &ctx,
            )
            .await
            .unwrap();
        let lines: Vec<&str> = result.output.lines().filter(|l| !l.starts_with('[')).collect();
        assert!(lines.len() <= 100, "grep must cap at 100 matches, got {}", lines.len());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_tool_registry_has_expected_tools() {
        let registry = super::ToolRegistry::new();
        let names: Vec<&str> = registry.list().iter().map(|t| t.name()).collect();
        assert!(names.contains(&"read"), "missing 'read' tool");
        assert!(names.contains(&"write"), "missing 'write' tool");
        assert!(names.contains(&"edit"), "missing 'edit' tool");
        assert!(names.contains(&"bash"), "missing 'bash' tool");
        assert!(names.contains(&"glob"), "missing 'glob' tool");
        assert!(names.contains(&"grep"), "missing 'grep' tool");
    }

    #[test]
    fn test_tool_registry_get_by_name() {
        let registry = super::ToolRegistry::new();
        assert!(registry.get("read").is_some());
        assert!(registry.get("write").is_some());
        assert!(registry.get("nonexistent").is_none());
    }

    #[test]
    fn test_tool_definitions_have_schemas() {
        let registry = super::ToolRegistry::new();
        let defs = registry.get_definitions();
        assert!(!defs.is_empty());
        for def in &defs {
            assert!(!def.name.is_empty(), "tool name should not be empty");
            assert!(!def.description.is_empty(), "tool description should not be empty");
        }
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;
    use std::sync::Arc;

    /// Build an in-memory SQLite pool that shares the same database across all
    /// connections (uses the `sqlite::memory:` URI, not the per-connection `:memory:`
    /// filename that `init_db` uses when given `Path::new(":memory:")`).
    async fn make_db() -> Arc<sqlx::SqlitePool> {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
        use std::str::FromStr;
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .unwrap()
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        for stmt in crate::storage::SCHEMA.split(';') {
            let stmt = stmt.trim();
            if !stmt.is_empty() {
                sqlx::query(stmt).execute(&pool).await.unwrap();
            }
        }
        Arc::new(pool)
    }

    async fn make_ctx() -> ToolContext {
        let db = make_db().await;
        let bus = Arc::new(crate::bus::Bus::new());
        ToolContext {
            session_id: crate::models::SessionId("sess1".into()),
            message_id: crate::models::MessageId("msg1".into()),
            call_id: "call1".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            instance_dir: "/tmp".into(),
            worktree: "/tmp".into(),
            project_id: crate::models::ProjectId("proj1".into()),
            permission: Arc::new(crate::permission::PermissionManager::new(bus.clone())),
            permission_rules: vec![],
            db,
            bus,
            questions: Arc::new(crate::question::QuestionManager::new()),
            providers: Arc::new(crate::provider::ProviderRegistry::new(
                &crate::config::Config::default(),
            )),
            agents: Arc::new(crate::agents::AgentRegistry::new(
                &crate::config::Config::default(),
            )),
            lsp: None,
        }
    }

    #[tokio::test]
    async fn test_memory_write_and_read_session_scope() {
        let ctx = make_ctx().await;
        let write = memory::MemoryWriteTool;
        let read = memory::MemoryReadTool;

        let out = write
            .execute(
                serde_json::json!({"key": "foo", "value": "bar", "scope": "session"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.output.contains("bar"), "write output should mention value");

        let out = read
            .execute(
                serde_json::json!({"key": "foo", "scope": "session"}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(out.output, "bar");
    }

    #[tokio::test]
    async fn test_memory_write_and_read_project_scope() {
        let ctx = make_ctx().await;
        let write = memory::MemoryWriteTool;
        let read = memory::MemoryReadTool;

        write
            .execute(
                serde_json::json!({"key": "stack", "value": "Rust+axum", "scope": "project"}),
                &ctx,
            )
            .await
            .unwrap();

        let out = read
            .execute(serde_json::json!({"key": "stack", "scope": "project"}), &ctx)
            .await
            .unwrap();
        assert_eq!(out.output, "Rust+axum");
    }

    #[tokio::test]
    async fn test_memory_delete() {
        let ctx = make_ctx().await;
        let write = memory::MemoryWriteTool;
        let delete = memory::MemoryDeleteTool;
        let read = memory::MemoryReadTool;

        write
            .execute(serde_json::json!({"key": "temp", "value": "x"}), &ctx)
            .await
            .unwrap();

        let del_out = delete
            .execute(serde_json::json!({"key": "temp", "scope": "session"}), &ctx)
            .await
            .unwrap();
        assert!(del_out.output.contains("Deleted"));

        let read_out = read
            .execute(serde_json::json!({"key": "temp", "scope": "session"}), &ctx)
            .await
            .unwrap();
        assert!(read_out.output.contains("no memory entry found"));
    }

    #[tokio::test]
    async fn test_memory_list_and_pattern_filter() {
        let ctx = make_ctx().await;
        let write = memory::MemoryWriteTool;
        let list = memory::MemoryListTool;

        write
            .execute(serde_json::json!({"key": "lang_primary", "value": "Rust", "scope": "project"}), &ctx)
            .await
            .unwrap();
        write
            .execute(serde_json::json!({"key": "lang_secondary", "value": "JS", "scope": "project"}), &ctx)
            .await
            .unwrap();
        write
            .execute(serde_json::json!({"key": "other_key", "value": "v", "scope": "project"}), &ctx)
            .await
            .unwrap();

        let out = list
            .execute(
                serde_json::json!({"scope": "project", "pattern": "lang_*"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.output.contains("lang_primary"), "should contain lang_primary");
        assert!(out.output.contains("lang_secondary"), "should contain lang_secondary");
        assert!(!out.output.contains("other_key"), "other_key should be filtered out");
    }

    #[tokio::test]
    async fn test_memory_invalid_scope_returns_error() {
        let ctx = make_ctx().await;
        let write = memory::MemoryWriteTool;
        let result = write
            .execute(
                serde_json::json!({"key": "x", "value": "y", "scope": "universe"}),
                &ctx,
            )
            .await;
        assert!(result.is_err(), "invalid scope should return an error");
    }

    #[tokio::test]
    async fn test_memory_global_scope() {
        let ctx = make_ctx().await;
        let write = memory::MemoryWriteTool;
        let read = memory::MemoryReadTool;

        write
            .execute(
                serde_json::json!({"key": "global_pref", "value": "dark_mode", "scope": "global"}),
                &ctx,
            )
            .await
            .unwrap();

        let out = read
            .execute(serde_json::json!({"key": "global_pref", "scope": "global"}), &ctx)
            .await
            .unwrap();
        assert_eq!(out.output, "dark_mode");
    }
}

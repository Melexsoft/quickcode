//! Memory tools — let agents store and retrieve key-value pairs.
//!
//! Three scopes:
//!   session — short-term, tied to the current session (auto-cleaned on session end)
//!   project — long-term, tied to the project, persists across sessions
//!   global  — long-term, not tied to any project, persists everywhere

use async_trait::async_trait;
use serde_json::{json, Value};
use wildmatch::WildMatch;

use crate::errors::*;
use crate::tools::{Tool, ToolContext, ToolOutput};

// ---------------------------------------------------------------------------
// memory_write
// ---------------------------------------------------------------------------

pub struct MemoryWriteTool;

#[async_trait]
impl Tool for MemoryWriteTool {
    fn name(&self) -> &str {
        "memory_write"
    }

    fn description(&self) -> &str {
        "Store a key-value pair in memory. \
         Use scope='session' for information relevant only to the current conversation, \
         scope='project' for information that should persist across sessions for this project, \
         or scope='global' for information that should be available in all projects."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Unique key for the memory entry (e.g. 'user_preference', 'project_stack')."
                },
                "value": {
                    "type": "string",
                    "description": "The value to store."
                },
                "scope": {
                    "type": "string",
                    "enum": ["session", "project", "global"],
                    "description": "Memory scope. 'session' = this conversation only; 'project' = all sessions for this project; 'global' = everywhere.",
                    "default": "session"
                }
            },
            "required": ["key", "value"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let key = args["key"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("memory_write: 'key' is required".into()))?;
        let value = args["value"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("memory_write: 'value' is required".into()))?;
        let scope = args["scope"].as_str().unwrap_or("session");

        validate_scope(scope)?;

        let (project_id, session_id) = scope_ids(scope, ctx);

        crate::storage::memory_set(
            &ctx.db,
            project_id.as_deref(),
            session_id.as_deref(),
            key,
            value,
            scope,
        )
        .await?;

        Ok(ToolOutput::text(format!(
            "Stored [{scope}] {key} = {value}"
        ))
        .with_title(format!("memory_write: {key}")))
    }
}

// ---------------------------------------------------------------------------
// memory_read
// ---------------------------------------------------------------------------

pub struct MemoryReadTool;

#[async_trait]
impl Tool for MemoryReadTool {
    fn name(&self) -> &str {
        "memory_read"
    }

    fn description(&self) -> &str {
        "Read a stored memory entry by key and scope. Returns the value or an empty string if not found."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "The key to look up."
                },
                "scope": {
                    "type": "string",
                    "enum": ["session", "project", "global"],
                    "description": "Memory scope to search in.",
                    "default": "session"
                }
            },
            "required": ["key"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let key = args["key"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("memory_read: 'key' is required".into()))?;
        let scope = args["scope"].as_str().unwrap_or("session");

        validate_scope(scope)?;

        let (project_id, session_id) = scope_ids(scope, ctx);

        let entry = crate::storage::memory_get(
            &ctx.db,
            project_id.as_deref(),
            session_id.as_deref(),
            key,
            scope,
        )
        .await?;

        match entry {
            Some(e) => Ok(ToolOutput::text(&e.value).with_title(format!("memory_read: {key}"))),
            None => Ok(
                ToolOutput::text(format!("(no memory entry found for key '{key}' in scope '{scope}')"))
                    .with_title(format!("memory_read: {key}")),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// memory_delete
// ---------------------------------------------------------------------------

pub struct MemoryDeleteTool;

#[async_trait]
impl Tool for MemoryDeleteTool {
    fn name(&self) -> &str {
        "memory_delete"
    }

    fn description(&self) -> &str {
        "Delete a memory entry by key and scope."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "The key to delete."
                },
                "scope": {
                    "type": "string",
                    "enum": ["session", "project", "global"],
                    "description": "Memory scope.",
                    "default": "session"
                }
            },
            "required": ["key"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let key = args["key"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("memory_delete: 'key' is required".into()))?;
        let scope = args["scope"].as_str().unwrap_or("session");

        validate_scope(scope)?;

        let (project_id, session_id) = scope_ids(scope, ctx);

        let deleted = crate::storage::memory_delete(
            &ctx.db,
            project_id.as_deref(),
            session_id.as_deref(),
            key,
            scope,
        )
        .await?;

        if deleted {
            Ok(ToolOutput::text(format!("Deleted [{scope}] {key}"))
                .with_title(format!("memory_delete: {key}")))
        } else {
            Ok(
                ToolOutput::text(format!("No entry found for key '{key}' in scope '{scope}'"))
                    .with_title(format!("memory_delete: {key}")),
            )
        }
    }
}

// ---------------------------------------------------------------------------
// memory_list
// ---------------------------------------------------------------------------

pub struct MemoryListTool;

#[async_trait]
impl Tool for MemoryListTool {
    fn name(&self) -> &str {
        "memory_list"
    }

    fn description(&self) -> &str {
        "List stored memory entries. Optionally filter by scope and/or a wildcard key pattern."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "scope": {
                    "type": "string",
                    "enum": ["session", "project", "global"],
                    "description": "Only return entries in this scope. Omit to return all scopes."
                },
                "pattern": {
                    "type": "string",
                    "description": "Wildcard pattern to filter keys (e.g. 'user_*'). Omit to return all keys."
                }
            }
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let scope_filter = args["scope"].as_str();
        let pattern = args["pattern"].as_str();

        // When a scope is given, constrain to the matching project/session IDs.
        let (project_filter, session_filter) = if let Some(scope) = scope_filter {
            validate_scope(scope)?;
            let (pid, sid) = scope_ids(scope, ctx);
            (pid, sid)
        } else {
            // No scope filter — still limit to entries visible to this session:
            // session-scoped entries for this session, project-scoped for this project, and global.
            // We fetch all and filter below.
            (None, None)
        };

        let entries = crate::storage::memory_list(
            &ctx.db,
            project_filter.as_deref(),
            session_filter.as_deref(),
            scope_filter,
        )
        .await?;

        // If no scope filter, further restrict to entries reachable from this context:
        // global, project-scoped for ctx.project_id, session-scoped for ctx.session_id.
        let entries: Vec<_> = entries
            .into_iter()
            .filter(|e| {
                if scope_filter.is_some() {
                    // Already filtered by scope_ids above
                    return true;
                }
                match e.scope.as_str() {
                    "global" => true,
                    "project" => e.project_id.as_deref() == Some(&ctx.project_id.0),
                    "session" => e.session_id.as_deref() == Some(&ctx.session_id.0),
                    _ => false,
                }
            })
            .filter(|e| {
                if let Some(pat) = pattern {
                    WildMatch::new(pat).matches(&e.key)
                } else {
                    true
                }
            })
            .collect();

        if entries.is_empty() {
            return Ok(ToolOutput::text("(no memory entries found)").with_title("memory_list"));
        }

        let lines: Vec<String> = entries
            .iter()
            .map(|e| format!("[{}] {} = {}", e.scope, e.key, e.value))
            .collect();

        Ok(ToolOutput::text(lines.join("\n")).with_title(format!("memory_list ({} entries)", entries.len())))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn validate_scope(scope: &str) -> Result<()> {
    match scope {
        "session" | "project" | "global" => Ok(()),
        other => Err(QuickcodeError::Tool(format!(
            "Invalid memory scope '{}'. Must be 'session', 'project', or 'global'.",
            other
        ))),
    }
}

/// Return the (project_id, session_id) pair to use for a given scope.
fn scope_ids(scope: &str, ctx: &ToolContext) -> (Option<String>, Option<String>) {
    match scope {
        "session" => (
            Some(ctx.project_id.0.clone()),
            Some(ctx.session_id.0.clone()),
        ),
        "project" => (Some(ctx.project_id.0.clone()), None),
        "global" => (None, None),
        _ => (None, None),
    }
}

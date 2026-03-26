use async_trait::async_trait;
use serde_json::Value;
use ulid::Ulid;

use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

// ---------------------------------------------------------------------------
// TodoReadTool
// ---------------------------------------------------------------------------

pub struct TodoReadTool;

#[async_trait]
impl Tool for TodoReadTool {
    fn name(&self) -> &str {
        "todo_read"
    }

    fn description(&self) -> &str {
        "Read the current todo list for this session. Returns all todos with their status and priority."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "required": []
        })
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let session_id = ctx.session_id.0.clone();

        let rows = sqlx::query_as::<_, TodoRow>(
            "SELECT id, content, status, priority, position \
             FROM todo \
             WHERE session_id = ? \
             ORDER BY position ASC, time_created ASC",
        )
        .bind(&session_id)
        .fetch_all(ctx.db.as_ref())
        .await?;

        if rows.is_empty() {
            return Ok(ToolOutput::text("No todos found."));
        }

        let mut lines = Vec::with_capacity(rows.len());
        for row in &rows {
            let status_icon = match row.status.as_str() {
                "pending" => "[ ]",
                "in_progress" => "[~]",
                "completed" => "[x]",
                "cancelled" => "[-]",
                other => other,
            };
            let priority_tag = match row.priority.as_str() {
                "high" => " (high)",
                "low" => " (low)",
                _ => "",
            };
            lines.push(format!(
                "{} {}{}",
                status_icon, row.content, priority_tag
            ));
        }

        let count = rows.len();
        Ok(ToolOutput::text(lines.join("\n")).with_title(format!("{} todos", count)))
    }
}

/// Minimal row type for fetching todos without compile-time checked macros.
#[derive(sqlx::FromRow)]
struct TodoRow {
    #[allow(dead_code)]
    id: String,
    content: String,
    status: String,
    priority: String,
    #[allow(dead_code)]
    position: i64,
}

// ---------------------------------------------------------------------------
// TodoWriteTool
// ---------------------------------------------------------------------------

pub struct TodoWriteTool;

/// Shape of a single todo item in the write request.
#[derive(serde::Deserialize)]
struct TodoItem {
    content: String,
    status: String,
    priority: String,
}

#[async_trait]
impl Tool for TodoWriteTool {
    fn name(&self) -> &str {
        "todo_write"
    }

    fn description(&self) -> &str {
        "Replace the entire todo list for this session with a new list."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "description": "The complete new todo list",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {
                                "type": "string",
                                "description": "The todo item text"
                            },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed", "cancelled"],
                                "description": "Status of the todo item"
                            },
                            "priority": {
                                "type": "string",
                                "enum": ["low", "medium", "high"],
                                "description": "Priority of the todo item"
                            }
                        },
                        "required": ["content", "status", "priority"]
                    }
                }
            },
            "required": ["todos"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let items: Vec<TodoItem> = serde_json::from_value(args["todos"].clone())
            .map_err(|e| QuickcodeError::Tool(format!("invalid todos argument: {}", e)))?;

        let session_id = ctx.session_id.0.clone();
        let now = chrono::Utc::now().timestamp_millis();

        let mut tx = ctx.db.begin().await?;

        // Delete existing todos for this session
        sqlx::query("DELETE FROM todo WHERE session_id = ?")
            .bind(&session_id)
            .execute(&mut *tx)
            .await?;

        // Insert new todos
        for (pos, item) in items.iter().enumerate() {
            let id = Ulid::new().to_string();
            let status = normalize_status(&item.status);
            let priority = normalize_priority(&item.priority);
            let position = pos as i64;

            sqlx::query(
                "INSERT INTO todo (id, session_id, content, status, priority, position, time_created, time_updated) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(&session_id)
            .bind(&item.content)
            .bind(status)
            .bind(priority)
            .bind(position)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        Ok(ToolOutput::text(format!(
            "Todo list updated: {} item(s)",
            items.len()
        )))
    }
}

fn normalize_status(s: &str) -> &str {
    match s {
        "in_progress" | "completed" | "cancelled" => s,
        _ => "pending",
    }
}

fn normalize_priority(s: &str) -> &str {
    match s {
        "high" | "low" => s,
        _ => "medium",
    }
}

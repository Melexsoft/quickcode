use std::path::Path;
use std::sync::Arc;

use sha2::Digest;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::{Row, SqlitePool};

use crate::errors::*;
use crate::models::*;

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS project (
    id TEXT PRIMARY KEY,
    worktree TEXT NOT NULL,
    vcs TEXT,
    name TEXT,
    icon_url TEXT,
    icon_color TEXT,
    sandboxes TEXT NOT NULL DEFAULT '[]',
    commands TEXT,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    time_initialized INTEGER
);

CREATE TABLE IF NOT EXISTS session (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    workspace_id TEXT,
    parent_id TEXT,
    slug TEXT NOT NULL,
    directory TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    version TEXT NOT NULL DEFAULT '',
    share_url TEXT,
    summary TEXT,
    revert TEXT,
    permission TEXT,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    time_compacting INTEGER,
    time_archived INTEGER,
    total_input_tokens INTEGER NOT NULL DEFAULT 0,
    total_output_tokens INTEGER NOT NULL DEFAULT 0,
    total_cost_usd REAL NOT NULL DEFAULT 0.0,
    token_by_agent TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS message (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    role TEXT NOT NULL,
    parent_id TEXT,
    agent TEXT,
    model_id TEXT,
    provider_id TEXT,
    system TEXT,
    finish TEXT,
    error TEXT,
    summary TEXT,
    cost REAL NOT NULL DEFAULT 0,
    tokens TEXT NOT NULL DEFAULT '{}',
    time_created INTEGER NOT NULL,
    time_completed INTEGER
);

CREATE TABLE IF NOT EXISTS part (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    type TEXT NOT NULL,
    data TEXT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0,
    time_created INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS todo (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    content TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    priority TEXT NOT NULL DEFAULT 'medium',
    position INTEGER NOT NULL DEFAULT 0,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS permission (
    project_id TEXT PRIMARY KEY,
    data TEXT NOT NULL DEFAULT '[]',
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS memory (
    id TEXT PRIMARY KEY,
    project_id TEXT,
    session_id TEXT,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    scope TEXT NOT NULL DEFAULT 'session',
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL
);
"#;

// ---------------------------------------------------------------------------
// init_db
// ---------------------------------------------------------------------------

pub async fn init_db(db_path: &Path) -> Result<Arc<SqlitePool>> {
    if let Some(parent) = db_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(opts)
        .await?;

    // Execute each statement individually (sqlx doesn't support multi-statement
    // execution via a single query call on SQLite).
    for stmt in SCHEMA.split(';') {
        let stmt = stmt.trim();
        if !stmt.is_empty() {
            sqlx::query(stmt).execute(&pool).await?;
        }
    }

    // Migration: add token columns if they don't exist
    for col_sql in &[
        "ALTER TABLE session ADD COLUMN total_input_tokens INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE session ADD COLUMN total_output_tokens INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE session ADD COLUMN total_cost_usd REAL NOT NULL DEFAULT 0.0",
        "ALTER TABLE session ADD COLUMN token_by_agent TEXT NOT NULL DEFAULT '{}'",
    ] {
        let _ = sqlx::query(col_sql).execute(&pool).await; // ignore if column already exists
    }

    Ok(Arc::new(pool))
}

// ---------------------------------------------------------------------------
// Part helpers
// ---------------------------------------------------------------------------

fn part_type_str(part: &Part) -> &'static str {
    match part {
        Part::Text(_) => "text",
        Part::Tool(_) => "tool",
        Part::File(_) => "file",
        Part::Snapshot(_) => "snapshot",
        Part::Patch(_) => "patch",
        Part::Reasoning(_) => "reasoning",
        Part::Subtask(_) => "subtask",
        Part::Retry(_) => "retry",
        Part::StepStart(_) => "step_start",
        Part::StepFinish(_) => "step_finish",
        Part::Compaction(_) => "compaction",
        Part::Agent(_) => "agent",
    }
}

fn part_id(part: &Part) -> &PartId {
    match part {
        Part::Text(p) => &p.id,
        Part::Tool(p) => &p.id,
        Part::File(p) => &p.id,
        Part::Snapshot(p) => &p.id,
        Part::Patch(p) => &p.id,
        Part::Reasoning(p) => &p.id,
        Part::Subtask(p) => &p.id,
        Part::Retry(p) => &p.id,
        Part::StepStart(p) => &p.id,
        Part::StepFinish(p) => &p.id,
        Part::Compaction(p) => &p.id,
        Part::Agent(p) => &p.id,
    }
}

fn part_message_id(part: &Part) -> &MessageId {
    match part {
        Part::Text(p) => &p.message_id,
        Part::Tool(p) => &p.message_id,
        Part::File(p) => &p.message_id,
        Part::Snapshot(p) => &p.message_id,
        Part::Patch(p) => &p.message_id,
        Part::Reasoning(p) => &p.message_id,
        Part::Subtask(p) => &p.message_id,
        Part::Retry(p) => &p.message_id,
        Part::StepStart(p) => &p.message_id,
        Part::StepFinish(p) => &p.message_id,
        Part::Compaction(p) => &p.message_id,
        Part::Agent(p) => &p.message_id,
    }
}

fn part_session_id(part: &Part) -> &SessionId {
    match part {
        Part::Text(p) => &p.session_id,
        Part::Tool(p) => &p.session_id,
        Part::File(p) => &p.session_id,
        Part::Snapshot(p) => &p.session_id,
        Part::Patch(p) => &p.session_id,
        Part::Reasoning(p) => &p.session_id,
        Part::Subtask(p) => &p.session_id,
        Part::Retry(p) => &p.session_id,
        Part::StepStart(p) => &p.session_id,
        Part::StepFinish(p) => &p.session_id,
        Part::Compaction(p) => &p.session_id,
        Part::Agent(p) => &p.session_id,
    }
}

fn part_time_created(part: &Part) -> i64 {
    match part {
        Part::Text(p) => p.time_start,
        Part::Reasoning(p) => p.time_start,
        _ => 0,
    }
}

fn deserialize_part(type_str: &str, data: &str) -> Result<Part> {
    let v: serde_json::Value = serde_json::from_str(data)?;
    let part = match type_str {
        "text" => Part::Text(serde_json::from_value(v)?),
        "tool" => Part::Tool(serde_json::from_value(v)?),
        "file" => Part::File(serde_json::from_value(v)?),
        "snapshot" => Part::Snapshot(serde_json::from_value(v)?),
        "patch" => Part::Patch(serde_json::from_value(v)?),
        "reasoning" => Part::Reasoning(serde_json::from_value(v)?),
        "subtask" => Part::Subtask(serde_json::from_value(v)?),
        "retry" => Part::Retry(serde_json::from_value(v)?),
        "step_start" => Part::StepStart(serde_json::from_value(v)?),
        "step_finish" => Part::StepFinish(serde_json::from_value(v)?),
        "compaction" => Part::Compaction(serde_json::from_value(v)?),
        "agent" => Part::Agent(serde_json::from_value(v)?),
        other => {
            return Err(QuickcodeError::Other(anyhow::anyhow!(
                "Unknown part type: {}",
                other
            )))
        }
    };
    Ok(part)
}

// ---------------------------------------------------------------------------
// Row -> model conversions
// ---------------------------------------------------------------------------

fn row_to_project(row: &SqliteRow) -> Result<Project> {
    let sandboxes_str: String = row.try_get("sandboxes")?;
    let sandboxes: Vec<String> = serde_json::from_str(&sandboxes_str)?;
    let commands_str: Option<String> = row.try_get("commands")?;
    let commands: Option<ProjectCommands> = commands_str
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;

    Ok(Project {
        id: ProjectId(row.try_get("id")?),
        worktree: row.try_get("worktree")?,
        vcs: row.try_get("vcs")?,
        name: row.try_get("name")?,
        icon_url: row.try_get("icon_url")?,
        icon_color: row.try_get("icon_color")?,
        sandboxes,
        commands,
        time_created: row.try_get("time_created")?,
        time_updated: row.try_get("time_updated")?,
        time_initialized: row.try_get("time_initialized")?,
    })
}

fn row_to_session(row: &SqliteRow) -> Result<Session> {
    let summary_str: Option<String> = row.try_get("summary")?;
    let summary: Option<SessionSummary> = summary_str
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let revert_str: Option<String> = row.try_get("revert")?;
    let revert: Option<RevertInfo> = revert_str
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    let perm_str: Option<String> = row.try_get("permission")?;
    let permission: Option<Vec<Rule>> = perm_str
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;

    let workspace_id: Option<String> = row.try_get("workspace_id")?;
    let parent_id: Option<String> = row.try_get("parent_id")?;

    Ok(Session {
        id: SessionId(row.try_get("id")?),
        project_id: ProjectId(row.try_get("project_id")?),
        workspace_id: workspace_id.map(WorkspaceId),
        parent_id: parent_id.map(SessionId),
        slug: row.try_get("slug")?,
        directory: row.try_get("directory")?,
        title: row.try_get("title")?,
        version: row.try_get("version")?,
        share_url: row.try_get("share_url")?,
        summary,
        revert,
        permission,
        time_created: row.try_get("time_created")?,
        time_updated: row.try_get("time_updated")?,
        time_compacting: row.try_get("time_compacting")?,
        time_archived: row.try_get("time_archived")?,
        total_input_tokens: row.try_get("total_input_tokens").unwrap_or(0),
        total_output_tokens: row.try_get("total_output_tokens").unwrap_or(0),
        total_cost_usd: row.try_get("total_cost_usd").unwrap_or(0.0),
        token_by_agent: row.try_get("token_by_agent").unwrap_or_else(|_| "{}".to_string()),
    })
}

fn row_to_message(row: &SqliteRow, parts: Vec<Part>) -> Result<Message> {
    let role: String = row.try_get("role")?;
    let id: String = row.try_get("id")?;
    let session_id: String = row.try_get("session_id")?;
    let time_created: i64 = row.try_get("time_created")?;

    match role.as_str() {
        "user" => Ok(Message::User(UserMessage {
            id: MessageId(id),
            session_id: SessionId(session_id),
            parts,
            time: time_created,
        })),
        "assistant" => {
            let system_str: Option<String> = row.try_get("system")?;
            let system: Vec<String> = system_str
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default();
            let finish_str: Option<String> = row.try_get("finish")?;
            let finish: Option<FinishReason> = finish_str
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?;
            let error_str: Option<String> = row.try_get("error")?;
            let error: Option<MessageError> = error_str
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?;
            let tokens_str: String = row.try_get("tokens")?;
            let tokens: TokenUsage = serde_json::from_str(&tokens_str)?;
            let parent_id: Option<String> = row.try_get("parent_id")?;

            Ok(Message::Assistant(AssistantMessage {
                id: MessageId(id),
                session_id: SessionId(session_id),
                parent_id: parent_id.map(MessageId),
                agent: row.try_get::<Option<String>, _>("agent")?.unwrap_or_default(),
                model_id: row.try_get::<Option<String>, _>("model_id")?.unwrap_or_default(),
                provider_id: row
                    .try_get::<Option<String>, _>("provider_id")?
                    .unwrap_or_default(),
                system,
                parts,
                finish,
                error,
                summary: row.try_get("summary")?,
                cost: row.try_get("cost")?,
                tokens,
                time_created,
                time_completed: row.try_get("time_completed")?,
            }))
        }
        other => Err(QuickcodeError::Other(anyhow::anyhow!(
            "Unknown message role: {}",
            other
        ))),
    }
}

fn row_to_todo(row: &SqliteRow) -> Result<Todo> {
    let status_str: String = row.try_get("status")?;
    let status: TodoStatus =
        serde_json::from_str(&format!("\"{}\"", status_str)).map_err(|_| {
            QuickcodeError::Other(anyhow::anyhow!("Unknown todo status: {}", status_str))
        })?;
    let priority_str: String = row.try_get("priority")?;
    let priority: Priority =
        serde_json::from_str(&format!("\"{}\"", priority_str)).map_err(|_| {
            QuickcodeError::Other(anyhow::anyhow!("Unknown todo priority: {}", priority_str))
        })?;
    let position: i64 = row.try_get("position")?;

    Ok(Todo {
        id: row.try_get("id")?,
        session_id: SessionId(row.try_get("session_id")?),
        content: row.try_get("content")?,
        status,
        priority,
        position: position as i32,
        time_created: row.try_get("time_created")?,
        time_updated: row.try_get("time_updated")?,
    })
}

// ---------------------------------------------------------------------------
// Part loading helper
// ---------------------------------------------------------------------------

async fn load_parts_for_message(db: &SqlitePool, message_id: &MessageId) -> Result<Vec<Part>> {
    let rows = sqlx::query(
        "SELECT id, message_id, session_id, type, data, position, time_created \
         FROM part WHERE message_id = ? ORDER BY position ASC, time_created ASC",
    )
    .bind(&message_id.0)
    .fetch_all(db)
    .await?;

    let mut parts = Vec::with_capacity(rows.len());
    for row in &rows {
        let type_str: String = row.try_get("type")?;
        let data: String = row.try_get("data")?;
        parts.push(deserialize_part(&type_str, &data)?);
    }
    Ok(parts)
}

// ---------------------------------------------------------------------------
// Project CRUD
// ---------------------------------------------------------------------------

pub async fn project_get(db: &SqlitePool, id: &ProjectId) -> Result<Project> {
    let row = sqlx::query(
        "SELECT id, worktree, vcs, name, icon_url, icon_color, sandboxes, commands, \
         time_created, time_updated, time_initialized \
         FROM project WHERE id = ?",
    )
    .bind(&id.0)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| QuickcodeError::NotFound {
        message: format!("project {}", id),
    })?;

    row_to_project(&row)
}

pub async fn project_get_by_directory(
    db: &SqlitePool,
    directory: &str,
) -> Result<Option<Project>> {
    let row = sqlx::query(
        "SELECT id, worktree, vcs, name, icon_url, icon_color, sandboxes, commands, \
         time_created, time_updated, time_initialized \
         FROM project WHERE worktree = ?",
    )
    .bind(directory)
    .fetch_optional(db)
    .await?;

    row.map(|r| row_to_project(&r)).transpose()
}

pub async fn project_create(db: &SqlitePool, project: &Project) -> Result<Project> {
    let sandboxes = serde_json::to_string(&project.sandboxes)?;
    let commands = project
        .commands
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    sqlx::query(
        "INSERT INTO project \
         (id, worktree, vcs, name, icon_url, icon_color, sandboxes, commands, \
          time_created, time_updated, time_initialized) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&project.id.0)
    .bind(&project.worktree)
    .bind(&project.vcs)
    .bind(&project.name)
    .bind(&project.icon_url)
    .bind(&project.icon_color)
    .bind(&sandboxes)
    .bind(&commands)
    .bind(project.time_created)
    .bind(project.time_updated)
    .bind(project.time_initialized)
    .execute(db)
    .await?;

    Ok(project.clone())
}

pub async fn project_update(db: &SqlitePool, project: &Project) -> Result<Project> {
    let sandboxes = serde_json::to_string(&project.sandboxes)?;
    let commands = project
        .commands
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    sqlx::query(
        "UPDATE project SET \
         worktree = ?, vcs = ?, name = ?, icon_url = ?, icon_color = ?, \
         sandboxes = ?, commands = ?, time_updated = ?, time_initialized = ? \
         WHERE id = ?",
    )
    .bind(&project.worktree)
    .bind(&project.vcs)
    .bind(&project.name)
    .bind(&project.icon_url)
    .bind(&project.icon_color)
    .bind(&sandboxes)
    .bind(&commands)
    .bind(project.time_updated)
    .bind(project.time_initialized)
    .bind(&project.id.0)
    .execute(db)
    .await?;

    Ok(project.clone())
}

pub async fn project_list(db: &SqlitePool) -> Result<Vec<Project>> {
    let rows = sqlx::query(
        "SELECT id, worktree, vcs, name, icon_url, icon_color, sandboxes, commands, \
         time_created, time_updated, time_initialized \
         FROM project ORDER BY time_created ASC",
    )
    .fetch_all(db)
    .await?;

    rows.iter().map(row_to_project).collect()
}

// ---------------------------------------------------------------------------
// Session CRUD
// ---------------------------------------------------------------------------

pub async fn session_get(db: &SqlitePool, id: &SessionId) -> Result<Session> {
    let row = sqlx::query(
        "SELECT id, project_id, workspace_id, parent_id, slug, directory, title, version, \
         share_url, summary, revert, permission, \
         time_created, time_updated, time_compacting, time_archived, \
         total_input_tokens, total_output_tokens, total_cost_usd, token_by_agent \
         FROM session WHERE id = ?",
    )
    .bind(&id.0)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| QuickcodeError::NotFound {
        message: format!("session {}", id),
    })?;

    row_to_session(&row)
}

pub async fn session_list(
    db: &SqlitePool,
    project_id: &ProjectId,
    archived: bool,
) -> Result<Vec<Session>> {
    let rows = if archived {
        sqlx::query(
            "SELECT id, project_id, workspace_id, parent_id, slug, directory, title, version, \
             share_url, summary, revert, permission, \
             time_created, time_updated, time_compacting, time_archived, \
             total_input_tokens, total_output_tokens, total_cost_usd, token_by_agent \
             FROM session WHERE project_id = ? ORDER BY time_created ASC",
        )
        .bind(&project_id.0)
        .fetch_all(db)
        .await?
    } else {
        sqlx::query(
            "SELECT id, project_id, workspace_id, parent_id, slug, directory, title, version, \
             share_url, summary, revert, permission, \
             time_created, time_updated, time_compacting, time_archived, \
             total_input_tokens, total_output_tokens, total_cost_usd, token_by_agent \
             FROM session WHERE project_id = ? AND time_archived IS NULL \
             ORDER BY time_created ASC",
        )
        .bind(&project_id.0)
        .fetch_all(db)
        .await?
    };

    rows.iter().map(row_to_session).collect()
}

pub async fn session_create(db: &SqlitePool, session: &Session) -> Result<Session> {
    let summary = session
        .summary
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let revert = session
        .revert
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let permission = session
        .permission
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let workspace_id = session.workspace_id.as_ref().map(|w| w.0.clone());
    let parent_id = session.parent_id.as_ref().map(|p| p.0.clone());

    sqlx::query(
        "INSERT INTO session \
         (id, project_id, workspace_id, parent_id, slug, directory, title, version, \
          share_url, summary, revert, permission, \
          time_created, time_updated, time_compacting, time_archived, \
          total_input_tokens, total_output_tokens, total_cost_usd, token_by_agent) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&session.id.0)
    .bind(&session.project_id.0)
    .bind(&workspace_id)
    .bind(&parent_id)
    .bind(&session.slug)
    .bind(&session.directory)
    .bind(&session.title)
    .bind(&session.version)
    .bind(&session.share_url)
    .bind(&summary)
    .bind(&revert)
    .bind(&permission)
    .bind(session.time_created)
    .bind(session.time_updated)
    .bind(session.time_compacting)
    .bind(session.time_archived)
    .bind(session.total_input_tokens)
    .bind(session.total_output_tokens)
    .bind(session.total_cost_usd)
    .bind(&session.token_by_agent)
    .execute(db)
    .await?;

    Ok(session.clone())
}

pub async fn session_update(db: &SqlitePool, session: &Session) -> Result<Session> {
    let summary = session
        .summary
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let revert = session
        .revert
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let permission = session
        .permission
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let workspace_id = session.workspace_id.as_ref().map(|w| w.0.clone());
    let parent_id = session.parent_id.as_ref().map(|p| p.0.clone());

    sqlx::query(
        "UPDATE session SET \
         project_id = ?, workspace_id = ?, parent_id = ?, slug = ?, directory = ?, \
         title = ?, version = ?, share_url = ?, summary = ?, revert = ?, \
         permission = ?, time_updated = ?, time_compacting = ?, time_archived = ?, \
         total_input_tokens = ?, total_output_tokens = ?, total_cost_usd = ?, token_by_agent = ? \
         WHERE id = ?",
    )
    .bind(&session.project_id.0)
    .bind(&workspace_id)
    .bind(&parent_id)
    .bind(&session.slug)
    .bind(&session.directory)
    .bind(&session.title)
    .bind(&session.version)
    .bind(&session.share_url)
    .bind(&summary)
    .bind(&revert)
    .bind(&permission)
    .bind(session.time_updated)
    .bind(session.time_compacting)
    .bind(session.time_archived)
    .bind(session.total_input_tokens)
    .bind(session.total_output_tokens)
    .bind(session.total_cost_usd)
    .bind(&session.token_by_agent)
    .bind(&session.id.0)
    .execute(db)
    .await?;

    Ok(session.clone())
}

pub async fn session_delete(db: &SqlitePool, id: &SessionId) -> Result<bool> {
    let result = sqlx::query("DELETE FROM session WHERE id = ?")
        .bind(&id.0)
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn session_add_tokens(
    db: &sqlx::SqlitePool,
    session_id: &crate::models::SessionId,
    input: i64,
    output: i64,
    cost: f64,
    agent: &str,
) -> Result<()> {
    // Update totals
    sqlx::query(
        "UPDATE session SET
            total_input_tokens = total_input_tokens + ?,
            total_output_tokens = total_output_tokens + ?,
            total_cost_usd = total_cost_usd + ?,
            time_updated = ?
         WHERE id = ?"
    )
    .bind(input).bind(output).bind(cost)
    .bind(chrono::Utc::now().timestamp_millis())
    .bind(&session_id.0)
    .execute(db).await?;

    // Read current per-agent JSON and update it
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT token_by_agent FROM session WHERE id = ?"
    )
    .bind(&session_id.0)
    .fetch_optional(db).await?;

    if let Some((json_str,)) = row {
        let mut map: std::collections::HashMap<String, serde_json::Value> =
            serde_json::from_str(&json_str).unwrap_or_default();
        let entry = map.entry(agent.to_string()).or_insert_with(|| {
            serde_json::json!({"input_tokens": 0, "output_tokens": 0, "cost_usd": 0.0})
        });
        let obj = entry.as_object_mut().unwrap();
        let prev_in = obj.get("input_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        let prev_out = obj.get("output_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        let prev_cost = obj.get("cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
        obj.insert("input_tokens".to_string(), serde_json::json!(prev_in + input));
        obj.insert("output_tokens".to_string(), serde_json::json!(prev_out + output));
        obj.insert("cost_usd".to_string(), serde_json::json!(prev_cost + cost));
        let new_json = serde_json::to_string(&map).unwrap_or_default();
        sqlx::query("UPDATE session SET token_by_agent = ? WHERE id = ?")
            .bind(&new_json)
            .bind(&session_id.0)
            .execute(db).await?;
    }

    Ok(())
}

pub async fn session_get_token_summary(
    db: &sqlx::SqlitePool,
    session_id: &crate::models::SessionId,
) -> Result<crate::models::TokenSummary> {
    let row: Option<(i64, i64, f64, String)> = sqlx::query_as(
        "SELECT total_input_tokens, total_output_tokens, total_cost_usd, token_by_agent
         FROM session WHERE id = ?"
    )
    .bind(&session_id.0)
    .fetch_optional(db).await?;

    if let Some((input, output, cost, by_agent_json)) = row {
        let by_agent: std::collections::HashMap<String, crate::models::AgentTokenUsage> =
            serde_json::from_str(&by_agent_json).unwrap_or_default();
        Ok(crate::models::TokenSummary {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            total_cost_usd: cost,
            by_agent,
        })
    } else {
        Ok(crate::models::TokenSummary::default())
    }
}

// ---------------------------------------------------------------------------
// Message CRUD
// ---------------------------------------------------------------------------

pub async fn message_get(db: &SqlitePool, id: &MessageId) -> Result<Message> {
    let row = sqlx::query(
        "SELECT id, session_id, role, parent_id, agent, model_id, provider_id, \
         system, finish, error, summary, cost, tokens, time_created, time_completed \
         FROM message WHERE id = ?",
    )
    .bind(&id.0)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| QuickcodeError::NotFound {
        message: format!("message {}", id),
    })?;

    let parts = load_parts_for_message(db, id).await?;
    row_to_message(&row, parts)
}

pub async fn message_list(
    db: &SqlitePool,
    session_id: &SessionId,
    cursor: Option<&MessageId>,
) -> Result<Vec<Message>> {
    let rows = match cursor {
        None => {
            sqlx::query(
                "SELECT id, session_id, role, parent_id, agent, model_id, provider_id, \
                 system, finish, error, summary, cost, tokens, time_created, time_completed \
                 FROM message WHERE session_id = ? ORDER BY time_created ASC",
            )
            .bind(&session_id.0)
            .fetch_all(db)
            .await?
        }
        Some(cursor_id) => {
            let cursor_row = sqlx::query("SELECT time_created FROM message WHERE id = ?")
                .bind(&cursor_id.0)
                .fetch_optional(db)
                .await?
                .ok_or_else(|| QuickcodeError::NotFound {
                    message: format!("cursor message {}", cursor_id),
                })?;
            let cursor_time: i64 = cursor_row.try_get("time_created")?;

            sqlx::query(
                "SELECT id, session_id, role, parent_id, agent, model_id, provider_id, \
                 system, finish, error, summary, cost, tokens, time_created, time_completed \
                 FROM message WHERE session_id = ? AND time_created > ? \
                 ORDER BY time_created ASC",
            )
            .bind(&session_id.0)
            .bind(cursor_time)
            .fetch_all(db)
            .await?
        }
    };

    let mut messages = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: String = row.try_get("id")?;
        let mid = MessageId(id);
        let parts = load_parts_for_message(db, &mid).await?;
        messages.push(row_to_message(row, parts)?);
    }
    Ok(messages)
}

pub async fn message_create_user(db: &SqlitePool, msg: &UserMessage) -> Result<UserMessage> {
    sqlx::query(
        "INSERT INTO message \
         (id, session_id, role, parent_id, agent, model_id, provider_id, \
          system, finish, error, summary, cost, tokens, time_created, time_completed) \
         VALUES (?, ?, 'user', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, '{}', ?, NULL)",
    )
    .bind(&msg.id.0)
    .bind(&msg.session_id.0)
    .bind(msg.time)
    .execute(db)
    .await?;

    Ok(msg.clone())
}

pub async fn message_create_assistant(
    db: &SqlitePool,
    msg: &AssistantMessage,
) -> Result<AssistantMessage> {
    let system = serde_json::to_string(&msg.system)?;
    let finish = msg
        .finish
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let error = msg.error.as_ref().map(serde_json::to_string).transpose()?;
    let tokens = serde_json::to_string(&msg.tokens)?;
    let parent_id = msg.parent_id.as_ref().map(|p| p.0.clone());

    sqlx::query(
        "INSERT INTO message \
         (id, session_id, role, parent_id, agent, model_id, provider_id, \
          system, finish, error, summary, cost, tokens, time_created, time_completed) \
         VALUES (?, ?, 'assistant', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&msg.id.0)
    .bind(&msg.session_id.0)
    .bind(&parent_id)
    .bind(&msg.agent)
    .bind(&msg.model_id)
    .bind(&msg.provider_id)
    .bind(&system)
    .bind(&finish)
    .bind(&error)
    .bind(&msg.summary)
    .bind(msg.cost)
    .bind(&tokens)
    .bind(msg.time_created)
    .bind(msg.time_completed)
    .execute(db)
    .await?;

    Ok(msg.clone())
}

pub async fn message_update_assistant(
    db: &SqlitePool,
    msg: &AssistantMessage,
) -> Result<AssistantMessage> {
    let system = serde_json::to_string(&msg.system)?;
    let finish = msg
        .finish
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let error = msg.error.as_ref().map(serde_json::to_string).transpose()?;
    let tokens = serde_json::to_string(&msg.tokens)?;
    let parent_id = msg.parent_id.as_ref().map(|p| p.0.clone());

    sqlx::query(
        "UPDATE message SET \
         parent_id = ?, agent = ?, model_id = ?, provider_id = ?, \
         system = ?, finish = ?, error = ?, summary = ?, \
         cost = ?, tokens = ?, time_completed = ? \
         WHERE id = ?",
    )
    .bind(&parent_id)
    .bind(&msg.agent)
    .bind(&msg.model_id)
    .bind(&msg.provider_id)
    .bind(&system)
    .bind(&finish)
    .bind(&error)
    .bind(&msg.summary)
    .bind(msg.cost)
    .bind(&tokens)
    .bind(msg.time_completed)
    .bind(&msg.id.0)
    .execute(db)
    .await?;

    Ok(msg.clone())
}

// ---------------------------------------------------------------------------
// Part CRUD
// ---------------------------------------------------------------------------

pub async fn part_create(db: &SqlitePool, part: &Part) -> Result<Part> {
    let id = part_id(part);
    let message_id = part_message_id(part);
    let session_id = part_session_id(part);
    let type_str = part_type_str(part);
    let time_created = part_time_created(part);
    // Serialize the entire Part enum; the `type` tag is embedded in the JSON
    // (because of `#[serde(tag = "type", rename_all = "snake_case")]`) but we
    // also store the type in its own column for efficient querying.
    let data = serde_json::to_string(part)?;

    // Determine the next position for this message.
    let position_row = sqlx::query("SELECT COUNT(*) AS cnt FROM part WHERE message_id = ?")
        .bind(&message_id.0)
        .fetch_one(db)
        .await?;
    let position: i64 = position_row.try_get("cnt")?;

    sqlx::query(
        "INSERT INTO part (id, message_id, session_id, type, data, position, time_created) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id.0)
    .bind(&message_id.0)
    .bind(&session_id.0)
    .bind(type_str)
    .bind(&data)
    .bind(position)
    .bind(time_created)
    .execute(db)
    .await?;

    Ok(part.clone())
}

pub async fn part_update(db: &SqlitePool, part: &Part) -> Result<Part> {
    let id = part_id(part);
    let type_str = part_type_str(part);
    let data = serde_json::to_string(part)?;

    sqlx::query("UPDATE part SET type = ?, data = ? WHERE id = ?")
        .bind(type_str)
        .bind(&data)
        .bind(&id.0)
        .execute(db)
        .await?;

    Ok(part.clone())
}

pub async fn part_list(db: &SqlitePool, message_id: &MessageId) -> Result<Vec<Part>> {
    load_parts_for_message(db, message_id).await
}

// ---------------------------------------------------------------------------
// Permission CRUD
// ---------------------------------------------------------------------------

pub async fn permission_get(
    db: &SqlitePool,
    project_id: &ProjectId,
) -> Result<Option<Permission>> {
    let row = sqlx::query(
        "SELECT project_id, data, time_created, time_updated \
         FROM permission WHERE project_id = ?",
    )
    .bind(&project_id.0)
    .fetch_optional(db)
    .await?;

    match row {
        None => Ok(None),
        Some(row) => {
            let data_str: String = row.try_get("data")?;
            let data: Vec<Rule> = serde_json::from_str(&data_str)?;
            Ok(Some(Permission {
                project_id: ProjectId(row.try_get("project_id")?),
                data,
                time_created: row.try_get("time_created")?,
                time_updated: row.try_get("time_updated")?,
            }))
        }
    }
}

pub async fn permission_upsert(db: &SqlitePool, permission: &Permission) -> Result<Permission> {
    let data = serde_json::to_string(&permission.data)?;

    sqlx::query(
        "INSERT INTO permission (project_id, data, time_created, time_updated) \
         VALUES (?, ?, ?, ?) \
         ON CONFLICT(project_id) DO UPDATE SET \
             data = excluded.data, \
             time_updated = excluded.time_updated",
    )
    .bind(&permission.project_id.0)
    .bind(&data)
    .bind(permission.time_created)
    .bind(permission.time_updated)
    .execute(db)
    .await?;

    Ok(permission.clone())
}

// ---------------------------------------------------------------------------
// Todo CRUD
// ---------------------------------------------------------------------------

pub async fn todo_list(db: &SqlitePool, session_id: &SessionId) -> Result<Vec<Todo>> {
    let rows = sqlx::query(
        "SELECT id, session_id, content, status, priority, position, time_created, time_updated \
         FROM todo WHERE session_id = ? ORDER BY position ASC, time_created ASC",
    )
    .bind(&session_id.0)
    .fetch_all(db)
    .await?;

    rows.iter().map(row_to_todo).collect()
}

pub async fn todo_create(db: &SqlitePool, todo: &Todo) -> Result<Todo> {
    let status = serde_json::to_string(&todo.status)?;
    let status = status.trim_matches('"').to_string();
    let priority = serde_json::to_string(&todo.priority)?;
    let priority = priority.trim_matches('"').to_string();

    sqlx::query(
        "INSERT INTO todo \
         (id, session_id, content, status, priority, position, time_created, time_updated) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&todo.id)
    .bind(&todo.session_id.0)
    .bind(&todo.content)
    .bind(&status)
    .bind(&priority)
    .bind(todo.position)
    .bind(todo.time_created)
    .bind(todo.time_updated)
    .execute(db)
    .await?;

    Ok(todo.clone())
}

pub async fn todo_update(db: &SqlitePool, todo: &Todo) -> Result<Todo> {
    let status = serde_json::to_string(&todo.status)?;
    let status = status.trim_matches('"').to_string();
    let priority = serde_json::to_string(&todo.priority)?;
    let priority = priority.trim_matches('"').to_string();

    sqlx::query(
        "UPDATE todo SET \
         content = ?, status = ?, priority = ?, position = ?, time_updated = ? \
         WHERE id = ?",
    )
    .bind(&todo.content)
    .bind(&status)
    .bind(&priority)
    .bind(todo.position)
    .bind(todo.time_updated)
    .bind(&todo.id)
    .execute(db)
    .await?;

    Ok(todo.clone())
}

pub async fn todo_delete(db: &SqlitePool, id: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM todo WHERE id = ?")
        .bind(id)
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Memory CRUD
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub project_id: Option<String>,
    pub session_id: Option<String>,
    pub key: String,
    pub value: String,
    pub scope: String,
    pub time_created: i64,
    pub time_updated: i64,
}

/// Compute a deterministic id for a memory entry from its unique coordinates.
fn memory_id(scope: &str, project_id: Option<&str>, session_id: Option<&str>, key: &str) -> String {
    use sha2::{Digest, Sha256};
    let raw = format!(
        "{}:{}:{}:{}",
        scope,
        project_id.unwrap_or(""),
        session_id.unwrap_or(""),
        key
    );
    let hash = Sha256::digest(raw.as_bytes());
    let hex: String = hash.iter().take(8).map(|b| format!("{:02x}", b)).collect();
    format!("mem_{}", hex)
}

fn row_to_memory(row: &SqliteRow) -> MemoryEntry {
    MemoryEntry {
        id: row.try_get("id").unwrap_or_default(),
        project_id: row.try_get::<Option<String>, _>("project_id").ok().flatten(),
        session_id: row.try_get::<Option<String>, _>("session_id").ok().flatten(),
        key: row.try_get("key").unwrap_or_default(),
        value: row.try_get("value").unwrap_or_default(),
        scope: row.try_get("scope").unwrap_or_default(),
        time_created: row.try_get("time_created").unwrap_or(0),
        time_updated: row.try_get("time_updated").unwrap_or(0),
    }
}

/// Upsert a memory entry. The entry is identified by (scope, project_id, session_id, key).
pub async fn memory_set(
    db: &SqlitePool,
    project_id: Option<&str>,
    session_id: Option<&str>,
    key: &str,
    value: &str,
    scope: &str,
) -> Result<MemoryEntry> {
    let now = chrono::Utc::now().timestamp_millis();
    let id = memory_id(scope, project_id, session_id, key);

    sqlx::query(
        "INSERT INTO memory (id, project_id, session_id, key, value, scope, time_created, time_updated) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(id) DO UPDATE SET value = excluded.value, time_updated = excluded.time_updated",
    )
    .bind(&id)
    .bind(project_id)
    .bind(session_id)
    .bind(key)
    .bind(value)
    .bind(scope)
    .bind(now)
    .bind(now)
    .execute(db)
    .await?;

    Ok(MemoryEntry {
        id,
        project_id: project_id.map(String::from),
        session_id: session_id.map(String::from),
        key: key.to_string(),
        value: value.to_string(),
        scope: scope.to_string(),
        time_created: now,
        time_updated: now,
    })
}

/// Retrieve a memory entry by its unique coordinates. Returns None if not found.
pub async fn memory_get(
    db: &SqlitePool,
    project_id: Option<&str>,
    session_id: Option<&str>,
    key: &str,
    scope: &str,
) -> Result<Option<MemoryEntry>> {
    let id = memory_id(scope, project_id, session_id, key);
    let row = sqlx::query(
        "SELECT id, project_id, session_id, key, value, scope, time_created, time_updated \
         FROM memory WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(db)
    .await?;
    Ok(row.as_ref().map(row_to_memory))
}

/// Delete a single memory entry. Returns true if a row was deleted.
pub async fn memory_delete(
    db: &SqlitePool,
    project_id: Option<&str>,
    session_id: Option<&str>,
    key: &str,
    scope: &str,
) -> Result<bool> {
    let id = memory_id(scope, project_id, session_id, key);
    let result = sqlx::query("DELETE FROM memory WHERE id = ?")
        .bind(&id)
        .execute(db)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Delete all session-scoped entries for a session (call at session end to clean up short-term memory).
pub async fn memory_delete_by_session(db: &SqlitePool, session_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM memory WHERE session_id = ?")
        .bind(session_id)
        .execute(db)
        .await?;
    Ok(())
}

/// List memory entries. Optional filters: `scope`, `project_id`, `session_id`.
/// Pass `None` to skip that filter.
pub async fn memory_list(
    db: &SqlitePool,
    project_id: Option<&str>,
    session_id: Option<&str>,
    scope: Option<&str>,
) -> Result<Vec<MemoryEntry>> {
    let rows = sqlx::query(
        "SELECT id, project_id, session_id, key, value, scope, time_created, time_updated \
         FROM memory ORDER BY scope, key",
    )
    .fetch_all(db)
    .await?;

    let entries = rows
        .iter()
        .filter_map(|r| {
            let entry = row_to_memory(r);
            if let Some(s) = scope {
                if entry.scope != s {
                    return None;
                }
            }
            if let Some(pid) = project_id {
                if entry.project_id.as_deref() != Some(pid) {
                    return None;
                }
            }
            if let Some(sid) = session_id {
                if entry.session_id.as_deref() != Some(sid) {
                    return None;
                }
            }
            Some(entry)
        })
        .collect();

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_db() -> Arc<sqlx::SqlitePool> {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
        use std::str::FromStr;

        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .unwrap()
            .journal_mode(SqliteJournalMode::Wal);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(opts)
            .await
            .unwrap();

        // Execute each statement individually
        for stmt in SCHEMA.split(';') {
            let stmt = stmt.trim();
            if !stmt.is_empty() {
                sqlx::query(stmt).execute(&pool).await.unwrap();
            }
        }

        Arc::new(pool)
    }

    fn make_project(id: &str) -> Project {
        let now = chrono::Utc::now().timestamp_millis();
        Project {
            id: ProjectId(id.to_string()),
            worktree: format!("/tmp/{}", id),
            vcs: None,
            name: Some(format!("Project {}", id)),
            icon_url: None,
            icon_color: None,
            sandboxes: vec![],
            commands: None,
            time_created: now,
            time_updated: now,
            time_initialized: None,
        }
    }

    fn make_session(project_id: &ProjectId) -> Session {
        let now = chrono::Utc::now().timestamp_millis();
        Session {
            id: SessionId::new(),
            project_id: project_id.clone(),
            workspace_id: None,
            parent_id: None,
            slug: "test-session".to_string(),
            directory: "/tmp/test".to_string(),
            title: "Test Session".to_string(),
            version: "1".to_string(),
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
        }
    }

    fn make_user_message(session_id: &SessionId) -> UserMessage {
        let now = chrono::Utc::now().timestamp_millis();
        UserMessage {
            id: MessageId::new(),
            session_id: session_id.clone(),
            parts: vec![],
            time: now,
        }
    }

    #[tokio::test]
    async fn test_session_create_and_get() {
        let db = test_db().await;
        let project = make_project("proj1");
        project_create(&db, &project).await.unwrap();

        let session = make_session(&project.id);
        let created = session_create(&db, &session).await.unwrap();
        assert_eq!(created.id, session.id);
        assert_eq!(created.project_id, project.id);

        let fetched = session_get(&db, &session.id).await.unwrap();
        assert_eq!(fetched.id, session.id);
        assert_eq!(fetched.title, "Test Session");
    }

    #[tokio::test]
    async fn test_session_list_by_project() {
        let db = test_db().await;
        let project = make_project("proj2");
        project_create(&db, &project).await.unwrap();

        let s1 = make_session(&project.id);
        let s2 = make_session(&project.id);
        session_create(&db, &s1).await.unwrap();
        session_create(&db, &s2).await.unwrap();

        let sessions = session_list(&db, &project.id, false).await.unwrap();
        assert_eq!(sessions.len(), 2);
    }

    #[tokio::test]
    async fn test_session_delete() {
        let db = test_db().await;
        let project = make_project("proj3");
        project_create(&db, &project).await.unwrap();

        let session = make_session(&project.id);
        session_create(&db, &session).await.unwrap();

        let deleted = session_delete(&db, &session.id).await.unwrap();
        assert!(deleted);

        let result = session_get(&db, &session.id).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_session_delete_nonexistent() {
        let db = test_db().await;
        let fake_id = SessionId("s_NONEXISTENT".to_string());
        let deleted = session_delete(&db, &fake_id).await.unwrap();
        assert!(!deleted);
    }

    #[tokio::test]
    async fn test_message_create_user() {
        let db = test_db().await;
        let project = make_project("proj4");
        project_create(&db, &project).await.unwrap();
        let session = make_session(&project.id);
        session_create(&db, &session).await.unwrap();

        let msg = make_user_message(&session.id);
        let created = message_create_user(&db, &msg).await.unwrap();
        assert_eq!(created.id, msg.id);
        assert_eq!(created.session_id, session.id);
    }

    #[tokio::test]
    async fn test_part_create_and_list() {
        let db = test_db().await;
        let project = make_project("proj5");
        project_create(&db, &project).await.unwrap();
        let session = make_session(&project.id);
        session_create(&db, &session).await.unwrap();

        let msg = make_user_message(&session.id);
        message_create_user(&db, &msg).await.unwrap();

        let now = chrono::Utc::now().timestamp_millis();
        let part = Part::Text(TextPart {
            id: PartId::new(),
            message_id: msg.id.clone(),
            session_id: session.id.clone(),
            text: "Hello, world!".to_string(),
            time_start: now,
            time_end: None,
            metadata: None,
        });

        part_create(&db, &part).await.unwrap();

        let parts = part_list(&db, &msg.id).await.unwrap();
        assert_eq!(parts.len(), 1);
        if let Part::Text(tp) = &parts[0] {
            assert_eq!(tp.text, "Hello, world!");
        } else {
            panic!("Expected text part");
        }
    }

    #[tokio::test]
    async fn test_permission_crud() {
        let db = test_db().await;
        let project = make_project("proj6");
        project_create(&db, &project).await.unwrap();

        // Initially no permission entry
        let result = permission_get(&db, &project.id).await.unwrap();
        assert!(result.is_none());

        let now = chrono::Utc::now().timestamp_millis();
        let perm = Permission {
            project_id: project.id.clone(),
            data: vec![Rule {
                permission: "bash".to_string(),
                pattern: "/tmp/*".to_string(),
                action: Action::Allow,
                always: false,
            }],
            time_created: now,
            time_updated: now,
        };

        permission_upsert(&db, &perm).await.unwrap();

        let fetched = permission_get(&db, &project.id).await.unwrap();
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.data.len(), 1);
        assert_eq!(fetched.data[0].permission, "bash");
    }

    #[tokio::test]
    async fn test_permission_upsert_updates() {
        let db = test_db().await;
        let project = make_project("proj7");
        project_create(&db, &project).await.unwrap();

        let now = chrono::Utc::now().timestamp_millis();
        let perm1 = Permission {
            project_id: project.id.clone(),
            data: vec![Rule {
                permission: "bash".to_string(),
                pattern: "**".to_string(),
                action: Action::Allow,
                always: false,
            }],
            time_created: now,
            time_updated: now,
        };
        permission_upsert(&db, &perm1).await.unwrap();

        let perm2 = Permission {
            project_id: project.id.clone(),
            data: vec![
                Rule {
                    permission: "bash".to_string(),
                    pattern: "**".to_string(),
                    action: Action::Allow,
                    always: false,
                },
                Rule {
                    permission: "lsp".to_string(),
                    pattern: "**".to_string(),
                    action: Action::Deny,
                    always: false,
                },
            ],
            time_created: now,
            time_updated: now + 1000,
        };
        permission_upsert(&db, &perm2).await.unwrap();

        let fetched = permission_get(&db, &project.id).await.unwrap().unwrap();
        assert_eq!(fetched.data.len(), 2);
    }

    #[tokio::test]
    async fn test_session_update() {
        let db = test_db().await;
        let project = make_project("proj8");
        project_create(&db, &project).await.unwrap();
        let mut session = make_session(&project.id);
        session_create(&db, &session).await.unwrap();

        session.title = "Updated Title".to_string();
        session_update(&db, &session).await.unwrap();

        let fetched = session_get(&db, &session.id).await.unwrap();
        assert_eq!(fetched.title, "Updated Title");
    }
}

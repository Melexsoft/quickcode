use async_trait::async_trait;
use serde_json::Value;

use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

async fn check_external_modification(path: &std::path::Path) -> Option<String> {
    let metadata = tokio::fs::metadata(path).await.ok()?;
    let modified = metadata.modified().ok()?;
    let elapsed = modified.elapsed().ok()?;
    // Warn if modified in last 60 seconds (but after program start)
    // This is a conservative heuristic — a full impl would track per-session write times
    if elapsed.as_secs() < 60 {
        Some(format!(
            "Warning: file was modified {} seconds ago — it may have been changed externally",
            elapsed.as_secs()
        ))
    } else {
        None
    }
}

pub struct WriteTool;

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "Write content to a file. Creates parent directories as needed. Overwrites any existing file."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute or relative path to the file to write"
                },
                "content": {
                    "type": "string",
                    "description": "Content to write to the file"
                }
            },
            "required": ["path", "content"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path_str = args["path"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: path".into()))?;

        let content = args["content"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: content".into()))?;

        // Resolve path
        let path = {
            let p = std::path::Path::new(path_str);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::path::Path::new(&ctx.instance_dir).join(p)
            }
        };

        // Canonicalize to resolve symlinks before boundary checks.
        // For new files, canonicalize the parent and rejoin the filename.
        let path = if path.exists() {
            tokio::fs::canonicalize(&path).await.unwrap_or(path)
        } else if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            let canonical_parent = tokio::fs::canonicalize(parent)
                .await
                .unwrap_or_else(|_| parent.to_path_buf());
            canonical_parent.join(name)
        } else {
            path
        };

        let canonical_instance = tokio::fs::canonicalize(&ctx.instance_dir)
            .await
            .unwrap_or_else(|_| std::path::PathBuf::from(&ctx.instance_dir));
        let canonical_worktree = tokio::fs::canonicalize(&ctx.worktree)
            .await
            .unwrap_or_else(|_| std::path::PathBuf::from(&ctx.worktree));

        // Check external directory permission if needed
        let in_instance = path.starts_with(&canonical_instance);
        let in_worktree = ctx.worktree != "/" && path.starts_with(&canonical_worktree);
        if !in_instance && !in_worktree {
            ctx.permission
                .check(
                    &ctx.session_id,
                    crate::permission::PERM_EXTERNAL_DIRECTORY,
                    path.to_string_lossy().as_ref(),
                    &ctx.permission_rules,
                    None,
                )
                .await?;
        }

        // Mtime check: warn if file already exists and was recently modified externally
        let mtime_warning = check_external_modification(&path).await;

        // Create parent directories
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let content_bytes = content.as_bytes().len();
        let abs_path = path.clone();
        tokio::fs::write(&path, content.as_bytes()).await?;

        // Attempt to get LSP diagnostics after write (spec §7.10, best-effort)
        let diagnostics = fetch_lsp_diagnostics(&abs_path, &content, ctx).await;
        let mut output = ToolOutput::text(format!("Written {} bytes to {}", content_bytes, abs_path.display()))
            .with_title(format!("Write: {}", abs_path.file_name().unwrap_or_default().to_string_lossy()));

        // Merge mtime warning and diagnostics into metadata
        let has_warning = mtime_warning.is_some();
        let has_diagnostics = !diagnostics.is_empty();
        if has_warning || has_diagnostics {
            let mut meta = serde_json::Map::new();
            if let Some(warning) = mtime_warning {
                meta.insert("warning".to_string(), serde_json::json!(warning));
            }
            if has_diagnostics {
                meta.insert("diagnostics".to_string(), serde_json::json!(diagnostics));
            }
            output.metadata = Some(serde_json::Value::Object(meta));
        }
        Ok(output)
    }
}

/// Fetch LSP diagnostics for the just-written file (spec §7.10).
/// Returns up to 20 error/warning items. Returns empty vec if LSP is unavailable.
async fn fetch_lsp_diagnostics(
    path: &std::path::Path,
    content: &str,
    ctx: &ToolContext,
) -> Vec<serde_json::Value> {
    let Some(ref lsp) = ctx.lsp else {
        return vec![];
    };
    let path_str = path.to_string_lossy();
    lsp.get_file_diagnostics(&path_str, content, 1500, 20).await
}

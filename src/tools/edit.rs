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

pub struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Edit a file by replacing a specific string with a new string. Supports replacing the first occurrence or all occurrences."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute or relative path to the file to edit"
                },
                "old_string": {
                    "type": "string",
                    "description": "Exact string to find and replace"
                },
                "new_string": {
                    "type": "string",
                    "description": "Replacement string"
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace all occurrences (default false)"
                }
            },
            "required": ["path", "old_string", "new_string"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path_str = args["path"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: path".into()))?;

        let old_string = args["old_string"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: old_string".into()))?;

        let new_string = args["new_string"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: new_string".into()))?;

        let replace_all = args["replace_all"].as_bool().unwrap_or(false);

        // Resolve path
        let path = {
            let p = std::path::Path::new(path_str);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::path::Path::new(&ctx.instance_dir).join(p)
            }
        };

        // Canonicalize to resolve symlinks before boundary checks
        let path = tokio::fs::canonicalize(&path).await.unwrap_or(path);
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

        // Mtime check: warn if file was recently modified externally
        let mtime_warning = check_external_modification(&path).await;

        // Read file
        let content = tokio::fs::read_to_string(&path).await?;

        // Check old_string exists
        let occurrences = content.matches(old_string).count();
        if occurrences == 0 {
            return Err(QuickcodeError::Tool(
                "old_string not found in file".into(),
            ));
        }

        // If not replace_all, ensure uniqueness
        if !replace_all && occurrences > 1 {
            return Err(QuickcodeError::Tool(
                "old_string is not unique in the file. Provide more context to make it unique."
                    .into(),
            ));
        }

        // Count lines before edit for diff summary
        let old_line_count = content.lines().count();

        // Perform replacement
        let new_content = if replace_all {
            content.replace(old_string, new_string)
        } else {
            content.replacen(old_string, new_string, 1)
        };

        let new_line_count = new_content.lines().count();

        // Write back
        tokio::fs::write(&path, new_content.as_bytes()).await?;

        let lines_changed = if new_line_count >= old_line_count {
            format!("+{} lines", new_line_count - old_line_count)
        } else {
            format!("-{} lines", old_line_count - new_line_count)
        };

        let replacements = if replace_all { occurrences } else { 1 };

        // Attempt to get LSP diagnostics after edit (spec §7.10, best-effort)
        let diagnostics = if let Some(ref lsp) = ctx.lsp {
            let path_str = path.to_string_lossy();
            lsp.get_file_diagnostics(&path_str, &new_content, 1500, 20).await
        } else {
            vec![]
        };

        let mut output = ToolOutput::text(format!(
            "Edited {}: {} replacement(s), {} (was {} lines, now {} lines)",
            path.display(),
            replacements,
            lines_changed,
            old_line_count,
            new_line_count
        ));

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

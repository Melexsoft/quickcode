use async_trait::async_trait;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;
use crate::models::Attachment;

const TEXT_TRUNCATE_BYTES: usize = 50 * 1024; // 50 KB
const MAX_LINE_LEN: usize = 2000;
const BINARY_PROBE_BYTES: usize = 512;

static BINARY_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "pdf", "zip", "exe", "bin", "ico",
];

fn is_binary_extension(ext: &str) -> bool {
    BINARY_EXTENSIONS.contains(&ext.to_lowercase().as_str())
}

fn mime_for_extension(ext: &str) -> &'static str {
    match ext.to_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "exe" | "bin" => "application/octet-stream",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

async fn probe_binary(path: &std::path::Path) -> std::io::Result<bool> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut buf = vec![0u8; BINARY_PROBE_BYTES];
    let n = file.read(&mut buf).await?;
    Ok(buf[..n].contains(&0u8))
}

pub struct ReadTool;

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn description(&self) -> &str {
        "Read the contents of a file. Returns the file content as text. For binary files (images, PDFs, etc.), returns them as attachments."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute or relative path to the file"
                },
                "start_line": {
                    "type": "integer",
                    "description": "Optional: start line (1-based)"
                },
                "end_line": {
                    "type": "integer",
                    "description": "Optional: end line (1-based, inclusive)"
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path_str = args["path"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: path".into()))?;

        let start_line = args["start_line"].as_u64().map(|v| v as usize);
        let end_line = args["end_line"].as_u64().map(|v| v as usize);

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

        // Check external directory permission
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

        // Determine extension
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let is_binary = if is_binary_extension(&ext) {
            true
        } else {
            probe_binary(&path).await.unwrap_or(false)
        };

        if is_binary {
            let data = tokio::fs::read(&path).await?;
            let media_type = mime_for_extension(&ext).to_string();
            let filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string());

            return Ok(ToolOutput {
                output: format!(
                    "Binary file: {} ({} bytes)",
                    path.display(),
                    data.len()
                ),
                title: filename.clone(),
                metadata: None,
                attachments: vec![Attachment {
                    media_type,
                    data,
                    filename,
                }],
            });
        }

        // Read text file
        let content = tokio::fs::read(&path).await?;
        // Truncate at 50 KB before decoding to avoid huge allocations
        let content = if content.len() > TEXT_TRUNCATE_BYTES {
            &content[..TEXT_TRUNCATE_BYTES]
        } else {
            &content
        };
        let text = String::from_utf8_lossy(content).into_owned();

        let all_lines: Vec<&str> = text.lines().collect();
        let total_lines = all_lines.len();

        let use_range = start_line.is_some() || end_line.is_some();
        let start = start_line.map(|s| s.saturating_sub(1)).unwrap_or(0);
        let end = end_line
            .map(|e| e.min(total_lines))
            .unwrap_or(total_lines);

        let selected = &all_lines[start.min(total_lines)..end.min(total_lines)];

        let output = if use_range {
            // Raw lines without line numbers for range reads
            selected
                .iter()
                .map(|line| {
                    if line.len() > MAX_LINE_LEN {
                        &line[..MAX_LINE_LEN]
                    } else {
                        line
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            // Prefix with line numbers for full file reads
            selected
                .iter()
                .enumerate()
                .map(|(i, line)| {
                    let line_no = start + i + 1;
                    let truncated = if line.len() > MAX_LINE_LEN {
                        &line[..MAX_LINE_LEN]
                    } else {
                        line
                    };
                    format!("{:>4}\t{}", line_no, truncated)
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string());

        Ok(ToolOutput {
            output,
            title,
            metadata: None,
            attachments: vec![],
        })
    }
}

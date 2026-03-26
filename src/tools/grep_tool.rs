use async_trait::async_trait;
use glob::Pattern;
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::Value;

use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

const MAX_MATCHES: usize = 100;
const MAX_LINE_LEN: usize = 500;

pub struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents using a regex pattern. Respects .gitignore. Returns matching lines with file path and line number."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Regex pattern to search for"
                },
                "path": {
                    "type": "string",
                    "description": "Root directory to search in (default: project directory)"
                },
                "file_pattern": {
                    "type": "string",
                    "description": "Glob pattern to filter files (e.g., *.rs)"
                },
                "case_sensitive": {
                    "type": "boolean",
                    "description": "Case sensitive search (default true)"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let pattern_str = args["pattern"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: pattern".into()))?;

        let case_sensitive = args["case_sensitive"].as_bool().unwrap_or(true);

        let root = args["path"]
            .as_str()
            .map(|p| {
                let pb = std::path::Path::new(p);
                if pb.is_absolute() {
                    pb.to_path_buf()
                } else {
                    std::path::Path::new(&ctx.instance_dir).join(pb)
                }
            })
            .unwrap_or_else(|| std::path::PathBuf::from(&ctx.instance_dir));

        let file_pattern = args["file_pattern"]
            .as_str()
            .map(|p| Pattern::new(p).map_err(|e| QuickcodeError::Tool(format!("invalid file pattern: {}", e))))
            .transpose()?;

        let regex = RegexBuilder::new(pattern_str)
            .case_insensitive(!case_sensitive)
            .build()
            .map_err(|e| QuickcodeError::Tool(format!("invalid regex: {}", e)))?;

        let root_clone = root.clone();

        let matches = tokio::task::spawn_blocking(move || {
            let mut results: Vec<String> = Vec::new();

            let walker = WalkBuilder::new(&root_clone)
                .hidden(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .build();

            'outer: for entry in walker {
                let entry = match entry {
                    Ok(e) => e,
                    Err(_) => continue,
                };

                if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    continue;
                }

                let full_path = entry.path();

                // Apply file pattern filter
                if let Some(ref pat) = file_pattern {
                    let rel = full_path
                        .strip_prefix(&root_clone)
                        .unwrap_or(full_path)
                        .to_string_lossy();
                    // Match against just the filename or the full relative path
                    let fname = full_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if !pat.matches(&fname) && !pat.matches(&rel) {
                        continue;
                    }
                }

                // Only process text files — skip on read error or binary
                let content = match std::fs::read(full_path) {
                    Ok(c) => c,
                    Err(_) => continue,
                };

                // Skip binary files (contains null bytes)
                if content.contains(&0u8) {
                    continue;
                }

                let text = String::from_utf8_lossy(&content);
                let rel_path = full_path
                    .strip_prefix(&root_clone)
                    .unwrap_or(full_path)
                    .to_string_lossy()
                    .into_owned();

                for (line_idx, line) in text.lines().enumerate() {
                    if regex.is_match(line) {
                        let truncated = if line.len() > MAX_LINE_LEN {
                            &line[..MAX_LINE_LEN]
                        } else {
                            line
                        };
                        results.push(format!("{}:{}: {}", rel_path, line_idx + 1, truncated));

                        if results.len() >= MAX_MATCHES {
                            break 'outer;
                        }
                    }
                }
            }

            results
        })
        .await
        .map_err(|e| QuickcodeError::Tool(format!("grep walk failed: {}", e)))?;

        if matches.is_empty() {
            return Ok(ToolOutput::text("No matches found."));
        }

        let count = matches.len();
        let mut output = matches.join("\n");
        if count == MAX_MATCHES {
            output.push_str(&format!("\n[...truncated at {} matches]", MAX_MATCHES));
        }

        Ok(ToolOutput::text(output).with_title(format!("{} matches", count)))
    }
}

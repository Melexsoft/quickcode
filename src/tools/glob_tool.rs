use async_trait::async_trait;
use glob::Pattern;
use ignore::WalkBuilder;
use serde_json::Value;

use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

const MAX_RESULTS: usize = 100;

pub struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Find files matching a glob pattern. Respects .gitignore. Returns relative paths sorted alphabetically."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob pattern (e.g., **/*.rs)"
                },
                "path": {
                    "type": "string",
                    "description": "Root directory to search from (default: project directory)"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let pattern_str = args["pattern"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: pattern".into()))?;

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

        let glob_pattern = Pattern::new(pattern_str)
            .map_err(|e| QuickcodeError::Tool(format!("invalid glob pattern: {}", e)))?;

        // Run the potentially blocking walk on a blocking thread
        let root_clone = root.clone();
        let pattern_clone = glob_pattern.clone();

        let matches = tokio::task::spawn_blocking(move || {
            let mut results: Vec<String> = Vec::new();

            let walker = WalkBuilder::new(&root_clone)
                .hidden(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .build();

            for entry in walker {
                let entry = match entry {
                    Ok(e) => e,
                    Err(_) => continue,
                };

                // Only match files, not directories
                if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    continue;
                }

                let full_path = entry.path();

                // Get relative path from root
                let rel = match full_path.strip_prefix(&root_clone) {
                    Ok(r) => r,
                    Err(_) => full_path,
                };

                let rel_str = rel.to_string_lossy();

                if pattern_clone.matches(&rel_str) {
                    results.push(rel_str.into_owned());
                }

                if results.len() >= MAX_RESULTS {
                    break;
                }
            }

            results.sort();
            results
        })
        .await
        .map_err(|e| QuickcodeError::Tool(format!("glob walk failed: {}", e)))?;

        if matches.is_empty() {
            return Ok(ToolOutput::text("No files found matching the pattern."));
        }

        let count = matches.len();
        let mut output = matches.join("\n");
        if count == MAX_RESULTS {
            output.push_str(&format!("\n[...truncated at {} results]", MAX_RESULTS));
        }

        Ok(ToolOutput::text(output).with_title(format!("{} files", count)))
    }
}

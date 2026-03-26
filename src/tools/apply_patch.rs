use async_trait::async_trait;
use serde_json::Value;
use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

pub struct ApplyPatchTool;

#[async_trait]
impl Tool for ApplyPatchTool {
    fn name(&self) -> &str { "apply_patch" }

    fn description(&self) -> &str {
        "Apply a unified diff patch to modify one or more files. The patch should be in standard unified diff format (as produced by `git diff` or `diff -u`). Useful for making structured multi-line edits."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "patch": {
                    "type": "string",
                    "description": "A unified diff patch string (--- a/file, +++ b/file, @@ ... format)"
                }
            },
            "required": ["patch"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let patch = args["patch"].as_str()
            .ok_or_else(|| QuickcodeError::Tool("patch is required".into()))?;

        // Parse the patch to find affected files
        let files = parse_patch_files(patch);
        if files.is_empty() {
            return Err(QuickcodeError::Tool("Could not parse any file paths from patch".into()));
        }

        let mut results = Vec::new();

        for (filename, hunks) in &files {
            // Resolve path
            let path = if std::path::Path::new(filename).is_absolute() {
                std::path::PathBuf::from(filename)
            } else {
                std::path::Path::new(&ctx.instance_dir).join(filename)
            };

            // Check external directory permission
            // Note: when worktree == "/" we do NOT treat it as a valid boundary
            // (it would match all paths and allow access to the entire filesystem).
            let in_instance = path.starts_with(&ctx.instance_dir);
            let in_worktree = ctx.worktree != "/" && path.starts_with(&ctx.worktree);
            let is_external = !in_instance && !in_worktree;
            if is_external {
                ctx.permission.check(
                    &ctx.session_id,
                    crate::permission::PERM_EXTERNAL_DIRECTORY,
                    &path.to_string_lossy(),
                    &ctx.permission_rules,
                    None,
                ).await?;
            }

            // Apply hunks to file
            match apply_hunks_to_file(&path, hunks).await {
                Ok(()) => results.push(format!("✓ {}", filename)),
                Err(e) => results.push(format!("✗ {}: {}", filename, e)),
            }
        }

        let output = results.join("\n");
        Ok(ToolOutput::text(output).with_title(format!("Applied patch to {} file(s)", files.len())))
    }
}

/// A patch hunk: context + additions/deletions
struct Hunk {
    old_start: usize,
    new_start: usize,
    lines: Vec<HunkLine>,
}

enum HunkLine {
    Context(String),
    Addition(String),
    Deletion(String),
}

fn parse_patch_files(patch: &str) -> Vec<(String, Vec<Hunk>)> {
    let mut files: Vec<(String, Vec<Hunk>)> = Vec::new();
    let mut current_file: Option<String> = None;
    let mut current_hunks: Vec<Hunk> = Vec::new();
    let mut current_hunk: Option<Hunk> = None;

    for line in patch.lines() {
        if line.starts_with("+++ ") {
            // Save previous file
            if let Some(prev_file) = current_file.take() {
                if let Some(h) = current_hunk.take() { current_hunks.push(h); }
                files.push((prev_file, std::mem::take(&mut current_hunks)));
            }
            // New file — strip leading "b/"
            let path = line[4..].trim();
            let path = path.strip_prefix("b/").unwrap_or(path);
            current_file = Some(path.to_string());
        } else if line.starts_with("@@ ") {
            if let Some(h) = current_hunk.take() { current_hunks.push(h); }
            // Parse @@ -old_start,old_count +new_start,new_count @@
            let (old_start, new_start) = parse_hunk_header(line);
            current_hunk = Some(Hunk { old_start, new_start, lines: Vec::new() });
        } else if let Some(ref mut hunk) = current_hunk {
            if line.starts_with('+') {
                hunk.lines.push(HunkLine::Addition(line[1..].to_string()));
            } else if line.starts_with('-') {
                hunk.lines.push(HunkLine::Deletion(line[1..].to_string()));
            } else if line.starts_with(' ') {
                hunk.lines.push(HunkLine::Context(line[1..].to_string()));
            }
        }
    }

    // Flush last file
    if let Some(file) = current_file {
        if let Some(h) = current_hunk { current_hunks.push(h); }
        files.push((file, current_hunks));
    }

    files
}

fn parse_hunk_header(line: &str) -> (usize, usize) {
    // Format: @@ -old_start[,old_count] +new_start[,new_count] @@
    let re = regex::Regex::new(r"@@ -(\d+)(?:,\d+)? \+(\d+)").unwrap();
    re.captures(line)
        .map(|c| {
            let old: usize = c[1].parse().unwrap_or(1);
            let new: usize = c[2].parse().unwrap_or(1);
            (old.saturating_sub(1), new.saturating_sub(1)) // convert to 0-based
        })
        .unwrap_or((0, 0))
}

async fn apply_hunks_to_file(path: &std::path::Path, hunks: &[Hunk]) -> std::io::Result<()> {
    // Read original content (empty if file doesn't exist)
    let original = if path.exists() {
        tokio::fs::read_to_string(path).await?
    } else {
        String::new()
    };

    let original_lines: Vec<&str> = original.lines().collect();
    let mut result_lines: Vec<String> = Vec::new();
    let mut orig_pos = 0usize; // current position in original_lines

    for hunk in hunks {
        // Copy context lines before this hunk
        while orig_pos < hunk.old_start {
            result_lines.push(original_lines.get(orig_pos).copied().unwrap_or("").to_string());
            orig_pos += 1;
        }

        // Apply hunk lines
        for hunk_line in &hunk.lines {
            match hunk_line {
                HunkLine::Context(l) => {
                    result_lines.push(l.clone());
                    orig_pos += 1;
                }
                HunkLine::Addition(l) => {
                    result_lines.push(l.clone());
                    // Don't advance orig_pos
                }
                HunkLine::Deletion(_) => {
                    orig_pos += 1; // Skip this original line
                }
            }
        }
    }

    // Copy remaining original lines
    while orig_pos < original_lines.len() {
        result_lines.push(original_lines[orig_pos].to_string());
        orig_pos += 1;
    }

    let new_content = result_lines.join("\n");
    // Preserve trailing newline if original had one
    let new_content = if original.ends_with('\n') && !new_content.ends_with('\n') {
        format!("{}\n", new_content)
    } else {
        new_content
    };

    // Create parent dirs if needed
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    tokio::fs::write(path, new_content).await?;
    Ok(())
}

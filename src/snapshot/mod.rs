use std::process::Command;
use crate::errors::*;
use crate::models::FileDiff;

pub struct Snapshot {
    worktree: String,
}

impl Snapshot {
    pub fn new(worktree: &str) -> Self {
        Self { worktree: worktree.to_string() }
    }

    /// Take a snapshot of current state using `git stash create`.
    /// Returns `Some(hash)` if there were uncommitted changes, `None` otherwise.
    pub async fn track(&self) -> Result<Option<String>> {
        let worktree = self.worktree.clone();
        let output = tokio::task::spawn_blocking(move || {
            Command::new("git")
                .args(["stash", "create"])
                .current_dir(&worktree)
                .output()
        })
        .await
        .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("spawn_blocking failed: {}", e)))?
        .map_err(|e| QuickcodeError::Io(e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(QuickcodeError::Other(anyhow::anyhow!(
                "git stash create failed: {}",
                stderr
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if stdout.is_empty() {
            Ok(None)
        } else {
            Ok(Some(stdout))
        }
    }

    /// Compute the diff between a snapshot state and the current working tree.
    /// Returns a list of `FileDiff` parsed from the unified diff output.
    pub async fn patch(&self, snapshot_id: &str) -> Result<Vec<FileDiff>> {
        let worktree = self.worktree.clone();
        let snapshot_id = snapshot_id.to_string();
        let output = tokio::task::spawn_blocking(move || {
            Command::new("git")
                .args(["diff", &snapshot_id])
                .current_dir(&worktree)
                .output()
        })
        .await
        .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("spawn_blocking failed: {}", e)))?
        .map_err(|e| QuickcodeError::Io(e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(QuickcodeError::Other(anyhow::anyhow!(
                "git diff failed: {}",
                stderr
            )));
        }

        let diff_output = String::from_utf8_lossy(&output.stdout).to_string();
        Ok(parse_unified_diff(&diff_output))
    }

    /// Restore files to the state recorded in `snapshot_id`.
    pub async fn restore(&self, snapshot_id: &str) -> Result<()> {
        let worktree = self.worktree.clone();
        let snapshot_id = snapshot_id.to_string();
        let output = tokio::task::spawn_blocking(move || {
            Command::new("git")
                .args(["checkout", &snapshot_id, "--", "."])
                .current_dir(&worktree)
                .output()
        })
        .await
        .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("spawn_blocking failed: {}", e)))?
        .map_err(|e| QuickcodeError::Io(e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(QuickcodeError::Other(anyhow::anyhow!(
                "git checkout failed: {}",
                stderr
            )));
        }

        Ok(())
    }
}

/// Parse unified diff output into a list of `FileDiff` structs.
/// Splits on "diff --git" lines and extracts the filename and the full patch text.
fn parse_unified_diff(diff_output: &str) -> Vec<FileDiff> {
    let mut result = Vec::new();

    // Split the diff into per-file sections. Each section starts with "diff --git".
    let sections: Vec<&str> = diff_output.split("\ndiff --git ").collect();

    for (i, section) in sections.iter().enumerate() {
        // The first element may or may not start with "diff --git " depending on split.
        let section = if i == 0 {
            if let Some(rest) = section.strip_prefix("diff --git ") {
                rest
            } else {
                // The first chunk before any "diff --git" is empty or preamble — skip.
                continue;
            }
        } else {
            section
        };

        // First line of this section is "a/<path> b/<path>"
        let mut lines = section.splitn(2, '\n');
        let header_line = match lines.next() {
            Some(l) => l,
            None => continue,
        };
        let rest = lines.next().unwrap_or("");

        // Extract filename from "a/<file> b/<file>"
        let filename = extract_filename_from_diff_header(header_line);

        // Reconstruct the full patch text (with the "diff --git" prefix restored).
        let patch = format!("diff --git {}\n{}", header_line, rest);

        if !filename.is_empty() {
            result.push(FileDiff { filename, patch });
        }
    }

    result
}

/// Extract a canonical filename from a unified diff header line such as
/// `a/src/foo.rs b/src/foo.rs`.
fn extract_filename_from_diff_header(header: &str) -> String {
    // The header has the form "a/<path> b/<path>".
    // We take the "b/" side (the destination) and strip the "b/" prefix.
    let parts: Vec<&str> = header.splitn(2, ' ').collect();
    if parts.len() == 2 {
        let b_part = parts[1];
        if let Some(stripped) = b_part.strip_prefix("b/") {
            return stripped.to_string();
        }
        return b_part.to_string();
    }
    header.to_string()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_unified_diff_single_file() {
        let diff = "diff --git a/foo.rs b/foo.rs\nindex abc..def 100644\n--- a/foo.rs\n+++ b/foo.rs\n@@ -1 +1 @@\n-old\n+new\n";
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename, "foo.rs");
        assert!(files[0].patch.contains("diff --git"));
    }

    #[test]
    fn test_parse_unified_diff_empty() {
        let files = parse_unified_diff("");
        assert!(files.is_empty());
    }

    #[test]
    fn test_parse_unified_diff_two_files() {
        let diff = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/b.rs b/b.rs\nindex 3..4 100644\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-p\n+q\n";
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].filename, "a.rs");
        assert_eq!(files[1].filename, "b.rs");
    }
}

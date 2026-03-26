use crate::errors::{QuickcodeError, Result};
use crate::models::FileDiff;

/// Run `git -C <directory> rev-parse --show-toplevel` and return the output.
/// Returns `None` if not in a git repo or on error.
pub fn worktree_root(directory: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["-C", directory, "rev-parse", "--show-toplevel"])
        .output()
        .ok()?;

    if output.status.success() {
        let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// DiffMode
// ---------------------------------------------------------------------------

pub enum DiffMode {
    WorkingTree,
    DefaultBranch,
}

// ---------------------------------------------------------------------------
// Vcs
// ---------------------------------------------------------------------------

pub struct Vcs {
    pub worktree: String,
}

impl Vcs {
    pub fn new(worktree: &str) -> Self {
        Vcs {
            worktree: worktree.to_string(),
        }
    }

    /// Returns true if the given directory is inside a git repository (synchronous static).
    pub fn is_git(directory: &str) -> bool {
        let output = std::process::Command::new("git")
            .args(["-C", directory, "rev-parse", "--is-inside-work-tree"])
            .output();
        matches!(output, Ok(o) if o.status.success())
    }

    /// Returns true if the worktree is a git repository (async, uses self.worktree).
    pub async fn is_git_async(&self) -> bool {
        let output = tokio::process::Command::new("git")
            .args(["rev-parse", "--is-inside-work-tree"])
            .current_dir(&self.worktree)
            .output()
            .await;
        matches!(output, Ok(o) if o.status.success())
    }

    /// Deprecated alias for `is_git_async` — kept for route compatibility.
    #[deprecated(note = "use is_git_async instead")]
    pub async fn is_git_instance(&self) -> bool {
        self.is_git_async().await
    }

    /// Return the current branch name (`git branch --show-current`).
    pub async fn branch(&self) -> Result<String> {
        let output = tokio::process::Command::new("git")
            .args(["branch", "--show-current"])
            .current_dir(&self.worktree)
            .output()
            .await?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(QuickcodeError::Worktree {
                message: String::from_utf8_lossy(&output.stderr).to_string(),
            })
        }
    }

    /// Return the default branch name by checking `main`, `master`, `trunk` in order.
    pub async fn default_branch(&self) -> Result<String> {
        for candidate in &["main", "master", "trunk"] {
            let output = tokio::process::Command::new("git")
                .args(["rev-parse", "--verify", candidate])
                .current_dir(&self.worktree)
                .output()
                .await?;
            if output.status.success() {
                return Ok(candidate.to_string());
            }
        }
        Err(QuickcodeError::Worktree {
            message: "Could not determine default branch (tried main, master, trunk)".to_string(),
        })
    }

    /// Compute a diff and return it as a list of `FileDiff`.
    pub async fn diff(&self, mode: DiffMode) -> Result<Vec<FileDiff>> {
        let args: Vec<&str> = match mode {
            DiffMode::WorkingTree => vec!["diff", "HEAD"],
            DiffMode::DefaultBranch => {
                // We'll build the args dynamically below for DefaultBranch.
                vec![]
            }
        };

        let output = match mode {
            DiffMode::WorkingTree => {
                tokio::process::Command::new("git")
                    .args(&args)
                    .current_dir(&self.worktree)
                    .output()
                    .await?
            }
            DiffMode::DefaultBranch => {
                let default = self.default_branch().await?;
                tokio::process::Command::new("git")
                    .args(["diff", &default])
                    .current_dir(&self.worktree)
                    .output()
                    .await?
            }
        };

        if !output.status.success() {
            return Err(QuickcodeError::Worktree {
                message: String::from_utf8_lossy(&output.stderr).to_string(),
            });
        }

        let diff_text = String::from_utf8_lossy(&output.stdout).to_string();
        Ok(parse_unified_diff(&diff_text))
    }
}

// ---------------------------------------------------------------------------
// Parse unified diff into FileDiff list
// ---------------------------------------------------------------------------

/// Split a unified diff string into per-file `FileDiff` entries.
fn parse_unified_diff(diff: &str) -> Vec<FileDiff> {
    let mut result = Vec::new();
    let mut current_filename: Option<String> = None;
    let mut current_patch = String::new();

    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            // Flush previous entry
            if let Some(filename) = current_filename.take() {
                result.push(FileDiff {
                    filename,
                    patch: current_patch.clone(),
                });
                current_patch.clear();
            }
            // Extract filename from "diff --git a/... b/..."
            // Use the b/ side as the canonical filename.
            if let Some(b_part) = line.split(" b/").nth(1) {
                current_filename = Some(b_part.to_string());
            }
        }
        if current_filename.is_some() {
            current_patch.push_str(line);
            current_patch.push('\n');
        }
    }

    // Flush last entry
    if let Some(filename) = current_filename {
        result.push(FileDiff {
            filename,
            patch: current_patch,
        });
    }

    result
}

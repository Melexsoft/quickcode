use std::path::Path;
use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::RwLock;

use crate::bus::Bus;
use crate::config::{load_config, Config};
use crate::errors::Result;
use crate::models::ProjectId;

// ---------------------------------------------------------------------------
// Instance
// ---------------------------------------------------------------------------

/// A project instance — one per working directory.
pub struct Instance {
    pub directory: String,
    pub worktree: String,
    pub vcs: Option<String>,
    pub project_id: ProjectId,
    pub bus: Arc<Bus>,
    pub db: Arc<sqlx::SqlitePool>,
    pub config: Arc<RwLock<Config>>,
}

impl Instance {
    pub async fn init(directory: &str, db: Arc<sqlx::SqlitePool>) -> Result<Arc<Instance>> {
        // 1. Canonicalize path
        let canonical_path = Path::new(directory).canonicalize()?;
        let canonical_dir = canonical_path.to_string_lossy().to_string();

        // 2. Detect git VCS and worktree root
        let is_git = crate::vcs::Vcs::is_git(&canonical_dir);
        let vcs = if is_git {
            Some("git".to_string())
        } else {
            None
        };
        let worktree = if is_git {
            crate::vcs::worktree_root(&canonical_dir)
                .unwrap_or_else(|| "/".to_string())
        } else {
            "/".to_string()
        };

        // 3. Derive project ID
        let project_id = ProjectId::from_directory(&canonical_path);

        // 4. Load config
        let config = load_config(&canonical_path)?;

        Ok(Arc::new(Instance {
            directory: canonical_dir,
            worktree,
            vcs,
            project_id,
            bus: Arc::new(Bus::new()),
            db,
            config: Arc::new(RwLock::new(config)),
        }))
    }
}

/// Run `git rev-parse --show-toplevel` to find the worktree root.
/// Falls back to `"/"` if not in a git repository or on error.
async fn detect_worktree(directory: &str) -> String {
    let output = tokio::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(directory)
        .output()
        .await;

    match output {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.is_empty() {
                "/".to_string()
            } else {
                s
            }
        }
        _ => "/".to_string(),
    }
}

// ---------------------------------------------------------------------------
// InstanceRegistry
// ---------------------------------------------------------------------------

/// Global registry mapping canonicalized directory path → Instance.
pub struct InstanceRegistry {
    instances: DashMap<String, Arc<Instance>>,
}

impl InstanceRegistry {
    pub fn new() -> Self {
        InstanceRegistry {
            instances: DashMap::new(),
        }
    }

    /// Get an existing instance or create a new one.
    pub async fn get_or_create(
        &self,
        directory: &str,
        db: Arc<sqlx::SqlitePool>,
    ) -> Result<Arc<Instance>> {
        // Canonicalize so lookups are consistent.
        let canonical = Path::new(directory)
            .canonicalize()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| directory.to_string());

        if let Some(existing) = self.instances.get(&canonical) {
            return Ok(Arc::clone(&existing));
        }

        let instance = Instance::init(directory, db).await?;
        self.instances.insert(canonical, Arc::clone(&instance));
        Ok(instance)
    }

    /// Look up an instance by directory without creating one.
    pub fn get(&self, directory: &str) -> Option<Arc<Instance>> {
        self.instances.get(directory).map(|r| Arc::clone(&r))
    }

    /// Remove an instance from the registry.
    pub fn remove(&self, directory: &str) {
        self.instances.remove(directory);
    }
}

impl Default for InstanceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

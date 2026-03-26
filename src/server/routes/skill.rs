use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::server::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub content: String,
}

/// GET /skill — list all available skills
/// Skills are loaded from $QUICKCODE_HOME/skill/*.md
pub async fn list_skills(
    State(_state): State<Arc<AppState>>,
) -> Json<Vec<Skill>> {
    let home_dir = std::env::var("QUICKCODE_HOME").unwrap_or_else(|_| {
        dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("quickcode")
            .to_string_lossy()
            .to_string()
    });

    let skill_dir = std::path::Path::new(&home_dir).join("skill");

    let mut skills = Vec::new();

    let read_dir = match std::fs::read_dir(&skill_dir) {
        Ok(rd) => rd,
        Err(_) => return Json(skills),
    };

    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }

        let name = match path.file_stem().and_then(|s| s.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };

        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => continue,
        };

        // Extract description: first line starting with '#', or just the first non-empty line
        let description = content
            .lines()
            .find(|line| line.starts_with('#'))
            .map(|line| line.trim_start_matches('#').trim().to_string())
            .or_else(|| {
                content
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .map(|line| line.trim().to_string())
            })
            .unwrap_or_default();

        skills.push(Skill {
            name,
            description,
            content,
        });
    }

    Json(skills)
}

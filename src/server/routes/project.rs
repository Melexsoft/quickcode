use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::Deserialize;
use std::sync::Arc;
use tokio_stream::StreamExt as _;

use crate::errors::QuickcodeError;
use crate::models::{Project, ProjectId};
use crate::server::AppState;
use crate::storage;

#[derive(Deserialize)]
pub struct DirectoryParam {
    pub directory: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateProjectBody {
    pub name: Option<String>,
    pub icon_url: Option<String>,
    pub icon_color: Option<String>,
}

/// GET /project — list all projects
pub async fn list_projects(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<Project>>, QuickcodeError> {
    let projects = storage::project_list(&state.db).await?;
    Ok(Json(projects))
}

/// GET /project/current — get the project for the given directory (or cwd)
pub async fn get_current_project(
    State(state): State<Arc<AppState>>,
    Query(params): Query<DirectoryParam>,
) -> Result<Json<Project>, QuickcodeError> {
    let directory = params
        .directory
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().to_string_lossy().to_string());

    let project = storage::project_get_by_directory(&state.db, &directory).await?;
    match project {
        Some(p) => Ok(Json(p)),
        None => {
            // Create a project entry from the directory if it doesn't exist
            let path = std::path::Path::new(&directory);
            let project_id = ProjectId::from_directory(path);
            let now = chrono::Utc::now().timestamp_millis();

            // Detect VCS
            let vcs_string = if crate::vcs::Vcs::is_git(&directory) {
                Some("git".to_string())
            } else {
                None
            };
            let worktree = crate::vcs::worktree_root(&directory)
                .unwrap_or_else(|| "/".to_string());

            let new_project = Project {
                id: project_id,
                worktree,
                vcs: vcs_string,
                name: None,
                icon_url: None,
                icon_color: None,
                sandboxes: vec![],
                commands: None,
                time_created: now,
                time_updated: now,
                time_initialized: None,
            };
            let created = storage::project_create(&state.db, &new_project).await?;
            Ok(Json(created))
        }
    }
}

/// POST /project/git/init — initialize a git repository
pub async fn git_init(
    State(_state): State<Arc<AppState>>,
    Query(params): Query<DirectoryParam>,
) -> Result<Json<bool>, QuickcodeError> {
    let directory = params
        .directory
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().to_string_lossy().to_string());

    let output = tokio::process::Command::new("git")
        .args(["init"])
        .current_dir(&directory)
        .output()
        .await
        .map_err(|e| QuickcodeError::Io(e))?;

    Ok(Json(output.status.success()))
}

/// POST /project/init — analyse the project and write QUICKCODE.md
///
/// Scans key files in the project directory (README, manifests, etc.), calls the
/// configured LLM to produce a structured `QUICKCODE.md`, writes it to the worktree
/// root, and marks the project as initialised (`time_initialized`).
pub async fn init_project(
    State(state): State<Arc<AppState>>,
    Query(params): Query<DirectoryParam>,
) -> Result<Json<Project>, QuickcodeError> {
    let directory = params.directory.unwrap_or_else(|| {
        std::env::current_dir()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    });
    let worktree = crate::vcs::worktree_root(&directory).unwrap_or_else(|| directory.clone());

    // Get or create the project record
    let path = std::path::Path::new(&worktree);
    let project_id = ProjectId::from_directory(path);

    let mut project = match storage::project_get_by_directory(&state.db, &worktree).await? {
        Some(p) => p,
        None => {
            let now = chrono::Utc::now().timestamp_millis();
            let vcs = if crate::vcs::Vcs::is_git(&worktree) {
                Some("git".to_string())
            } else {
                None
            };
            let new_project = Project {
                id: project_id,
                worktree: worktree.clone(),
                vcs,
                name: None,
                icon_url: None,
                icon_color: None,
                sandboxes: vec![],
                commands: None,
                time_created: now,
                time_updated: now,
                time_initialized: None,
            };
            storage::project_create(&state.db, &new_project).await?
        }
    };

    // Collect project context from well-known files
    let context = collect_project_context(&worktree).await;

    // Generate QUICKCODE.md content via the LLM
    let quickcode_content =
        generate_quickcode_md(&state.providers, &state.agents, &worktree, &context).await;

    // Write the file
    let quickcode_path = std::path::Path::new(&worktree).join("QUICKCODE.md");
    tokio::fs::write(&quickcode_path, &quickcode_content)
        .await
        .map_err(QuickcodeError::Io)?;

    // Mark the project as initialized
    let now = chrono::Utc::now().timestamp_millis();
    project.time_initialized = Some(now);
    project.time_updated = now;
    let updated = storage::project_update(&state.db, &project).await?;

    Ok(Json(updated))
}

/// Collect context from well-known project files for the LLM prompt.
async fn collect_project_context(worktree: &str) -> String {
    let mut parts: Vec<String> = Vec::new();

    // Top-level directory listing
    if let Ok(mut entries) = tokio::fs::read_dir(worktree).await {
        let mut names: Vec<String> = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with('.') {
                names.push(name);
            }
        }
        names.sort();
        parts.push(format!("## Directory listing\n{}", names.join("  ")));
    }

    // Read well-known project manifests and docs (capped at 4 KB each)
    let manifest_files = [
        "README.md",
        "README.rst",
        "README.txt",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "setup.py",
        "go.mod",
        "build.gradle",
        "pom.xml",
        "Makefile",
        ".gitignore",
        "CLAUDE.md",
    ];

    for filename in &manifest_files {
        let file_path = std::path::Path::new(worktree).join(filename);
        if let Ok(content) = tokio::fs::read_to_string(&file_path).await {
            let truncated: String = content.chars().take(4096).collect();
            parts.push(format!("## {}\n```\n{}\n```", filename, truncated.trim()));
        }
    }

    parts.join("\n\n")
}

/// Call the LLM to generate a QUICKCODE.md for the project.
/// Falls back to a static template if no provider is available.
async fn generate_quickcode_md(
    providers: &Arc<crate::provider::ProviderRegistry>,
    agents: &Arc<crate::agents::AgentRegistry>,
    worktree: &str,
    context: &str,
) -> String {
    // Try to find an authenticated provider
    let authenticated = providers.list().into_iter().find(|p| p.is_authenticated());
    let Some(provider) = authenticated else {
        return default_quickcode_template(worktree, context);
    };

    // Use the general agent's model, or fall back to a default
    let general_agent = agents
        .get("general")
        .await
        .unwrap_or_else(|| crate::agents::AgentInfo::default_agent("general"));

    let config =
        crate::config::load_config(std::path::Path::new(worktree)).unwrap_or_default();
    // Derive model_id from the agent config, but always use the authenticated provider
    let (_, model_id) = crate::session::default_model(&config, &general_agent);
    let provider_id = provider.id().to_string();

    let system = "You are a technical writer creating a QUICKCODE.md file for a software project. \
                  QUICKCODE.md is a persistent memory file read at the start of every AI coding session. \
                  It should be concise, structured, and help an AI agent quickly understand the project.";

    let user_prompt = format!(
        "Analyse the following project context and generate a QUICKCODE.md file.\n\n\
         The file should include:\n\
         - A one-line project description\n\
         - Tech stack / languages / frameworks\n\
         - Key directories and what they contain\n\
         - How to build, test, and run the project\n\
         - Important conventions or rules the agent should follow\n\
         - Any other context useful for an AI coding assistant\n\n\
         Keep it under 400 words. Use Markdown headers.\n\n\
         Project context:\n{context}"
    );

    use crate::provider::{LlmContent, LlmMessage, StreamEvent, StreamInput};
    use tokio_util::sync::CancellationToken;

    let cancel = CancellationToken::new();
    let input = StreamInput {
        session_id: crate::models::SessionId("init".to_string()),
        model_id,
        provider_id,
        system_prompts: vec![system.to_string()],
        messages: vec![LlmMessage {
            role: "user".to_string(),
            content: vec![LlmContent::Text { text: user_prompt }],
        }],
        tools: vec![],
        cancel,
        max_tokens: Some(1024),
        temperature: Some(0.3),
        top_p: None,
        response_format: None,
    };

    let Ok(mut stream) = provider.stream(input).await else {
        return default_quickcode_template(worktree, context);
    };

    let mut output = String::new();
    while let Some(ev) = stream.next().await {
        match ev {
            Ok(StreamEvent::TextDelta { text, .. }) => output.push_str(&text),
            Ok(StreamEvent::Finish { .. }) | Ok(StreamEvent::Error(_)) => break,
            Err(_) => break,
            _ => {}
        }
    }

    if output.trim().is_empty() {
        default_quickcode_template(worktree, context)
    } else {
        output
    }
}

/// Static QUICKCODE.md template used when no LLM is available.
fn default_quickcode_template(worktree: &str, context: &str) -> String {
    let project_name = std::path::Path::new(worktree)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "Project".to_string());

    format!(
        "# {project_name}\n\n\
         > Auto-generated by `quickcode init`. Edit this file to add project-specific context.\n\n\
         ## Overview\n\n\
         <!-- Describe what this project does -->\n\n\
         ## Tech Stack\n\n\
         <!-- Languages, frameworks, databases -->\n\n\
         ## Project Structure\n\n\
         <!-- Key directories and what they contain -->\n\n\
         ## Build & Run\n\n\
         ```sh\n\
         # build\n\
         # test\n\
         # run\n\
         ```\n\n\
         ## Conventions\n\n\
         <!-- Coding conventions, naming rules, PR process -->\n\n\
         ## Notes for AI Agent\n\n\
         <!-- Anything else the AI assistant should know -->\n\n\
         ---\n\
         *Collected context (for reference):*\n\
         <details><summary>Project scan</summary>\n\n\
         {context}\n\
         </details>\n"
    )
}

/// PATCH /project/:project_id — update project fields
pub async fn update_project(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(body): Json<UpdateProjectBody>,
) -> Result<Json<Project>, QuickcodeError> {
    let id = ProjectId(project_id);
    let mut project = storage::project_get(&state.db, &id).await?;

    let now = chrono::Utc::now().timestamp_millis();
    if let Some(name) = body.name {
        project.name = Some(name);
    }
    if let Some(icon_url) = body.icon_url {
        project.icon_url = Some(icon_url);
    }
    if let Some(icon_color) = body.icon_color {
        project.icon_color = Some(icon_color);
    }
    project.time_updated = now;

    let updated = storage::project_update(&state.db, &project).await?;
    Ok(Json(updated))
}

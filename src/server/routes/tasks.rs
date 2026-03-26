use axum::Json;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecTask {
    pub id: &'static str,
    pub spec_section: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub status: &'static str,
    pub priority: &'static str,
}

static SPEC_TASKS: &[SpecTask] = &[
    SpecTask {
        id: "spec-8.2-copilot",
        spec_section: "8.2",
        title: "GitHub Copilot provider",
        description: "Implement LlmProvider for https://api.githubcopilot.com using OAuth token from GitHub CLI.",
        status: "done",
        priority: "medium",
    },
    SpecTask {
        id: "spec-8.2-gitlab",
        spec_section: "8.2",
        title: "GitLab AI provider",
        description: "Implement LlmProvider for GitLab AI gateway using GITLAB_TOKEN.",
        status: "done",
        priority: "low",
    },
    SpecTask {
        id: "spec-8.1-tree-sitter",
        spec_section: "8.1",
        title: "Tree-sitter code parsing",
        description: "Integrate tree-sitter crate for structured code analysis (AST queries, symbol extraction).",
        status: "open",
        priority: "low",
    },
    SpecTask {
        id: "spec-8.1-syntect",
        spec_section: "8.1",
        title: "Syntax highlighting in TUI",
        description: "Use syntect crate to apply syntax highlighting to code blocks in TUI message rendering.",
        status: "done",
        priority: "low",
    },
    SpecTask {
        id: "spec-8.1-pulldown-cmark",
        spec_section: "8.1",
        title: "Markdown rendering in TUI",
        description: "Use pulldown-cmark to parse markdown and render bold, italic, code, headings in the TUI.",
        status: "done",
        priority: "medium",
    },
    SpecTask {
        id: "spec-8.1-fuzzy",
        spec_section: "8.1",
        title: "Fuzzy search in TUI file picker",
        description: "Add a Ctrl+P file picker using fuzzy-matcher crate for fast file navigation.",
        status: "done",
        priority: "low",
    },
    SpecTask {
        id: "spec-3.10-mcp-server-tool-exec",
        spec_section: "3.10",
        title: "MCP server: real tool execution with session context",
        description: "When tools/call is received by McpServer, look up or create a session context and execute the tool properly.",
        status: "done",
        priority: "medium",
    },
    SpecTask {
        id: "spec-5.1-websocket",
        spec_section: "5.1",
        title: "WebSocket event stream",
        description: "Add ws:// endpoint alongside the existing SSE /event endpoint per spec section 5.1.",
        status: "done",
        priority: "low",
    },
    SpecTask {
        id: "spec-11.3-litellm",
        spec_section: "11.3",
        title: "LiteLLM proxy dummy tool injection",
        description: "When using LiteLLM proxy and tools list is empty, inject a dummy tool to satisfy the API.",
        status: "done",
        priority: "low",
    },
    SpecTask {
        id: "spec-7.1-bedrock-streaming",
        spec_section: "7.1",
        title: "Bedrock real streaming",
        description: "Implement actual AWS SigV4 signed request streaming for the Bedrock provider.",
        status: "done",
        priority: "medium",
    },
    SpecTask {
        id: "spec-9.4-skills-reload",
        spec_section: "9.4",
        title: "Hot-reload skills without restart",
        description: "Watch $QUICKCODE_HOME/skill/ with notify crate and reload skill list on file changes.",
        status: "done",
        priority: "low",
    },
    SpecTask {
        id: "spec-12.2-session-lifecycle-tests",
        spec_section: "12.2",
        title: "Full session lifecycle integration tests",
        description: "Tests: create session, send message (mocked provider), receive streamed response, verify parts in DB.",
        status: "done",
        priority: "medium",
    },
    SpecTask {
        id: "spec-12.3-api-tests",
        spec_section: "12.3",
        title: "HTTP endpoint contract tests",
        description: "All REST endpoints return correct status codes. Session SSE stream delivers events in correct order.",
        status: "done",
        priority: "medium",
    },
    SpecTask {
        id: "spec-11.2-always-rules",
        spec_section: "11.2",
        title: "Always-allow permission lists per permission type",
        description: "Some permission types have an always-allow list. Patterns in this list bypass ask/deny logic.",
        status: "done",
        priority: "low",
    },
];

pub async fn list_tasks() -> Json<Vec<SpecTask>> {
    Json(SPEC_TASKS.to_vec())
}

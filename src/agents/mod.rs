use std::collections::HashMap;

// ---------------------------------------------------------------------------
// AgentMode
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentMode {
    Primary,
    Subagent,
    All,
}

// ---------------------------------------------------------------------------
// AgentInfo — describes a named AI agent configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    /// Unique agent identifier (e.g. "build", "plan", "title")
    pub name: String,
    /// Human-readable description
    pub description: String,
    /// Whether this is a primary (user-facing) or subagent
    pub mode: AgentMode,
    /// Optional model override in "provider_id/model_id" format
    pub model: Option<String>,
    /// Optional temperature override
    pub temperature: Option<f64>,
    /// Optional top_p override
    pub top_p: Option<f64>,
    /// Whether this agent is a native built-in
    pub native: bool,
    /// Whether this agent is hidden from user-facing listings
    pub hidden: bool,
    /// System prompt used when this agent is active
    pub system_prompt: String,
}

impl AgentInfo {
    /// Convenience: construct a minimal default agent with just a name.
    pub fn default_agent(name: impl Into<String>) -> Self {
        let name = name.into();
        AgentInfo {
            description: name.clone(),
            mode: AgentMode::All,
            model: None,
            temperature: None,
            top_p: None,
            native: false,
            hidden: false,
            system_prompt: String::new(),
            name,
        }
    }
}

// ---------------------------------------------------------------------------
// Built-in agent constants
// ---------------------------------------------------------------------------

pub const AGENT_BUILD: &str = "build";
pub const AGENT_PLAN: &str = "plan";
pub const AGENT_GENERAL: &str = "general";
pub const AGENT_EXPLORE: &str = "explore";
pub const AGENT_COMPACTION: &str = "compaction";
pub const AGENT_TITLE: &str = "title";
pub const AGENT_SUMMARY: &str = "summary";

// ---------------------------------------------------------------------------
// System prompts
// ---------------------------------------------------------------------------

const BUILD_SYSTEM_PROMPT: &str = r#"You are quickcode, an AI coding assistant. You have access to tools for reading, writing, and editing files, executing shell commands, searching code, and more.

When helping with code:
- Read relevant files before making changes
- Make targeted, minimal changes
- Run tests after making changes when applicable
- Explain what you're doing and why

You are precise, helpful, and focused on solving the user's actual problem."#;

const PLAN_SYSTEM_PROMPT: &str = r#"You are quickcode in planning mode. You can read files and analyze code, but you do not make changes without explicit user confirmation.

Focus on:
- Understanding the codebase structure
- Identifying the best approach to solving problems
- Asking clarifying questions before proceeding
- Providing clear, actionable plans"#;

const GENERAL_SYSTEM_PROMPT: &str = r#"You are a general-purpose AI assistant for software development tasks. Complete the assigned task thoroughly and return results."#;

const EXPLORE_SYSTEM_PROMPT: &str = r#"You are a fast codebase exploration agent. Quickly find and analyze relevant code, then provide a clear summary of findings."#;

const COMPACTION_SYSTEM_PROMPT: &str = r#"You are a conversation summarizer. Summarize the provided conversation history into a concise summary that captures:
1. What was accomplished
2. Key decisions made
3. Current state of the work
4. Any pending items or issues

Be concise but complete. The summary will replace the conversation history."#;

const TITLE_SYSTEM_PROMPT: &str = r#"Generate a short, descriptive title (under 50 characters) for this conversation based on what was discussed or accomplished. Reply with only the title, no quotes or punctuation."#;

const SUMMARY_SYSTEM_PROMPT: &str = r#"Summarize the changes made in this conversation. Focus on what files were changed and why."#;

// ---------------------------------------------------------------------------
// Built-in agents factory
// ---------------------------------------------------------------------------

pub fn built_in_agents() -> Vec<AgentInfo> {
    vec![
        AgentInfo {
            name: AGENT_BUILD.to_string(),
            description: "A coding assistant with full tool access for reading, writing, and executing code".to_string(),
            mode: AgentMode::Primary,
            model: None,
            temperature: None,
            top_p: None,
            native: true,
            hidden: false,
            system_prompt: BUILD_SYSTEM_PROMPT.to_string(),
        },
        AgentInfo {
            name: AGENT_PLAN.to_string(),
            description: "Read-only agent for planning and analysis without making changes".to_string(),
            mode: AgentMode::Primary,
            model: None,
            temperature: None,
            top_p: None,
            native: true,
            hidden: false,
            system_prompt: PLAN_SYSTEM_PROMPT.to_string(),
        },
        AgentInfo {
            name: AGENT_GENERAL.to_string(),
            description: "A general-purpose assistant for software development tasks".to_string(),
            mode: AgentMode::All,
            model: None,
            temperature: None,
            top_p: None,
            native: true,
            hidden: false,
            system_prompt: GENERAL_SYSTEM_PROMPT.to_string(),
        },
        AgentInfo {
            name: AGENT_EXPLORE.to_string(),
            description: "Fast codebase exploration and analysis agent".to_string(),
            mode: AgentMode::Subagent,
            model: None,
            temperature: None,
            top_p: None,
            native: true,
            hidden: false,
            system_prompt: EXPLORE_SYSTEM_PROMPT.to_string(),
        },
        AgentInfo {
            name: AGENT_COMPACTION.to_string(),
            description: "Summarizes conversation history to reduce context length".to_string(),
            mode: AgentMode::Subagent,
            model: None,
            temperature: None,
            top_p: None,
            native: true,
            hidden: true,
            system_prompt: COMPACTION_SYSTEM_PROMPT.to_string(),
        },
        AgentInfo {
            name: AGENT_TITLE.to_string(),
            description: "Generates a short title for a conversation".to_string(),
            mode: AgentMode::Subagent,
            model: None,
            temperature: Some(0.3),
            top_p: None,
            native: true,
            hidden: true,
            system_prompt: TITLE_SYSTEM_PROMPT.to_string(),
        },
        AgentInfo {
            name: AGENT_SUMMARY.to_string(),
            description: "Summarizes changes made during a conversation".to_string(),
            mode: AgentMode::Subagent,
            model: None,
            temperature: Some(0.2),
            top_p: None,
            native: true,
            hidden: true,
            system_prompt: SUMMARY_SYSTEM_PROMPT.to_string(),
        },
    ]
}

// ---------------------------------------------------------------------------
// AgentRegistry
// ---------------------------------------------------------------------------

pub struct AgentRegistry {
    agents: std::sync::Arc<tokio::sync::RwLock<HashMap<String, AgentInfo>>>,
}

impl AgentRegistry {
    /// Build a registry populated with built-in agents, optionally merged with
    /// per-project overrides from the config.
    pub fn new(config: &crate::config::Config) -> Self {
        let mut agents: HashMap<String, AgentInfo> = built_in_agents()
            .into_iter()
            .map(|a| (a.name.clone(), a))
            .collect();

        // Apply any agent overrides from config
        if let Some(overrides) = &config.agent {
            for (name, ov) in overrides {
                if let Some(agent) = agents.get_mut(name) {
                    if let Some(m) = &ov.model {
                        agent.model = Some(m.clone());
                    }
                    if let Some(t) = ov.temperature {
                        agent.temperature = Some(t);
                    }
                    if let Some(tp) = ov.top_p {
                        agent.top_p = Some(tp);
                    }
                } else {
                    // Unknown agent name from config — register as a custom agent
                    agents.insert(
                        name.clone(),
                        AgentInfo {
                            name: name.clone(),
                            description: name.clone(),
                            mode: AgentMode::All,
                            model: ov.model.clone(),
                            temperature: ov.temperature,
                            top_p: ov.top_p,
                            native: false,
                            hidden: false,
                            system_prompt: String::new(),
                        },
                    );
                }
            }
        }

        AgentRegistry { agents: std::sync::Arc::new(tokio::sync::RwLock::new(agents)) }
    }

    /// Get an agent by name.
    pub async fn get(&self, name: &str) -> Option<AgentInfo> {
        self.agents.read().await.get(name).cloned()
    }

    /// Get the default (build) agent.
    pub async fn default_agent(&self) -> AgentInfo {
        self.agents.read().await.get(AGENT_BUILD).cloned()
            .unwrap_or_else(|| AgentInfo::default_agent("build"))
    }

    /// List all registered agents.
    pub async fn list(&self) -> Vec<AgentInfo> {
        self.agents.read().await.values().cloned().collect()
    }

    /// List agents that should appear in user-facing menus (primary/all, not hidden).
    pub async fn list_primary(&self) -> Vec<AgentInfo> {
        self.agents.read().await.values()
            .filter(|a| matches!(a.mode, AgentMode::Primary | AgentMode::All) && !a.hidden)
            .cloned()
            .collect()
    }

    /// Set the model for a named agent at runtime.
    pub async fn set_model(&self, agent_name: &str, model: String) -> bool {
        let mut agents = self.agents.write().await;
        if let Some(agent) = agents.get_mut(agent_name) {
            agent.model = Some(model);
            true
        } else {
            false
        }
    }

    /// Set the temperature for a named agent at runtime.
    pub async fn set_temperature(&self, agent_name: &str, temperature: f64) -> bool {
        let mut agents = self.agents.write().await;
        if let Some(agent) = agents.get_mut(agent_name) {
            agent.temperature = Some(temperature);
            true
        } else {
            false
        }
    }
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::new(&crate::config::Config::default())
    }
}

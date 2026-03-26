use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::errors::QuickcodeError;
use crate::tools::{Tool, ToolContext, ToolOutput};

/// A plugin-backed tool that runs an external command.
pub struct PluginTool {
    pub name: String,
    pub description: String,
    pub schema: serde_json::Value,
    pub command: String,
    pub working_dir: PathBuf,
}

#[async_trait::async_trait]
impl Tool for PluginTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.schema.clone()
    }

    async fn execute(
        &self,
        args: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, QuickcodeError> {
        // Run the command with args as JSON via env var.
        // Split command into binary + arguments (no shell interpolation to prevent injection).
        let args_str = serde_json::to_string(&args).unwrap_or_default();
        let mut parts = self.command.split_whitespace();
        let binary = parts
            .next()
            .ok_or_else(|| QuickcodeError::Tool("Plugin command is empty".into()))?;
        let cmd_args: Vec<&str> = parts.collect();

        let output = tokio::process::Command::new(binary)
            .args(&cmd_args)
            .env("TOOL_ARGS", &args_str)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir(&self.working_dir)
            .output()
            .await
            .map_err(|e| QuickcodeError::Tool(format!("Plugin execution failed: {}", e)))?;

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        if !output.status.success() {
            return Err(QuickcodeError::Tool(format!("Plugin failed: {}", stderr)));
        }

        Ok(ToolOutput::text(if stdout.is_empty() {
            stderr
        } else {
            stdout
        }))
    }
}

/// Load all plugins from the plugin directory and register them.
pub async fn load_plugins(home_dir: &str, registry: &mut crate::tools::ToolRegistry) {
    let plugin_dir = Path::new(home_dir).join("plugin");
    if !plugin_dir.exists() {
        return;
    }

    let entries = match std::fs::read_dir(&plugin_dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();

        // Case 1: Single .sh file
        if path.extension().map_or(false, |e| e == "sh") {
            if let Some(tool) = load_script_plugin(&path) {
                registry.register_pub(Arc::new(tool));
            }
        }
        // Case 2: Directory with plugin.toml
        else if path.is_dir() {
            let toml_path = path.join("plugin.toml");
            if toml_path.exists() {
                if let Some(tool) = load_toml_plugin(&toml_path, &path) {
                    registry.register_pub(Arc::new(tool));
                }
            }
        }
    }
}

fn load_script_plugin(script_path: &Path) -> Option<PluginTool> {
    let name = script_path.file_stem()?.to_string_lossy().to_string();
    let content = std::fs::read_to_string(script_path).ok()?;

    // Extract description from first comment line (skip shebang lines)
    let description = content
        .lines()
        .find(|l| l.starts_with("# ") && !l.starts_with("#!/"))
        .map(|l| l.trim_start_matches("# ").to_string())
        .unwrap_or_else(|| format!("Plugin tool: {}", name));

    Some(PluginTool {
        name,
        description,
        schema: serde_json::json!({"type": "object", "properties": {"input": {"type": "string"}}}),
        command: format!("sh {}", script_path.to_string_lossy()),
        working_dir: script_path.parent()?.to_path_buf(),
    })
}

fn load_toml_plugin(toml_path: &Path, plugin_dir: &Path) -> Option<PluginTool> {
    let content = std::fs::read_to_string(toml_path).ok()?;
    // Simple TOML parsing without adding the toml crate
    // Parse key = "value" pairs manually
    let mut name = String::new();
    let mut description = String::new();
    let mut schema_str = String::new();
    let mut command = String::new();

    for line in content.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("name = ") {
            name = rest.trim_matches('"').to_string();
        } else if let Some(rest) = line.strip_prefix("description = ") {
            description = rest.trim_matches('"').to_string();
        } else if let Some(rest) = line.strip_prefix("command = ") {
            command = rest.trim_matches('"').to_string();
        } else if let Some(rest) = line.strip_prefix("parameters = ") {
            schema_str = rest.trim_matches('\'').trim_matches('"').to_string();
        }
    }

    if name.is_empty() || command.is_empty() {
        return None;
    }

    let schema = serde_json::from_str(&schema_str).unwrap_or_else(|_| {
        serde_json::json!({"type": "object", "properties": {}})
    });

    Some(PluginTool {
        name,
        description,
        schema,
        command,
        working_dir: plugin_dir.to_path_buf(),
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load_script_plugin_extracts_description() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mytool.sh");
        std::fs::write(
            &script,
            "#!/bin/bash\n# Does something useful\necho hello\n",
        )
        .unwrap();

        let tool = load_script_plugin(&script).unwrap();
        assert_eq!(tool.name, "mytool");
        assert_eq!(tool.description, "Does something useful");
    }

    #[test]
    fn test_load_script_plugin_fallback_description() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("foo.sh");
        std::fs::write(&script, "#!/bin/bash\necho hello\n").unwrap();

        let tool = load_script_plugin(&script).unwrap();
        assert_eq!(tool.name, "foo");
        assert_eq!(tool.description, "Plugin tool: foo");
    }

    #[test]
    fn test_load_toml_plugin_parses_fields() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("plugin.toml");
        std::fs::write(
            &toml,
            r#"name = "my_tool"
description = "Does something useful"
command = "./run.sh"
parameters = {"type": "object", "properties": {}}
"#,
        )
        .unwrap();

        let tool = load_toml_plugin(&toml, dir.path()).unwrap();
        assert_eq!(tool.name, "my_tool");
        assert_eq!(tool.description, "Does something useful");
        assert_eq!(tool.command, "./run.sh");
    }

    #[test]
    fn test_load_toml_plugin_missing_name_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("plugin.toml");
        std::fs::write(
            &toml,
            r#"description = "Something"
command = "./run.sh"
"#,
        )
        .unwrap();

        assert!(load_toml_plugin(&toml, dir.path()).is_none());
    }

    #[test]
    fn test_load_toml_plugin_missing_command_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("plugin.toml");
        std::fs::write(
            &toml,
            r#"name = "my_tool"
description = "Something"
"#,
        )
        .unwrap();

        assert!(load_toml_plugin(&toml, dir.path()).is_none());
    }
}

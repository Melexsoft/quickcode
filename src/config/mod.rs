use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use crate::models::Rule;
use crate::errors::{QuickcodeError, Result};

// ---------------------------------------------------------------------------
// Config types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub permission: Option<Vec<Rule>>,
    pub provider: Option<HashMap<String, ProviderConfig>>,
    pub model: Option<String>,
    pub command: Option<HashMap<String, CommandConfig>>,
    pub mcp: Option<HashMap<String, McpServerConfig>>,
    pub agent: Option<HashMap<String, AgentOverride>>,
    pub experimental: Option<ExperimentalConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderConfig {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    /// Azure OpenAI: the resource name (subdomain)
    pub resource_name: Option<String>,
    /// Azure OpenAI: the deployment ID
    pub deployment_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandConfig {
    pub description: Option<String>,
    pub run: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub command: Vec<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentOverride {
    pub model: Option<String>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    /// Per-agent permission rules (spec §7.7: merged after session-level rules)
    pub permission: Option<Vec<Rule>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExperimentalConfig {
    pub continue_loop_on_deny: Option<bool>,
}

// ---------------------------------------------------------------------------
// Substitution helpers
// ---------------------------------------------------------------------------

/// Replace `{env:VAR}` with environment variable value (empty string if not set).
pub fn substitute_env(s: &str) -> String {
    let re = regex::Regex::new(r"\{env:([^}]+)\}").expect("valid regex");
    re.replace_all(s, |caps: &regex::Captures<'_>| {
        let var_name = &caps[1];
        std::env::var(var_name).unwrap_or_default()
    })
    .into_owned()
}

/// Replace `{file:path}` with the contents of the file at `path`
/// (resolved relative to `base_dir`). Empty string if file cannot be read.
pub fn substitute_file(s: &str, base_dir: &Path) -> String {
    let re = regex::Regex::new(r"\{file:([^}]+)\}").expect("valid regex");
    re.replace_all(s, |caps: &regex::Captures<'_>| {
        let rel_path = &caps[1];
        let full_path = base_dir.join(rel_path);
        std::fs::read_to_string(&full_path).unwrap_or_default()
    })
    .into_owned()
}

/// Apply `{file:path}` substitution line-by-line, skipping lines that start with `//`.
/// This matches the spec §11.7: lines starting with `//` that contain `{file:}` tokens
/// are treated as comments and the substitution is skipped.
fn apply_file_substitutions(content: &str, base_dir: &Path) -> String {
    content
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                // Comment line — skip {file:} substitution
                line.to_string()
            } else {
                substitute_file(line, base_dir)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Apply both env and file substitutions.
pub fn apply_substitutions(content: &str, base_dir: &Path) -> String {
    let after_env = substitute_env(content);
    apply_file_substitutions(&after_env, base_dir)
}

// ---------------------------------------------------------------------------
// JSONC parsing
// ---------------------------------------------------------------------------

/// Parse a JSONC string into a `Config`.
pub fn parse_jsonc(content: &str, path: &Path) -> Result<Config> {
    let path_str = path.to_string_lossy().to_string();
    let json_value = jsonc_parser::parse_to_serde_value(content, &Default::default())
        .map_err(|e: jsonc_parser::errors::ParseError| QuickcodeError::ConfigJson {
            path: path_str.clone(),
            message: e.to_string(),
        })?;

    match json_value {
        Some(val) => serde_json::from_value(val).map_err(|e| QuickcodeError::ConfigInvalid {
            path: path_str,
            message: e.to_string(),
        }),
        None => Ok(Config::default()),
    }
}

// ---------------------------------------------------------------------------
// Config merging
// ---------------------------------------------------------------------------

fn merge_configs(base: Config, overlay: Config) -> Config {
    Config {
        // Arrays: concatenate (permissions accumulate)
        permission: match (base.permission, overlay.permission) {
            (None, None) => None,
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (Some(mut a), Some(b)) => {
                a.extend(b);
                Some(a)
            }
        },
        // Scalars: overlay wins
        model: overlay.model.or(base.model),
        // Maps: merge keys, overlay wins on conflict
        provider: match (base.provider, overlay.provider) {
            (None, None) => None,
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (Some(mut a), Some(b)) => {
                a.extend(b);
                Some(a)
            }
        },
        command: match (base.command, overlay.command) {
            (None, None) => None,
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (Some(mut a), Some(b)) => {
                a.extend(b);
                Some(a)
            }
        },
        mcp: match (base.mcp, overlay.mcp) {
            (None, None) => None,
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (Some(mut a), Some(b)) => {
                a.extend(b);
                Some(a)
            }
        },
        agent: match (base.agent, overlay.agent) {
            (None, None) => None,
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (Some(mut a), Some(b)) => {
                a.extend(b);
                Some(a)
            }
        },
        experimental: overlay.experimental.or(base.experimental),
    }
}

/// Load a single config file. Returns `Config::default()` if file does not exist.
fn load_file(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let base_dir = path.parent().unwrap_or(Path::new("/"));
    let raw = std::fs::read_to_string(path)?;
    let substituted = apply_substitutions(&raw, base_dir);
    parse_jsonc(&substituted, path)
}

// ---------------------------------------------------------------------------
// Public: load_config
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Global config path
// ---------------------------------------------------------------------------

/// Returns the path to the global config file: `$QUICKCODE_HOME/config.jsonc`
/// or `~/.config/quickcode/config.jsonc` by default.
pub fn global_config_path() -> PathBuf {
    std::env::var("QUICKCODE_HOME")
        .ok()
        .map(PathBuf::from)
        .or_else(|| dirs::config_dir().map(|d| d.join("quickcode")))
        .unwrap_or_else(|| PathBuf::from(".config/quickcode"))
        .join("config.jsonc")
}

/// Merge `partial` (a flat JSON object of top-level config keys) into the
/// global config file, creating the file and its parent directories if needed.
///
/// Only the keys present in `partial` are updated; all other existing keys
/// are preserved.  The file is written as pretty-printed JSON (valid JSONC).
pub fn upsert_global_config(partial: serde_json::Value) -> Result<()> {
    let path = global_config_path();

    // Read + parse existing file, or start with an empty object.
    let mut root: serde_json::Map<String, serde_json::Value> = if path.exists() {
        let raw = std::fs::read_to_string(&path)?;
        jsonc_parser::parse_to_serde_value(&raw, &Default::default())
            .ok()
            .flatten()
            .and_then(|v| {
                if let serde_json::Value::Object(m) = v {
                    Some(m)
                } else {
                    None
                }
            })
            .unwrap_or_default()
    } else {
        serde_json::Map::new()
    };

    // Deep-merge partial into root: object values merge keys, scalars overwrite.
    // A Null value signals deletion of that key.
    fn deep_merge(
        base: &mut serde_json::Map<String, serde_json::Value>,
        updates: serde_json::Map<String, serde_json::Value>,
    ) {
        for (key, new_val) in updates {
            if new_val.is_null() {
                base.remove(&key);
                continue;
            }
            match base.entry(key) {
                serde_json::map::Entry::Occupied(mut occ) => {
                    match (occ.get_mut(), new_val) {
                        (serde_json::Value::Object(existing), serde_json::Value::Object(incoming)) => {
                            deep_merge(existing, incoming);
                        }
                        (slot, other) => {
                            *slot = other;
                        }
                    }
                }
                serde_json::map::Entry::Vacant(vac) => {
                    vac.insert(new_val);
                }
            }
        }
    }

    if let serde_json::Value::Object(updates) = partial {
        deep_merge(&mut root, updates);
    }

    // Write back.
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("json serialise: {}", e)))?;
    std::fs::write(&path, json)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Public: load_config
// ---------------------------------------------------------------------------

/// Load and merge all configs in priority order (later overrides earlier).
pub fn load_config(project_dir: &Path) -> Result<Config> {
    let mut config = Config::default();

    // 1. Global config: ~/.config/quickcode/config.jsonc
    //    (override with $QUICKCODE_HOME/config.jsonc)
    config = merge_configs(config, load_file(&global_config_path())?);

    // 1b. ~/.quickcode/quickcode.jsonc  (spec §9.1 item 3)
    if let Some(home) = dirs::home_dir() {
        let home_quickcode = home.join(".quickcode").join("quickcode.jsonc");
        config = merge_configs(config, load_file(&home_quickcode)?);
    }

    // 2. Walk from project_dir up to git root (or fs root) collecting .quickcode/quickcode.jsonc
    // QUICKCODE_DISABLE_PROJECT_CONFIG: if set, skip project-local config files
    if std::env::var("QUICKCODE_DISABLE_PROJECT_CONFIG").is_err() {
        let git_root = find_git_root(project_dir);
        let stop_at = git_root.as_deref().unwrap_or_else(|| Path::new("/"));

        let mut search_dirs: Vec<PathBuf> = Vec::new();
        let mut current = project_dir.to_path_buf();
        loop {
            search_dirs.push(current.clone());
            if current == stop_at {
                break;
            }
            match current.parent() {
                Some(p) => current = p.to_path_buf(),
                None => break,
            }
        }
        // Apply from outermost (git root) to innermost (project dir) so innermost wins
        search_dirs.reverse();
        for dir in &search_dirs {
            let candidate = dir.join(".quickcode").join("quickcode.jsonc");
            config = merge_configs(config, load_file(&candidate)?);
        }

        // 3. $QUICKCODE_CONFIG_DIR/quickcode.jsonc
        if let Ok(config_dir) = std::env::var("QUICKCODE_CONFIG_DIR") {
            let env_config = PathBuf::from(config_dir).join("quickcode.jsonc");
            config = merge_configs(config, load_file(&env_config)?);
        }
    }

    Ok(config)
}

/// Find the git root by walking up from `dir` looking for `.git`.
fn find_git_root(dir: &Path) -> Option<PathBuf> {
    let mut current = dir.to_path_buf();
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        match current.parent() {
            Some(p) => current = p.to_path_buf(),
            None => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_env_substitution() {
        std::env::set_var("QUICKCODE_TEST_VAR", "hello_world");
        let input = "prefix_{env:QUICKCODE_TEST_VAR}_suffix";
        let result = substitute_env(input);
        assert_eq!(result, "prefix_hello_world_suffix");
        std::env::remove_var("QUICKCODE_TEST_VAR");
    }

    #[test]
    fn test_env_substitution_missing() {
        // Make sure the var doesn't exist
        std::env::remove_var("QUICKCODE_NONEXISTENT_VAR_99999");
        let input = "prefix_{env:QUICKCODE_NONEXISTENT_VAR_99999}_suffix";
        let result = substitute_env(input);
        assert_eq!(result, "prefix__suffix");
    }

    #[test]
    fn test_env_substitution_multiple() {
        std::env::set_var("QUICKCODE_VAR_A", "foo");
        std::env::set_var("QUICKCODE_VAR_B", "bar");
        let input = "{env:QUICKCODE_VAR_A} and {env:QUICKCODE_VAR_B}";
        let result = substitute_env(input);
        assert_eq!(result, "foo and bar");
        std::env::remove_var("QUICKCODE_VAR_A");
        std::env::remove_var("QUICKCODE_VAR_B");
    }

    #[test]
    fn test_config_merge() {
        let base = Config {
            model: Some("gpt-4".to_string()),
            permission: Some(vec![Rule {
                permission: "bash".to_string(),
                pattern: "**".to_string(),
                action: crate::models::Action::Allow,
                always: false,
            }]),
            ..Default::default()
        };

        let overlay = Config {
            model: Some("claude-3".to_string()),
            permission: Some(vec![Rule {
                permission: "lsp".to_string(),
                pattern: "**".to_string(),
                action: crate::models::Action::Deny,
                always: false,
            }]),
            ..Default::default()
        };

        let merged = merge_configs(base, overlay);

        // Overlay model wins
        assert_eq!(merged.model, Some("claude-3".to_string()));

        // Permissions are concatenated
        let perms = merged.permission.unwrap();
        assert_eq!(perms.len(), 2);
        assert_eq!(perms[0].permission, "bash");
        assert_eq!(perms[1].permission, "lsp");
    }

    #[test]
    fn test_config_merge_base_wins_when_overlay_none() {
        let base = Config {
            model: Some("gpt-4".to_string()),
            ..Default::default()
        };
        let overlay = Config::default();
        let merged = merge_configs(base, overlay);
        assert_eq!(merged.model, Some("gpt-4".to_string()));
    }

    #[test]
    fn test_jsonc_parse_with_comments() {
        let content = r#"
        {
            // This is a comment
            "model": "claude-3-opus",
            /* Block comment */
            "provider": {
                "anthropic": {
                    "api_key": "test-key"
                }
            }
        }
        "#;
        let path = Path::new("test.jsonc");
        let config = parse_jsonc(content, path).unwrap();
        assert_eq!(config.model, Some("claude-3-opus".to_string()));
        let providers = config.provider.unwrap();
        assert!(providers.contains_key("anthropic"));
    }

    #[test]
    fn test_jsonc_parse_empty() {
        let content = "{}";
        let path = Path::new("test.jsonc");
        let config = parse_jsonc(content, path).unwrap();
        assert!(config.model.is_none());
        assert!(config.permission.is_none());
    }

    #[test]
    fn test_jsonc_parse_mcp_config() {
        let content = r#"
        {
            "mcp": {
                "my-server": {
                    "command": ["npx", "my-mcp-server"],
                    "args": ["--verbose"],
                    "env": {
                        "MY_KEY": "my-value"
                    }
                }
            }
        }
        "#;
        let path = Path::new("test.jsonc");
        let config = parse_jsonc(content, path).unwrap();
        let mcp = config.mcp.unwrap();
        assert!(mcp.contains_key("my-server"));
        let server = &mcp["my-server"];
        assert_eq!(server.command, vec!["npx", "my-mcp-server"]);
        assert_eq!(server.args, Some(vec!["--verbose".to_string()]));
    }
}

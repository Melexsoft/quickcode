use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::oneshot;
use uuid::Uuid;
use wildmatch::WildMatch;

use crate::bus::BusEvent;
use crate::errors::{QuickcodeError, Result};
use crate::models::{Action, PermissionRequest, Rule, SessionId, ToolPart, ToolState};

// ---------------------------------------------------------------------------
// Permission type constants
// ---------------------------------------------------------------------------

pub const PERM_BASH: &str = "bash";
pub const PERM_EXTERNAL_DIRECTORY: &str = "external_directory";
pub const PERM_LSP: &str = "lsp";
pub const PERM_DOOM_LOOP: &str = "doom_loop";
pub const PERM_PLAN_EXIT: &str = "plan_exit";

// ---------------------------------------------------------------------------
// Rule evaluation
// ---------------------------------------------------------------------------

/// Evaluate a list of rules against a permission name and pattern.
/// Returns the Action from the last matching rule, or Ask if no match.
/// Rules with `always == true` and `action == Allow` short-circuit all other evaluation.
pub fn evaluate_rules(rules: &[Rule], permission: &str, pattern: &str) -> Action {
    // First pass: always-allow rules short-circuit all other evaluation
    for rule in rules {
        if !rule.always || rule.action != Action::Allow {
            continue;
        }
        let perm_match = rule.permission == "*" || rule.permission == permission
            || WildMatch::new(&rule.permission).matches(permission);
        let pat_match = rule.pattern == "*"
            || WildMatch::new(&rule.pattern).matches(pattern);
        if perm_match && pat_match {
            return Action::Allow;
        }
    }

    // Second pass: last-match-wins
    let mut last_match: Option<Action> = None;
    for rule in rules {
        let perm_match = rule.permission == "*" || rule.permission == permission
            || WildMatch::new(&rule.permission).matches(permission);
        let pat_match = rule.pattern == "*"
            || WildMatch::new(&rule.pattern).matches(pattern);
        if perm_match && pat_match {
            last_match = Some(rule.action.clone());
        }
    }
    match last_match {
        Some(Action::Allow) => Action::Allow,
        Some(Action::Deny) => Action::Deny,
        Some(Action::Ask) | None => Action::Ask,
    }
}

// ---------------------------------------------------------------------------
// Ruleset merging
// ---------------------------------------------------------------------------

/// Merge multiple rulesets into one (concatenation, later rules take priority
/// via last-match-wins).
pub fn merge_rulesets(rulesets: &[&[Rule]]) -> Vec<Rule> {
    rulesets.iter().flat_map(|rs| rs.iter().cloned()).collect()
}

// ---------------------------------------------------------------------------
// Doom loop detection
// ---------------------------------------------------------------------------

/// Check if the last N tool parts in a list are all identical (same tool +
/// same input JSON). Returns true if doom loop detected (threshold = 3).
pub fn is_doom_loop(recent_tool_parts: &[&ToolPart]) -> bool {
    const THRESHOLD: usize = 3;

    if recent_tool_parts.len() < THRESHOLD {
        return false;
    }

    let last_n = &recent_tool_parts[recent_tool_parts.len() - THRESHOLD..];

    let first = last_n[0];
    let first_input = tool_state_input(&first.state);

    for part in &last_n[1..] {
        if part.tool != first.tool {
            return false;
        }
        match (first_input, tool_state_input(&part.state)) {
            (Some(a), Some(b)) => {
                if a != b {
                    return false;
                }
            }
            (None, None) => {}
            _ => return false,
        }
    }

    true
}

/// Extract the input JSON value from a ToolState, regardless of status.
fn tool_state_input(state: &ToolState) -> Option<&serde_json::Value> {
    match state {
        ToolState::Pending { input, .. } => Some(input),
        ToolState::Running { input, .. } => Some(input),
        ToolState::Completed { input, .. } => Some(input),
        ToolState::Error { input, .. } => Some(input),
    }
}

// ---------------------------------------------------------------------------
// PermissionManager
// ---------------------------------------------------------------------------

pub struct PermissionManager {
    /// Pending oneshot senders awaiting user response, keyed by request_id.
    pending_senders: DashMap<String, oneshot::Sender<bool>>,
    /// Full PermissionRequest records for API exposure, keyed by request_id.
    pending_info: DashMap<String, PermissionRequest>,
    bus: Arc<crate::bus::Bus>,
}

impl PermissionManager {
    pub fn new(bus: Arc<crate::bus::Bus>) -> Self {
        PermissionManager {
            pending_senders: DashMap::new(),
            pending_info: DashMap::new(),
            bus,
        }
    }

    /// Check permission against rules.
    /// - Allow  → Ok(true)
    /// - Deny   → Err(QuickcodeError::PermissionDenied)
    /// - Ask    → publishes PermissionRequest via bus, awaits user response
    ///   - allow  → Ok(true)
    ///   - deny   → Err(QuickcodeError::PermissionRejected)
    pub async fn check(
        &self,
        session_id: &SessionId,
        permission: &str,
        pattern: &str,
        rules: &[Rule],
        metadata: Option<serde_json::Value>,
    ) -> Result<bool> {
        match evaluate_rules(rules, permission, pattern) {
            Action::Allow => Ok(true),
            Action::Deny => Err(QuickcodeError::PermissionDenied {
                permission: permission.to_string(),
                pattern: pattern.to_string(),
            }),
            Action::Ask => {
                let request_id = Uuid::new_v4().to_string();

                let request = PermissionRequest {
                    id: request_id.clone(),
                    session_id: session_id.clone(),
                    permission: permission.to_string(),
                    patterns: vec![pattern.to_string()],
                    metadata,
                };

                let (tx, rx) = oneshot::channel::<bool>();

                self.pending_senders.insert(request_id.clone(), tx);
                self.pending_info.insert(request_id.clone(), request.clone());

                self.bus.publish(BusEvent::PermissionRequested { request });

                // Await user response. If the sender side is dropped, treat as denied.
                let allow = rx.await.unwrap_or(false);

                self.pending_senders.remove(&request_id);
                self.pending_info.remove(&request_id);

                if allow {
                    Ok(true)
                } else {
                    Err(QuickcodeError::PermissionRejected {
                        permission: permission.to_string(),
                        pattern: pattern.to_string(),
                    })
                }
            }
        }
    }

    /// Respond to a pending permission request.
    /// Called by the UI/API when the user allows or denies.
    /// Returns true if a pending request with that id existed, false otherwise.
    pub fn respond(&self, request_id: &str, allow: bool) -> bool {
        if let Some((_, tx)) = self.pending_senders.remove(request_id) {
            let _ = tx.send(allow);
            true
        } else {
            false
        }
    }

    /// Get all pending permission requests (for API exposure).
    pub fn pending_requests(&self) -> Vec<PermissionRequest> {
        self.pending_info
            .iter()
            .map(|entry| entry.value().clone())
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{MessageId, PartId, SessionId, ToolState};

    // -----------------------------------------------------------------------
    // evaluate_rules
    // -----------------------------------------------------------------------

    fn make_rule(permission: &str, pattern: &str, action: Action) -> Rule {
        Rule {
            permission: permission.to_string(),
            pattern: pattern.to_string(),
            action,
            always: false,
        }
    }

    fn make_rule_always(permission: &str, pattern: &str, action: Action, always: bool) -> Rule {
        Rule {
            permission: permission.to_string(),
            pattern: pattern.to_string(),
            action,
            always,
        }
    }

    #[test]
    fn test_evaluate_rules_no_match_returns_ask() {
        let rules = vec![make_rule("bash", "/tmp/*", Action::Allow)];
        let result = evaluate_rules(&rules, "lsp", "/tmp/foo");
        assert!(matches!(result, Action::Ask));
    }

    #[test]
    fn test_evaluate_rules_single_allow() {
        let rules = vec![make_rule("bash", "/tmp/*", Action::Allow)];
        let result = evaluate_rules(&rules, "bash", "/tmp/foo");
        assert!(matches!(result, Action::Allow));
    }

    #[test]
    fn test_evaluate_rules_single_deny() {
        let rules = vec![make_rule("bash", "/etc/*", Action::Deny)];
        let result = evaluate_rules(&rules, "bash", "/etc/passwd");
        assert!(matches!(result, Action::Deny));
    }

    #[test]
    fn test_evaluate_rules_last_rule_wins_deny_overrides_allow() {
        let rules = vec![
            make_rule("bash", "**", Action::Allow),
            make_rule("bash", "/etc/*", Action::Deny),
        ];
        // /etc/passwd matches both rules; last (Deny) should win
        let result = evaluate_rules(&rules, "bash", "/etc/passwd");
        assert!(matches!(result, Action::Deny));
    }

    #[test]
    fn test_evaluate_rules_last_rule_wins_allow_overrides_deny() {
        let rules = vec![
            make_rule("bash", "**", Action::Deny),
            make_rule("bash", "/tmp/*", Action::Allow),
        ];
        // /tmp/foo matches both; last (Allow) should win
        let result = evaluate_rules(&rules, "bash", "/tmp/foo");
        assert!(matches!(result, Action::Allow));
    }

    #[test]
    fn test_evaluate_rules_wildcard_double_star() {
        let rules = vec![make_rule("**", "**", Action::Allow)];
        let result = evaluate_rules(&rules, "bash", "/some/deep/path/file.txt");
        assert!(matches!(result, Action::Allow));
    }

    #[test]
    fn test_evaluate_rules_ask_action_in_rule() {
        let rules = vec![make_rule("bash", "/home/*", Action::Ask)];
        let result = evaluate_rules(&rules, "bash", "/home/user");
        assert!(matches!(result, Action::Ask));
    }

    #[test]
    fn test_evaluate_rules_empty_rules_returns_ask() {
        let result = evaluate_rules(&[], "bash", "/tmp/foo");
        assert!(matches!(result, Action::Ask));
    }

    #[test]
    fn test_evaluate_rules_permission_wildcard() {
        let rules = vec![make_rule("*", "/tmp/*", Action::Allow)];
        // * should match any single segment like "bash" or "lsp"
        let result_bash = evaluate_rules(&rules, "bash", "/tmp/foo");
        let result_lsp = evaluate_rules(&rules, "lsp", "/tmp/bar");
        assert!(matches!(result_bash, Action::Allow));
        assert!(matches!(result_lsp, Action::Allow));
    }

    // -----------------------------------------------------------------------
    // merge_rulesets
    // -----------------------------------------------------------------------

    #[test]
    fn test_merge_rulesets_empty() {
        let merged = merge_rulesets(&[]);
        assert!(merged.is_empty());
    }

    #[test]
    fn test_merge_rulesets_single() {
        let rules = vec![make_rule("bash", "**", Action::Allow)];
        let merged = merge_rulesets(&[&rules]);
        assert_eq!(merged.len(), 1);
        assert!(matches!(merged[0].action, Action::Allow));
    }

    #[test]
    fn test_merge_rulesets_concatenation_order() {
        let global = vec![make_rule("bash", "**", Action::Allow)];
        let session = vec![make_rule("bash", "/etc/*", Action::Deny)];
        let agent = vec![make_rule("bash", "/etc/safe", Action::Allow)];

        let merged = merge_rulesets(&[&global, &session, &agent]);

        assert_eq!(merged.len(), 3);
        // Global comes first
        assert_eq!(merged[0].pattern, "**");
        assert!(matches!(merged[0].action, Action::Allow));
        // Session second
        assert_eq!(merged[1].pattern, "/etc/*");
        assert!(matches!(merged[1].action, Action::Deny));
        // Agent last
        assert_eq!(merged[2].pattern, "/etc/safe");
        assert!(matches!(merged[2].action, Action::Allow));
    }

    #[test]
    fn test_merge_rulesets_last_match_wins_after_merge() {
        let global = vec![make_rule("bash", "**", Action::Deny)];
        let session = vec![make_rule("bash", "/tmp/*", Action::Allow)];

        let merged = merge_rulesets(&[&global, &session]);
        let result = evaluate_rules(&merged, "bash", "/tmp/foo");
        // /tmp/foo matches both; last (Allow from session) wins
        assert!(matches!(result, Action::Allow));
    }

    // -----------------------------------------------------------------------
    // is_doom_loop
    // -----------------------------------------------------------------------

    fn make_tool_part(tool: &str, input: serde_json::Value) -> ToolPart {
        ToolPart {
            id: PartId::new(),
            message_id: MessageId::new(),
            session_id: SessionId::new(),
            tool: tool.to_string(),
            call_id: Uuid::new_v4().to_string(),
            state: ToolState::Pending {
                input,
                raw: String::new(),
            },
            metadata: None,
        }
    }

    #[test]
    fn test_is_doom_loop_three_identical_triggers() {
        let input = serde_json::json!({"cmd": "ls"});
        let p1 = make_tool_part("bash", input.clone());
        let p2 = make_tool_part("bash", input.clone());
        let p3 = make_tool_part("bash", input.clone());

        assert!(is_doom_loop(&[&p1, &p2, &p3]));
    }

    #[test]
    fn test_is_doom_loop_two_identical_does_not_trigger() {
        let input = serde_json::json!({"cmd": "ls"});
        let p1 = make_tool_part("bash", input.clone());
        let p2 = make_tool_part("bash", input.clone());

        assert!(!is_doom_loop(&[&p1, &p2]));
    }

    #[test]
    fn test_is_doom_loop_different_args_does_not_trigger() {
        let p1 = make_tool_part("bash", serde_json::json!({"cmd": "ls"}));
        let p2 = make_tool_part("bash", serde_json::json!({"cmd": "pwd"}));
        let p3 = make_tool_part("bash", serde_json::json!({"cmd": "ls"}));

        assert!(!is_doom_loop(&[&p1, &p2, &p3]));
    }

    #[test]
    fn test_is_doom_loop_different_tools_does_not_trigger() {
        let input = serde_json::json!({"cmd": "ls"});
        let p1 = make_tool_part("bash", input.clone());
        let p2 = make_tool_part("lsp", input.clone());
        let p3 = make_tool_part("bash", input.clone());

        assert!(!is_doom_loop(&[&p1, &p2, &p3]));
    }

    #[test]
    fn test_is_doom_loop_more_than_three_last_three_identical() {
        let input = serde_json::json!({"cmd": "ls"});
        // First part is different; last three are identical → should trigger
        let p0 = make_tool_part("bash", serde_json::json!({"cmd": "pwd"}));
        let p1 = make_tool_part("bash", input.clone());
        let p2 = make_tool_part("bash", input.clone());
        let p3 = make_tool_part("bash", input.clone());

        assert!(is_doom_loop(&[&p0, &p1, &p2, &p3]));
    }

    #[test]
    fn test_is_doom_loop_empty_does_not_trigger() {
        assert!(!is_doom_loop(&[]));
    }

    #[test]
    fn test_always_allow_bypasses_deny() {
        // always:true + Allow wins even when a Deny also matches
        let rules = vec![
            make_rule_always("bash", "*", Action::Deny, false),
            make_rule_always("bash", "/tmp/*", Action::Allow, true),
        ];
        assert!(matches!(evaluate_rules(&rules, "bash", "/tmp/foo"), Action::Allow));
        assert!(matches!(evaluate_rules(&rules, "bash", "/etc/passwd"), Action::Deny));
    }

    #[test]
    fn test_always_deny_does_not_short_circuit() {
        // always:true on a Deny rule has no special power — normal last-wins applies
        let rules = vec![
            make_rule_always("bash", "*", Action::Allow, false),
            make_rule_always("bash", "/etc/*", Action::Deny, true),
        ];
        // /etc/passwd: last match is Deny → Deny
        assert!(matches!(evaluate_rules(&rules, "bash", "/etc/passwd"), Action::Deny));
        // /tmp/foo: only matches Allow → Allow
        assert!(matches!(evaluate_rules(&rules, "bash", "/tmp/foo"), Action::Allow));
    }
}

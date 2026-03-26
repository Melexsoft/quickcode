use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::time::{timeout, Duration};

use crate::bus::BusEvent;
use crate::errors::{QuickcodeError, Result};
use crate::models::{Action, Message, Part, PartId, Rule, SessionId, SubtaskPart};
use crate::storage;
use crate::tools::{Tool, ToolContext, ToolOutput};

/// SubtaskTool — delegates a task to a sub-agent session.
pub struct SubtaskTool;

#[async_trait]
impl Tool for SubtaskTool {
    fn name(&self) -> &str {
        "Task"
    }

    fn description(&self) -> &str {
        "Spawn a sub-agent to work on a specific task. Returns when the sub-agent completes."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "description": {
                    "type": "string",
                    "description": "The task description to give to the sub-agent"
                },
                "agent": {
                    "type": "string",
                    "description": "The agent type to use (default: 'general')",
                    "default": "general"
                }
            },
            "required": ["description"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .ok_or_else(|| QuickcodeError::Tool("missing 'description' argument".to_string()))?
            .to_string();

        let agent_name = args
            .get("agent")
            .and_then(|v| v.as_str())
            .unwrap_or("general")
            .to_string();

        // Look up parent session to inherit its permission rules
        let parent_rules: Vec<Rule> = storage::session_get(&ctx.db, &ctx.session_id)
            .await
            .ok()
            .and_then(|s| s.permission)
            .unwrap_or_default();

        // Build subtask rules: inherit parent rules then add explicit denials for
        // recursive delegation tools (prevents delegation loops)
        let mut subtask_rules = parent_rules;
        subtask_rules.push(Rule {
            permission: "task".to_string(),
            pattern: "*".to_string(),
            action: Action::Deny,
            always: false,
        });
        subtask_rules.push(Rule {
            permission: "todowrite".to_string(),
            pattern: "*".to_string(),
            action: Action::Deny,
            always: false,
        });

        // Build a fresh PermissionManager for the sub-session
        let sub_permission = Arc::new(crate::permission::PermissionManager::new(
            Arc::clone(&ctx.bus),
        ));

        // Build a SessionService using deps from context
        let svc = Arc::new(crate::session::SessionService::new(
            Arc::clone(&ctx.db),
            Arc::clone(&ctx.bus),
            Arc::clone(&ctx.providers),
            Arc::new(crate::tools::ToolRegistry::new()),
            sub_permission,
            Arc::clone(&ctx.agents),
            Arc::clone(&ctx.questions),
            ctx.instance_dir.clone(),
            ctx.worktree.clone(),
            crate::models::ProjectId::from_directory(std::path::Path::new(&ctx.worktree)),
        ));

        // Create a sub-session with the parent session as parent_id
        let short_desc = if description.len() > 40 {
            &description[..40]
        } else {
            &description
        };
        let title = format!("subtask: {}", short_desc);
        let mut sub_session = svc
            .create(
                Some(title),
                Some(ctx.session_id.clone()),
                Some(agent_name.clone()),
            )
            .await?;

        // Apply the inherited + denial permission rules to the child session
        sub_session.permission = Some(subtask_rules);
        let _ = svc.update(sub_session.clone()).await;

        let sub_session_id: SessionId = sub_session.id.clone();

        // Subscribe to bus BEFORE sending message to avoid missing the completion event
        let mut bus_rx = ctx.bus.subscribe();

        // Send the message and kick off async processing
        let _rx = svc
            .send_message(
                &sub_session_id,
                description,
                None,
                Some(agent_name.clone()),
            )
            .await?;

        // Wait up to 120s for the sub-session assistant message to be completed
        let result = timeout(Duration::from_secs(120), async {
            loop {
                match bus_rx.recv().await {
                    Ok(BusEvent::MessageUpdated {
                        message: Message::Assistant(a),
                    }) => {
                        if a.session_id == sub_session_id && a.finish.is_some() {
                            // Load fresh messages from storage to get full text
                            let msgs =
                                storage::message_list(&ctx.db, &sub_session_id, None)
                                    .await
                                    .unwrap_or_default();
                            return Ok::<String, QuickcodeError>(
                                extract_last_assistant_text(&msgs),
                            );
                        }
                    }
                    Ok(BusEvent::SessionError { session_id, error }) => {
                        if session_id == sub_session_id {
                            return Err(QuickcodeError::Tool(format!(
                                "Subtask failed: {error}"
                            )));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return Ok(String::new());
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    _ => continue,
                }
            }
        })
        .await
        .map_err(|_| QuickcodeError::Tool("Subtask timed out after 120s".to_string()))?;

        let result_text = result?;

        // Record a SubtaskPart in the parent message
        let subtask_part = Part::Subtask(SubtaskPart {
            id: PartId::new(),
            message_id: ctx.message_id.clone(),
            session_id: ctx.session_id.clone(),
            subtask_session_id: sub_session_id,
            agent: agent_name,
        });
        let _ = storage::part_create(&ctx.db, &subtask_part).await;
        ctx.bus.publish(BusEvent::PartCreated {
            part: subtask_part,
        });

        Ok(ToolOutput::text(if result_text.is_empty() {
            "Subtask completed.".to_string()
        } else {
            result_text
        }))
    }
}

/// Extract the last non-empty text from the last assistant message.
fn extract_last_assistant_text(messages: &[crate::models::Message]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|m| {
            if let crate::models::Message::Assistant(a) = m {
                let text: String = a
                    .parts
                    .iter()
                    .rev()
                    .find_map(|p| {
                        if let crate::models::Part::Text(t) = p {
                            if !t.text.is_empty() {
                                Some(t.text.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();
                if !text.is_empty() {
                    Some(text)
                } else {
                    None
                }
            } else {
                None
            }
        })
        .unwrap_or_default()
}

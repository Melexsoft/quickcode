use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{mpsc, RwLock};
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::agents::{AgentInfo, AgentRegistry};
use crate::bus::{Bus, BusEvent};
use crate::errors::*;
use crate::models::*;
use crate::permission::PermissionManager;
use crate::provider::{LlmMessage, ProviderRegistry, StreamEvent, StreamInput};
use crate::tools::{ToolContext, ToolRegistry};
use crate::{storage, permission};

// ---------------------------------------------------------------------------
// Helper: current unix timestamp in milliseconds
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// ---------------------------------------------------------------------------
// Helper: slug from title
// ---------------------------------------------------------------------------

fn slug_from_title(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

// ---------------------------------------------------------------------------
// Default model selection
// ---------------------------------------------------------------------------

pub fn default_model(config: &crate::config::Config, agent: &AgentInfo) -> (String, String) {
    let model_str = agent
        .model
        .as_ref()
        .or(config.model.as_ref())
        .map(|s| s.as_str())
        .unwrap_or("anthropic/claude-3-5-sonnet-20241022");

    let parts: Vec<&str> = model_str.splitn(2, '/').collect();
    if parts.len() == 2 {
        (parts[0].to_string(), parts[1].to_string())
    } else {
        ("anthropic".to_string(), model_str.to_string())
    }
}

/// Resolve the best model variant for a given model, based on estimated token count.
///
/// If the model has named variants, select the one with the largest context window
/// (to reduce the risk of running out of context). If a variant has a `model_id_override`,
/// return that instead of the original model_id.
pub fn resolve_model_variant(
    model_info: &crate::provider::ModelInfo,
    _estimated_tokens: Option<i64>,
) -> String {
    if let Some(variants) = &model_info.variants {
        // Pick the variant with the largest context_window
        let best = variants
            .values()
            .max_by_key(|v| v.context_window.unwrap_or(0));
        if let Some(variant) = best {
            if let Some(override_id) = &variant.model_id_override {
                return override_id.clone();
            }
        }
    }
    model_info.id.clone()
}

// ---------------------------------------------------------------------------
// Cost calculation
// ---------------------------------------------------------------------------

fn calculate_cost(usage: &TokenUsage, model: &crate::provider::ModelInfo) -> f64 {
    let input_cost =
        usage.input as f64 * model.input_cost.unwrap_or(0.0) / 1_000_000.0;
    let output_cost =
        usage.output as f64 * model.output_cost.unwrap_or(0.0) / 1_000_000.0;
    let cache_read_cost = usage.cache_read.unwrap_or(0) as f64
        * model.cache_read_cost.unwrap_or(0.0)
        / 1_000_000.0;
    let cache_write_cost = usage.cache_write.unwrap_or(0) as f64
        * model.cache_write_cost.unwrap_or(0.0)
        / 1_000_000.0;
    input_cost + output_cost + cache_read_cost + cache_write_cost
}

// ---------------------------------------------------------------------------
// Accumulate token usage
// ---------------------------------------------------------------------------

fn add_token_usage(a: &mut TokenUsage, b: &TokenUsage) {
    a.input += b.input;
    a.output += b.output;
    a.cache_read = Some(a.cache_read.unwrap_or(0) + b.cache_read.unwrap_or(0));
    a.cache_write = Some(a.cache_write.unwrap_or(0) + b.cache_write.unwrap_or(0));
    a.reasoning = Some(a.reasoning.unwrap_or(0) + b.reasoning.unwrap_or(0));
}

// ---------------------------------------------------------------------------
// ProcessResult
// ---------------------------------------------------------------------------

enum ProcessResult {
    Continue,
    Compact,
    Stop,
}

// ---------------------------------------------------------------------------
// Active cancellation tokens — keyed by session id
// ---------------------------------------------------------------------------

type CancelMap = Arc<RwLock<HashMap<String, CancellationToken>>>;

// ---------------------------------------------------------------------------
// SessionService
// ---------------------------------------------------------------------------

pub struct SessionService {
    db: Arc<sqlx::SqlitePool>,
    bus: Arc<Bus>,
    providers: Arc<ProviderRegistry>,
    tools: Arc<ToolRegistry>,
    permission: Arc<PermissionManager>,
    agents: Arc<AgentRegistry>,
    questions: Arc<crate::question::QuestionManager>,
    instance_dir: String,
    worktree: String,
    project_id: ProjectId,
    /// Live cancellation tokens for ongoing processing tasks.
    cancel_tokens: CancelMap,
}

impl SessionService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<sqlx::SqlitePool>,
        bus: Arc<Bus>,
        providers: Arc<ProviderRegistry>,
        tools: Arc<ToolRegistry>,
        permission: Arc<PermissionManager>,
        agents: Arc<AgentRegistry>,
        questions: Arc<crate::question::QuestionManager>,
        instance_dir: String,
        worktree: String,
        project_id: ProjectId,
    ) -> Self {
        SessionService {
            db,
            bus,
            providers,
            tools,
            permission,
            agents,
            questions,
            instance_dir,
            worktree,
            project_id,
            cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    // -----------------------------------------------------------------------
    // create
    // -----------------------------------------------------------------------

    pub async fn create(
        &self,
        title: Option<String>,
        parent_id: Option<SessionId>,
        agent: Option<String>,
    ) -> Result<Session> {
        let title = title.unwrap_or_default();
        let slug = slug_from_title(if title.is_empty() { "session" } else { &title });
        let now = now_ms();

        let session = Session {
            id: SessionId::new(),
            project_id: self.project_id.clone(),
            workspace_id: None,
            parent_id,
            slug,
            directory: self.worktree.clone(),
            title,
            version: String::new(),
            share_url: None,
            summary: None,
            revert: None,
            permission: None,
            time_created: now,
            time_updated: now,
            time_compacting: None,
            time_archived: None,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cost_usd: 0.0,
            token_by_agent: "{}".to_string(),
        };

        let _ = agent; // agent preference stored at message level

        storage::session_create(&self.db, &session).await?;
        self.bus
            .publish(BusEvent::SessionCreated { session: session.clone() });
        Ok(session)
    }

    // -----------------------------------------------------------------------
    // fork
    // -----------------------------------------------------------------------

    pub async fn fork(&self, session_id: &SessionId) -> Result<Session> {
        let original = storage::session_get(&self.db, session_id).await?;
        let now = now_ms();

        let mut forked = original.clone();
        forked.id = SessionId::new();
        forked.parent_id = Some(session_id.clone());
        forked.time_created = now;
        forked.time_updated = now;
        forked.time_archived = None;

        storage::session_create(&self.db, &forked).await?;

        // Copy all messages (with new ids) into the forked session
        let messages = storage::message_list(&self.db, session_id, None).await?;
        for msg in messages {
            match msg {
                Message::User(mut u) => {
                    let old_msg_id = u.id.clone();
                    u.id = MessageId::new();
                    u.session_id = forked.id.clone();
                    storage::message_create_user(&self.db, &u).await?;
                    // Copy parts
                    let parts = storage::part_list(&self.db, &old_msg_id).await?;
                    for part in parts {
                        let part = remap_part_ids(part, &u.id, &forked.id);
                        storage::part_create(&self.db, &part).await?;
                    }
                }
                Message::Assistant(mut a) => {
                    let old_msg_id = a.id.clone();
                    a.id = MessageId::new();
                    a.session_id = forked.id.clone();
                    storage::message_create_assistant(&self.db, &a).await?;
                    // Copy parts
                    let parts = storage::part_list(&self.db, &old_msg_id).await?;
                    for part in parts {
                        let part = remap_part_ids(part, &a.id, &forked.id);
                        storage::part_create(&self.db, &part).await?;
                    }
                }
            }
        }

        self.bus
            .publish(BusEvent::SessionCreated { session: forked.clone() });
        Ok(forked)
    }

    // -----------------------------------------------------------------------
    // archive
    // -----------------------------------------------------------------------

    pub async fn archive(&self, session_id: &SessionId) -> Result<bool> {
        let mut session = storage::session_get(&self.db, session_id).await?;
        let now = now_ms();
        session.time_archived = Some(now);
        session.time_updated = now;
        storage::session_update(&self.db, &session).await?;
        self.bus
            .publish(BusEvent::SessionUpdated { session: session.clone() });
        Ok(true)
    }

    // -----------------------------------------------------------------------
    // get
    // -----------------------------------------------------------------------

    pub async fn get(&self, session_id: &SessionId) -> Result<Session> {
        storage::session_get(&self.db, session_id).await
    }

    // -----------------------------------------------------------------------
    // list
    // -----------------------------------------------------------------------

    pub async fn list(&self, archived: bool) -> Result<Vec<Session>> {
        storage::session_list(&self.db, &self.project_id, archived).await
    }

    // -----------------------------------------------------------------------
    // update
    // -----------------------------------------------------------------------

    pub async fn update(&self, session: Session) -> Result<Session> {
        let mut s = session;
        s.time_updated = now_ms();
        storage::session_update(&self.db, &s).await?;
        self.bus.publish(BusEvent::SessionUpdated { session: s.clone() });
        Ok(s)
    }

    // -----------------------------------------------------------------------
    // send_message
    // -----------------------------------------------------------------------

    /// Send a user message and kick off async AI processing.
    /// Returns an mpsc receiver that the caller can read BusEvents from.
    pub async fn send_message(
        &self,
        session_id: &SessionId,
        text: String,
        model: Option<String>,
        agent: Option<String>,
    ) -> Result<mpsc::Receiver<BusEvent>> {
        // 1. Load session
        let session = storage::session_get(&self.db, session_id).await?;

        // 2. Resolve agent
        let agent_name = agent
            .as_deref()
            .unwrap_or("build");
        let agent_info: Option<crate::agents::AgentInfo> = self.agents.get(agent_name).await;

        // 3. Create UserMessage
        let now = now_ms();
        let user_msg_id = MessageId::new();
        let user_msg = UserMessage {
            id: user_msg_id.clone(),
            session_id: session_id.clone(),
            parts: vec![],
            time: now,
        };
        storage::message_create_user(&self.db, &user_msg).await?;

        // Create the text part for the user message
        let text_part = Part::Text(TextPart {
            id: PartId::new(),
            message_id: user_msg_id.clone(),
            session_id: session_id.clone(),
            text: text.clone(),
            time_start: now,
            time_end: Some(now),
            metadata: None,
        });
        storage::part_create(&self.db, &text_part).await?;

        // Publish user message created
        let user_msg_with_parts = Message::User(UserMessage {
            parts: vec![text_part],
            ..user_msg
        });
        self.bus.publish(BusEvent::MessageCreated {
            message: user_msg_with_parts,
        });

        // 4. Create AssistantMessage (empty)
        let asst_msg_id = MessageId::new();
        let (provider_id, model_id) = if let Some(ref m) = model {
            let parts: Vec<&str> = m.splitn(2, '/').collect();
            if parts.len() == 2 {
                (parts[0].to_string(), parts[1].to_string())
            } else {
                ("anthropic".to_string(), m.clone())
            }
        } else {
            // Load config for default model resolution
            let config = crate::config::load_config(
                std::path::Path::new(&self.worktree),
            )
            .unwrap_or_default();
            let fallback = crate::agents::AgentInfo::default_agent("build");
            let agent_ref = agent_info.as_ref().unwrap_or(&fallback);
            default_model(&config, agent_ref)
        };

        let asst_msg = AssistantMessage {
            id: asst_msg_id.clone(),
            session_id: session_id.clone(),
            parent_id: None,
            agent: agent_name.to_string(),
            model_id: model_id.clone(),
            provider_id: provider_id.clone(),
            system: vec![],
            parts: vec![],
            finish: None,
            error: None,
            summary: None,
            cost: 0.0,
            tokens: TokenUsage {
                input: 0,
                output: 0,
                cache_read: None,
                cache_write: None,
                reasoning: None,
            },
            time_created: now,
            time_completed: None,
        };
        storage::message_create_assistant(&self.db, &asst_msg).await?;
        self.bus.publish(BusEvent::MessageCreated {
            message: Message::Assistant(asst_msg.clone()),
        });

        // 5. Prepare mpsc channel for event forwarding
        let (tx, rx) = mpsc::channel::<BusEvent>(256);

        // Subscribe to bus so we can forward events to the mpsc channel
        let mut bus_rx = self.bus.subscribe();

        // Clone everything the task needs
        let service = Arc::new(SessionService {
            db: Arc::clone(&self.db),
            bus: Arc::clone(&self.bus),
            providers: Arc::clone(&self.providers),
            tools: Arc::clone(&self.tools),
            permission: Arc::clone(&self.permission),
            agents: Arc::clone(&self.agents),
            questions: Arc::clone(&self.questions),
            instance_dir: self.instance_dir.clone(),
            worktree: self.worktree.clone(),
            project_id: self.project_id.clone(),
            cancel_tokens: Arc::clone(&self.cancel_tokens),
        });

        let cancel = CancellationToken::new();
        {
            let mut tokens = self.cancel_tokens.write().await;
            tokens.insert(session_id.0.clone(), cancel.clone());
        }

        let session_id_clone = session_id.clone();
        let cancel_tokens_clone = Arc::clone(&self.cancel_tokens);

        // Task: forward bus events to the mpsc channel
        let tx_clone = tx.clone();
        let session_id_for_fwd = session_id.clone();
        tokio::spawn(async move {
            loop {
                match bus_rx.recv().await {
                    Ok(event) => {
                        // Only forward events relevant to this session
                        let relevant = is_session_event(&event, &session_id_for_fwd);
                        if relevant {
                            if tx_clone.send(event).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                }
            }
        });

        // Task: run the processor
        tokio::spawn(async move {
            let processor = SessionProcessor {
                session_id: session_id_clone.clone(),
                assistant_message_id: asst_msg_id,
                service: Arc::clone(&service),
                cancel: cancel.clone(),
            };

            let resolved_agent = agent_info
                .unwrap_or_else(|| crate::agents::AgentInfo::default_agent("build"));

            let mut compact_attempts = 0;
            loop {
                let result = processor.process(session.clone(), resolved_agent.clone(), model.clone()).await;
                match result {
                    Ok(ProcessResult::Compact) if compact_attempts < 2 => {
                        compact_attempts += 1;
                        // Run actual compaction
                        let _ = service.compact(&session_id_clone).await;
                    }
                    _ => break,
                }
            }

            // Clean up cancel token
            let mut tokens = cancel_tokens_clone.write().await;
            tokens.remove(&session_id_clone.0);

            // Signal end to the forwarding channel
            drop(tx);
        });

        Ok(rx)
    }

    // -----------------------------------------------------------------------
    // abort
    // -----------------------------------------------------------------------

    pub async fn abort(&self, session_id: &SessionId) -> Result<bool> {
        let tokens = self.cancel_tokens.read().await;
        if let Some(token) = tokens.get(&session_id.0) {
            token.cancel();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    // -----------------------------------------------------------------------
    // compact
    // -----------------------------------------------------------------------

    pub async fn compact(&self, session_id: &SessionId) -> Result<bool> {
        // 1. Mark session as compacting
        let mut session = storage::session_get(&self.db, session_id).await?;
        let now = now_ms();
        session.time_compacting = Some(now);
        session.time_updated = now;
        storage::session_update(&self.db, &session).await?;
        self.bus.publish(BusEvent::SessionUpdated { session: session.clone() });

        // 2. Load all messages
        let messages = storage::message_list(&self.db, session_id, None).await?;
        if messages.len() < 4 {
            // Not enough to compact
            session.time_compacting = None;
            session.time_updated = now_ms();
            storage::session_update(&self.db, &session).await?;
            return Ok(false);
        }

        // 3. Run compaction agent to summarize
        let svc_arc = Arc::new(SessionService {
            db: Arc::clone(&self.db),
            bus: Arc::clone(&self.bus),
            providers: Arc::clone(&self.providers),
            tools: Arc::clone(&self.tools),
            permission: Arc::clone(&self.permission),
            agents: Arc::clone(&self.agents),
            questions: Arc::clone(&self.questions),
            instance_dir: self.instance_dir.clone(),
            worktree: self.worktree.clone(),
            project_id: self.project_id.clone(),
            cancel_tokens: Arc::clone(&self.cancel_tokens),
        });
        let summary = run_compaction_agent(svc_arc, &messages)
            .await
            .unwrap_or_else(|_| "Previous conversation was summarized.".to_string());

        // 4. Find the newest assistant message to attach the CompactionPart to
        let newest_asst_id = messages.iter().rev().find_map(|m| {
            if let Message::Assistant(a) = m { Some(a.id.clone()) } else { None }
        });

        if let Some(msg_id) = newest_asst_id {
            let compaction_part = Part::Compaction(CompactionPart {
                id: PartId::new(),
                message_id: msg_id.clone(),
                session_id: session_id.clone(),
                summary: summary.clone(),
            });
            storage::part_create(&self.db, &compaction_part).await?;
            self.bus.publish(BusEvent::PartCreated { part: compaction_part });
        }

        // 5. Mark session as no longer compacting
        session.time_compacting = None;
        session.time_updated = now_ms();
        storage::session_update(&self.db, &session).await?;
        self.bus.publish(BusEvent::SessionUpdated { session: session.clone() });

        Ok(true)
    }

    // -----------------------------------------------------------------------
    // revert
    // -----------------------------------------------------------------------

    /// Revert the filesystem to the state it was in just before the given message_id.
    pub async fn revert(&self, session_id: &SessionId, message_id: &MessageId) -> Result<bool> {
        // 1. Find the SnapshotPart or StepStartPart before/at message_id
        let messages = storage::message_list(&self.db, session_id, None).await?;

        // Find snapshot from the StepStartPart of that message
        let target_snapshot: Option<String> = messages.iter()
            .filter_map(|m| {
                if let Message::Assistant(a) = m {
                    if &a.id == message_id {
                        // Look for StepStartPart in this message's parts
                        a.parts.iter().find_map(|p| {
                            if let Part::StepStart(s) = p { s.snapshot.clone() } else { None }
                        })
                    } else { None }
                } else { None }
            })
            .next();

        let snapshot_id = match target_snapshot {
            Some(s) => s,
            None => return Err(QuickcodeError::NotFound {
                message: format!("no snapshot found for message {}", message_id),
            }),
        };

        // 2. Use Snapshot to restore files
        let snapshot = crate::snapshot::Snapshot::new(&self.worktree);
        snapshot.restore(&snapshot_id).await?;

        // 3. Update session revert info
        let mut session = storage::session_get(&self.db, session_id).await?;
        session.revert = Some(crate::models::RevertInfo {
            message_id: message_id.clone(),
            part_id: None,
            snapshot: Some(snapshot_id),
            diff: None,
        });
        session.time_updated = now_ms();
        storage::session_update(&self.db, &session).await?;
        self.bus.publish(BusEvent::SessionUpdated { session });

        Ok(true)
    }
}

// ---------------------------------------------------------------------------
// Helper: determine if a BusEvent is relevant to a given session
// ---------------------------------------------------------------------------

fn is_session_event(event: &BusEvent, session_id: &SessionId) -> bool {
    match event {
        BusEvent::SessionCreated { session } => &session.id == session_id,
        BusEvent::SessionUpdated { session } => &session.id == session_id,
        BusEvent::SessionDeleted { session_id: sid } => sid == session_id,
        BusEvent::SessionDiff { session_id: sid, .. } => sid == session_id,
        BusEvent::SessionError { session_id: sid, .. } => sid == session_id,
        BusEvent::MessageCreated { message } => message_session_id(message) == session_id,
        BusEvent::MessageUpdated { message } => message_session_id(message) == session_id,
        BusEvent::PartCreated { part } => part_session_id_from_part(part) == session_id,
        BusEvent::PartUpdated { part } => part_session_id_from_part(part) == session_id,
        BusEvent::PermissionRequested { request } => &request.session_id == session_id,
        BusEvent::PermissionResponded { .. } => false,
        BusEvent::ServerConnected => false,
        BusEvent::GlobalDisposed => true,
        BusEvent::InstanceDisposed { .. } => false,
        BusEvent::SkillsReloaded => false,
    }
}

fn message_session_id(msg: &Message) -> &SessionId {
    match msg {
        Message::User(u) => &u.session_id,
        Message::Assistant(a) => &a.session_id,
    }
}

fn part_session_id_from_part(part: &Part) -> &SessionId {
    match part {
        Part::Text(p) => &p.session_id,
        Part::Tool(p) => &p.session_id,
        Part::File(p) => &p.session_id,
        Part::Snapshot(p) => &p.session_id,
        Part::Patch(p) => &p.session_id,
        Part::Reasoning(p) => &p.session_id,
        Part::Subtask(p) => &p.session_id,
        Part::Retry(p) => &p.session_id,
        Part::StepStart(p) => &p.session_id,
        Part::StepFinish(p) => &p.session_id,
        Part::Compaction(p) => &p.session_id,
        Part::Agent(p) => &p.session_id,
    }
}

// ---------------------------------------------------------------------------
// Helper: remap part ids for fork
// ---------------------------------------------------------------------------

fn remap_part_ids(part: Part, new_msg_id: &MessageId, new_sess_id: &SessionId) -> Part {
    match part {
        Part::Text(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Text(p)
        }
        Part::Tool(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Tool(p)
        }
        Part::File(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::File(p)
        }
        Part::Snapshot(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Snapshot(p)
        }
        Part::Patch(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Patch(p)
        }
        Part::Reasoning(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Reasoning(p)
        }
        Part::Subtask(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Subtask(p)
        }
        Part::Retry(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Retry(p)
        }
        Part::StepStart(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::StepStart(p)
        }
        Part::StepFinish(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::StepFinish(p)
        }
        Part::Compaction(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Compaction(p)
        }
        Part::Agent(mut p) => {
            p.id = PartId::new();
            p.message_id = new_msg_id.clone();
            p.session_id = new_sess_id.clone();
            Part::Agent(p)
        }
    }
}

// ---------------------------------------------------------------------------
// SessionProcessor
// ---------------------------------------------------------------------------

struct SessionProcessor {
    session_id: SessionId,
    assistant_message_id: MessageId,
    service: Arc<SessionService>,
    cancel: CancellationToken,
}

impl SessionProcessor {
    async fn process(
        &self,
        session: Session,
        agent_info: AgentInfo,
        model_override: Option<String>,
    ) -> Result<ProcessResult> {
        let svc = &self.service;

        // --- 1. Resolve provider / model ---
        let (provider_id, model_id) = if let Some(ref m) = model_override {
            let parts: Vec<&str> = m.splitn(2, '/').collect();
            if parts.len() == 2 {
                (parts[0].to_string(), parts[1].to_string())
            } else {
                ("anthropic".to_string(), m.clone())
            }
        } else {
            let config =
                crate::config::load_config(std::path::Path::new(&svc.worktree))
                    .unwrap_or_default();
            default_model(&config, &agent_info)
        };

        let provider = svc
            .providers
            .get(&provider_id)
            .ok_or_else(|| QuickcodeError::Provider(format!("provider not found: {}", provider_id)))?;

        // --- 2. Load messages ---
        let messages = storage::message_list(&svc.db, &self.session_id, None).await?;
        let is_first_message = messages.len() <= 2; // user + (empty) assistant

        // --- 3. Convert messages to LLM format ---
        // agent_llm_messages is the running conversation context; it grows with each
        // ReAct step as tool results are appended before the next LLM call.
        let mut agent_llm_messages: Vec<LlmMessage> =
            crate::provider::message_convert::messages_to_llm(&messages);

        // --- 3b. Context window check ---
        // Lookup model info early for context window management
        let model_info_opt: Option<crate::provider::ModelInfo> = provider
            .models()
            .await
            .ok()
            .and_then(|models| models.into_iter().find(|m| m.id == model_id));

        // Apply variant selection: if model has variants, resolve to the best model ID (spec §7.1)
        let model_id = if let Some(ref info) = model_info_opt {
            resolve_model_variant(info, None)
        } else {
            model_id
        };

        let estimated = estimate_tokens(&agent_llm_messages);
        let context_limit = model_info_opt.as_ref()
            .and_then(|m| m.context_length)
            .unwrap_or(200_000);

        // If over 80% of context, trigger compaction first
        if estimated > (context_limit * 80 / 100) {
            return Ok(ProcessResult::Compact);
        }

        // --- 4. Build system prompts ---
        let mut system_prompts: Vec<String> = Vec::new();
        if !agent_info.system_prompt.is_empty() {
            system_prompts.push(agent_info.system_prompt.clone());
        }

        // --- 4a. Inject QUICKCODE.md project memory if present ---
        let quickcode_md_path = std::path::Path::new(&svc.worktree).join("QUICKCODE.md");
        if let Ok(quickcode_content) = tokio::fs::read_to_string(&quickcode_md_path).await {
            let trimmed = quickcode_content.trim();
            if !trimmed.is_empty() {
                system_prompts.push(format!(
                    "## Project Context (QUICKCODE.md)\n\n\
                     The following is project-specific context and memory. \
                     Use it to inform your responses:\n\n{}",
                    trimmed
                ));
            }
        }

        // --- 4b. Inject persisted project-level memory entries from the database ---
        if let Ok(project_memories) = storage::memory_list(
            &svc.db,
            Some(&svc.project_id.0),
            None,
            Some("project"),
        )
        .await
        {
            if !project_memories.is_empty() {
                let lines: Vec<String> = project_memories
                    .iter()
                    .map(|m| format!("- **{}**: {}", m.key, m.value))
                    .collect();
                system_prompts.push(format!(
                    "## Project Memory\n\n{}\n",
                    lines.join("\n")
                ));
            }
        }

        // --- 5. Get tool definitions (filtered by provider and agent mode) ---
        let tool_defs: Vec<crate::tools::ToolDefinition> = if agent_info.name == "plan" {
            // Plan mode: read-only, exclude write/edit/apply_patch/bash tools
            svc.tools.get_definitions()
                .into_iter()
                .filter(|t| !["write", "edit", "apply_patch", "bash"].contains(&t.name.as_str()))
                .collect()
        } else {
            svc.tools.get_definitions()
                .into_iter()
                .filter(|t| {
                    if provider_id == "openai" || provider_id == "openrouter" {
                        // Prefer apply_patch for GPT/OpenRouter — exclude edit
                        t.name != "edit"
                    } else {
                        // Prefer edit for Claude/others — exclude apply_patch
                        t.name != "apply_patch"
                    }
                })
                .collect()
        };

        // --- 6. Load the assistant message we will be updating ---
        let mut asst_msg = match storage::message_get(&svc.db, &self.assistant_message_id).await? {
            Message::Assistant(a) => a,
            _ => {
                return Err(QuickcodeError::Other(anyhow::anyhow!(
                    "Expected assistant message"
                )))
            }
        };

        // Update provider/model on the message if defaults were applied
        asst_msg.provider_id = provider_id.clone();
        asst_msg.model_id = model_id.clone();
        asst_msg.system = system_prompts.clone();

        // --- 7. Agent ReAct loop: Reason → Act (tool calls) → Observe → repeat ---

        // State that persists across all ReAct steps
        let mut all_tool_parts: Vec<ToolPart> = Vec::new(); // doom-loop detection

        // Build permission ruleset: global config → session-level → agent-level (spec §7.7)
        let permission_rules: Vec<Rule> = {
            let mut rules = session.permission.clone().unwrap_or_default();
            let cfg = crate::config::load_config(std::path::Path::new(&svc.worktree))
                .unwrap_or_default();
            if let Some(agent_overrides) = cfg.agent {
                if let Some(agent_override) = agent_overrides.get(&agent_info.name) {
                    if let Some(agent_rules) = &agent_override.permission {
                        rules.extend(agent_rules.iter().cloned());
                    }
                }
            }
            rules
        };
        let mut had_error = false;
        let mut had_file_changes = false;
        // Snapshot id captured at StartStep, consumed at FinishStep to produce PatchPart
        let mut step_snapshot_id: Option<String> = None;

        // Shared LSP manager for the lifetime of this processing call (spec §7.10)
        let lsp_manager: Arc<crate::lsp::LspManager> =
            Arc::new(crate::lsp::LspManager::new(&svc.worktree));

        // Safety cap: at most 50 LLM turns per user message
        'agent: for _agent_step in 0..50usize {
            if self.cancel.is_cancelled() {
                break 'agent;
            }

            // Per-step in-flight parts (reset on each retry within this step)
            let mut text_parts: HashMap<String, TextPart> = HashMap::new();
            let mut reasoning_parts: HashMap<String, ReasoningPart> = HashMap::new();
            let mut tool_parts: HashMap<String, ToolPart> = HashMap::new();
            let mut tool_input_bufs: HashMap<String, String> = HashMap::new();

            // Accumulate this step's output so we can append it to agent_llm_messages
            // if the LLM called tools and we need to loop for another turn.
            let mut step_asst_content: Vec<crate::provider::LlmContent> = Vec::new();
            let mut step_tool_results: Vec<crate::provider::LlmContent> = Vec::new();
            let mut had_tool_calls_this_step = false;

        'retry: for attempt in 0..=3usize {
            // Reset per-retry state (clears partial data from any failed attempt)
            text_parts.clear();
            reasoning_parts.clear();
            tool_parts.clear();
            tool_input_bufs.clear();
            step_asst_content.clear();
            step_tool_results.clear();
            had_tool_calls_this_step = false;

            let stream_input = StreamInput {
                session_id: self.session_id.clone(),
                model_id: model_id.clone(),
                provider_id: provider_id.clone(),
                system_prompts: system_prompts.clone(),
                messages: agent_llm_messages.clone(),
                tools: tool_defs.clone(),
                cancel: self.cancel.clone(),
                max_tokens: None,
                temperature: agent_info.temperature,
                top_p: agent_info.top_p,
                response_format: None,
            };

            let stream_result = provider.stream(stream_input).await;
            let mut stream = match stream_result {
                Ok(s) => s,
                Err(e) => {
                    let err_msg = e.to_string();
                    let retryable = is_retryable_error(&e);
                    if retryable && attempt < 3 {
                        let delay_ms = (1u64 << attempt) * 1000;
                        let retry_part = Part::Retry(RetryPart {
                            id: PartId::new(),
                            message_id: self.assistant_message_id.clone(),
                            session_id: self.session_id.clone(),
                            error: MessageError::UnknownError { provider_id: provider_id.clone(), message: err_msg.clone() },
                            attempt: attempt as i32,
                            delay_ms: delay_ms as i64,
                        });
                        storage::part_create(&svc.db, &retry_part).await?;
                        svc.bus.publish(BusEvent::PartCreated { part: retry_part });
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue 'retry;
                    }
                    asst_msg.error = Some(MessageError::UnknownError {
                        provider_id: provider_id.clone(),
                        message: err_msg,
                    });
                    had_error = true;
                    break 'retry;
                }
            };

        // --- 8. Process stream events ---

        while let Some(event_result) = stream.next().await {
            if self.cancel.is_cancelled() {
                break;
            }

            let event = match event_result {
                Ok(e) => e,
                Err(e) => {
                    let err_msg = e.to_string();
                    let retryable = is_retryable_error(&e);
                    if retryable && attempt < 3 {
                        let delay_ms = (1u64 << attempt) * 1000;
                        let retry_part = Part::Retry(RetryPart {
                            id: PartId::new(),
                            message_id: self.assistant_message_id.clone(),
                            session_id: self.session_id.clone(),
                            error: MessageError::UnknownError { provider_id: provider_id.clone(), message: err_msg.clone() },
                            attempt: attempt as i32,
                            delay_ms: delay_ms as i64,
                        });
                        storage::part_create(&svc.db, &retry_part).await?;
                        svc.bus.publish(BusEvent::PartCreated { part: retry_part });
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue 'retry;
                    }
                    asst_msg.error = Some(MessageError::UnknownError {
                        provider_id: provider_id.clone(),
                        message: err_msg,
                    });
                    had_error = true;
                    break;
                }
            };

            match event {
                StreamEvent::Start => {}

                // --- Text ---
                StreamEvent::TextStart { id } => {
                    let part = TextPart {
                        id: PartId::new(),
                        message_id: self.assistant_message_id.clone(),
                        session_id: self.session_id.clone(),
                        text: String::new(),
                        time_start: now_ms(),
                        time_end: None,
                        metadata: None,
                    };
                    storage::part_create(&svc.db, &Part::Text(part.clone())).await?;
                    svc.bus.publish(BusEvent::PartCreated {
                        part: Part::Text(part.clone()),
                    });
                    text_parts.insert(id, part);
                }
                StreamEvent::TextDelta { id, text } => {
                    if let Some(part) = text_parts.get_mut(&id) {
                        part.text.push_str(&text);
                        storage::part_update(&svc.db, &Part::Text(part.clone())).await?;
                        svc.bus.publish(BusEvent::PartUpdated {
                            part: Part::Text(part.clone()),
                        });
                    }
                }
                StreamEvent::TextEnd { id } => {
                    if let Some(part) = text_parts.get_mut(&id) {
                        part.time_end = Some(now_ms());
                        storage::part_update(&svc.db, &Part::Text(part.clone())).await?;
                        svc.bus.publish(BusEvent::PartUpdated {
                            part: Part::Text(part.clone()),
                        });
                        // Capture completed text for multi-turn context
                        if !part.text.is_empty() {
                            step_asst_content.push(crate::provider::LlmContent::Text {
                                text: part.text.clone(),
                            });
                        }
                    }
                }

                // --- Reasoning ---
                StreamEvent::ReasoningStart { id } => {
                    let part = ReasoningPart {
                        id: PartId::new(),
                        message_id: self.assistant_message_id.clone(),
                        session_id: self.session_id.clone(),
                        text: String::new(),
                        time_start: now_ms(),
                        time_end: None,
                        metadata: None,
                    };
                    storage::part_create(&svc.db, &Part::Reasoning(part.clone())).await?;
                    svc.bus.publish(BusEvent::PartCreated {
                        part: Part::Reasoning(part.clone()),
                    });
                    reasoning_parts.insert(id, part);
                }
                StreamEvent::ReasoningDelta { id, text } => {
                    if let Some(part) = reasoning_parts.get_mut(&id) {
                        part.text.push_str(&text);
                        storage::part_update(&svc.db, &Part::Reasoning(part.clone())).await?;
                        svc.bus.publish(BusEvent::PartUpdated {
                            part: Part::Reasoning(part.clone()),
                        });
                    }
                }
                StreamEvent::ReasoningEnd { id } => {
                    if let Some(part) = reasoning_parts.get_mut(&id) {
                        part.time_end = Some(now_ms());
                        storage::part_update(&svc.db, &Part::Reasoning(part.clone())).await?;
                        svc.bus.publish(BusEvent::PartUpdated {
                            part: Part::Reasoning(part.clone()),
                        });
                    }
                }

                // --- Tool input accumulation ---
                StreamEvent::ToolInputStart { id, tool_name } => {
                    let part = ToolPart {
                        id: PartId::new(),
                        message_id: self.assistant_message_id.clone(),
                        session_id: self.session_id.clone(),
                        tool: tool_name,
                        call_id: id.clone(),
                        state: ToolState::Pending {
                            input: serde_json::Value::Null,
                            raw: String::new(),
                        },
                        metadata: None,
                    };
                    storage::part_create(&svc.db, &Part::Tool(part.clone())).await?;
                    svc.bus.publish(BusEvent::PartCreated {
                        part: Part::Tool(part.clone()),
                    });
                    tool_parts.insert(id.clone(), part);
                    tool_input_bufs.insert(id, String::new());
                }
                StreamEvent::ToolInputDelta { id, delta } => {
                    if let Some(buf) = tool_input_bufs.get_mut(&id) {
                        buf.push_str(&delta);
                    }
                    if let Some(part) = tool_parts.get_mut(&id) {
                        let raw = tool_input_bufs.get(&id).cloned().unwrap_or_default();
                        let input_val = serde_json::from_str(&raw)
                            .unwrap_or(serde_json::Value::String(raw.clone()));
                        part.state = ToolState::Pending {
                            input: input_val,
                            raw,
                        };
                        storage::part_update(&svc.db, &Part::Tool(part.clone())).await?;
                        svc.bus.publish(BusEvent::PartUpdated {
                            part: Part::Tool(part.clone()),
                        });
                    }
                }
                StreamEvent::ToolInputEnd { .. } => {
                    // Nothing extra needed; the full input will arrive via ToolCall.
                }

                // --- Tool execution ---
                StreamEvent::ToolCall { tool_call_id, tool_name, input } => {
                    let time_start = now_ms();

                    // Update part to Running state
                    if let Some(part) = tool_parts.get_mut(&tool_call_id) {
                        part.state = ToolState::Running {
                            input: input.clone(),
                            time_start,
                        };
                        storage::part_update(&svc.db, &Part::Tool(part.clone())).await?;
                        svc.bus.publish(BusEvent::PartUpdated {
                            part: Part::Tool(part.clone()),
                        });
                    }

                    // Doom-loop detection
                    let tool_refs: Vec<&ToolPart> = all_tool_parts.iter().collect();
                    if permission::is_doom_loop(&tool_refs) {
                        if let Some(part) = tool_parts.get_mut(&tool_call_id) {
                            part.state = ToolState::Error {
                                input: input.clone(),
                                error: "Doom loop detected: aborting repeated tool calls".to_string(),
                                time_start,
                                time_end: now_ms(),
                            };
                            storage::part_update(&svc.db, &Part::Tool(part.clone())).await?;
                            svc.bus.publish(BusEvent::PartUpdated {
                                part: Part::Tool(part.clone()),
                            });
                        }
                        had_error = true;
                        break;
                    }

                    // Session-level bash permission pre-check.
                    // Only the bash tool is checked here; all other tools perform
                    // their own internal permission checks (e.g. PERM_EXTERNAL_DIRECTORY
                    // for write/edit/read). Applying PERM_BASH to non-bash tools would
                    // incorrectly deny or allow them under the wrong permission category.
                    if tool_name == "bash" {
                    let perm_result = svc
                        .permission
                        .check(
                            &self.session_id,
                            permission::PERM_BASH,
                            &tool_name,
                            &permission_rules,
                            None,
                        )
                        .await;

                    if let Err(e) = perm_result {
                        let time_end = now_ms();
                        let is_permission_denied = matches!(e, QuickcodeError::PermissionDenied { .. });
                        if let Some(part) = tool_parts.get_mut(&tool_call_id) {
                            part.state = ToolState::Error {
                                input: input.clone(),
                                error: e.to_string(),
                                time_start,
                                time_end,
                            };
                            storage::part_update(&svc.db, &Part::Tool(part.clone())).await?;
                            svc.bus.publish(BusEvent::PartUpdated {
                                part: Part::Tool(part.clone()),
                            });
                            all_tool_parts.push(part.clone());
                        }
                        if is_permission_denied {
                            // Check experimental.continue_loop_on_deny config
                            let config = crate::config::load_config(
                                std::path::Path::new(&svc.worktree),
                            )
                            .unwrap_or_default();
                            let should_continue = config
                                .experimental
                                .as_ref()
                                .and_then(|e| e.continue_loop_on_deny)
                                .unwrap_or(false);
                            if should_continue {
                                continue;
                            } else {
                                had_error = true;
                                break;
                            }
                        }
                        continue;
                    }
                    } // end bash pre-check

                    // Record that this step made a tool call; add ToolUse to step context
                    had_tool_calls_this_step = true;
                    step_asst_content.push(crate::provider::LlmContent::ToolUse {
                        id: tool_call_id.clone(),
                        name: tool_name.clone(),
                        input: input.clone(),
                    });

                    // Execute tool
                    let tool_opt = svc.tools.get(&tool_name);
                    let tool_result = match tool_opt {
                        None => Err(QuickcodeError::Tool(format!(
                            "tool not found: {}",
                            tool_name
                        ))),
                        Some(tool) => {
                            let ctx = ToolContext {
                                session_id: self.session_id.clone(),
                                message_id: self.assistant_message_id.clone(),
                                call_id: tool_call_id.clone(),
                                cancel: self.cancel.clone(),
                                instance_dir: svc.instance_dir.clone(),
                                worktree: svc.worktree.clone(),
                                project_id: svc.project_id.clone(),
                                permission: Arc::clone(&svc.permission),
                                permission_rules: permission_rules.clone(),
                                db: Arc::clone(&svc.db),
                                bus: Arc::clone(&svc.bus),
                                questions: Arc::clone(&svc.questions),
                                providers: Arc::clone(&svc.providers),
                                agents: Arc::clone(&svc.agents),
                                lsp: Some(Arc::clone(&lsp_manager)),
                            };
                            tool.execute(input.clone(), &ctx).await
                        }
                    };

                    let time_end = now_ms();

                    match tool_result {
                        Ok(output) => {
                            // Check if the tool produced file changes
                            if matches!(tool_name.as_str(), "write" | "edit" | "apply_patch" | "bash") {
                                had_file_changes = true;
                            }

                            if let Some(part) = tool_parts.get_mut(&tool_call_id) {
                                part.state = ToolState::Completed {
                                    input: input.clone(),
                                    output: output.output.clone(),
                                    title: output.title.clone(),
                                    metadata: output.metadata.clone(),
                                    attachments: output.attachments.clone(),
                                    time_start,
                                    time_end,
                                };
                                storage::part_update(&svc.db, &Part::Tool(part.clone())).await?;
                                svc.bus.publish(BusEvent::PartUpdated {
                                    part: Part::Tool(part.clone()),
                                });
                                all_tool_parts.push(part.clone());
                            }
                            // Append tool result to step context for next LLM turn
                            step_tool_results.push(crate::provider::LlmContent::ToolResult {
                                tool_use_id: tool_call_id.clone(),
                                content: vec![crate::provider::LlmContent::Text {
                                    text: output.output.clone(),
                                }],
                                is_error: None,
                            });
                        }
                        Err(e) => {
                            let err_str = e.to_string();
                            if let Some(part) = tool_parts.get_mut(&tool_call_id) {
                                part.state = ToolState::Error {
                                    input: input.clone(),
                                    error: err_str.clone(),
                                    time_start,
                                    time_end,
                                };
                                storage::part_update(&svc.db, &Part::Tool(part.clone())).await?;
                                svc.bus.publish(BusEvent::PartUpdated {
                                    part: Part::Tool(part.clone()),
                                });
                                all_tool_parts.push(part.clone());
                            }
                            // Append tool error as result so the LLM can reason about it
                            step_tool_results.push(crate::provider::LlmContent::ToolResult {
                                tool_use_id: tool_call_id.clone(),
                                content: vec![crate::provider::LlmContent::Text {
                                    text: err_str,
                                }],
                                is_error: Some(true),
                            });
                        }
                    }
                }

                // --- Steps ---
                StreamEvent::StartStep => {
                    // Take a snapshot before the step so revert() has something to restore.
                    let snapshot_obj = crate::snapshot::Snapshot::new(&svc.worktree);
                    let snapshot_id = snapshot_obj.track().await.ok().flatten();

                    // Remember this step's snapshot so FinishStep can produce a PatchPart.
                    step_snapshot_id = snapshot_id.clone();

                    let part = StepStartPart {
                        id: PartId::new(),
                        message_id: self.assistant_message_id.clone(),
                        session_id: self.session_id.clone(),
                        snapshot: snapshot_id,
                    };
                    storage::part_create(&svc.db, &Part::StepStart(part.clone())).await?;
                    svc.bus.publish(BusEvent::PartCreated {
                        part: Part::StepStart(part),
                    });
                }
                StreamEvent::FinishStep { finish_reason, usage } => {
                    let cost = model_info_opt
                        .as_ref()
                        .map(|m| calculate_cost(&usage, m))
                        .unwrap_or(0.0);

                    add_token_usage(&mut asst_msg.tokens, &usage);
                    asst_msg.cost += cost;

                    // Accumulate session-level token totals
                    let _ = storage::session_add_tokens(
                        &svc.db,
                        &self.session_id,
                        usage.input,
                        usage.output,
                        cost,
                        &agent_info.name,
                    ).await;

                    // Compute PatchPart: diff against the snapshot taken at StartStep (spec §3.8 / §6.7)
                    let patch_snapshot = step_snapshot_id.take();
                    if let Some(ref snap_hash) = patch_snapshot {
                        let snapshot_obj = crate::snapshot::Snapshot::new(&svc.worktree);
                        match snapshot_obj.patch(snap_hash).await {
                            Ok(file_diffs) => {
                                let patch_part = PatchPart {
                                    id: PartId::new(),
                                    message_id: self.assistant_message_id.clone(),
                                    session_id: self.session_id.clone(),
                                    hash: snap_hash.clone(),
                                    files: file_diffs,
                                };
                                if let Err(e) = storage::part_create(&svc.db, &Part::Patch(patch_part.clone())).await {
                                    tracing::warn!("Failed to store PatchPart: {}", e);
                                } else {
                                    svc.bus.publish(BusEvent::PartCreated {
                                        part: Part::Patch(patch_part),
                                    });
                                }
                            }
                            Err(e) => tracing::debug!("Snapshot::patch() skipped: {}", e),
                        }
                    }

                    let part = StepFinishPart {
                        id: PartId::new(),
                        message_id: self.assistant_message_id.clone(),
                        session_id: self.session_id.clone(),
                        reason: finish_reason,
                        snapshot: patch_snapshot,
                        tokens: usage,
                        cost,
                    };
                    storage::part_create(&svc.db, &Part::StepFinish(part.clone())).await?;
                    svc.bus.publish(BusEvent::PartCreated {
                        part: Part::StepFinish(part),
                    });
                }

                // --- Finish ---
                StreamEvent::Finish { finish_reason } => {
                    asst_msg.finish = Some(finish_reason);
                    asst_msg.time_completed = Some(now_ms());
                }

                // --- Error ---
                StreamEvent::Error(msg) => {
                    asst_msg.error = Some(MessageError::UnknownError {
                        provider_id: provider_id.clone(),
                        message: msg,
                    });
                    had_error = true;
                }
            }
        }

        // Successfully completed stream (no retry needed)
        break 'retry;
        } // end 'retry loop

        // --- ReAct continuation: if the LLM called tools, append this turn's
        // context and loop for another reasoning step.  Otherwise we're done.
        if had_tool_calls_this_step && !had_error && !self.cancel.is_cancelled() {
            // Build the assistant turn (text + tool_use blocks)
            if !step_asst_content.is_empty() {
                agent_llm_messages.push(crate::provider::LlmMessage {
                    role: "assistant".to_string(),
                    content: step_asst_content,
                });
            }
            // Build the user turn (tool results)
            if !step_tool_results.is_empty() {
                agent_llm_messages.push(crate::provider::LlmMessage {
                    role: "user".to_string(),
                    content: step_tool_results,
                });
            }
            // Loop: next iteration calls the LLM with the enriched context
        } else {
            break 'agent;
        }
        } // end 'agent loop

        // Persist final assistant message state
        storage::message_update_assistant(&svc.db, &asst_msg).await?;
        svc.bus.publish(BusEvent::MessageUpdated {
            message: Message::Assistant(asst_msg.clone()),
        });

        if had_error {
            svc.bus.publish(BusEvent::SessionError {
                session_id: self.session_id.clone(),
                error: asst_msg
                    .error
                    .as_ref()
                    .map(|e| format!("{:?}", e))
                    .unwrap_or_else(|| "unknown error".to_string()),
            });
        }

        // --- Post-processing ---

        // Title generation (first message)
        if is_first_message && !had_error {
            let svc_clone = Arc::clone(&svc);
            let sess_id = self.session_id.clone();
            let msgs = messages.clone();
            tokio::spawn(async move {
                let _ = generate_title(&svc_clone, &sess_id, &msgs).await;
            });
        }

        // Summary generation after file changes
        if had_file_changes && !had_error {
            let svc_clone = Arc::clone(&svc);
            let sess_id = self.session_id.clone();
            let msgs_clone = messages.clone();
            tokio::spawn(async move {
                let _ = generate_summary(&svc_clone, &sess_id, &msgs_clone).await;
            });
        }

        Ok(ProcessResult::Stop)
    }
}

// ---------------------------------------------------------------------------
// Title generation
// ---------------------------------------------------------------------------

async fn generate_title(
    svc: &Arc<SessionService>,
    session_id: &SessionId,
    messages: &[Message],
) -> Result<()> {
    // Build a minimal message list: just include the first user message text
    let minimal_messages: Vec<LlmMessage> =
        crate::provider::message_convert::messages_to_llm(messages)
            .into_iter()
            .take(1)
            .collect();

    if minimal_messages.is_empty() {
        return Ok(());
    }

    #[derive(serde::Deserialize)]
    struct TitleOutput {
        title: String,
    }

    let schema = serde_json::json!({
        "type": "object",
        "properties": { "title": { "type": "string", "maxLength": 50 } },
        "required": ["title"]
    });

    let title = match generate_structured::<TitleOutput>(svc, "title", &minimal_messages, schema).await {
        Ok(output) => output.title.trim().to_string(),
        Err(_) => return Ok(()),
    };

    if title.is_empty() {
        return Ok(());
    }

    let mut session = match storage::session_get(&svc.db, session_id).await {
        Ok(s) => s,
        Err(_) => return Ok(()),
    };
    session.title = title;
    session.time_updated = now_ms();

    let _ = storage::session_update(&svc.db, &session).await;
    svc.bus.publish(BusEvent::SessionUpdated { session });

    Ok(())
}

// ---------------------------------------------------------------------------
// Structured output generation
// ---------------------------------------------------------------------------

/// Call an agent with a JSON schema and return structured output.
/// Falls back to text parsing if the provider doesn't support structured output.
pub async fn generate_structured<T: serde::de::DeserializeOwned>(
    svc: &Arc<SessionService>,
    agent_name: &str,
    messages: &[crate::provider::LlmMessage],
    schema: serde_json::Value,
) -> Result<T> {
    let fallback = crate::agents::AgentInfo::default_agent(agent_name);
    let agent = svc.agents.get(agent_name).await.unwrap_or(fallback);
    let config = crate::config::load_config(std::path::Path::new(&svc.worktree)).unwrap_or_default();
    let (provider_id, model_id) = default_model(&config, &agent);
    let provider = svc
        .providers
        .get(&provider_id)
        .ok_or_else(|| QuickcodeError::Other(anyhow::anyhow!("Provider {} not found", provider_id)))?;

    let input = StreamInput {
        session_id: SessionId("structured".into()),
        model_id: model_id.clone(),
        provider_id: provider_id.clone(),
        system_prompts: if !agent.system_prompt.is_empty() {
            vec![agent.system_prompt.clone()]
        } else {
            vec![]
        },
        messages: messages.to_vec(),
        tools: vec![],
        cancel: tokio_util::sync::CancellationToken::new(),
        max_tokens: None,
        temperature: agent.temperature,
        top_p: agent.top_p,
        response_format: Some(schema),
    };

    let mut stream = provider.stream(input).await?;
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::TextDelta { text: delta, .. } => text.push_str(&delta),
            StreamEvent::ToolCall { input, .. } => {
                // Anthropic returns structured output as tool input
                return Ok(serde_json::from_value(input)
                    .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("JSON parse error: {}", e)))?);
            }
            _ => {}
        }
    }
    // Fall back to parsing the text response
    let json_text = extract_json_from_text(&text).unwrap_or(text);
    serde_json::from_str(&json_text)
        .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("JSON parse error: {}", e)))
}

fn extract_json_from_text(text: &str) -> Option<String> {
    // Find first { or [ and last } or ]
    let start = text.find(|c| c == '{' || c == '[')?;
    let end_brace = text.rfind('}');
    let end_bracket = text.rfind(']');
    let end = match (end_brace, end_bracket) {
        (Some(b), Some(k)) => Some(b.max(k)),
        (Some(b), None) => Some(b),
        (None, Some(k)) => Some(k),
        _ => None,
    }?;
    if end >= start {
        Some(text[start..=end].to_string())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Helpers: retry, token estimation
// ---------------------------------------------------------------------------

fn is_retryable_error(e: &QuickcodeError) -> bool {
    match e {
        QuickcodeError::Provider(msg) | QuickcodeError::Http(msg) => {
            let m = msg.to_lowercase();
            m.contains("429") || m.contains("rate") || m.contains("timeout")
                || (m.contains('5') && (m.contains("500") || m.contains("502") || m.contains("503") || m.contains("504")))
        }
        _ => false,
    }
}

fn estimate_tokens(messages: &[crate::provider::LlmMessage]) -> i64 {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .map(|c| match c {
            crate::provider::LlmContent::Text { text } => text.len() as i64 / 4,
            _ => 100,
        })
        .sum()
}

// ---------------------------------------------------------------------------
// Compaction agent
// ---------------------------------------------------------------------------

async fn run_compaction_agent(svc: Arc<SessionService>, messages: &[Message]) -> Result<String> {
    let fallback = crate::agents::AgentInfo::default_agent("compaction");
    let compaction_agent = svc.agents.get("compaction").await.unwrap_or(fallback);
    let config = crate::config::load_config(std::path::Path::new(&svc.worktree)).unwrap_or_default();
    let (provider_id, model_id) = default_model(&config, &compaction_agent);

    let provider = match svc.providers.get(&provider_id) {
        Some(p) => p,
        None => return Err(QuickcodeError::Provider("no provider for compaction".into())),
    };

    if !provider.is_authenticated() {
        return Err(QuickcodeError::Provider("provider not authenticated".into()));
    }

    let llm_messages = crate::provider::message_convert::messages_to_llm(messages);
    let system_prompts = if !compaction_agent.system_prompt.is_empty() {
        vec![compaction_agent.system_prompt.clone()]
    } else {
        vec!["Summarize the conversation concisely.".to_string()]
    };

    let cancel = CancellationToken::new();
    let stream_input = StreamInput {
        session_id: SessionId("compaction".to_string()),
        model_id,
        provider_id,
        system_prompts,
        messages: llm_messages,
        tools: vec![],
        cancel,
        max_tokens: Some(2048),
        temperature: Some(0.3),
        top_p: None,
        response_format: None,
    };

    let mut stream = provider.stream(stream_input).await?;
    let mut summary = String::new();
    while let Some(ev) = stream.next().await {
        match ev {
            Ok(StreamEvent::TextDelta { text, .. }) => summary.push_str(&text),
            Ok(StreamEvent::Finish { .. }) | Ok(StreamEvent::Error(_)) => break,
            Err(_) => break,
            _ => {}
        }
    }
    Ok(if summary.is_empty() { "Conversation was summarized.".to_string() } else { summary })
}

// ---------------------------------------------------------------------------
// Summary generation after file changes
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn make_session(project_id: ProjectId, title: &str) -> Session {
        let now = chrono::Utc::now().timestamp_millis();
        Session {
            id: SessionId::new(),
            project_id,
            workspace_id: None,
            parent_id: None,
            slug: "test".to_string(),
            directory: "/tmp".to_string(),
            title: title.to_string(),
            version: "1".to_string(),
            share_url: None,
            summary: None,
            revert: None,
            permission: None,
            time_created: now,
            time_updated: now,
            time_compacting: None,
            time_archived: None,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cost_usd: 0.0,
            token_by_agent: "{}".to_string(),
        }
    }

    async fn make_service(tmp_path: &std::path::Path) -> Arc<SessionService> {
        let db = crate::storage::init_db(&tmp_path.join("test.db")).await.unwrap();
        let bus = Arc::new(crate::bus::Bus::new());
        let config = crate::config::Config::default();
        let providers = Arc::new(crate::provider::ProviderRegistry::new_with_providers(vec![
            Box::new(crate::provider::mock::MockProvider::with_response("hello")),
        ]));
        let agents = Arc::new(crate::agents::AgentRegistry::new(&config));
        let tools = Arc::new(crate::tools::ToolRegistry::new());
        let permission = Arc::new(crate::permission::PermissionManager::new(bus.clone()));
        let questions = Arc::new(crate::question::QuestionManager::new());
        let project_id = ProjectId("test-project".to_string());

        Arc::new(SessionService::new(
            db,
            bus,
            providers,
            tools,
            permission,
            agents,
            questions,
            "/tmp".to_string(),
            "/tmp".to_string(),
            project_id,
        ))
    }

    #[tokio::test]
    async fn test_fork_session() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path()).await;

        let project_id = ProjectId("test-project".to_string());
        let session = make_session(project_id, "Fork test");
        crate::storage::session_create(&svc.db, &session).await.unwrap();

        let forked = svc.fork(&session.id).await.unwrap();
        assert_ne!(forked.id, session.id);
        assert_eq!(forked.parent_id, Some(session.id));
    }

    #[tokio::test]
    async fn test_create_session() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path()).await;

        let session = svc.create(Some("My session".to_string()), None, None).await.unwrap();
        assert_eq!(session.title, "My session");
        assert!(session.id.0.starts_with("s_"));
    }
}

async fn generate_summary(
    svc: &Arc<SessionService>,
    session_id: &SessionId,
    messages: &[Message],
) -> Result<()> {
    let llm_messages = crate::provider::message_convert::messages_to_llm(messages);

    #[derive(serde::Deserialize)]
    struct SummaryOutput {
        additions: i32,
        deletions: i32,
        files: i32,
    }

    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "additions": { "type": "integer" },
            "deletions": { "type": "integer" },
            "files": { "type": "integer" }
        },
        "required": ["additions", "deletions", "files"]
    });

    let output = match generate_structured::<SummaryOutput>(svc, "summary", &llm_messages, schema).await {
        Ok(o) => o,
        Err(_) => return Ok(()),
    };

    let mut session = match storage::session_get(&svc.db, session_id).await {
        Ok(s) => s,
        Err(_) => return Ok(()),
    };
    session.summary = Some(crate::models::SessionSummary {
        additions: output.additions,
        deletions: output.deletions,
        files: output.files,
        diffs: vec![],
    });
    session.time_updated = now_ms();
    let _ = storage::session_update(&svc.db, &session).await;
    svc.bus.publish(BusEvent::SessionUpdated { session });

    Ok(())
}

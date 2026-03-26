mod highlight;
mod markdown;

use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Row, Table, Wrap},
    Terminal,
};
use std::io;
use tokio::sync::mpsc;

// ── Internal event types ─────────────────────────────────────────────────────

#[derive(Debug)]
enum TuiEvent {
    BusEvent(crate::bus::BusEvent),
    SseError(String),
    SseDone,
}

// ── Onboarding step ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum OnboardingStep {
    SelectProvider,
    EnterApiKey { provider_id: String, provider_name: String },
    SelectModel { provider_id: String },
    Complete,
}

// ── App modes ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum AppMode {
    /// Splash / onboarding — shown until the user starts typing or presses Enter
    Welcome,
    /// Main chat interface
    Chat,
    /// Interactive permission approval prompt
    PermissionPrompt {
        request: crate::models::PermissionRequest,
    },
    /// Agent list / launcher
    AgentList { cursor: usize },
    /// Session switcher
    SessionSwitcher { cursor: usize },
    /// Per-agent model picker
    AgentModelPicker { agent_name: String, cursor: usize, models: Vec<serde_json::Value> },
    /// First-run onboarding wizard
    Onboarding { step: OnboardingStep },
    /// Spec task list
    TaskList { cursor: usize },
    /// Fuzzy file picker overlay
    FilePicker {
        query: String,
        all_files: Vec<String>,
        results: Vec<String>,
        cursor: usize,
    },
}

impl PartialEq for AppMode {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (AppMode::Welcome, AppMode::Welcome)
                | (AppMode::Chat, AppMode::Chat)
                | (AppMode::PermissionPrompt { .. }, AppMode::PermissionPrompt { .. })
                | (AppMode::AgentList { .. }, AppMode::AgentList { .. })
                | (AppMode::SessionSwitcher { .. }, AppMode::SessionSwitcher { .. })
                | (AppMode::AgentModelPicker { .. }, AppMode::AgentModelPicker { .. })
                | (AppMode::Onboarding { .. }, AppMode::Onboarding { .. })
                | (AppMode::TaskList { .. }, AppMode::TaskList { .. })
                | (AppMode::FilePicker { .. }, AppMode::FilePicker { .. })
        )
    }
}

// ── Chat message display type ────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct DisplayMessage {
    role: Role,
    content: String,
    is_error: bool,
    tool_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Role {
    User,
    Assistant,
    Tool,
    System,
}

// ── Token summary ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct TokenSummary {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_cost_usd: f64,
}

impl TokenSummary {
    pub fn format_tokens(&self) -> String {
        format!(
            "{} in / {} out  ${:.4}",
            fmt_tokens(self.input_tokens),
            fmt_tokens(self.output_tokens),
            self.total_cost_usd
        )
    }
}

fn fmt_tokens(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

// ── Pasted block ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct PastedBlock {
    pub index: usize,
    pub content: String,
    pub line_count: usize,
}

// ── Agent pane ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct AgentPane {
    pub session_id: crate::models::SessionId,
    pub agent_name: String,
    pub title: String,
    pub(crate) messages: Vec<DisplayMessage>,
    pub thinking: bool,
    /// When the current thinking run started (set when thinking = true)
    pub thinking_started: Option<std::time::Instant>,
    pub spinner_frame: usize,
    pub input: String,
    pub cursor_pos: usize,
    pub scroll: u16,
    pub max_scroll: u16,
    pub token_summary: TokenSummary,
    pub error: Option<String>,
    pub pasted_blocks: Vec<PastedBlock>,
}

impl AgentPane {
    pub fn new(session_id: crate::models::SessionId, agent_name: String) -> Self {
        Self {
            session_id,
            agent_name: agent_name.clone(),
            title: format!("{} session", agent_name),
            messages: vec![],
            thinking: false,
            thinking_started: None,
            spinner_frame: 0,
            input: String::new(),
            cursor_pos: 0,
            scroll: 0,
            max_scroll: 0,
            token_summary: TokenSummary::default(),
            error: None,
            pasted_blocks: vec![],
        }
    }
}

// ── Main app state ───────────────────────────────────────────────────────────

pub struct TuiApp {
    mode: AppMode,
    /// Multi-pane state
    panes: Vec<AgentPane>,
    active_pane: usize,
    server_url: String,
    client: reqwest::Client,
    /// Status bar text
    status: String,
    /// Error overlay (cleared on next keypress)
    error: Option<String>,
    /// Provider states: (name, authenticated)
    providers: Vec<(String, bool)>,
    /// Events from background SSE reader
    event_rx: mpsc::UnboundedReceiver<TuiEvent>,
    event_tx: mpsc::UnboundedSender<TuiEvent>,
    /// Reference to permission manager (same process)
    permission_manager: std::sync::Arc<crate::permission::PermissionManager>,
    /// Queue of pending permission requests
    pending_permissions: Vec<crate::models::PermissionRequest>,
    // Feature 1 — onboarding
    onboarding_provider_cursor: usize,
    onboarding_key_input: String,
    onboarding_key_visible: bool,
    onboarding_model_cursor: usize,
    onboarding_available_models: Vec<serde_json::Value>,
    // Feature 4 — agent list
    agent_list_items: Vec<serde_json::Value>,
}

static SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

static ASCII_ART: &str = "██████╗ ██╗   ██╗██╗ ██████╗██╗  ██╗ ██████╗ ██████╗ ██████╗ ███████╗\n██╔═══██╗██║   ██║██║██╔════╝██║ ██╔╝██╔════╝██╔═══██╗██╔══██╗██╔════╝\n██║   ██║██║   ██║██║██║     █████╔╝ ██║     ██║   ██║██║  ██║█████╗  \n██║▄▄ ██║██║   ██║██║██║     ██╔═██╗ ██║     ██║   ██║██║  ██║██╔══╝  \n╚██████╔╝╚██████╔╝██║╚██████╗██║  ██╗╚██████╗╚██████╔╝██████╔╝███████╗\n ╚══▀▀═╝  ╚═════╝ ╚═╝ ╚═════╝╚═╝  ╚═╝ ╚═════╝ ╚═════╝ ╚═════╝ ╚══════╝";

static TAGLINE: &str = "AI-powered coding agent  ·  v0.1.0";

static ONBOARDING_PROVIDERS: &[(&str, &str)] = &[
    ("anthropic", "Anthropic (Claude)"),
    ("openai", "OpenAI (GPT-4)"),
    ("google", "Google (Gemini)"),
    ("openrouter", "OpenRouter"),
    ("azure", "Azure OpenAI"),
    ("bedrock", "Amazon Bedrock"),
];

static SPEC_TASKS_DISPLAY: &[(&str, &str, &str)] = &[
    ("8.2", "GitHub Copilot provider", "medium"),
    ("8.2", "GitLab AI provider", "low"),
    ("8.1", "Tree-sitter code parsing", "low"),
    ("8.1", "Syntax highlighting in TUI", "low"),
    ("8.1", "Markdown rendering in TUI", "medium"),
    ("8.1", "Fuzzy search in TUI", "low"),
    ("3.10", "MCP server: real tool execution", "medium"),
    ("5.1", "WebSocket event stream", "low"),
    ("11.3", "LiteLLM dummy tool injection", "low"),
    ("7.1", "Bedrock real streaming", "medium"),
    ("9.4", "Hot-reload skills", "low"),
    ("12.2", "Session lifecycle tests", "medium"),
    ("12.3", "HTTP endpoint contract tests", "medium"),
    ("11.2", "Always-allow permission lists", "low"),
];

// ── File picker helpers ───────────────────────────────────────────────────────

fn scan_files_sync(root: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for result in ignore::WalkBuilder::new(root).hidden(false).build() {
        if let Ok(entry) = result {
            if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                if let Ok(rel) = entry.path().strip_prefix(root) {
                    paths.push(rel.to_string_lossy().to_string());
                }
            }
        }
        if paths.len() >= 10_000 {
            break;
        }
    }
    paths
}

fn filter_files(all: &[String], query: &str) -> Vec<String> {
    use fuzzy_matcher::FuzzyMatcher;
    use fuzzy_matcher::skim::SkimMatcherV2;
    if query.is_empty() {
        return all.iter().take(50).cloned().collect();
    }
    let matcher = SkimMatcherV2::default();
    let mut scored: Vec<(i64, &String)> = all
        .iter()
        .filter_map(|p| matcher.fuzzy_match(p, query).map(|s| (s, p)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.iter().take(50).map(|(_, p)| (*p).clone()).collect()
}

// ── Constructor ──────────────────────────────────────────────────────────────

impl TuiApp {
    pub fn new(
        server_url: String,
        permission_manager: std::sync::Arc<crate::permission::PermissionManager>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut app = Self {
            mode: AppMode::Welcome,
            panes: vec![],
            active_pane: 0,
            server_url,
            client: reqwest::Client::new(),
            status: String::from("Enter to start · Ctrl+Q to quit"),
            error: None,
            providers: vec![
                ("Anthropic".into(), std::env::var("ANTHROPIC_API_KEY").is_ok()),
                ("OpenAI".into(), std::env::var("OPENAI_API_KEY").is_ok()),
                ("Google".into(), std::env::var("GOOGLE_API_KEY").is_ok()),
            ],
            event_rx: rx,
            event_tx: tx,
            permission_manager,
            pending_permissions: vec![],
            onboarding_provider_cursor: 0,
            onboarding_key_input: String::new(),
            onboarding_key_visible: false,
            onboarding_model_cursor: 0,
            onboarding_available_models: vec![],
            agent_list_items: vec![],
        };

        let has_auth = app.providers.iter().any(|(_, authed)| *authed);
        if !has_auth {
            app.mode = AppMode::Onboarding {
                step: OnboardingStep::SelectProvider,
            };
        }

        app
    }

    fn active_pane(&self) -> Option<&AgentPane> {
        self.panes.get(self.active_pane)
    }

    fn active_pane_mut(&mut self) -> Option<&mut AgentPane> {
        self.panes.get_mut(self.active_pane)
    }

    // ── Main loop ────────────────────────────────────────────────────────────

    pub async fn run(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;

        // Connect to the global SSE event stream in a background task
        self.spawn_sse_listener();

        loop {
            // Advance spinners for all thinking panes
            for pane in self.panes.iter_mut() {
                if pane.thinking {
                    pane.spinner_frame = (pane.spinner_frame + 1) % SPINNER.len();
                }
            }

            terminal.draw(|f| self.render(f))?;

            // Drain background SSE events (non-blocking)
            while let Ok(ev) = self.event_rx.try_recv() {
                self.handle_tui_event(ev);
            }

            // Poll for keyboard/mouse events (100ms timeout → ~10fps)
            if event::poll(std::time::Duration::from_millis(100))? {
                match event::read()? {
                    Event::Paste(text) => {
                        // Route paste to the onboarding API key field when active
                        if let AppMode::Onboarding { step: OnboardingStep::EnterApiKey { .. } } = &self.mode {
                            // Strip surrounding whitespace/newlines from pasted keys
                            let trimmed = text.trim().to_string();
                            self.onboarding_key_input.push_str(&trimmed);
                        } else if let Some(pane) = self.active_pane_mut() {
                            let lines = text.lines().count();
                            let chars = text.chars().count();
                            const INLINE_LINES: usize = 3;
                            const INLINE_CHARS: usize = 200;
                            if lines <= INLINE_LINES && chars <= INLINE_CHARS {
                                pane.input.insert_str(pane.cursor_pos, &text);
                                pane.cursor_pos += text.len();
                            } else {
                                let idx = pane.pasted_blocks.len() + 1;
                                let placeholder =
                                    format!("[Pasted Text #{}, {} lines]", idx, lines);
                                pane.pasted_blocks.push(PastedBlock {
                                    index: idx,
                                    content: text,
                                    line_count: lines,
                                });
                                pane.input.insert_str(pane.cursor_pos, &placeholder);
                                pane.cursor_pos += placeholder.len();
                            }
                        }
                    }
                    Event::Key(key) => {
                        // Clear error overlay on any key
                        if self.error.is_some() {
                            self.error = None;
                            continue;
                        }

                        // Handle permission prompt mode separately
                        if let AppMode::PermissionPrompt { request } = self.mode.clone() {
                            match key.code {
                                // Allow: y / Y / Enter
                                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                                    self.permission_manager.respond(&request.id, true);
                                    self.mode = AppMode::Chat;
                                    self.advance_permission_queue();
                                }
                                // Deny: n / N / Esc
                                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                                    self.permission_manager.respond(&request.id, false);
                                    self.mode = AppMode::Chat;
                                    self.advance_permission_queue();
                                }
                                // Always allow (same as allow for now): a / A
                                KeyCode::Char('a') | KeyCode::Char('A') => {
                                    self.permission_manager.respond(&request.id, true);
                                    self.mode = AppMode::Chat;
                                    self.advance_permission_queue();
                                }
                                _ => {}
                            }
                            continue;
                        }

                        // Handle onboarding mode
                        if let AppMode::Onboarding { step } = self.mode.clone() {
                            match step.clone() {
                                OnboardingStep::SelectProvider => match key.code {
                                    KeyCode::Up => {
                                        if self.onboarding_provider_cursor > 0 {
                                            self.onboarding_provider_cursor -= 1;
                                        }
                                    }
                                    KeyCode::Down => {
                                        if self.onboarding_provider_cursor
                                            < ONBOARDING_PROVIDERS.len() - 1
                                        {
                                            self.onboarding_provider_cursor += 1;
                                        }
                                    }
                                    KeyCode::Enter => {
                                        let (provider_id, provider_name) =
                                            ONBOARDING_PROVIDERS[self.onboarding_provider_cursor];
                                        self.mode = AppMode::Onboarding {
                                            step: OnboardingStep::EnterApiKey {
                                                provider_id: provider_id.to_string(),
                                                provider_name: provider_name.to_string(),
                                            },
                                        };
                                        self.onboarding_key_input.clear();
                                    }
                                    KeyCode::Char('q') | KeyCode::Esc => {
                                        self.mode = AppMode::Welcome;
                                    }
                                    _ => {}
                                },
                                OnboardingStep::EnterApiKey {
                                    provider_id,
                                    provider_name: _,
                                } => match key.code {
                                    KeyCode::Char(c) => {
                                        self.onboarding_key_input.push(c);
                                    }
                                    KeyCode::Backspace => {
                                        self.onboarding_key_input.pop();
                                    }
                                    KeyCode::Tab => {
                                        self.onboarding_key_visible =
                                            !self.onboarding_key_visible;
                                    }
                                    KeyCode::Enter => {
                                        let key_val = self.onboarding_key_input.clone();
                                        if !key_val.is_empty() {
                                            self.save_provider_key(
                                                provider_id.clone(),
                                                key_val,
                                            )
                                            .await;
                                            let models =
                                                self.fetch_provider_models(&provider_id).await;
                                            self.onboarding_available_models = models;
                                            self.onboarding_model_cursor = 0;
                                            self.mode = AppMode::Onboarding {
                                                step: OnboardingStep::SelectModel {
                                                    provider_id,
                                                },
                                            };
                                        }
                                    }
                                    KeyCode::Esc => {
                                        self.mode = AppMode::Onboarding {
                                            step: OnboardingStep::SelectProvider,
                                        };
                                    }
                                    _ => {}
                                },
                                OnboardingStep::SelectModel { provider_id } => match key.code {
                                    KeyCode::Up => {
                                        if self.onboarding_model_cursor > 0 {
                                            self.onboarding_model_cursor -= 1;
                                        }
                                    }
                                    KeyCode::Down => {
                                        if self.onboarding_model_cursor
                                            < self
                                                .onboarding_available_models
                                                .len()
                                                .saturating_sub(1)
                                        {
                                            self.onboarding_model_cursor += 1;
                                        }
                                    }
                                    KeyCode::Enter => {
                                        if let Some(model) = self
                                            .onboarding_available_models
                                            .get(self.onboarding_model_cursor)
                                        {
                                            let model_id = model["id"]
                                                .as_str()
                                                .unwrap_or("")
                                                .to_string();
                                            let full_model =
                                                format!("{}/{}", provider_id, model_id);
                                            self.save_default_model(full_model).await;
                                        }
                                        self.mode = AppMode::Onboarding {
                                            step: OnboardingStep::Complete,
                                        };
                                        let providers = self.fetch_providers().await;
                                        self.providers = providers;
                                        self.mode = AppMode::Welcome;
                                    }
                                    _ => {}
                                },
                                OnboardingStep::Complete => {
                                    self.mode = AppMode::Welcome;
                                }
                            }
                            continue;
                        }

                        // Handle agent list mode
                        if let AppMode::AgentList { cursor } = self.mode.clone() {
                            match key.code {
                                KeyCode::Up => {
                                    if cursor > 0 {
                                        self.mode = AppMode::AgentList { cursor: cursor - 1 };
                                    }
                                }
                                KeyCode::Down => {
                                    let max = self.agent_list_items.len().saturating_sub(1);
                                    if cursor < max {
                                        self.mode = AppMode::AgentList { cursor: cursor + 1 };
                                    }
                                }
                                KeyCode::Enter => {
                                    if let Some(agent) =
                                        self.agent_list_items.get(cursor).cloned()
                                    {
                                        let name = agent["name"]
                                            .as_str()
                                            .unwrap_or("build")
                                            .to_string();
                                        self.spawn_agent_session(name).await;
                                    }
                                }
                                KeyCode::Char('m') => {
                                    if let Some(agent) =
                                        self.agent_list_items.get(cursor).cloned()
                                    {
                                        let name = agent["name"]
                                            .as_str()
                                            .unwrap_or("")
                                            .to_string();
                                        let models =
                                            self.fetch_provider_models("anthropic").await;
                                        self.mode = AppMode::AgentModelPicker {
                                            agent_name: name,
                                            cursor: 0,
                                            models,
                                        };
                                    }
                                }
                                KeyCode::Char('q') | KeyCode::Esc => {
                                    if self.panes.is_empty() {
                                        self.mode = AppMode::Welcome;
                                    } else {
                                        self.mode = AppMode::Chat;
                                    }
                                }
                                _ => {}
                            }
                            continue;
                        }

                        // Handle session switcher mode
                        if let AppMode::SessionSwitcher { cursor } = self.mode.clone() {
                            match key.code {
                                KeyCode::Up => {
                                    if cursor > 0 {
                                        self.mode =
                                            AppMode::SessionSwitcher { cursor: cursor - 1 };
                                    }
                                }
                                KeyCode::Down => {
                                    let max = self.panes.len().saturating_sub(1);
                                    if cursor < max {
                                        self.mode =
                                            AppMode::SessionSwitcher { cursor: cursor + 1 };
                                    }
                                }
                                KeyCode::Enter => {
                                    self.active_pane = cursor;
                                    self.mode = AppMode::Chat;
                                }
                                KeyCode::Char('x') => {
                                    if cursor < self.panes.len() {
                                        self.panes.remove(cursor);
                                        if self.active_pane >= self.panes.len()
                                            && !self.panes.is_empty()
                                        {
                                            self.active_pane = self.panes.len() - 1;
                                        }
                                    }
                                    self.mode = AppMode::Chat;
                                }
                                KeyCode::Char('n') => {
                                    let agents = self.fetch_agents().await;
                                    self.agent_list_items = agents;
                                    self.mode = AppMode::AgentList { cursor: 0 };
                                }
                                KeyCode::Char('q') | KeyCode::Esc => {
                                    self.mode = AppMode::Chat;
                                }
                                _ => {}
                            }
                            continue;
                        }

                        // Handle agent model picker mode
                        if let AppMode::AgentModelPicker {
                            agent_name,
                            cursor,
                            models,
                        } = self.mode.clone()
                        {
                            match key.code {
                                KeyCode::Up => {
                                    if cursor > 0 {
                                        self.mode = AppMode::AgentModelPicker {
                                            agent_name,
                                            cursor: cursor - 1,
                                            models,
                                        };
                                    }
                                }
                                KeyCode::Down => {
                                    let max = models.len().saturating_sub(1);
                                    if cursor < max {
                                        self.mode = AppMode::AgentModelPicker {
                                            agent_name,
                                            cursor: cursor + 1,
                                            models,
                                        };
                                    }
                                }
                                KeyCode::Enter => {
                                    // Model selection action — for now just go back
                                    self.mode = AppMode::AgentList { cursor: 0 };
                                }
                                KeyCode::Char('q') | KeyCode::Esc => {
                                    self.mode = AppMode::AgentList { cursor: 0 };
                                }
                                _ => {}
                            }
                            continue;
                        }

                        // Handle task list mode
                        if let AppMode::TaskList { cursor } = self.mode.clone() {
                            match key.code {
                                KeyCode::Up => {
                                    if cursor > 0 {
                                        self.mode = AppMode::TaskList { cursor: cursor - 1 };
                                    }
                                }
                                KeyCode::Down => {
                                    let max = SPEC_TASKS_DISPLAY.len().saturating_sub(1);
                                    if cursor < max {
                                        self.mode = AppMode::TaskList { cursor: cursor + 1 };
                                    }
                                }
                                KeyCode::Char('q') | KeyCode::Esc => {
                                    if self.panes.is_empty() {
                                        self.mode = AppMode::Welcome;
                                    } else {
                                        self.mode = AppMode::Chat;
                                    }
                                }
                                _ => {}
                            }
                            continue;
                        }

                        // Handle file picker mode
                        if let AppMode::FilePicker { .. } = &self.mode {
                            if let AppMode::FilePicker { query, all_files, results, cursor } = &mut self.mode {
                                match key.code {
                                    KeyCode::Esc => {}  // handled below after borrow ends
                                    KeyCode::Enter => {
                                        if let Some(selected) = results.get(*cursor) {
                                            let path = selected.clone();
                                            let pos = if let Some(p) = self.panes.get(self.active_pane) {
                                                p.cursor_pos
                                            } else {
                                                0
                                            };
                                            if let Some(pane) = self.panes.get_mut(self.active_pane) {
                                                pane.input.insert_str(pos, &path);
                                                pane.cursor_pos += path.len();
                                            }
                                        }
                                        // mode reset happens outside borrow
                                    }
                                    KeyCode::Up => {
                                        if *cursor > 0 {
                                            *cursor -= 1;
                                        }
                                        continue;
                                    }
                                    KeyCode::Down => {
                                        if *cursor + 1 < results.len() {
                                            *cursor += 1;
                                        }
                                        continue;
                                    }
                                    KeyCode::Backspace => {
                                        query.pop();
                                        let q = query.clone();
                                        let all = all_files.clone();
                                        *results = filter_files(&all, &q);
                                        *cursor = 0;
                                        continue;
                                    }
                                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                                        query.push(c);
                                        let q = query.clone();
                                        let all = all_files.clone();
                                        *results = filter_files(&all, &q);
                                        *cursor = 0;
                                        continue;
                                    }
                                    _ => { continue; }
                                }
                            }
                            // For Esc and Enter we fall through here to reset mode
                            self.mode = AppMode::Chat;
                            continue;
                        }

                        // Global keys (Welcome / Chat)
                        match key.code {
                            // Quit
                            KeyCode::Char('q') | KeyCode::Char('Q')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                break;
                            }
                            // F2 — agent list
                            KeyCode::F(2) => {
                                let agents = self.fetch_agents().await;
                                self.agent_list_items = agents;
                                self.mode = AppMode::AgentList { cursor: 0 };
                            }
                            // F3 / Ctrl+W — session switcher
                            KeyCode::F(3) => {
                                let cur = self.active_pane;
                                self.mode = AppMode::SessionSwitcher { cursor: cur };
                            }
                            KeyCode::Char('w')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                let cur = self.active_pane;
                                self.mode = AppMode::SessionSwitcher { cursor: cur };
                            }
                            // F4 — task list
                            KeyCode::F(4) => {
                                self.mode = AppMode::TaskList { cursor: 0 };
                            }
                            // Ctrl+P — open file picker
                            KeyCode::Char('p')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                let root = std::env::current_dir()
                                    .map(|p| p.to_string_lossy().to_string())
                                    .unwrap_or_else(|_| ".".to_string());
                                let all_files = scan_files_sync(&root);
                                let results = filter_files(&all_files, "");
                                self.mode = AppMode::FilePicker {
                                    query: String::new(),
                                    all_files,
                                    results,
                                    cursor: 0,
                                };
                            }
                            // Send / start
                            KeyCode::Enter => {
                                if self.mode == AppMode::Welcome {
                                    self.start_session().await;
                                } else {
                                    self.handle_send().await;
                                }
                            }
                            // Typing
                            KeyCode::Char(c) => {
                                if self.mode == AppMode::Welcome {
                                    // Start chat mode, put char in input
                                    self.start_session().await;
                                    if let Some(pane) = self.active_pane_mut() {
                                        pane.input.push(c);
                                        pane.cursor_pos = pane.input.len();
                                    }
                                } else if let Some(pane) = self.active_pane_mut() {
                                    pane.input.insert(pane.cursor_pos, c);
                                    pane.cursor_pos += 1;
                                }
                            }
                            KeyCode::Backspace => {
                                if let Some(pane) = self.active_pane_mut() {
                                    if pane.cursor_pos > 0 {
                                        pane.cursor_pos -= 1;
                                        pane.input.remove(pane.cursor_pos);
                                    }
                                }
                            }
                            KeyCode::Delete => {
                                if let Some(pane) = self.active_pane_mut() {
                                    if pane.cursor_pos < pane.input.len() {
                                        pane.input.remove(pane.cursor_pos);
                                    }
                                }
                            }
                            KeyCode::Left => {
                                if let Some(pane) = self.active_pane_mut() {
                                    if pane.cursor_pos > 0 {
                                        pane.cursor_pos -= 1;
                                    }
                                }
                            }
                            KeyCode::Right => {
                                if let Some(pane) = self.active_pane_mut() {
                                    if pane.cursor_pos < pane.input.len() {
                                        pane.cursor_pos += 1;
                                    }
                                }
                            }
                            KeyCode::Home => {
                                if let Some(pane) = self.active_pane_mut() {
                                    pane.cursor_pos = 0;
                                }
                            }
                            KeyCode::End => {
                                if let Some(pane) = self.active_pane_mut() {
                                    pane.cursor_pos = pane.input.len();
                                }
                            }
                            KeyCode::Up => {
                                if let Some(pane) = self.active_pane_mut() {
                                    if pane.scroll > 0 {
                                        pane.scroll -= 1;
                                    }
                                }
                            }
                            KeyCode::Down => {
                                if let Some(pane) = self.active_pane_mut() {
                                    pane.scroll =
                                        pane.scroll.saturating_add(1).min(pane.max_scroll);
                                }
                            }
                            KeyCode::PageUp => {
                                if let Some(pane) = self.active_pane_mut() {
                                    pane.scroll = pane.scroll.saturating_sub(10);
                                }
                            }
                            KeyCode::PageDown => {
                                if let Some(pane) = self.active_pane_mut() {
                                    pane.scroll =
                                        pane.scroll.saturating_add(10).min(pane.max_scroll);
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }

        crossterm::execute!(
            std::io::stdout(),
            crossterm::event::DisableBracketedPaste
        )?;
        disable_raw_mode()?;
        execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
        terminal.show_cursor()?;
        Ok(())
    }

    // ── SSE listener ─────────────────────────────────────────────────────────

    fn spawn_sse_listener(&self) {
        let url = format!("{}/event", self.server_url);
        let client = self.client.clone();
        let tx = self.event_tx.clone();

        tokio::spawn(async move {
            // Retry loop — reconnect on disconnect
            loop {
                match client.get(&url).send().await {
                    Err(e) => {
                        let _ = tx.send(TuiEvent::SseError(format!("SSE connect error: {}", e)));
                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                        continue;
                    }
                    Ok(resp) => {
                        use futures::StreamExt;
                        let mut stream = resp.bytes_stream();
                        let mut buf = String::new();

                        while let Some(chunk) = stream.next().await {
                            match chunk {
                                Err(e) => {
                                    let _ = tx.send(TuiEvent::SseError(e.to_string()));
                                    break;
                                }
                                Ok(bytes) => {
                                    buf.push_str(&String::from_utf8_lossy(&bytes));
                                    // Parse SSE lines
                                    while let Some(pos) = buf.find("\n\n") {
                                        let block = buf[..pos].to_string();
                                        buf = buf[pos + 2..].to_string();
                                        for line in block.lines() {
                                            if let Some(data) = line.strip_prefix("data: ") {
                                                if let Ok(ev) = serde_json::from_str::<
                                                    crate::bus::BusEvent,
                                                >(
                                                    data
                                                ) {
                                                    let _ = tx.send(TuiEvent::BusEvent(ev));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let _ = tx.send(TuiEvent::SseDone);
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        });
    }

    // ── Handle incoming SSE events ───────────────────────────────────────────

    fn handle_tui_event(&mut self, ev: TuiEvent) {
        use crate::bus::BusEvent;

        match ev {
            TuiEvent::SseError(msg) => {
                self.error = Some(format!("Connection error: {}", msg));
            }
            TuiEvent::SseDone => {
                self.status = "⚠ Disconnected from server — reconnecting…".into();
            }
            TuiEvent::BusEvent(bus_ev) => match bus_ev {
                BusEvent::SessionUpdated { session } => {
                    if let Some(pane) = self
                        .panes
                        .iter_mut()
                        .find(|p| p.session_id.0 == session.id.0)
                    {
                        if !session.title.is_empty() {
                            pane.title = session.title.clone();
                        }
                        pane.token_summary.input_tokens = session.total_input_tokens;
                        pane.token_summary.output_tokens = session.total_output_tokens;
                        pane.token_summary.total_cost_usd = session.total_cost_usd;
                    }
                }
                BusEvent::MessageCreated { message } | BusEvent::MessageUpdated { message } => {
                    match &message {
                        crate::models::Message::Assistant(a) => {
                            if let Some(pane) =
                                self.panes.iter_mut().find(|p| p.session_id == a.session_id)
                            {
                                if let Some(err) = &a.error {
                                    let msg_text = match err {
                                        crate::models::MessageError::AuthError {
                                            message,
                                            provider_id,
                                        } => {
                                            format!(
                                                "Auth error ({}): {} — check your API key",
                                                provider_id, message
                                            )
                                        }
                                        crate::models::MessageError::ApiError {
                                            message,
                                            status_code,
                                            ..
                                        } => {
                                            format!(
                                                "API error {}: {}",
                                                status_code
                                                    .map(|c: u16| c.to_string())
                                                    .unwrap_or_default(),
                                                message
                                            )
                                        }
                                        crate::models::MessageError::ContextOverflowError {
                                            message,
                                            ..
                                        } => {
                                            format!("Context window full: {}", message)
                                        }
                                        crate::models::MessageError::OutputLengthError {
                                            message,
                                            ..
                                        } => {
                                            format!("Output too long: {}", message)
                                        }
                                        crate::models::MessageError::AbortedError { .. } => {
                                            "Request aborted".into()
                                        }
                                        _ => format!("{:?}", err),
                                    };
                                    pane.error = Some(msg_text.clone());
                                    pane.thinking = false;
                                    pane.thinking_started = None;
                                    pane.messages.push(DisplayMessage {
                                        role: Role::System,
                                        content: format!("✗ {}", msg_text),
                                        is_error: true,
                                        tool_name: None,
                                    });
                                    self.error = pane.error.clone();
                                } else if a.time_completed.is_some() && pane.thinking {
                                    // All ReAct steps done — show elapsed time and stop spinner
                                    let elapsed_str = pane.thinking_started
                                        .map(|s| format!(" in {:.1}s", s.elapsed().as_secs_f32()))
                                        .unwrap_or_default();
                                    pane.thinking = false;
                                    pane.thinking_started = None;
                                    pane.messages.push(DisplayMessage {
                                        role: Role::System,
                                        content: format!("✓ Done{}", elapsed_str),
                                        is_error: false,
                                        tool_name: None,
                                    });
                                    pane.scroll = pane.max_scroll;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                BusEvent::PartCreated { part } | BusEvent::PartUpdated { part } => {
                    let sess_id = part_session_id(&part);
                    if let Some(pane) = self.panes.iter_mut().find(|p| &p.session_id == sess_id) {
                        handle_part_event(pane, &part);
                    }
                }
                BusEvent::SessionError { session_id, error } => {
                    if let Some(pane) =
                        self.panes.iter_mut().find(|p| p.session_id == session_id)
                    {
                        pane.error = Some(error.clone());
                        pane.thinking = false;
                        pane.thinking_started = None;
                        pane.messages.push(DisplayMessage {
                            role: Role::System,
                            content: format!("✗ {}", error),
                            is_error: true,
                            tool_name: None,
                        });
                        self.error = Some(error);
                    }
                }
                BusEvent::PermissionRequested { request } => {
                    if self.panes.iter().any(|p| p.session_id == request.session_id) {
                        self.pending_permissions.push(request);
                        if self.mode == AppMode::Chat || self.mode == AppMode::Welcome {
                            self.advance_permission_queue();
                        }
                    }
                }
                BusEvent::SkillsReloaded => {
                    // Re-fetch the skill list from the server
                    // This is a fire-and-forget refresh — skills are fetched via GET /skill
                    // which is already called when switching to certain modes.
                    // Just log it for now; the next time the user opens the skill picker
                    // it will get the updated list.
                    tracing::debug!("Skills reloaded — skill list will refresh on next access");
                }
                _ => {}
            },
        }
    }


    /// Pop the next pending permission request and show it as a prompt.
    fn advance_permission_queue(&mut self) {
        if !self.pending_permissions.is_empty() {
            let request = self.pending_permissions.remove(0);
            self.mode = AppMode::PermissionPrompt { request };
        }
    }

    // ── Session management ────────────────────────────────────────────────────

    async fn start_session(&mut self) {
        self.mode = AppMode::Chat;
        self.status = "Creating session…".into();

        match self
            .client
            .post(format!("{}/session", self.server_url))
            .json(&serde_json::json!({"title": "New session"}))
            .send()
            .await
        {
            Ok(resp) => match resp.json::<serde_json::Value>().await {
                Ok(session) => {
                    let id_str = session["id"].as_str().unwrap_or("").to_string();
                    let pane = AgentPane::new(
                        crate::models::SessionId(id_str),
                        "build".to_string(),
                    );
                    self.panes.push(pane);
                    self.active_pane = self.panes.len() - 1;
                    self.status = "Ready · Enter to send · Ctrl+Q to quit".into();
                }
                Err(e) => {
                    self.status = format!("Session parse error: {}", e);
                }
            },
            Err(e) => {
                self.status = format!("Session error: {}", e);
            }
        }
    }

    async fn spawn_agent_session(&mut self, agent_name: String) {
        match self
            .client
            .post(format!("{}/session", self.server_url))
            .json(&serde_json::json!({
                "agent": agent_name,
                "title": format!("{} session", agent_name)
            }))
            .send()
            .await
        {
            Ok(resp) => {
                if let Ok(session) = resp.json::<serde_json::Value>().await {
                    let id_str = session["id"].as_str().unwrap_or("").to_string();
                    let pane = AgentPane::new(
                        crate::models::SessionId(id_str),
                        agent_name,
                    );
                    self.panes.push(pane);
                    self.active_pane = self.panes.len() - 1;
                    self.mode = AppMode::Chat;
                }
            }
            Err(_) => {}
        }
    }

    // ── Send message ─────────────────────────────────────────────────────────

    async fn handle_send(&mut self) {
        let (session_id, raw_input, pasted_blocks) = {
            let pane = match self.active_pane_mut() {
                Some(p) => p,
                None => return,
            };
            if pane.input.trim().is_empty() {
                return;
            }
            let text = pane.input.drain(..).collect::<String>();
            pane.cursor_pos = 0;
            pane.thinking = true;
            pane.thinking_started = Some(std::time::Instant::now());
            (pane.session_id.clone(), text, pane.pasted_blocks.clone())
        };

        // Expand pasted block placeholders
        let expanded = expand_pasted_blocks(&raw_input, &pasted_blocks);
        if let Some(pane) = self.active_pane_mut() {
            pane.pasted_blocks.clear();
        }

        // Push user message to display
        if let Some(pane) = self.active_pane_mut() {
            pane.messages.push(DisplayMessage {
                role: Role::User,
                content: raw_input.clone(),
                is_error: false,
                tool_name: None,
            });
            pane.scroll = pane.max_scroll;
        }

        self.status = "Thinking…".into();

        let url = format!("{}/session/{}/chat", self.server_url, session_id.0);
        let client = self.client.clone();
        let body = serde_json::json!({ "text": expanded });

        // Fire-and-forget POST — the SSE listener will pick up responses via /event
        match client.post(&url).json(&body).send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    let code = resp.status();
                    let body_text = resp.text().await.unwrap_or_default();

                    let display =
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body_text) {
                            match (v.get("error"), v.get("type")) {
                                (Some(e), Some(t)) => format!(
                                    "[{}] {}",
                                    t.as_str().unwrap_or("error"),
                                    e.as_str().unwrap_or(&body_text)
                                ),
                                (Some(e), None) => {
                                    e.as_str().unwrap_or(&body_text).to_string()
                                }
                                _ => body_text.clone(),
                            }
                        } else {
                            format!("HTTP {}: {}", code, body_text)
                        };

                    let display = if code.as_u16() == 401
                        || display.to_lowercase().contains("auth")
                        || display.to_lowercase().contains("api key")
                    {
                        format!(
                            "Auth error — set your API key (e.g. export ANTHROPIC_API_KEY=…)\n{}",
                            display
                        )
                    } else if code.as_u16() == 429 {
                        "Rate limited by provider — please wait and retry".to_string()
                    } else if code.as_u16() >= 500 {
                        format!("Provider error ({}): {}", code, display)
                    } else {
                        display
                    };

                    self.error = Some(display.clone());
                    if let Some(pane) = self.active_pane_mut() {
                        pane.thinking = false;
                        pane.messages.push(DisplayMessage {
                            role: Role::System,
                            content: format!("✗ {}", display),
                            is_error: true,
                            tool_name: None,
                        });
                    }
                }
            }
            Err(e) => {
                let msg = if e.is_connect() {
                    format!(
                        "Cannot connect to server at {} — is quickcode serve running?",
                        self.server_url
                    )
                } else if e.is_timeout() {
                    "Request timed out".into()
                } else {
                    format!("Network error: {}", e)
                };
                self.error = Some(msg.clone());
                if let Some(pane) = self.active_pane_mut() {
                    pane.thinking = false;
                }
            }
        }
    }

    // ── Fetch helpers ─────────────────────────────────────────────────────────

    async fn fetch_agents(&self) -> Vec<serde_json::Value> {
        match self
            .client
            .get(format!("{}/agent", self.server_url))
            .send()
            .await
        {
            Ok(r) => r
                .json::<Vec<serde_json::Value>>()
                .await
                .unwrap_or_default(),
            Err(_) => vec![],
        }
    }

    async fn save_provider_key(&self, provider_id: String, key: String) {
        let _ = self
            .client
            .put(format!("{}/auth/{}", self.server_url, provider_id))
            .json(&serde_json::json!({"key": key}))
            .send()
            .await;
    }

    async fn save_default_model(&self, model: String) {
        let _ = self
            .client
            .patch(format!("{}/config", self.server_url))
            .json(&serde_json::json!({"model": model}))
            .send()
            .await;
    }

    async fn fetch_provider_models(&self, provider_id: &str) -> Vec<serde_json::Value> {
        match self
            .client
            .get(format!(
                "{}/provider/{}/models",
                self.server_url, provider_id
            ))
            .send()
            .await
        {
            Ok(r) => r
                .json::<Vec<serde_json::Value>>()
                .await
                .unwrap_or_default(),
            Err(_) => vec![],
        }
    }

    async fn fetch_providers(&self) -> Vec<(String, bool)> {
        match self
            .client
            .get(format!("{}/provider", self.server_url))
            .send()
            .await
        {
            Ok(r) => r
                .json::<Vec<serde_json::Value>>()
                .await
                .ok()
                .map(|v| {
                    v.iter()
                        .map(|p| {
                            (
                                p["id"].as_str().unwrap_or("").to_string(),
                                p["authenticated"].as_bool().unwrap_or(false),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Err(_) => vec![],
        }
    }

    // ── Rendering ────────────────────────────────────────────────────────────

    fn render(&mut self, f: &mut ratatui::Frame) {
        match &self.mode.clone() {
            AppMode::Welcome => self.render_welcome(f),
            AppMode::Chat => self.render_chat(f),
            AppMode::PermissionPrompt { request } => {
                self.render_chat(f);
                let req = request.clone();
                self.render_permission_prompt(f, &req);
            }
            AppMode::AgentList { cursor } => self.render_agent_list(f, *cursor),
            AppMode::SessionSwitcher { cursor } => self.render_session_switcher(f, *cursor),
            AppMode::Onboarding { step } => {
                let s = step.clone();
                self.render_onboarding(f, &s);
            }
            AppMode::AgentModelPicker { .. } => self.render_agent_model_picker(f),
            AppMode::TaskList { cursor } => self.render_task_list(f, *cursor),
            AppMode::FilePicker { .. } => {
                self.render_chat(f);
                self.render_file_picker(f);
            }
        }

        // Error overlay (modal)
        if let Some(ref err) = self.error.clone() {
            self.render_error_overlay(f, err);
        }
    }

    // ── Welcome screen ───────────────────────────────────────────────────────

    fn render_welcome(&self, f: &mut ratatui::Frame) {
        let area = f.size();

        // Background
        let bg = Block::default().style(Style::default().bg(Color::Black));
        f.render_widget(bg, area);

        // Centre the welcome box (80 wide, ~30 tall, clamped to terminal)
        let box_w = 80_u16.min(area.width.saturating_sub(2));
        let box_h = 32_u16.min(area.height.saturating_sub(4));
        let x = (area.width.saturating_sub(box_w)) / 2;
        let y = (area.height.saturating_sub(box_h)) / 2;
        let welcome_area = Rect::new(x, y, box_w, box_h);

        let outer = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Cyan))
            .style(Style::default().bg(Color::Black));
        f.render_widget(outer, welcome_area);

        // Inner area
        let inner = Rect::new(
            welcome_area.x + 2,
            welcome_area.y + 1,
            welcome_area.width.saturating_sub(4),
            welcome_area.height.saturating_sub(2),
        );

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(6), // ASCII art (6-line block art)
                Constraint::Length(1), // tagline
                Constraint::Length(1), // spacer
                Constraint::Length(5), // provider status
                Constraint::Length(1), // spacer
                Constraint::Length(6), // getting started
                Constraint::Length(1), // spacer
                Constraint::Length(1), // CTA
                Constraint::Min(0),
            ])
            .split(inner);

        // ASCII art
        let art_lines: Vec<Line> = ASCII_ART
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                Line::from(Span::styled(
                    l,
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ))
            })
            .collect();
        let art = Paragraph::new(art_lines).alignment(Alignment::Center);
        f.render_widget(art, chunks[0]);

        // Tagline
        let tagline = Paragraph::new(TAGLINE)
            .style(Style::default().fg(Color::DarkGray))
            .alignment(Alignment::Center);
        f.render_widget(tagline, chunks[1]);

        // Provider status
        let status_title = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(Span::styled(
                " Provider Status ",
                Style::default().fg(Color::Yellow),
            ));
        f.render_widget(status_title, chunks[3]);

        let provider_lines: Vec<Line> = self
            .providers
            .iter()
            .map(|(name, authed)| {
                let (icon, color) = if *authed {
                    ("✓", Color::Green)
                } else {
                    ("✗", Color::Red)
                };
                let detail = if *authed {
                    " (API key found)"
                } else {
                    " (no API key — set env var)"
                };
                Line::from(vec![
                    Span::styled(
                        format!("  {} ", icon),
                        Style::default()
                            .fg(color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:<12}", name),
                        Style::default().fg(Color::White),
                    ),
                    Span::styled(detail, Style::default().fg(Color::DarkGray)),
                ])
            })
            .collect();

        let provider_widget =
            Paragraph::new(provider_lines).style(Style::default().bg(Color::Black));
        let provider_area = Rect::new(
            chunks[3].x,
            chunks[3].y + 1,
            chunks[3].width,
            chunks[3].height.saturating_sub(1),
        );
        f.render_widget(provider_widget, provider_area);

        // Getting started
        let gs_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(Span::styled(
                " Getting Started ",
                Style::default().fg(Color::Yellow),
            ));
        f.render_widget(gs_block, chunks[5]);

        let any_auth = self.providers.iter().any(|(_, a)| *a);
        let steps: Vec<Line> = if any_auth {
            vec![
                Line::from(vec![
                    Span::styled(
                        "  ↵ Enter  ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("start a new session"),
                ]),
                Line::from(vec![
                    Span::styled("  F2       ", Style::default().fg(Color::Cyan)),
                    Span::raw("agent list"),
                ]),
                Line::from(vec![
                    Span::styled("  F3       ", Style::default().fg(Color::Cyan)),
                    Span::raw("session switcher"),
                ]),
                Line::from(vec![
                    Span::styled("  F4       ", Style::default().fg(Color::Cyan)),
                    Span::raw("task list"),
                ]),
                Line::from(vec![
                    Span::styled("  Ctrl+Q   ", Style::default().fg(Color::Cyan)),
                    Span::raw("quit"),
                ]),
            ]
        } else {
            vec![
                Line::from(Span::styled(
                    "  ⚠ No API keys found. Set at least one:",
                    Style::default().fg(Color::Yellow),
                )),
                Line::from(Span::styled(
                    "    export ANTHROPIC_API_KEY=sk-ant-...",
                    Style::default().fg(Color::DarkGray),
                )),
                Line::from(Span::styled(
                    "    export OPENAI_API_KEY=sk-...",
                    Style::default().fg(Color::DarkGray),
                )),
                Line::from(Span::styled(
                    "  Then restart quickcode.",
                    Style::default().fg(Color::DarkGray),
                )),
            ]
        };

        let gs_area = Rect::new(
            chunks[5].x,
            chunks[5].y + 1,
            chunks[5].width,
            chunks[5].height.saturating_sub(1),
        );
        let gs_widget = Paragraph::new(steps);
        f.render_widget(gs_widget, gs_area);

        // CTA
        let cta = if any_auth {
            Paragraph::new("[ Press Enter to start coding ]")
                .style(
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                )
                .alignment(Alignment::Center)
        } else {
            Paragraph::new("[ Set an API key and restart to begin ]")
                .style(Style::default().fg(Color::DarkGray))
                .alignment(Alignment::Center)
        };
        f.render_widget(cta, chunks[7]);
    }

    // ── Chat screen ──────────────────────────────────────────────────────────

    fn render_chat(&mut self, f: &mut ratatui::Frame) {
        let area = f.size();

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // header
                Constraint::Min(0),    // messages
                Constraint::Length(3), // input
                Constraint::Length(1), // status bar
            ])
            .split(area);

        self.render_header(f, chunks[0]);
        self.render_messages(f, chunks[1]);
        self.render_input(f, chunks[2]);
        self.render_status_bar(f, chunks[3]);
    }

    fn render_header(&self, f: &mut ratatui::Frame, area: Rect) {
        let title_style = Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD);
        let dim_style = Style::default().fg(Color::DarkGray);

        let header_line = if let Some(pane) = self.active_pane() {
            let header_text = format!(
                " [{}/{} {}] {}   {}",
                self.active_pane + 1,
                self.panes.len(),
                pane.agent_name,
                pane.title,
                pane.token_summary.format_tokens()
            );
            Line::from(vec![
                Span::styled(" ⚡ quickcode", title_style),
                Span::styled("  │  ", dim_style),
                Span::styled(header_text, Style::default().fg(Color::White)),
            ])
        } else {
            Line::from(vec![
                Span::styled(" ⚡ quickcode", title_style),
                Span::styled("  │  ", dim_style),
                Span::styled("No active session", Style::default().fg(Color::DarkGray)),
            ])
        };

        let header = Paragraph::new(header_line).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::DarkGray))
                .style(Style::default().bg(Color::Black)),
        );
        f.render_widget(header, area);
    }

    fn render_messages(&mut self, f: &mut ratatui::Frame, area: Rect) {
        let width = area.width.saturating_sub(4) as usize;

        // Extract what we need from the active pane before borrowing mutably
        let (messages, thinking, spinner_frame, thinking_started) =
            if let Some(pane) = self.panes.get(self.active_pane) {
                (pane.messages.clone(), pane.thinking, pane.spinner_frame, pane.thinking_started)
            } else {
                (vec![], false, 0, None)
            };

        let items: Vec<ListItem> = messages
            .iter()
            .flat_map(|msg| message_to_list_items(msg, width))
            .collect();

        // Update scroll limits
        let total = items.len() as u16;
        let visible = area.height.saturating_sub(2);

        if let Some(pane) = self.panes.get_mut(self.active_pane) {
            pane.max_scroll = total.saturating_sub(visible);
            if pane.scroll > pane.max_scroll {
                pane.scroll = pane.max_scroll;
            }
        }

        let scroll = self
            .panes
            .get(self.active_pane)
            .map(|p| p.scroll)
            .unwrap_or(0);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::DarkGray))
            .style(Style::default().bg(Color::Black));

        let mut display_items = items;
        if thinking {
            let spinner = SPINNER[spinner_frame];
            let elapsed_str = thinking_started
                .map(|s| format!(" ({:.1}s)", s.elapsed().as_secs_f32()))
                .unwrap_or_default();
            display_items.push(ListItem::new(Line::from(vec![Span::styled(
                format!("  {} Working…{}", spinner, elapsed_str),
                Style::default().fg(Color::Yellow),
            )])));
        }

        let list = List::new(display_items)
            .block(block)
            .style(Style::default().bg(Color::Black));

        use ratatui::widgets::ListState;
        let mut state = ListState::default();
        let len = messages.len();
        if len > 0 {
            state.select(Some(scroll as usize));
        }
        f.render_stateful_widget(list, area, &mut state);
    }

    fn render_input(&self, f: &mut ratatui::Frame, area: Rect) {
        let (thinking, input, cursor_pos) = if let Some(pane) = self.active_pane() {
            (pane.thinking, pane.input.clone(), pane.cursor_pos)
        } else {
            (false, String::new(), 0)
        };

        let prompt = if thinking { "  " } else { "› " };
        let display = format!("{}{}", prompt, input);

        let input_style = if thinking {
            Style::default().fg(Color::DarkGray)
        } else {
            Style::default().fg(Color::White)
        };

        let border_style = if thinking {
            Style::default().fg(Color::DarkGray)
        } else {
            Style::default().fg(Color::Cyan)
        };

        let input_widget = Paragraph::new(display)
            .style(input_style)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(border_style)
                    .title(Span::styled(
                        if thinking { " Waiting… " } else { " Message " },
                        Style::default().fg(Color::Yellow),
                    ))
                    .style(Style::default().bg(Color::Black)),
            )
            .wrap(Wrap { trim: false });
        f.render_widget(input_widget, area);

        // Show cursor position
        if !thinking {
            let cursor_x = area.x + 1 + 2 + cursor_pos as u16;
            let cursor_y = area.y + 1;
            if cursor_x < area.x + area.width - 1 {
                f.set_cursor(cursor_x, cursor_y);
            }
        }
    }

    fn render_status_bar(&self, f: &mut ratatui::Frame, area: Rect) {
        let left = Span::styled(
            format!("  {}", self.status),
            Style::default().fg(Color::White),
        );
        let right = Span::styled(
            "Enter→send  F2→agents  F3→sessions  F4→tasks  Ctrl+Q→quit  ",
            Style::default().fg(Color::DarkGray),
        );

        let total_width = area.width as usize;
        let right_text = "Enter→send  F2→agents  F3→sessions  F4→tasks  Ctrl+Q→quit  ";
        let left_text = self.status.as_str();
        let padding = total_width.saturating_sub(left_text.len() + right_text.len() + 4);
        let spacer = " ".repeat(padding);

        let bar = Paragraph::new(Line::from(vec![left, Span::raw(spacer), right]))
            .style(Style::default().bg(Color::Rgb(30, 30, 40)));
        f.render_widget(bar, area);
    }

    // ── Agent list screen ─────────────────────────────────────────────────────

    fn render_agent_list(&self, f: &mut ratatui::Frame, cursor: usize) {
        let area = f.size();
        let block = Block::default()
            .title(" Agents  (Enter: launch  m: model  q: back) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan));

        let header = Row::new(vec!["NAME", "MODE", "MODEL", "ACTIVE"])
            .style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );

        let rows: Vec<Row> = self
            .agent_list_items
            .iter()
            .enumerate()
            .map(|(i, agent)| {
                let name = agent["name"].as_str().unwrap_or("").to_string();
                let mode = agent["mode"].as_str().unwrap_or("").to_string();
                let model = agent
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("(default)")
                    .to_string();
                let active = if self.panes.iter().any(|p| p.agent_name == name) {
                    "●"
                } else {
                    "○"
                }
                .to_string();
                let style = if i == cursor {
                    Style::default().fg(Color::Black).bg(Color::Cyan)
                } else {
                    Style::default()
                };
                Row::new(vec![name, mode, model, active]).style(style)
            })
            .collect();

        let table = Table::new(
            rows,
            [
                Constraint::Length(12),
                Constraint::Length(10),
                Constraint::Length(22),
                Constraint::Length(6),
            ],
        )
        .header(header)
        .block(block);

        f.render_widget(table, area);
    }

    // ── Session switcher screen ───────────────────────────────────────────────

    fn render_session_switcher(&self, f: &mut ratatui::Frame, cursor: usize) {
        let area = f.size();
        let block = Block::default()
            .title(" Active Sessions (F3) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Green));

        let header = Row::new(vec!["#", "AGENT", "TITLE", "STATUS", "TOKENS"])
            .style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );

        let rows: Vec<Row> = self
            .panes
            .iter()
            .enumerate()
            .map(|(i, pane)| {
                let num = format!("{}", i + 1);
                let status = if pane.thinking { "thinking" } else { "idle" }.to_string();
                let tokens = fmt_tokens(
                    pane.token_summary.input_tokens + pane.token_summary.output_tokens,
                );
                let title_short = if pane.title.len() > 20 {
                    format!("{}…", &pane.title[..19])
                } else {
                    pane.title.clone()
                };
                let style = if i == cursor {
                    Style::default().fg(Color::Black).bg(Color::Green)
                } else {
                    Style::default()
                };
                Row::new(vec![
                    num,
                    pane.agent_name.clone(),
                    title_short,
                    status,
                    tokens,
                ])
                .style(style)
            })
            .collect();

        let table = Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Length(10),
                Constraint::Length(22),
                Constraint::Length(10),
                Constraint::Length(8),
            ],
        )
        .header(header)
        .block(block);

        let help = Paragraph::new("Enter: switch   x: close   n: new   q: back")
            .style(Style::default().fg(Color::DarkGray));

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(1)])
            .split(area);

        f.render_widget(table, chunks[0]);
        f.render_widget(help, chunks[1]);
    }

    // ── Agent model picker screen ─────────────────────────────────────────────

    fn render_agent_model_picker(&self, f: &mut ratatui::Frame) {
        if let AppMode::AgentModelPicker {
            agent_name,
            cursor,
            models,
        } = &self.mode
        {
            let area = f.size();
            let block = Block::default()
                .title(format!(" Model for {} ", agent_name))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Magenta));

            let items: Vec<ListItem> = models
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let name = m["id"].as_str().unwrap_or(m.as_str().unwrap_or(""));
                    let prefix = if i == *cursor { "▶ " } else { "  " };
                    let style = if i == *cursor {
                        Style::default()
                            .fg(Color::Magenta)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    ListItem::new(format!("{}{}", prefix, name)).style(style)
                })
                .collect();

            let list = List::new(items).block(block);
            f.render_widget(list, area);
        }
    }

    // ── Onboarding screen ─────────────────────────────────────────────────────

    fn render_onboarding(&self, f: &mut ratatui::Frame, step: &OnboardingStep) {
        let area = f.size();
        let popup_width = 50.min(area.width.saturating_sub(4));
        let popup_height = 20.min(area.height.saturating_sub(4));
        let popup_x = (area.width.saturating_sub(popup_width)) / 2;
        let popup_y = (area.height.saturating_sub(popup_height)) / 2;
        let popup_area = ratatui::layout::Rect::new(popup_x, popup_y, popup_width, popup_height);

        // Clear behind popup
        f.render_widget(Clear, popup_area);

        match step {
            OnboardingStep::SelectProvider => {
                let block = Block::default()
                    .title(" Welcome to quickcode ")
                    .title_bottom(" ↑↓ navigate   Enter select   q quit ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Cyan));

                let items: Vec<ListItem> = ONBOARDING_PROVIDERS
                    .iter()
                    .enumerate()
                    .map(|(i, (_, name))| {
                        let prefix = if i == self.onboarding_provider_cursor {
                            "▶ "
                        } else {
                            "  "
                        };
                        let style = if i == self.onboarding_provider_cursor {
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        ListItem::new(format!("{}{}", prefix, name)).style(style)
                    })
                    .collect();

                let list = List::new(items).block(block);
                f.render_widget(list, popup_area);
            }
            OnboardingStep::EnterApiKey {
                provider_id: _,
                provider_name,
            } => {
                let block = Block::default()
                    .title(format!(" {} — API Key ", provider_name))
                    .title_bottom(" Enter: confirm   Tab: show/hide   Esc: back ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow));

                let masked: String = if self.onboarding_key_visible {
                    self.onboarding_key_input.clone()
                } else {
                    let len = self.onboarding_key_input.len();
                    if len <= 4 {
                        "*".repeat(len)
                    } else {
                        format!(
                            "{}{}",
                            "*".repeat(len - 4),
                            &self.onboarding_key_input[len - 4..]
                        )
                    }
                };

                let text = vec![
                    Line::from(""),
                    Line::from("  Enter your API key:"),
                    Line::from(""),
                    Line::from(Span::styled(
                        format!("  {}", masked),
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    )),
                ];
                let para = Paragraph::new(text).block(block);
                f.render_widget(para, popup_area);
            }
            OnboardingStep::SelectModel { provider_id: _ } => {
                let block = Block::default()
                    .title(" Select default model ")
                    .title_bottom(" ↑↓ navigate   Enter select ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Green));

                let items: Vec<ListItem> = self
                    .onboarding_available_models
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let name = m["id"].as_str().unwrap_or(m.as_str().unwrap_or(""));
                        let prefix = if i == self.onboarding_model_cursor {
                            "▶ "
                        } else {
                            "  "
                        };
                        let style = if i == self.onboarding_model_cursor {
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        ListItem::new(format!("{}{}", prefix, name)).style(style)
                    })
                    .collect();

                let list = List::new(items).block(block);
                f.render_widget(list, popup_area);
            }
            OnboardingStep::Complete => {
                let block = Block::default()
                    .title(" Setup complete! ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Green));
                let para =
                    Paragraph::new("\n  ✓ Provider configured. Starting quickcode…")
                        .style(Style::default().fg(Color::Green))
                        .block(block);
                f.render_widget(para, popup_area);
            }
        }
    }

    // ── Task list screen ──────────────────────────────────────────────────────

    fn render_task_list(&self, f: &mut ratatui::Frame, cursor: usize) {
        let area = f.size();
        let block = Block::default()
            .title(" Spec Tasks (q: back) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow));

        let header = Row::new(vec!["SECTION", "TITLE", "PRIORITY"])
            .style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            );

        let rows: Vec<Row> = SPEC_TASKS_DISPLAY
            .iter()
            .enumerate()
            .map(|(i, (section, title, priority))| {
                let style = if i == cursor {
                    Style::default().fg(Color::Black).bg(Color::Yellow)
                } else {
                    Style::default()
                };
                let priority_span = if i == cursor {
                    priority.to_string()
                } else {
                    // Color will be overridden by row style when highlighted
                    priority.to_string()
                };
                Row::new(vec![
                    section.to_string(),
                    title.to_string(),
                    priority_span,
                ])
                .style(style)
            })
            .collect();

        let table = Table::new(
            rows,
            [
                Constraint::Length(8),
                Constraint::Min(30),
                Constraint::Length(8),
            ],
        )
        .header(header)
        .block(block);

        f.render_widget(table, area);
    }

    // ── Permission prompt overlay ─────────────────────────────────────────────

    fn render_permission_prompt(
        &self,
        f: &mut ratatui::Frame,
        request: &crate::models::PermissionRequest,
    ) {
        let area = f.size();

        // Popup dimensions
        let popup_w = 70_u16.min(area.width.saturating_sub(4));
        let popup_h = 12_u16.min(area.height.saturating_sub(4));
        let x = (area.width.saturating_sub(popup_w)) / 2;
        let y = (area.height.saturating_sub(popup_h)) / 2;
        let popup_area = Rect::new(x, y, popup_w, popup_h);

        f.render_widget(Clear, popup_area);

        let patterns_str = request.patterns.join(", ");

        let content_lines = vec![
            Line::from(vec![
                Span::styled("  Permission: ", Style::default().fg(Color::Yellow)),
                Span::styled(
                    &request.permission,
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Pattern(s): ", Style::default().fg(Color::Yellow)),
                Span::styled(patterns_str.clone(), Style::default().fg(Color::Cyan)),
            ]),
            Line::from(vec![]),
            Line::from(vec![Span::styled(
                "  Allow this action?",
                Style::default().fg(Color::White),
            )]),
            Line::from(vec![]),
            Line::from(vec![
                Span::styled(
                    "  [Y] Allow  ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    "  [N] Deny  ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Red)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    "  [A] Always allow  ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Blue)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
        ];

        let popup = Paragraph::new(content_lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .border_style(Style::default().fg(Color::Yellow))
                    .title(Span::styled(
                        " ! Permission Required ",
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ))
                    .style(Style::default().bg(Color::Rgb(20, 20, 40))),
            )
            .wrap(Wrap { trim: false });
        f.render_widget(popup, popup_area);
    }

    // ── File picker overlay ───────────────────────────────────────────────────

    fn render_file_picker(&mut self, f: &mut ratatui::Frame) {
        use ratatui::widgets::ListState;

        let (query, results, cursor) = if let AppMode::FilePicker { query, results, cursor, .. } = &self.mode {
            (query.clone(), results.clone(), *cursor)
        } else {
            return;
        };

        let area = f.size();
        // Center popup: 80% width, 60% height
        let popup_width = (area.width as f32 * 0.8) as u16;
        let popup_height = (area.height as f32 * 0.6) as u16;
        let popup_x = (area.width - popup_width) / 2;
        let popup_y = (area.height - popup_height) / 2;
        let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

        // Clear background
        f.render_widget(Clear, popup_area);

        // Outer block
        let block = Block::default()
            .title(" File Picker  Ctrl+P ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Cyan));
        f.render_widget(block, popup_area);

        // Inner area
        let inner = Rect::new(
            popup_area.x + 1,
            popup_area.y + 1,
            popup_area.width.saturating_sub(2),
            popup_area.height.saturating_sub(2),
        );

        // Split: query input (3 rows) + file list
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(1)])
            .split(inner);

        // Query input box
        let query_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow));
        let query_para = Paragraph::new(format!("> {}", query))
            .block(query_block)
            .style(Style::default().fg(Color::White));
        f.render_widget(query_para, chunks[0]);

        // File list
        let items: Vec<ListItem> = results.iter().enumerate().map(|(i, path)| {
            let style = if i == cursor {
                Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            ListItem::new(Line::from(Span::styled(format!("  {}", path), style)))
        }).collect();

        let file_list = List::new(items)
            .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::DarkGray)))
            .style(Style::default().bg(Color::Black));

        let mut list_state = ListState::default();
        list_state.select(Some(cursor));
        f.render_stateful_widget(file_list, chunks[1], &mut list_state);
    }

    // ── Error overlay ─────────────────────────────────────────────────────────

    fn render_error_overlay(&self, f: &mut ratatui::Frame, msg: &str) {
        let area = f.size();

        let max_w = 70_u16.min(area.width.saturating_sub(4));
        let lines: Vec<&str> = msg.lines().collect();
        let h = (lines.len() as u16 + 4).min(area.height.saturating_sub(4));
        let x = (area.width.saturating_sub(max_w)) / 2;
        let y = (area.height.saturating_sub(h)) / 2;
        let popup_area = Rect::new(x, y, max_w, h);

        f.render_widget(Clear, popup_area);

        let error_lines: Vec<Line> = lines
            .iter()
            .map(|l| {
                Line::from(Span::styled(
                    format!("  {}", l),
                    Style::default().fg(Color::White),
                ))
            })
            .collect();

        let popup = Paragraph::new(error_lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .border_style(Style::default().fg(Color::Red))
                    .title(Span::styled(
                        " ✗ Error — press any key to dismiss ",
                        Style::default()
                            .fg(Color::Red)
                            .add_modifier(Modifier::BOLD),
                    ))
                    .style(Style::default().bg(Color::Rgb(40, 10, 10))),
            )
            .wrap(Wrap { trim: true });
        f.render_widget(popup, popup_area);
    }
}

// ── Part helpers ──────────────────────────────────────────────────────────────

fn part_session_id(part: &crate::models::Part) -> &crate::models::SessionId {
    use crate::models::Part;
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

fn handle_part_event(pane: &mut AgentPane, part: &crate::models::Part) {
    use crate::models::Part;

    match part {
        Part::Text(t) => {
            let key = t.message_id.0.clone();
            if let Some(last) = pane.messages.last_mut() {
                if last.role == Role::Assistant && last.tool_name.as_deref() == Some(&key) {
                    last.content = t.text.clone();
                    pane.scroll = pane.max_scroll;
                    return;
                }
            }
            pane.messages.push(DisplayMessage {
                role: Role::Assistant,
                content: t.text.clone(),
                is_error: false,
                tool_name: Some(key),
            });
            pane.scroll = pane.max_scroll;
        }
        Part::Tool(tp) => {
            use crate::models::ToolState;
            let desc = match &tp.state {
                ToolState::Running { .. } => format!("⚙ {}", tp.tool),
                ToolState::Completed { output, .. } => {
                    format!("✓ {} → {}", tp.tool, truncate(output, 80))
                }
                ToolState::Error { error, .. } => {
                    format!("✗ {} error: {}", tp.tool, truncate(error, 80))
                }
                ToolState::Pending { .. } => format!("… {}", tp.tool),
            };
            let call_id = tp.call_id.clone();
            if let Some(existing) = pane
                .messages
                .iter_mut()
                .find(|m| m.role == Role::Tool && m.tool_name.as_deref() == Some(&call_id))
            {
                existing.content = desc;
            } else {
                pane.messages.push(DisplayMessage {
                    role: Role::Tool,
                    content: desc,
                    is_error: matches!(&tp.state, ToolState::Error { .. }),
                    tool_name: Some(call_id),
                });
            }
            pane.scroll = pane.max_scroll;
        }
        Part::StepFinish(_) => {
            // StepFinish fires after each ReAct step; more steps may follow.
            // Final completion is signalled by MessageUpdated with time_completed set.
        }
        _ => {}
    }
}

fn expand_pasted_blocks(input: &str, blocks: &[PastedBlock]) -> String {
    let mut result = input.to_string();
    for block in blocks {
        let placeholder = format!("[Pasted Text #{}, {} lines]", block.index, block.line_count);
        result = result.replace(&placeholder, &block.content);
    }
    result
}

// ── Misc helpers ───────────────────────────────────────────────────────────────

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        s
    } else {
        &s[..max]
    }
}

fn message_to_list_items(msg: &DisplayMessage, _width: usize) -> Vec<ListItem<'static>> {
    match msg.role {
        Role::User => {
            vec![
                ListItem::new(Line::from(vec![])), // blank separator
                ListItem::new(Line::from(vec![
                    Span::styled(
                        "  You  ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("  "),
                    Span::styled(msg.content.clone(), Style::default().fg(Color::White)),
                ])),
            ]
        }
        Role::Assistant => {
            let mut items = vec![ListItem::new(Line::from(vec![]))];
            // Label line
            items.push(ListItem::new(Line::from(vec![
                Span::styled(
                    "  AI   ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(""),
            ])));
            // Content lines — render as markdown
            let md_lines = crate::tui::markdown::markdown_to_lines(&msg.content);
            if md_lines.is_empty() {
                // fallback for empty content
            } else {
                for md_line in md_lines {
                    let mut spans = vec![Span::raw("         ")];
                    spans.extend(md_line.spans.into_iter().map(|s| Span::styled(s.content.into_owned(), s.style)));
                    items.push(ListItem::new(Line::from(spans)));
                }
            }
            items
        }
        Role::Tool => {
            let style = if msg.is_error {
                Style::default().fg(Color::Red)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            vec![ListItem::new(Line::from(vec![
                Span::styled("  Tool  ", Style::default().fg(Color::Yellow)),
                Span::styled(format!("  {}", msg.content), style),
            ]))]
        }
        Role::System => {
            let style = if msg.is_error {
                Style::default().fg(Color::Red).add_modifier(Modifier::ITALIC)
            } else {
                Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
            };
            vec![ListItem::new(Line::from(vec![Span::styled(
                format!("  {} ", msg.content),
                style,
            )]))]
        }
    }
}

// ── Public entry point ────────────────────────────────────────────────────────

pub async fn run_tui(
    server_url: String,
    permission_manager: std::sync::Arc<crate::permission::PermissionManager>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut app = TuiApp::new(server_url, permission_manager);
    app.run().await
}

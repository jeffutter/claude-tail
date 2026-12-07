use std::collections::VecDeque;
use std::path::PathBuf;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::logs::{
    Agent, DisplayEntry, Project, Session, Tail, TailBatch, ToolCallResult, discover_agents,
    discover_projects, discover_sessions, merge_tool_results,
};
use crate::ui::{AgentListState, ConversationState, ProjectListState, SessionListState, Theme};

/// Maximum number of conversation entries to keep in memory.
/// When exceeded, oldest entries are dropped.
const MAX_CONVERSATION_ENTRIES: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Projects,
    Sessions,
    Agents,
    Conversation,
}

/// The lists as re-read from disk in the background.
pub struct Snapshot {
    projects: Result<Vec<Project>>,
    /// Sessions of the project that was selected, keyed by its path.
    sessions: Option<(PathBuf, Result<Vec<Session>>)>,
    /// Agents of the session that was selected, keyed by its log path.
    agents: Option<(PathBuf, Result<Vec<Agent>>)>,
}

pub struct App {
    pub focus: FocusPane,
    pub projects: Vec<Project>,
    pub sessions: Vec<Session>,
    pub agents: Vec<Agent>,
    pub conversation: VecDeque<DisplayEntry>,
    pub project_state: ProjectListState,
    pub session_state: SessionListState,
    pub agent_state: AgentListState,
    pub conversation_state: ConversationState,
    pub theme: Theme,
    pub show_thinking: bool,
    pub expand_tools: bool,
    pub show_help: bool,
    pub viewport_height: Option<usize>,
    pub error_message: Option<String>,
    /// Number of entries dropped from the front due to MAX_CONVERSATION_ENTRIES limit
    pub entries_truncated: usize,
    /// Parse errors encountered (line number and error message)
    pub parse_errors: Vec<String>,
    /// Whether the selected conversation has yet to be read
    pub is_loading: bool,
    /// Whether to automatically switch to most recent project/session/agent
    pub super_follow_enabled: bool,
    pub refresh_rx: mpsc::UnboundedReceiver<Snapshot>,
    refresh_tx: mpsc::UnboundedSender<Snapshot>,
    refresh_in_flight: bool,
    /// Project path `sessions` was loaded for
    sessions_for: Option<PathBuf>,
    /// Session log path `agents` was loaded for
    agents_for: Option<PathBuf>,
    /// Log file shown in the conversation pane, and the task following it
    tail: Option<(PathBuf, Tail)>,
    /// Cached maximum content width for projects list
    cached_project_width: Option<u16>,
    /// Cached maximum content width for sessions list
    cached_session_width: Option<u16>,
    /// Cached maximum content width for agents list
    cached_agent_width: Option<u16>,
}

impl App {
    pub fn new(theme: Theme, super_follow_enabled: bool) -> Self {
        let (refresh_tx, refresh_rx) = mpsc::unbounded_channel();
        let mut error_message = None;
        let projects = discover_projects().unwrap_or_else(|e| {
            error_message = Some(format!("Failed to load projects: {e}"));
            Vec::new()
        });

        let mut app = Self {
            focus: FocusPane::Projects,
            projects,
            sessions: Vec::new(),
            agents: Vec::new(),
            conversation: VecDeque::new(),
            project_state: ProjectListState::new(),
            session_state: SessionListState::new(),
            agent_state: AgentListState::new(),
            conversation_state: ConversationState::new(),
            theme,
            show_thinking: false,
            expand_tools: true,
            show_help: false,
            viewport_height: None,
            error_message,
            entries_truncated: 0,
            parse_errors: Vec::new(),
            is_loading: false,
            super_follow_enabled,
            refresh_rx,
            refresh_tx,
            refresh_in_flight: false,
            sessions_for: None,
            agents_for: None,
            tail: None,
            cached_project_width: None,
            cached_session_width: None,
            cached_agent_width: None,
        };
        app.sync();
        app
    }

    pub fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            FocusPane::Projects => FocusPane::Sessions,
            FocusPane::Sessions => FocusPane::Agents,
            FocusPane::Agents => FocusPane::Conversation,
            FocusPane::Conversation => FocusPane::Projects,
        };
    }

    pub fn cycle_focus_reverse(&mut self) {
        self.focus = match self.focus {
            FocusPane::Projects => FocusPane::Conversation,
            FocusPane::Sessions => FocusPane::Projects,
            FocusPane::Agents => FocusPane::Sessions,
            FocusPane::Conversation => FocusPane::Agents,
        };
    }

    pub fn toggle_thinking(&mut self) {
        self.show_thinking = !self.show_thinking;
    }

    pub fn toggle_tool_expansion(&mut self) {
        self.expand_tools = !self.expand_tools;
    }

    fn selected_project(&self) -> Option<&Project> {
        self.project_state
            .selected()
            .and_then(|idx| self.projects.get(idx))
    }

    fn selected_session(&self) -> Option<&Session> {
        self.session_state
            .selected()
            .and_then(|idx| self.sessions.get(idx))
    }

    fn selected_agent(&self) -> Option<&Agent> {
        self.agent_state
            .selected()
            .and_then(|idx| self.agents.get(idx))
    }

    /// Brings the sessions and agents lists in line with the selection. Cheap
    /// enough to run after every key press, so the next key sees current lists.
    pub fn sync_lists(&mut self) {
        let project = self.selected_project().map(|p| p.path.clone());
        if project != self.sessions_for {
            let loaded = self.selected_project().map(discover_sessions);
            self.sessions = self.loaded_or_report("sessions", loaded);
            self.sessions_for = project;
            self.session_state = SessionListState::new();
            self.cached_session_width = None;
        }

        let session = self.selected_session().map(|s| s.log_path.clone());
        if session != self.agents_for {
            let loaded = self.selected_session().map(discover_agents);
            self.agents = self.loaded_or_report("agents", loaded);
            self.agents_for = session;
            self.agent_state = AgentListState::new();
            self.cached_agent_width = None;
        }
    }

    /// Brings everything, including the conversation, in line with the
    /// selection. Whatever changed the selection, this is what loads it.
    pub fn sync(&mut self) {
        self.sync_lists();

        let agent = self.selected_agent().map(|a| a.log_path.clone());
        if agent.as_ref() != self.tail.as_ref().map(|(path, _)| path) {
            self.conversation.clear();
            self.conversation_state = ConversationState::new();
            self.entries_truncated = 0;
            self.parse_errors.clear();
            self.error_message = None;
            self.is_loading = agent.is_some();
            self.tail = agent.map(|path| (path.clone(), Tail::spawn(path)));
        }
    }

    fn loaded_or_report<T>(&mut self, what: &str, loaded: Option<Result<Vec<T>>>) -> Vec<T> {
        match loaded {
            Some(Ok(items)) => items,
            Some(Err(e)) => {
                self.error_message = Some(format!("Failed to load {what}: {e}"));
                Vec::new()
            }
            None => Vec::new(),
        }
    }

    /// Waits for new content in the selected conversation. Cancel safe.
    pub async fn next_batch(tail: &mut Option<(PathBuf, Tail)>) -> Result<TailBatch> {
        if let Some((_, tail)) = tail
            && let Some(batch) = tail.recv().await
        {
            return batch;
        }
        std::future::pending().await
    }

    /// Waits for whichever happens first: new conversation content or a
    /// finished list refresh, and applies it.
    pub async fn wait_for_update(&mut self) {
        tokio::select! {
            batch = Self::next_batch(&mut self.tail) => self.apply_batch(batch),
            Some(snapshot) = self.refresh_rx.recv() => self.apply_refresh(snapshot),
        }
    }

    fn apply_batch(&mut self, batch: Result<TailBatch>) {
        self.is_loading = false;
        let batch = match batch {
            Ok(batch) => batch,
            Err(e) => {
                self.error_message = Some(format!("Failed to read conversation: {e}"));
                return;
            }
        };

        if batch.reset {
            self.conversation.clear();
            self.conversation_state.invalidate_from(0);
            self.entries_truncated = 0;
            self.parse_errors.clear();
        }
        self.parse_errors.extend(batch.errors);

        let mut entries = merge_tool_results(batch.entries).into_iter().peekable();

        // A result can arrive in a later batch than the call it belongs to
        if let Some(DisplayEntry::ToolCall { id, result, .. }) = self.conversation.back_mut()
            && result.is_none()
            && let Some(DisplayEntry::ToolResult {
                content, is_error, ..
            }) = entries.next_if(|next| {
                matches!(next, DisplayEntry::ToolResult { tool_use_id, .. } if tool_use_id == id)
            })
        {
            *result = Some(ToolCallResult { content, is_error });
            self.conversation_state
                .invalidate_from(self.conversation.len() - 1);
        }
        self.conversation.extend(entries);

        let excess = self
            .conversation
            .len()
            .saturating_sub(MAX_CONVERSATION_ENTRIES);
        if excess > 0 {
            self.conversation.drain(..excess);
            self.conversation_state.invalidate_from(0);
            self.entries_truncated += excess;
        }
    }

    /// Re-reads the lists on a background thread, unless one is already running.
    pub fn request_refresh(&mut self) {
        if self.refresh_in_flight {
            return;
        }
        self.refresh_in_flight = true;

        let project = self.selected_project().cloned();
        let session = self.selected_session().cloned();
        let tx = self.refresh_tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(Snapshot {
                projects: discover_projects(),
                sessions: project.map(|p| (p.path.clone(), discover_sessions(&p))),
                agents: session.map(|s| (s.log_path.clone(), discover_agents(&s))),
            });
        });
    }

    /// Swaps in freshly read lists, keeping the same items selected even though
    /// they may have moved.
    fn apply_refresh(&mut self, snapshot: Snapshot) {
        self.refresh_in_flight = false;

        let selected = self.selected_project().map(|p| p.path.clone());
        match snapshot.projects {
            Ok(projects) => {
                self.projects = projects;
                self.cached_project_width = None;
                let idx = self
                    .projects
                    .iter()
                    .position(|p| Some(&p.path) == selected.as_ref());
                self.project_state.select(Some(idx.unwrap_or(0)));
            }
            Err(e) => self.error_message = Some(format!("Failed to refresh projects: {e}")),
        }

        // Results for a selection the user has since left are ignored
        if let Some((key, Ok(sessions))) = snapshot.sessions
            && self.sessions_for.as_ref() == Some(&key)
        {
            let selected = self.selected_session().map(|s| s.log_path.clone());
            self.sessions = sessions;
            self.cached_session_width = None;
            let idx = self
                .sessions
                .iter()
                .position(|s| Some(&s.log_path) == selected.as_ref());
            self.session_state.select(Some(idx.unwrap_or(0)));
        }

        if let Some((key, Ok(agents))) = snapshot.agents
            && self.agents_for.as_ref() == Some(&key)
        {
            let selected = self.selected_agent().map(|a| a.log_path.clone());
            self.agents = agents;
            self.cached_agent_width = None;
            let idx = self
                .agents
                .iter()
                .position(|a| Some(&a.log_path) == selected.as_ref());
            self.agent_state.select(Some(idx.unwrap_or(0)));
        }

        if self.super_follow_enabled {
            self.switch_to_most_recent();
        }
    }

    /// Returns the abbreviated path of the selected project (compressed intermediate dirs)
    pub fn selected_project_abbreviated_path(&self) -> Option<String> {
        self.project_state
            .selected()
            .and_then(|idx| self.projects.get(idx))
            .map(|p| p.abbreviated_path())
    }

    pub fn selected_session_name(&self) -> Option<String> {
        self.session_state
            .selected()
            .and_then(|idx| self.sessions.get(idx))
            .map(|s| s.display_name())
    }

    pub fn selected_agent_name(&self) -> Option<&str> {
        self.agent_state
            .selected()
            .and_then(|idx| self.agents.get(idx))
            .map(|a| a.display_name.as_str())
    }

    /// Get cached project width, computing and caching if needed
    pub fn get_project_width(&mut self) -> u16 {
        if let Some(width) = self.cached_project_width {
            width
        } else {
            use crate::ui::ProjectList;
            let width = ProjectList::max_content_width(&self.projects);
            self.cached_project_width = Some(width);
            width
        }
    }

    /// Get cached session width, computing and caching if needed
    pub fn get_session_width(&mut self) -> u16 {
        if let Some(width) = self.cached_session_width {
            width
        } else {
            use crate::ui::SessionList;
            let width = SessionList::max_content_width(&self.sessions);
            self.cached_session_width = Some(width);
            width
        }
    }

    /// Get cached agent width, computing and caching if needed
    pub fn get_agent_width(&mut self) -> u16 {
        if let Some(width) = self.cached_agent_width {
            width
        } else {
            use crate::ui::AgentList;
            let width = AgentList::max_content_width(&self.agents);
            self.cached_agent_width = Some(width);
            width
        }
    }

    /// Selects the project, session and agent with the most recent activity
    fn switch_to_most_recent(&mut self) {
        // Projects and sessions are sorted newest first
        self.project_state.select(Some(0));
        self.sync_lists();
        self.session_state.select(Some(0));
        self.sync_lists();

        let newest = (0..self.agents.len()).max_by_key(|&i| self.agents[i].last_modified);
        if newest.is_some() {
            self.agent_state.select(newest);
        }
    }
}

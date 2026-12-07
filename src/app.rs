use std::collections::VecDeque;
use std::path::PathBuf;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::logs::{
    Agent, DisplayEntry, Project, Session, Tail, TailBatch, append_entries, discover_agents,
    discover_projects, discover_sessions,
};
use crate::ui::{
    AgentListState, ConversationState, ProjectListState, ProjectRow, SessionListState, Theme,
    project_rows,
};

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
    /// Selects a row of `project_rows`, not an index into `projects`
    pub project_state: ProjectListState,
    /// Whether the temp projects are listed below their row
    pub temp_expanded: bool,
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
        let mut error_message = None;
        let projects = discover_projects().unwrap_or_else(|e| {
            error_message = Some(format!("Failed to load projects: {e}"));
            Vec::new()
        });

        let mut app = Self::with_projects(theme, super_follow_enabled, projects);
        app.error_message = error_message;
        app.sync();
        app
    }

    /// An app listing `projects`, with nothing loaded for the selection yet.
    fn with_projects(theme: Theme, super_follow_enabled: bool, projects: Vec<Project>) -> Self {
        let (refresh_tx, refresh_rx) = mpsc::unbounded_channel();

        Self {
            focus: FocusPane::Projects,
            projects,
            sessions: Vec::new(),
            agents: Vec::new(),
            conversation: VecDeque::new(),
            project_state: ProjectListState::new(),
            temp_expanded: false,
            session_state: SessionListState::new(),
            agent_state: AgentListState::new(),
            conversation_state: ConversationState::new(),
            theme,
            show_thinking: false,
            expand_tools: true,
            show_help: false,
            viewport_height: None,
            error_message: None,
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
        }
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

    pub fn project_rows(&self) -> Vec<ProjectRow> {
        project_rows(&self.projects, self.temp_expanded)
    }

    fn selected_project_row(&self) -> Option<ProjectRow> {
        let idx = self.project_state.selected()?;
        self.project_rows().get(idx).copied()
    }

    /// None while the cursor is on the temp row
    fn selected_project(&self) -> Option<&Project> {
        match self.selected_project_row()? {
            ProjectRow::Project(i) => self.projects.get(i),
            ProjectRow::Temp => None,
        }
    }

    /// Folds or expands the temp projects if the cursor is on their row.
    /// Returns whether it was.
    pub fn toggle_temp_if_selected(&mut self) -> bool {
        let on_temp_row = self.selected_project_row() == Some(ProjectRow::Temp);
        if on_temp_row {
            self.set_temp_expanded(!self.temp_expanded);
        }
        on_temp_row
    }

    fn set_temp_expanded(&mut self, expanded: bool) {
        self.temp_expanded = expanded;
        self.cached_project_width = None;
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

        if let Some(index) = append_entries(&mut self.conversation, batch.entries) {
            self.conversation_state.invalidate_from(index);
        }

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

        let on_temp_row = self.selected_project_row() == Some(ProjectRow::Temp);
        let selected = self.selected_project().map(|p| p.path.clone());
        match snapshot.projects {
            Ok(projects) => {
                self.projects = projects;
                self.cached_project_width = None;
                let idx = self.project_rows().iter().position(|row| match *row {
                    ProjectRow::Temp => on_temp_row,
                    ProjectRow::Project(i) => Some(&self.projects[i].path) == selected.as_ref(),
                });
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
        self.selected_project().map(|p| p.abbreviated_path())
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
            let width = ProjectList::max_content_width(&self.projects, self.temp_expanded);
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
        // Projects and sessions are sorted newest first. The newest project is
        // not the first row when it is a temp one.
        if let Some(newest) = self.projects.first() {
            if newest.is_temp && !self.temp_expanded {
                self.set_temp_expanded(true);
            }
            let row = self
                .project_rows()
                .iter()
                .position(|row| *row == ProjectRow::Project(0));
            self.project_state.select(row);
        }
        self.sync_lists();
        self.session_state.select(Some(0));
        self.sync_lists();

        let newest = (0..self.agents.len()).max_by_key(|&i| self.agents[i].last_modified);
        if newest.is_some() {
            self.agent_state.select(newest);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{buffer::Buffer, layout::Rect, widgets::StatefulWidget};

    use super::*;
    use crate::input::handle_key_event;
    use crate::ui::ConversationView;

    /// A project with one session, whose logs are stored under `store`.
    fn project(store: &Path, name: &str, is_temp: bool, age: u64) -> Project {
        let path = store.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(format!("{name}-session.jsonl")), "{}\n").unwrap();
        Project {
            name: name.into(),
            path,
            encoded_path: name.into(),
            original_path: PathBuf::from("/made/up").join(name),
            last_modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1000 - age),
            is_temp,
            worktree_of: None,
            qualifier: None,
        }
    }

    /// Newest first: `one`, `scratch` (temp), `two`. So the rows are
    /// `one`, `two`, temp and, when expanded, `scratch`.
    fn projects(store: &Path) -> Vec<Project> {
        vec![
            project(store, "one", false, 1),
            project(store, "scratch", true, 2),
            project(store, "two", false, 3),
        ]
    }

    fn app(super_follow: bool, projects: Vec<Project>) -> App {
        let mut app = App::with_projects(Theme::default(), super_follow, projects);
        app.sync_lists();
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        handle_key_event(app, KeyEvent::new(code, KeyModifiers::NONE));
        app.sync_lists();
    }

    fn refresh(app: &mut App, projects: Vec<Project>) {
        app.apply_refresh(Snapshot {
            projects: Ok(projects),
            sessions: None,
            agents: None,
        });
        app.sync_lists();
    }

    /// The selected project and the sessions loaded for it
    fn selection(app: &App) -> (Option<&str>, Vec<&str>) {
        (
            app.selected_project().map(|p| p.name.as_str()),
            app.sessions.iter().map(|s| s.id.as_str()).collect(),
        )
    }

    #[test]
    fn enter_expands_and_folds_the_temp_row() {
        let store = tempfile::tempdir().unwrap();
        let mut app = app(false, projects(store.path()));
        assert_eq!(selection(&app), (Some("one"), vec!["one-session"]));

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.selected_project_row(), Some(ProjectRow::Temp));
        assert_eq!(selection(&app), (None, vec![]));
        assert_eq!(app.selected_project_abbreviated_path(), None);

        press(&mut app, KeyCode::Enter);
        assert!(app.temp_expanded);
        assert_eq!(app.focus, FocusPane::Projects);
        assert_eq!(app.selected_project_row(), Some(ProjectRow::Temp));

        press(&mut app, KeyCode::Char('j'));
        assert_eq!(selection(&app), (Some("scratch"), vec!["scratch-session"]));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(selection(&app).0, Some("one"));

        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        assert!(!app.temp_expanded);
        assert_eq!(app.project_rows().len(), 3);
        assert_eq!(app.selected_project_row(), Some(ProjectRow::Temp));

        press(&mut app, KeyCode::Char('k'));
        assert_eq!(selection(&app).0, Some("two"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus, FocusPane::Sessions);
    }

    #[test]
    fn refresh_keeps_the_selected_row_as_projects_move() {
        let store = tempfile::tempdir().unwrap();
        // A newer temp and a newer regular project shift everything down
        let reordered = || {
            let mut all = vec![
                project(store.path(), "new-temp", true, 0),
                project(store.path(), "new", false, 0),
            ];
            all.extend(projects(store.path()));
            all
        };

        for expanded in [false, true] {
            let mut app = app(false, projects(store.path()));
            app.set_temp_expanded(expanded);

            app.project_state.select(Some(1));
            app.sync_lists();
            refresh(&mut app, reordered());
            assert_eq!(selection(&app), (Some("two"), vec!["two-session"]));

            let temp_row = app
                .project_rows()
                .iter()
                .position(|row| *row == ProjectRow::Temp);
            app.project_state.select(temp_row);
            app.sync_lists();
            refresh(&mut app, projects(store.path()));
            assert_eq!(app.selected_project_row(), Some(ProjectRow::Temp));
            assert_eq!(app.temp_expanded, expanded);
        }

        let mut app = app(false, projects(store.path()));
        app.set_temp_expanded(true);
        press(&mut app, KeyCode::Char('G'));
        refresh(&mut app, reordered());
        assert_eq!(selection(&app), (Some("scratch"), vec!["scratch-session"]));
    }

    #[test]
    fn super_follow_leaves_temp_folded_for_a_regular_project() {
        let store = tempfile::tempdir().unwrap();
        let mut app = app(true, projects(store.path()));
        press(&mut app, KeyCode::Char('G'));

        refresh(&mut app, projects(store.path()));
        assert!(!app.temp_expanded);
        assert_eq!(selection(&app), (Some("one"), vec!["one-session"]));
    }

    #[test]
    fn super_follow_expands_temp_to_reach_the_newest_project() {
        let store = tempfile::tempdir().unwrap();
        let mut app = app(true, projects(store.path()));
        let mut all = vec![project(store.path(), "new-temp", true, 0)];
        all.extend(projects(store.path()));

        for _ in 0..2 {
            refresh(&mut app, all.clone());
            assert!(app.temp_expanded);
            assert_eq!(
                selection(&app),
                (Some("new-temp"), vec!["new-temp-session"])
            );
            assert_eq!(app.agents.len(), 1);
        }
    }

    #[test]
    fn super_follow_switches_to_a_session_where_only_a_sub_agent_writes() {
        let store = tempfile::tempdir().unwrap();
        let followed = project(store.path(), "one", false, 1);
        let log = |name: &str, day: u8| {
            let path = followed.path.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let entry = format!("{{\"timestamp\":\"2020-01-0{day}T00:00:00Z\"}}\n");
            std::fs::write(path, entry).unwrap();
        };
        log("one-session.jsonl", 1);
        log("newer.jsonl", 2);
        let mut app = app(true, vec![followed.clone()]);
        assert_eq!(app.selected_session().unwrap().id, "newer");

        log("one-session/subagents/workflows/wf_1/agent-busy.jsonl", 3);
        app.apply_refresh(Snapshot {
            projects: Ok(vec![followed.clone()]),
            sessions: Some((followed.path.clone(), discover_sessions(&followed))),
            agents: None,
        });

        assert_eq!(app.selected_session().unwrap().id, "one-session");
        assert_eq!(app.selected_agent().unwrap().id, "busy");
    }

    /// Draws the conversation and returns the text of each row
    fn draw(app: &mut App) -> Vec<String> {
        let area = Rect::new(0, 0, 60, 40);
        let mut buf = Buffer::empty(area);
        ConversationView::new(&app.conversation, false, &app.theme, false, true, false).render(
            area,
            &mut buf,
            &mut app.conversation_state,
        );
        buf.content
            .chunks(area.width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn read(app: &mut App, entries: Vec<DisplayEntry>) {
        app.apply_batch(Ok(TailBatch {
            entries,
            errors: Vec::new(),
            reset: false,
        }));
    }

    #[test]
    fn results_read_later_are_drawn_under_their_calls() {
        let call = |id: &str| DisplayEntry::ToolCall {
            name: format!("Tool-{id}"),
            input: "{}".into(),
            id: id.into(),
            timestamp: None,
            result: None,
        };
        let result = |id: &str| DisplayEntry::ToolResult {
            tool_use_id: id.into(),
            content: format!("output-{id}"),
            is_error: false,
            timestamp: None,
        };
        let mut app = app(false, Vec::new());

        read(
            &mut app,
            vec![
                call("a"),
                call("b"),
                DisplayEntry::AssistantText {
                    text: "meanwhile".into(),
                    timestamp: None,
                },
            ],
        );
        // Fills the line cache, which the merge below has to invalidate
        draw(&mut app);
        read(&mut app, vec![result("b"), result("a")]);

        assert_eq!(app.conversation.len(), 3);
        let rows = draw(&mut app);
        let row = |text: &str| {
            rows.iter()
                .position(|r| r.contains(text))
                .unwrap_or_else(|| panic!("{text} not drawn in {rows:#?}"))
        };
        let order = ["Tool-a", "output-a", "Tool-b", "output-b", "meanwhile"].map(row);
        assert!(order.is_sorted(), "{rows:#?}");
    }
}

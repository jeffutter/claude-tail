use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, StatefulWidget, Widget},
};
use unicode_width::UnicodeWidthStr;

use super::styles::Theme;
use super::text;
use crate::logs::Project;

pub struct ProjectList<'a> {
    projects: &'a [Project],
    focused: bool,
    collapsed: bool,
    theme: &'a Theme,
}

impl<'a> ProjectList<'a> {
    pub fn new(projects: &'a [Project], focused: bool, collapsed: bool, theme: &'a Theme) -> Self {
        Self {
            projects,
            focused,
            collapsed,
            theme,
        }
    }

    /// Calculate the maximum display width needed for the project list
    pub fn max_content_width(projects: &[Project]) -> u16 {
        projects
            .iter()
            .map(|p| p.display_name_with_timestamp().width() + 2) // +2 for "> " prefix
            .max()
            .unwrap_or(10) as u16
    }
}

impl<'a> StatefulWidget for ProjectList<'a> {
    type State = ListState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        let (border_style, title_style) = if self.focused {
            (self.theme.border_focused, self.theme.title_focused)
        } else {
            (self.theme.border, self.theme.title)
        };

        if self.collapsed {
            // Render collapsed view - just "P" with borders
            let block = Block::default()
                .title(Span::styled("P", title_style))
                .borders(Borders::ALL)
                .border_style(border_style);
            block.render(area, buf);
            return;
        }

        // Calculate available width for right-aligning timestamps
        let available_width = area.width.saturating_sub(2); // Subtract borders

        let items: Vec<ListItem> = self
            .projects
            .iter()
            .enumerate()
            .map(|(i, project)| {
                let is_selected = state.selected() == Some(i);
                let prefix = if is_selected { "> " } else { "  " };
                let style = if is_selected {
                    self.theme.selected
                } else {
                    ratatui::style::Style::default()
                };

                // Build multi-span line with right-aligned timestamp
                let timestamp = format!("({})", project.timestamp_str());
                // Prefix, timestamp and a space between them are always shown
                let room = (available_width as usize)
                    .saturating_sub(prefix.width() + timestamp.width() + 1);
                let label = format!(
                    "{}{}",
                    prefix,
                    text::truncate_start(&project.abbreviated_path(), room)
                );

                let label_width = label.width();
                let timestamp_width = timestamp.width();
                let padding_width = available_width
                    .saturating_sub(label_width as u16)
                    .saturating_sub(timestamp_width as u16);

                ListItem::new(Line::from(vec![
                    Span::styled(label, style),
                    Span::styled(
                        " ".repeat(padding_width as usize),
                        ratatui::style::Style::default(),
                    ),
                    Span::styled(timestamp, self.theme.timestamp),
                ]))
            })
            .collect();

        let block = Block::default()
            .title(Span::styled(" Projects ", title_style))
            .borders(Borders::ALL)
            .border_style(border_style);

        let list = List::new(items)
            .block(block)
            .highlight_style(self.theme.selected.add_modifier(Modifier::BOLD));

        StatefulWidget::render(list, area, buf, state);
    }
}

pub struct ProjectListState {
    pub list_state: ListState,
}

impl ProjectListState {
    pub fn new() -> Self {
        let mut list_state = ListState::default();
        list_state.select(Some(0));
        Self { list_state }
    }

    pub fn selected(&self) -> Option<usize> {
        self.list_state.selected()
    }

    pub fn select(&mut self, index: Option<usize>) {
        self.list_state.select(index);
    }

    pub fn next(&mut self, len: usize) {
        if len == 0 {
            return;
        }
        let i = match self.list_state.selected() {
            Some(i) => {
                if i >= len - 1 {
                    0
                } else {
                    i + 1
                }
            }
            None => 0,
        };
        self.list_state.select(Some(i));
    }

    pub fn previous(&mut self, len: usize) {
        if len == 0 {
            return;
        }
        let i = match self.list_state.selected() {
            Some(i) => {
                if i == 0 {
                    len - 1
                } else {
                    i - 1
                }
            }
            None => 0,
        };
        self.list_state.select(Some(i));
    }

    pub fn first(&mut self) {
        self.list_state.select(Some(0));
    }

    pub fn last(&mut self, len: usize) {
        if len > 0 {
            self.list_state.select(Some(len - 1));
        }
    }
}

impl Default for ProjectListState {
    fn default() -> Self {
        Self::new()
    }
}

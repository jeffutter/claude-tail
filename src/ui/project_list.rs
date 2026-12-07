use std::time::SystemTime;

use chrono::{DateTime, Local};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, StatefulWidget, Widget},
};
use unicode_width::UnicodeWidthStr;

use super::styles::Theme;
use super::text;
use crate::logs::Project;

/// One line of the project pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRow {
    /// Index into the projects the rows were built from
    Project(usize),
    /// Stands for all temp projects, and folds or expands them
    Temp,
}

/// The lines of the pane: regular projects, then the temp row followed, when
/// expanded, by the temp projects.
pub fn project_rows(projects: &[Project], temp_expanded: bool) -> Vec<ProjectRow> {
    let of_kind = |temp: bool| {
        projects
            .iter()
            .enumerate()
            .filter(move |(_, p)| p.is_temp == temp)
            .map(|(i, _)| ProjectRow::Project(i))
    };

    let mut rows: Vec<ProjectRow> = of_kind(false).collect();
    if projects.iter().any(|p| p.is_temp) {
        rows.push(ProjectRow::Temp);
        if temp_expanded {
            rows.extend(of_kind(true));
        }
    }
    rows
}

/// Columns taken by the `> ` selection marker
const PREFIX_WIDTH: usize = 2;
/// Columns between a name and its annotation
const GAP: usize = 2;
/// An annotation is shortened to no less than this before the name is
const MIN_ANNOTATION: usize = 6;

/// The text of one row before it is fitted to the pane.
struct RowText {
    name: String,
    /// `⎇ repo` and the qualifier, whichever apply
    annotation: String,
    /// Byte offset in `annotation` where the qualifier starts
    qualifier_at: usize,
    /// Width the name is padded to so that annotations line up
    column: usize,
    time: String,
}

impl RowText {
    fn new(row: ProjectRow, projects: &[Project], temp_expanded: bool) -> Self {
        let time = |modified: SystemTime| {
            DateTime::<Local>::from(modified)
                .format("%H:%M")
                .to_string()
        };

        match row {
            ProjectRow::Temp => {
                let temp = projects.iter().filter(|p| p.is_temp);
                let arrow = if temp_expanded { '▾' } else { '▸' };
                Self {
                    name: format!("{arrow} temp ({})", temp.clone().count()),
                    annotation: String::new(),
                    qualifier_at: 0,
                    column: 0,
                    time: time(
                        temp.map(|p| p.last_modified)
                            .max()
                            .unwrap_or(SystemTime::UNIX_EPOCH),
                    ),
                }
            }
            ProjectRow::Project(i) => {
                let project = &projects[i];
                let indent = if project.is_temp { "  " } else { "" };
                let repo = project.worktree_of.as_ref().map(|r| format!("⎇ {r}"));
                let qualifier = project.qualifier.as_deref().map(text::clean);
                let qualifier_len = qualifier.as_ref().map_or(0, String::len);
                let annotation: Vec<String> = repo.into_iter().chain(qualifier).collect();
                let annotation = annotation.join("  ");
                Self {
                    name: format!("{indent}{}", text::clean(&project.name)),
                    qualifier_at: annotation.len() - qualifier_len,
                    annotation,
                    column: 0,
                    time: time(project.last_modified),
                }
            }
        }
    }

    /// Name and annotation in at most `room` columns, lined up if there is
    /// space. Returns the name (including any padding) and the annotation.
    ///
    /// A shortened annotation loses its end: the first of a qualifier's folders
    /// is the one that tells it apart.
    fn fit(&self, room: usize) -> (String, String) {
        let name_width = self.name.width();
        if self.annotation.is_empty() {
            return (text::truncate_end(&self.name, room), String::new());
        }
        let annotation_width = self.annotation.width();

        let padding = self.column.saturating_sub(name_width);
        if name_width + padding + annotation_width <= room {
            let name = format!("{}{}", self.name, " ".repeat(padding));
            return (name, self.annotation.clone());
        }

        let reserved = GAP + annotation_width.min(MIN_ANNOTATION);
        let name = text::truncate_end(&self.name, room.saturating_sub(reserved));
        let left = room.saturating_sub(name.width() + GAP);
        let annotation = text::truncate_end(&self.annotation, left);
        (format!("{name}{}", " ".repeat(GAP)), annotation)
    }
}

/// Every row's text, with annotations lined up.
fn layout_rows(projects: &[Project], temp_expanded: bool) -> Vec<RowText> {
    let mut rows: Vec<RowText> = project_rows(projects, temp_expanded)
        .into_iter()
        .map(|row| RowText::new(row, projects, temp_expanded))
        .collect();

    // The temp group lines up on its own, so expanding it leaves the rows
    // above where they were. Only annotated names count: a long name with
    // nothing after it would push everyone else's annotation away.
    let temp_at = rows.len()
        - if temp_expanded {
            projects.iter().filter(|p| p.is_temp).count()
        } else {
            0
        };
    let (regular, temp) = rows.split_at_mut(temp_at);
    for group in [regular, temp] {
        let widest = group
            .iter()
            .filter(|r| !r.annotation.is_empty())
            .map(|r| r.name.width())
            .max()
            .unwrap_or(0);
        for row in group {
            row.column = widest + GAP;
        }
    }
    rows
}

pub struct ProjectList<'a> {
    projects: &'a [Project],
    temp_expanded: bool,
    focused: bool,
    collapsed: bool,
    theme: &'a Theme,
}

impl<'a> ProjectList<'a> {
    pub fn new(
        projects: &'a [Project],
        temp_expanded: bool,
        focused: bool,
        collapsed: bool,
        theme: &'a Theme,
    ) -> Self {
        Self {
            projects,
            temp_expanded,
            focused,
            collapsed,
            theme,
        }
    }

    /// Calculate the maximum display width needed for the project list
    pub fn max_content_width(projects: &[Project], temp_expanded: bool) -> u16 {
        layout_rows(projects, temp_expanded)
            .iter()
            .map(|row| {
                let label = if row.annotation.is_empty() {
                    row.name.width()
                } else {
                    row.column + row.annotation.width()
                };
                PREFIX_WIDTH + label + 1 + row.time.width()
            })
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
        let available_width = area.width.saturating_sub(2) as usize; // Subtract borders

        let items: Vec<ListItem> = layout_rows(self.projects, self.temp_expanded)
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let is_selected = state.selected() == Some(i);
                let prefix = if is_selected { "> " } else { "  " };
                let style = if is_selected {
                    self.theme.selected
                } else {
                    Style::default()
                };

                // Prefix, time and a space between them are always shown
                let room = available_width.saturating_sub(PREFIX_WIDTH + 1 + row.time.width());
                let (name, annotation) = row.fit(room);
                let padding = available_width.saturating_sub(
                    PREFIX_WIDTH + name.width() + annotation.width() + row.time.width(),
                );
                let (repo, qualifier) =
                    annotation.split_at(annotation.floor_char_boundary(row.qualifier_at));

                ListItem::new(Line::from(vec![
                    Span::styled(format!("{prefix}{name}"), style),
                    Span::styled(repo.to_string(), style),
                    Span::styled(qualifier.to_string(), self.theme.timestamp),
                    Span::raw(" ".repeat(padding)),
                    Span::styled(row.time, self.theme.timestamp),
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn project(name: &str, is_temp: bool) -> Project {
        Project {
            name: name.into(),
            path: PathBuf::from(name),
            encoded_path: name.into(),
            original_path: PathBuf::from(name),
            last_modified: SystemTime::UNIX_EPOCH,
            is_temp,
            worktree_of: None,
            qualifier: None,
        }
    }

    fn render(projects: &[Project], temp_expanded: bool, width: u16) -> Vec<String> {
        let theme = Theme::default();
        let area = Rect::new(0, 0, width, 8);
        let mut buf = Buffer::empty(area);
        let mut state = ListState::default();
        ProjectList::new(projects, temp_expanded, true, false, &theme)
            .render(area, &mut buf, &mut state);

        // The rows inside the border, without the empty ones
        (1..area.height - 1)
            .map(|y| {
                (1..width - 1)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .filter(|line| !line.trim().is_empty())
            .collect()
    }

    fn sample() -> Vec<Project> {
        let mut worktree = project("voice-brain", false);
        worktree.worktree_of = Some("pipecat-herdr".into());
        let mut clash = project("shop", false);
        clash.qualifier = Some("cairn".into());
        vec![
            project("claude-tail", false),
            project("scratch", true),
            worktree,
            clash,
        ]
    }

    /// The time of the epoch in whatever zone the tests run in
    fn epoch() -> String {
        DateTime::<Local>::from(SystemTime::UNIX_EPOCH)
            .format("%H:%M")
            .to_string()
    }

    #[test]
    fn temp_projects_sit_behind_one_row_at_the_bottom() {
        use ProjectRow::{Project as P, Temp};
        let projects = sample();
        assert_eq!(project_rows(&projects, false), [P(0), P(2), P(3), Temp]);
        assert_eq!(
            project_rows(&projects, true),
            [P(0), P(2), P(3), Temp, P(1)]
        );
        assert_eq!(project_rows(&[project("a", false)], true), [P(0)]);
        assert_eq!(project_rows(&[project("a", true)], false), [Temp]);
        assert_eq!(project_rows(&[], true), []);
    }

    #[test]
    fn renders_names_first_with_aligned_annotations() {
        let projects = sample();
        let t = epoch();
        let width = ProjectList::max_content_width(&projects, false) + 2;
        assert_eq!(
            render(&projects, false, width),
            [
                format!("  claude-tail                  {t}"),
                format!("  voice-brain  ⎇ pipecat-herdr {t}"),
                format!("  shop         cairn           {t}"),
                format!("  ▸ temp (1)                   {t}"),
            ]
        );
        assert_eq!(
            render(&projects, true, width)[3..],
            [
                format!("  ▾ temp (1)                   {t}"),
                format!("    scratch                    {t}"),
            ]
        );
    }

    #[test]
    fn long_unannotated_names_do_not_move_the_annotations() {
        let mut projects = sample();
        projects.push(project("a-long-name-with-nothing-after-it", false));
        let width = ProjectList::max_content_width(&projects, false) + 2;
        assert!(render(&projects, false, width)[1].starts_with("  voice-brain  ⎇ pipecat-herdr "));
    }

    #[test]
    fn expanding_temp_leaves_the_annotations_above_in_place() {
        let mut projects = sample();
        let mut temp = project("a-much-longer-temporary-name", true);
        temp.qualifier = Some("nix-shell-a/pytest-0".into());
        projects.push(temp);
        let width = ProjectList::max_content_width(&projects, true) + 2;
        let folded = render(&projects, false, width);
        let expanded = render(&projects, true, width);
        assert_eq!(folded[..3], expanded[..3]);

        // The folder that tells it apart survives shortening
        assert!(render(&projects, true, 40)[5].contains("nix-s…"));
    }

    #[test]
    fn narrow_panes_shorten_the_annotation_before_the_name() {
        let projects = sample();
        let t = epoch();
        assert_eq!(
            render(&projects, false, 30)[1],
            format!("  voice-brain  ⎇ pipe… {t}")
        );
        assert_eq!(
            render(&projects, false, 22),
            [
                format!("  claude-tail  {t}"),
                format!("  voi…  ⎇ pip… {t}"),
                format!("  shop  cairn  {t}"),
                format!("  ▸ temp (1)   {t}"),
            ]
        );
    }

    #[test]
    fn folded_temp_names_do_not_widen_the_pane() {
        let projects = vec![
            project("a", false),
            project("a-very-long-temporary-directory-name", true),
        ];
        let folded = ProjectList::max_content_width(&projects, false);
        assert!(folded < ProjectList::max_content_width(&projects, true));
        assert_eq!(folded as usize, "  ▸ temp (1) 00:00".width());
    }
}

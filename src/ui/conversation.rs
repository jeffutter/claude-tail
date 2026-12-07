use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span, Text},
    widgets::{
        Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, StatefulWidget,
        Widget,
    },
};
use std::collections::VecDeque;

use super::styles::Theme;
use super::text;
use crate::logs::{DisplayEntry, ToolCallResult};

pub struct ConversationView<'a> {
    entries: &'a VecDeque<DisplayEntry>,
    focused: bool,
    theme: &'a Theme,
    show_thinking: bool,
    expand_tools: bool,
    is_loading: bool,
}

impl<'a> ConversationView<'a> {
    pub fn new(
        entries: &'a VecDeque<DisplayEntry>,
        focused: bool,
        theme: &'a Theme,
        show_thinking: bool,
        expand_tools: bool,
        is_loading: bool,
    ) -> Self {
        Self {
            entries,
            focused,
            theme,
            show_thinking,
            expand_tools,
            is_loading,
        }
    }

    fn render_tool_call(
        &self,
        lines: &mut Vec<Line<'static>>,
        name: &str,
        input: &str,
        result: Option<&ToolCallResult>,
        content_width: usize,
    ) {
        // Parse the JSON input to extract relevant fields
        let parsed: Option<serde_json::Value> = serde_json::from_str(input).ok();

        match name {
            "Bash" => self.render_bash_tool(lines, parsed.as_ref(), content_width),
            "Read" => self.render_read_tool(lines, parsed.as_ref(), content_width),
            "Write" => self.render_write_tool(lines, parsed.as_ref(), content_width),
            "Edit" => self.render_edit_tool(lines, parsed.as_ref(), content_width),
            "Grep" => self.render_grep_tool(lines, parsed.as_ref(), content_width),
            "Glob" => self.render_glob_tool(lines, parsed.as_ref(), content_width),
            "Task" => self.render_agent_like_tool(lines, "Task", parsed.as_ref(), content_width),
            "Agent" => self.render_agent_like_tool(lines, "Agent", parsed.as_ref(), content_width),
            "Skill" => self.render_skill_tool(lines, parsed.as_ref(), content_width),
            "TodoWrite" => self.render_todowrite_tool(lines, parsed.as_ref(), content_width),
            _ => self.render_generic_tool(lines, name, input, content_width),
        }

        // Render inline result if present
        if let Some(res) = result {
            self.render_inline_result(lines, res, content_width);
        }
    }

    fn render_inline_result(
        &self,
        lines: &mut Vec<Line<'static>>,
        result: &ToolCallResult,
        content_width: usize,
    ) {
        if !self.expand_tools {
            // Show collapsed indicator
            let style = if result.is_error {
                self.theme.tool_error
            } else {
                self.theme.tool_result
            };
            let label = if result.is_error { "Error" } else { "OK" };
            lines.push(Line::from(Span::styled(format!("  → [{}]", label), style)));
            return;
        }

        // Separator line
        lines.push(Line::from(Span::styled(
            format!("  {}", "─".repeat(content_width.saturating_sub(4).min(40))),
            self.theme.border,
        )));

        let style = if result.is_error {
            self.theme.tool_error
        } else {
            self.theme.tool_result
        };

        if result.content.is_empty() {
            let label = if result.is_error {
                "[Error: no output]"
            } else {
                "[OK]"
            };
            lines.push(Line::from(Span::styled(format!("  {}", label), style)));
        } else {
            let display_content = text::excerpt(&result.content, 500);
            for line in text::wrap(&display_content, content_width.saturating_sub(2)) {
                lines.push(Line::from(Span::styled(format!("  {}", line), style)));
            }
        }
    }

    fn render_bash_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        content_width: usize,
    ) {
        let command = parsed
            .and_then(|v| v.get("command"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let description = parsed
            .and_then(|v| v.get("description"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        // Header with description if available
        if let Some(desc) = description {
            lines.push(Line::from(vec![
                Span::styled("$ ", self.theme.tool_name),
                Span::styled(desc, self.theme.tool_name),
            ]));
        } else {
            lines.push(Line::from(Span::styled("$ Bash", self.theme.tool_name)));
        }

        // Command with syntax highlighting style
        if self.expand_tools && !command.is_empty() {
            for line in text::wrap(&command, content_width.saturating_sub(2)) {
                lines.push(Line::from(Span::styled(
                    format!("  {}", line),
                    self.theme.tool_input,
                )));
            }
        }
    }

    fn render_read_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        _content_width: usize,
    ) {
        let file_path = parsed
            .and_then(|v| v.get("file_path"))
            .and_then(|v| v.as_str())
            .unwrap_or("<unknown>")
            .to_string();

        // Abbreviate the path for display
        let display_path = abbreviate_path(&file_path);

        lines.push(Line::from(vec![
            Span::styled("Read: ", self.theme.tool_name),
            Span::styled(display_path, self.theme.tool_input),
        ]));

        // Show offset/limit if present
        if self.expand_tools {
            let offset = parsed
                .and_then(|v| v.get("offset"))
                .and_then(|v| v.as_u64());
            let limit = parsed.and_then(|v| v.get("limit")).and_then(|v| v.as_u64());

            if offset.is_some() || limit.is_some() {
                let mut range_parts = Vec::new();
                if let Some(off) = offset {
                    range_parts.push(format!("offset: {}", off));
                }
                if let Some(lim) = limit {
                    range_parts.push(format!("limit: {}", lim));
                }
                lines.push(Line::from(Span::styled(
                    format!("  [{}]", range_parts.join(", ")),
                    self.theme.tool_input,
                )));
            }
        }
    }

    fn render_write_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        content_width: usize,
    ) {
        let file_path = parsed
            .and_then(|v| v.get("file_path"))
            .and_then(|v| v.as_str())
            .unwrap_or("<unknown>")
            .to_string();
        let content = parsed
            .and_then(|v| v.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Abbreviate the path for display
        let display_path = abbreviate_path(&file_path);

        // Count lines in content
        let line_count = content.lines().count();

        lines.push(Line::from(vec![
            Span::styled("Write: ", self.theme.tool_name),
            Span::styled(display_path, self.theme.tool_input),
            Span::styled(
                format!(" ({} lines)", line_count),
                self.theme.thinking_collapsed,
            ),
        ]));

        // Show preview of content
        if self.expand_tools && !content.is_empty() {
            let preview_lines: Vec<&str> = content.lines().take(5).collect();
            for line in &preview_lines {
                let truncated = truncate_line(line, content_width.saturating_sub(4));
                lines.push(Line::from(Span::styled(
                    format!("  │ {}", truncated),
                    self.theme.tool_input,
                )));
            }
            if line_count > 5 {
                lines.push(Line::from(Span::styled(
                    format!("  │ ... ({} more lines)", line_count - 5),
                    self.theme.thinking_collapsed,
                )));
            }
        }
    }

    fn render_edit_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        content_width: usize,
    ) {
        let file_path = parsed
            .and_then(|v| v.get("file_path"))
            .and_then(|v| v.as_str())
            .unwrap_or("<unknown>")
            .to_string();
        let old_string = parsed
            .and_then(|v| v.get("old_string"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let new_string = parsed
            .and_then(|v| v.get("new_string"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Abbreviate the path for display
        let display_path = abbreviate_path(&file_path);

        lines.push(Line::from(vec![
            Span::styled("Edit: ", self.theme.tool_name),
            Span::styled(display_path, self.theme.tool_input),
        ]));

        if self.expand_tools {
            // Show old string (what's being replaced)
            if !old_string.is_empty() {
                let old_preview: Vec<&str> = old_string.lines().take(3).collect();
                lines.push(Line::from(Span::styled("  - old:", self.theme.tool_error)));
                for line in old_preview {
                    let truncated = truncate_line(line, content_width.saturating_sub(6));
                    lines.push(Line::from(Span::styled(
                        format!("    {}", truncated),
                        self.theme.tool_error,
                    )));
                }
                if old_string.lines().count() > 3 {
                    lines.push(Line::from(Span::styled(
                        format!("    ... ({} more lines)", old_string.lines().count() - 3),
                        self.theme.thinking_collapsed,
                    )));
                }
            }

            // Show new string (the replacement)
            if !new_string.is_empty() {
                let new_preview: Vec<&str> = new_string.lines().take(3).collect();
                lines.push(Line::from(Span::styled("  + new:", self.theme.tool_result)));
                for line in new_preview {
                    let truncated = truncate_line(line, content_width.saturating_sub(6));
                    lines.push(Line::from(Span::styled(
                        format!("    {}", truncated),
                        self.theme.tool_result,
                    )));
                }
                if new_string.lines().count() > 3 {
                    lines.push(Line::from(Span::styled(
                        format!("    ... ({} more lines)", new_string.lines().count() - 3),
                        self.theme.thinking_collapsed,
                    )));
                }
            }
        }
    }

    fn render_grep_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        _content_width: usize,
    ) {
        let pattern = parsed
            .and_then(|v| v.get("pattern"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let path = parsed
            .and_then(|v| v.get("path"))
            .and_then(|v| v.as_str())
            .map(abbreviate_path);
        let glob = parsed
            .and_then(|v| v.get("glob"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        lines.push(Line::from(vec![
            Span::styled("Grep: ", self.theme.tool_name),
            Span::styled(format!("/{}/", pattern), self.theme.tool_input),
        ]));

        if self.expand_tools {
            let mut details = Vec::new();
            if let Some(p) = path {
                details.push(format!("in {}", p));
            }
            if let Some(g) = glob {
                details.push(format!("glob: {}", g));
            }
            if !details.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("  [{}]", details.join(", ")),
                    self.theme.thinking_collapsed,
                )));
            }
        }
    }

    fn render_glob_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        _content_width: usize,
    ) {
        let pattern = parsed
            .and_then(|v| v.get("pattern"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let path = parsed
            .and_then(|v| v.get("path"))
            .and_then(|v| v.as_str())
            .map(abbreviate_path);

        lines.push(Line::from(vec![
            Span::styled("Glob: ", self.theme.tool_name),
            Span::styled(pattern, self.theme.tool_input),
        ]));

        if self.expand_tools
            && let Some(p) = path
        {
            lines.push(Line::from(Span::styled(
                format!("  [in {}]", p),
                self.theme.thinking_collapsed,
            )));
        }
    }

    fn render_agent_like_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        label: &str,
        parsed: Option<&serde_json::Value>,
        content_width: usize,
    ) {
        let description = parsed
            .and_then(|v| v.get("description"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let subagent_type = parsed
            .and_then(|v| v.get("subagent_type"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let prompt = parsed
            .and_then(|v| v.get("prompt"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Header: {label} (subagent_type): description
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", label), self.theme.agent_spawn),
            Span::styled(
                format!("({})", subagent_type),
                self.theme.thinking_collapsed,
            ),
            Span::styled(": ", self.theme.agent_spawn),
            Span::styled(description, self.theme.tool_input),
        ]));

        // Show prompt when expanded
        if self.expand_tools && !prompt.is_empty() {
            let display_prompt = text::excerpt(&prompt, 300);
            for line in text::wrap(&display_prompt, content_width.saturating_sub(2)) {
                lines.push(Line::from(Span::styled(
                    format!("  {}", line),
                    self.theme.thinking,
                )));
            }
        }
    }

    fn render_skill_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        content_width: usize,
    ) {
        let skill = parsed
            .and_then(|v| v.get("skill"))
            .and_then(|v| v.as_str())
            .unwrap_or("<unknown>")
            .to_string();
        let args = parsed
            .and_then(|v| v.get("args"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Header: Skill: /{skill}
        lines.push(Line::from(vec![
            Span::styled("Skill: ", self.theme.tool_name),
            Span::styled(format!("/{}", skill), self.theme.tool_input),
        ]));

        if self.expand_tools && !args.is_empty() {
            for line in text::wrap(&args, content_width.saturating_sub(2)) {
                lines.push(Line::from(Span::styled(
                    format!("  {}", line),
                    self.theme.thinking_collapsed,
                )));
            }
        }
    }

    fn render_todowrite_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        parsed: Option<&serde_json::Value>,
        content_width: usize,
    ) {
        let todos = parsed
            .and_then(|v| v.get("todos"))
            .and_then(|v| v.as_array());

        let total = todos.map(|t| t.len()).unwrap_or(0);

        // Count by status
        let (pending, in_progress, completed) = if let Some(items) = todos {
            items.iter().fold((0, 0, 0), |(p, ip, c), item| {
                match item.get("status").and_then(|s| s.as_str()) {
                    Some("completed") => (p, ip, c + 1),
                    Some("in_progress") => (p, ip + 1, c),
                    _ => (p + 1, ip, c),
                }
            })
        } else {
            (0, 0, 0)
        };

        // Header line with status summary
        let mut header_spans = vec![
            Span::styled("Todo ", self.theme.tool_name),
            Span::styled(format!("({})", total), self.theme.thinking_collapsed),
        ];

        if total > 0 {
            header_spans.push(Span::styled(": ", self.theme.tool_name));
            let mut summary_parts = Vec::new();
            if pending > 0 {
                summary_parts.push(format!("{} pending", pending));
            }
            if in_progress > 0 {
                summary_parts.push(format!("{} in progress", in_progress));
            }
            if completed > 0 {
                summary_parts.push(format!("{} completed", completed));
            }
            header_spans.push(Span::styled(
                summary_parts.join(", "),
                self.theme.thinking_collapsed,
            ));
        }

        lines.push(Line::from(header_spans));

        // Expanded: show each todo item
        if self.expand_tools
            && let Some(items) = todos
        {
            for item in items {
                let status = item
                    .get("status")
                    .and_then(|s| s.as_str())
                    .unwrap_or("pending");
                let content = item.get("content").and_then(|c| c.as_str()).unwrap_or("");

                let (symbol, style) = match status {
                    "completed" => ("✓", self.theme.tool_result),
                    "in_progress" => ("◐", self.theme.tool_name),
                    _ => ("○", self.theme.tool_input),
                };

                let truncated = truncate_line(content, content_width.saturating_sub(6));
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(symbol, style),
                    Span::raw(" "),
                    Span::styled(truncated, style),
                ]));
            }
        }
    }

    fn render_generic_tool(
        &self,
        lines: &mut Vec<Line<'static>>,
        name: &str,
        input: &str,
        content_width: usize,
    ) {
        lines.push(Line::from(vec![
            Span::styled("Tool: ", self.theme.tool_name),
            Span::styled(name.to_string(), self.theme.tool_name),
        ]));
        if self.expand_tools && !input.is_empty() {
            for line in text::wrap(&text::excerpt(input, 1000), content_width.saturating_sub(2)) {
                lines.push(Line::from(Span::styled(
                    format!("  {}", line),
                    self.theme.tool_input,
                )));
            }
        }
    }

    /// Appends the lines for one entry. This is the only description of an
    /// entry's height: scrolling counts the lines produced here.
    fn render_entry(
        &self,
        lines: &mut Vec<Line<'static>>,
        entry: &DisplayEntry,
        content_width: usize,
    ) {
        match entry {
            DisplayEntry::UserMessage { text, .. } => {
                lines.push(Line::from(vec![
                    Span::styled("User", self.theme.user_label),
                    Span::raw(": "),
                ]));
                for line in text::wrap(text, content_width) {
                    lines.push(Line::from(Span::styled(
                        format!("  {}", line),
                        self.theme.user_message,
                    )));
                }
                lines.push(Line::from(""));
            }
            DisplayEntry::AssistantText { text, .. } => {
                lines.push(Line::from(vec![
                    Span::styled("Assistant", self.theme.assistant_label),
                    Span::raw(": "),
                ]));
                for line in text::wrap(text, content_width) {
                    lines.push(Line::from(Span::styled(
                        format!("  {}", line),
                        self.theme.assistant_text,
                    )));
                }
                lines.push(Line::from(""));
            }
            DisplayEntry::ToolCall {
                name,
                input,
                result,
                ..
            } => {
                self.render_tool_call(lines, name, input, result.as_ref(), content_width);
                lines.push(Line::from(""));
            }
            DisplayEntry::ToolResult {
                content, is_error, ..
            } => {
                let (label, style) = if *is_error {
                    ("Error", self.theme.tool_error)
                } else {
                    ("Result", self.theme.tool_result)
                };
                lines.push(Line::from(Span::styled(format!("[{}]", label), style)));
                if self.expand_tools && !content.is_empty() {
                    let display_content = text::excerpt(content, 500);
                    for line in text::wrap(&display_content, content_width) {
                        lines.push(Line::from(Span::styled(format!("  {}", line), style)));
                    }
                }
                lines.push(Line::from(""));
            }
            DisplayEntry::Thinking { text, .. } => {
                if self.show_thinking {
                    lines.push(Line::from(Span::styled(
                        "Thinking:",
                        self.theme.thinking_collapsed,
                    )));
                    for line in text::wrap(text, content_width) {
                        lines.push(Line::from(Span::styled(
                            format!("  {}", line),
                            self.theme.thinking,
                        )));
                    }
                    lines.push(Line::from(""));
                } else {
                    lines.push(Line::from(Span::styled(
                        "[Thinking collapsed - press 't' to show]",
                        self.theme.thinking_collapsed,
                    )));
                }
            }
            DisplayEntry::HookEvent {
                event,
                hook_name,
                command,
                ..
            } => {
                // Extract tool name from hook_name if present (e.g., "PostToolUse:Read" -> "Read")
                let tool_info = hook_name
                    .as_ref()
                    .and_then(|name| name.split(':').nth(1).map(|s| s.to_string()));

                // Build the header line
                let header = if let Some(tool) = &tool_info {
                    format!("Hook: {} ({})", event, tool)
                } else {
                    format!("Hook: {}", event)
                };

                lines.push(Line::from(Span::styled(header, self.theme.hook_event)));

                // Show command if expanded and it's a real command (not just "callback")
                if self.expand_tools
                    && let Some(cmd) = command
                    && cmd != "callback"
                {
                    let display_cmd = text::excerpt(cmd, 57);
                    lines.push(Line::from(Span::styled(
                        format!("  → {}", display_cmd),
                        self.theme.hook_event,
                    )));
                }
                lines.push(Line::from(""));
            }
            DisplayEntry::AgentSpawn {
                agent_type,
                description,
                ..
            } => {
                lines.push(Line::from(vec![
                    Span::styled("Agent: ", self.theme.agent_spawn),
                    Span::styled(agent_type.clone(), self.theme.agent_spawn),
                ]));
                if !description.is_empty() {
                    lines.push(Line::from(Span::styled(
                        format!("  {}", description),
                        self.theme.agent_spawn,
                    )));
                }
                lines.push(Line::from(""));
            }
        }
    }

    /// Renders any entries not yet in the cache.
    fn update_cache(&self, cache: &mut LineCache, width: usize) {
        let key = (width, self.show_thinking, self.expand_tools);
        if cache.key != key {
            *cache = LineCache {
                key,
                ..LineCache::default()
            };
        }

        let content_width = width.saturating_sub(4);
        for entry in self.entries.iter().skip(cache.entry_starts.len()) {
            let start = cache.lines.len();
            cache.entry_starts.push(start);
            self.render_entry(&mut cache.lines, entry, content_width);
            for span in cache.lines[start..].iter_mut().flat_map(|l| &mut l.spans) {
                if span.content.chars().any(char::is_control) {
                    span.content = text::clean(&span.content).replace('\n', " ").into();
                }
            }
        }
    }
}

impl<'a> StatefulWidget for ConversationView<'a> {
    type State = ConversationState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        let (border_style, title_style) = if self.focused {
            (self.theme.border_focused, self.theme.title_focused)
        } else {
            (self.theme.border, self.theme.title)
        };

        let block = Block::default()
            .title(Span::styled(" Conversation ", title_style))
            .borders(Borders::ALL)
            .border_style(border_style);

        let inner = block.inner(area);
        block.render(area, buf);

        // Add horizontal padding
        let padded = Rect {
            x: inner.x + 1,
            y: inner.y,
            width: inner.width.saturating_sub(2),
            height: inner.height,
        };

        // Show loading indicator if parsing
        if self.is_loading {
            let loading_text = vec![Line::from(Span::styled(
                "Loading conversation...",
                self.theme.assistant_text,
            ))];
            let paragraph = Paragraph::new(Text::from(loading_text));
            paragraph.render(padded, buf);
            return;
        }

        self.update_cache(&mut state.cache, padded.width as usize);
        let total_lines = state.cache.lines.len();

        // Update state with total lines for scrollbar
        state.total_lines = total_lines;

        // Auto-scroll to bottom if follow mode is enabled, and clamp
        let max_scroll = total_lines.saturating_sub(inner.height as usize);
        if state.follow_mode {
            state.scroll_offset = max_scroll;
        }
        state.scroll_offset = state.scroll_offset.min(max_scroll);

        let visible_lines: Vec<Line> = state.cache.lines[state.scroll_offset..]
            .iter()
            .take(inner.height as usize)
            .cloned()
            .collect();

        let paragraph = Paragraph::new(Text::from(visible_lines));
        paragraph.render(padded, buf);

        // Render scrollbar
        if total_lines > inner.height as usize {
            let scrollbar = Scrollbar::default()
                .orientation(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"));

            let mut scrollbar_state = ScrollbarState::default()
                .content_length(max_scroll + 1)
                .position(state.scroll_offset)
                .viewport_content_length(inner.height as usize);

            scrollbar.render(
                area.inner(ratatui::layout::Margin {
                    vertical: 1,
                    horizontal: 0,
                }),
                buf,
                &mut scrollbar_state,
            );
        }
    }
}

/// Cleans a single line of log content and fits it to `max_width`.
fn truncate_line(line: &str, max_width: usize) -> String {
    text::truncate_end(&text::clean(line), max_width)
}

/// Abbreviates a file path for display (e.g., ~/s/c/project/src/main.rs)
fn abbreviate_path(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();

    // Replace home directory with ~
    let path = if !home.is_empty() && path.starts_with(&home) {
        format!("~{}", &path[home.len()..])
    } else {
        path.to_string()
    };

    // Abbreviate directory components, keeping the last 2 full
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= 3 {
        return path;
    }

    let abbreviated: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            // Keep first (~ or empty for root), last two components, and abbreviate the rest
            if i == 0 || i >= parts.len() - 2 || part.is_empty() {
                part.to_string()
            } else {
                let keep = if part.starts_with('.') { 2 } else { 1 };
                part.chars().take(keep).collect()
            }
        })
        .collect();

    abbreviated.join("/")
}

pub struct ConversationState {
    pub scroll_offset: usize,
    pub total_lines: usize,
    pub follow_mode: bool,
    cache: LineCache,
}

/// Rendered lines for a prefix of the conversation.
#[derive(Default)]
struct LineCache {
    /// Width, show_thinking and expand_tools the lines were rendered with.
    key: (usize, bool, bool),
    lines: Vec<Line<'static>>,
    /// First line of each rendered entry.
    entry_starts: Vec<usize>,
}

impl ConversationState {
    pub fn new() -> Self {
        Self {
            scroll_offset: 0,
            total_lines: 0,
            follow_mode: true, // Start with follow mode enabled
            cache: LineCache::default(),
        }
    }

    /// Call when the entry at `index` or any after it has changed.
    pub fn invalidate_from(&mut self, index: usize) {
        if let Some(&start) = self.cache.entry_starts.get(index) {
            self.cache.lines.truncate(start);
            self.cache.entry_starts.truncate(index);
        }
    }

    pub fn scroll_down(&mut self, amount: usize, viewport_height: usize) {
        self.follow_mode = false;
        let max_scroll = self.total_lines.saturating_sub(viewport_height);
        self.scroll_offset = (self.scroll_offset + amount).min(max_scroll);
    }

    pub fn scroll_up(&mut self, amount: usize) {
        self.follow_mode = false;
        self.scroll_offset = self.scroll_offset.saturating_sub(amount);
    }

    pub fn scroll_to_top(&mut self) {
        self.follow_mode = false;
        self.scroll_offset = 0;
    }

    pub fn scroll_to_bottom(&mut self, viewport_height: usize) {
        self.scroll_offset = self.total_lines.saturating_sub(viewport_height);
        self.follow_mode = true;
    }

    pub fn toggle_follow(&mut self) {
        self.follow_mode = !self.follow_mode;
    }
}

impl Default for ConversationState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, input: serde_json::Value) -> DisplayEntry {
        DisplayEntry::ToolCall {
            name: name.into(),
            input: input.to_string(),
            id: String::new(),
            timestamp: None,
            result: None,
        }
    }

    #[test]
    fn long_multibyte_tool_input_renders() {
        let long = format!("a{}", "é".repeat(400));
        let entries = VecDeque::from([
            tool(
                "Write",
                serde_json::json!({"file_path": "/f", "content": long}),
            ),
            tool("Agent", serde_json::json!({"prompt": long})),
        ]);
        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 10);
        let mut state = ConversationState::new();
        ConversationView::new(&entries, false, &theme, false, true, false).render(
            area,
            &mut Buffer::empty(area),
            &mut state,
        );
        assert!(state.total_lines > 0);
    }
}

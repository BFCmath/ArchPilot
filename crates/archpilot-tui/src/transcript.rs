use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::LazyLock;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::model::{MessageKind, ViewMessage};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocumentPoint {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct TextSelection {
    pub anchor: DocumentPoint,
    pub head: DocumentPoint,
    pub dragging: bool,
}

#[derive(Debug, Clone)]
struct RenderedLine {
    message_id: i64,
    plain: String,
    line: Line<'static>,
}

#[derive(Debug, Clone)]
struct CachedMessage {
    revision: u64,
    width: u16,
    lines: Vec<RenderedLine>,
}

pub struct TranscriptDocument {
    messages: Vec<ViewMessage>,
    cache: HashMap<i64, CachedMessage>,
    lines: Vec<RenderedLine>,
    width: u16,
    height: u16,
    top: usize,
    follow_tail: bool,
    unread: usize,
    selection: Option<TextSelection>,
    theme: Theme,
}

impl TranscriptDocument {
    #[must_use]
    pub fn new(messages: Vec<ViewMessage>) -> Self {
        Self {
            messages,
            cache: HashMap::new(),
            lines: Vec::new(),
            width: 0,
            height: 0,
            top: 0,
            follow_tail: true,
            unread: 0,
            selection: None,
            theme: Theme::named("archpilot"),
        }
    }

    pub fn replace(&mut self, messages: Vec<ViewMessage>) {
        self.messages = messages;
        self.cache.clear();
        self.lines.clear();
        self.top = 0;
        self.follow_tail = true;
        self.unread = 0;
        self.selection = None;
    }

    pub fn push(&mut self, message: ViewMessage) {
        let rendered = (self.width > 0).then(|| render_message(&message, self.width, self.theme));
        self.messages.push(message);
        if let Some(rendered) = rendered {
            if let Some(last) = self.messages.last() {
                self.cache.insert(
                    last.id,
                    CachedMessage {
                        revision: revision(last),
                        width: self.width,
                        lines: rendered.clone(),
                    },
                );
            }
            self.lines.extend(rendered);
        }
        if self.follow_tail {
            self.go_to_bottom();
        } else {
            self.unread = self.unread.saturating_add(1);
        }
    }

    pub fn append_to_message(&mut self, id: i64, value: &str) {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.content.push_str(value);
            if self.width > 0 {
                let rendered = render_message(message, self.width, self.theme);
                let first = self
                    .lines
                    .iter()
                    .position(|line| line.message_id == id)
                    .unwrap_or(self.lines.len());
                let end = self
                    .lines
                    .iter()
                    .rposition(|line| line.message_id == id)
                    .map_or(first, |index| index + 1);
                self.lines.splice(first..end, rendered.iter().cloned());
                self.cache.insert(
                    id,
                    CachedMessage {
                        revision: revision(message),
                        width: self.width,
                        lines: rendered,
                    },
                );
                self.top = self.top.min(self.max_top());
            }
            if self.follow_tail {
                self.go_to_bottom();
            } else {
                self.unread = self.unread.saturating_add(1);
            }
        }
    }

    pub fn update_status(&mut self, id: i64, status: &str) {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.status = status.to_owned();
            self.cache.remove(&id);
            self.rebuild(None);
        }
    }

    pub fn replace_message_content(&mut self, id: i64, content: &str) {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.content = content.to_owned();
            self.cache.remove(&id);
            self.rebuild(None);
            if self.follow_tail {
                self.go_to_bottom();
            }
        }
    }

    #[must_use]
    pub fn message_content(&self, id: i64) -> Option<&str> {
        self.messages
            .iter()
            .find(|message| message.id == id)
            .map(|message| message.content.as_str())
    }

    pub fn relayout(&mut self, width: u16, height: u16, theme: Theme) {
        let width = width.max(1);
        let anchor = if self.follow_tail {
            None
        } else {
            self.anchor()
        };
        if self.theme != theme {
            self.theme = theme;
            self.cache.clear();
        }
        self.width = width;
        self.height = height;
        self.rebuild(anchor);
        if self.follow_tail {
            self.go_to_bottom();
        }
    }

    fn anchor(&self) -> Option<(i64, usize)> {
        let line = self.lines.get(self.top)?;
        let first = self
            .lines
            .iter()
            .position(|candidate| candidate.message_id == line.message_id)?;
        Some((line.message_id, self.top.saturating_sub(first)))
    }

    fn rebuild(&mut self, anchor: Option<(i64, usize)>) {
        if self.width == 0 {
            return;
        }
        let mut rebuilt = Vec::new();
        for message in &self.messages {
            let revision = revision(message);
            let cached = self
                .cache
                .entry(message.id)
                .or_insert_with(|| CachedMessage {
                    revision,
                    width: self.width,
                    lines: render_message(message, self.width, self.theme),
                });
            if cached.revision != revision || cached.width != self.width {
                *cached = CachedMessage {
                    revision,
                    width: self.width,
                    lines: render_message(message, self.width, self.theme),
                };
            }
            rebuilt.extend(cached.lines.iter().cloned());
        }
        self.lines = rebuilt;
        if let Some((message_id, offset)) = anchor {
            if let Some(first) = self
                .lines
                .iter()
                .position(|line| line.message_id == message_id)
            {
                self.top = (first + offset).min(self.max_top());
            }
        }
        self.top = self.top.min(self.max_top());
    }

    #[must_use]
    pub fn total_lines(&self) -> usize {
        self.lines.len()
    }
    #[must_use]
    pub fn top(&self) -> usize {
        self.top
    }
    #[must_use]
    pub fn viewport_height(&self) -> usize {
        usize::from(self.height)
    }
    #[must_use]
    pub fn is_following_tail(&self) -> bool {
        self.follow_tail
    }
    #[must_use]
    pub fn unread(&self) -> usize {
        self.unread
    }
    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    fn max_top(&self) -> usize {
        self.lines.len().saturating_sub(usize::from(self.height))
    }

    pub fn scroll_lines(&mut self, delta: isize) {
        self.top = self.top.saturating_add_signed(delta).min(self.max_top());
        self.follow_tail = self.top == self.max_top();
        if self.follow_tail {
            self.unread = 0;
        }
    }

    pub fn page_up(&mut self) {
        self.scroll_lines(-(self.viewport_height().saturating_sub(1) as isize));
    }
    pub fn page_down(&mut self) {
        self.scroll_lines(self.viewport_height().saturating_sub(1) as isize);
    }
    pub fn half_page_up(&mut self) {
        self.scroll_lines(-((self.viewport_height() / 2).max(1) as isize));
    }
    pub fn half_page_down(&mut self) {
        self.scroll_lines((self.viewport_height() / 2).max(1) as isize);
    }
    pub fn go_to_top(&mut self) {
        self.top = 0;
        self.follow_tail = self.max_top() == 0;
    }
    pub fn go_to_bottom(&mut self) {
        self.top = self.max_top();
        self.follow_tail = true;
        self.unread = 0;
    }

    pub fn previous_message(&mut self) {
        let current = self.lines.get(self.top).map(|line| line.message_id);
        if let Some(index) = (0..self.top).rev().find(|index| {
            self.lines
                .get(*index)
                .is_some_and(|line| Some(line.message_id) != current)
        }) {
            let id = self.lines[index].message_id;
            self.top = self
                .lines
                .iter()
                .position(|line| line.message_id == id)
                .unwrap_or(index);
            self.follow_tail = false;
        }
    }

    pub fn next_message(&mut self) {
        let current = self.lines.get(self.top).map(|line| line.message_id);
        if let Some(index) = (self.top + 1..self.lines.len()).find(|index| {
            self.lines
                .get(*index)
                .is_some_and(|line| Some(line.message_id) != current)
        }) {
            self.top = index.min(self.max_top());
            self.follow_tail = self.top == self.max_top();
        }
    }

    fn point_at(&self, area: Rect, column: u16, row: u16) -> DocumentPoint {
        let line = self.top
            + usize::from(row.saturating_sub(area.y))
                .min(usize::from(area.height.saturating_sub(1)));
        let column = usize::from(column.saturating_sub(area.x)).min(usize::from(area.width));
        DocumentPoint {
            line: line.min(self.lines.len().saturating_sub(1)),
            column,
        }
    }

    pub fn begin_selection(&mut self, area: Rect, column: u16, row: u16) {
        if self.lines.is_empty() {
            return;
        }
        let point = self.point_at(area, column, row);
        self.selection = Some(TextSelection {
            anchor: point,
            head: point,
            dragging: true,
        });
    }

    pub fn extend_selection(&mut self, area: Rect, column: u16, row: u16) {
        let point = self.point_at(area, column, row);
        if let Some(selection) = &mut self.selection {
            selection.head = point;
        }
    }

    pub fn finish_selection(&mut self) {
        if let Some(selection) = &mut self.selection {
            selection.dragging = false;
        }
        if self.selected_text().as_deref() == Some("") {
            self.selection = None;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        let (start, end) = ordered(selection.anchor, selection.head);
        let mut output = String::new();
        for index in start.line..=end.line.min(self.lines.len().saturating_sub(1)) {
            let line = &self.lines[index].plain;
            let left = if index == start.line { start.column } else { 0 };
            let right = if index == end.line {
                end.column
            } else {
                UnicodeWidthStr::width(line.as_str())
            };
            output.push_str(&slice_columns(line, left, right));
            if index != end.line {
                output.push('\n');
            }
        }
        Some(output)
    }

    #[must_use]
    pub fn complete_text(&self) -> String {
        self.messages
            .iter()
            .map(|message| {
                let role = match message.kind {
                    MessageKind::User => "You",
                    MessageKind::Assistant => "ArchPilot",
                    MessageKind::Tool => "Tool",
                    MessageKind::Warning => "Warning",
                    MessageKind::Error => "Error",
                };
                format!("{role}\n{}", message.content)
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    #[must_use]
    pub fn last_assistant_text(&self) -> Option<&str> {
        self.messages
            .iter()
            .rev()
            .find(|message| message.kind == MessageKind::Assistant)
            .map(|message| message.content.as_str())
    }
}

pub struct TranscriptWidget<'a> {
    pub document: &'a TranscriptDocument,
    pub theme: Theme,
}

impl Widget for TranscriptWidget<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let end = (self.document.top + usize::from(area.height)).min(self.document.lines.len());
        for (row, rendered) in self.document.lines[self.document.top..end]
            .iter()
            .enumerate()
        {
            let target = Rect::new(
                area.x,
                area.y + u16::try_from(row).unwrap_or(0),
                area.width,
                1,
            );
            rendered.line.clone().render(target, buffer);
        }
        if let Some(selection) = self.document.selection {
            let (start, end) = ordered(selection.anchor, selection.head);
            for line_index in start.line..=end.line {
                if line_index < self.document.top
                    || line_index >= self.document.top + usize::from(area.height)
                {
                    continue;
                }
                let row = area.y + u16::try_from(line_index - self.document.top).unwrap_or(0);
                let from = if line_index == start.line {
                    start.column
                } else {
                    0
                };
                let to = if line_index == end.line {
                    end.column
                } else {
                    usize::from(area.width)
                };
                for column in from.min(usize::from(area.width))..to.min(usize::from(area.width)) {
                    if let Some(cell) =
                        buffer.cell_mut((area.x + u16::try_from(column).unwrap_or(0), row))
                    {
                        cell.set_bg(self.theme.selection);
                    }
                }
            }
        }
    }
}

fn revision(message: &ViewMessage) -> u64 {
    let mut hasher = DefaultHasher::new();
    message.content.hash(&mut hasher);
    message.status.hash(&mut hasher);
    hasher.finish()
}

fn render_message(message: &ViewMessage, width: u16, theme: Theme) -> Vec<RenderedLine> {
    let content_width = usize::from(width.saturating_sub(4).max(1));
    let (label, color) = match message.kind {
        MessageKind::User => ("YOU", theme.accent),
        MessageKind::Assistant => ("ARCHPILOT", theme.secondary),
        MessageKind::Tool => ("TOOL", theme.success),
        MessageKind::Warning => ("WARNING", theme.warning),
        MessageKind::Error => ("ERROR", theme.error),
    };
    let time = message.created_at.format("%H:%M");
    let mut output = vec![styled_line(
        message.id,
        format!("  {label}  {time}"),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )];
    let logical = markdown_lines(&message.content, theme);
    for line in logical {
        for wrapped in wrap_line(&line, content_width) {
            let mut spans = vec![Span::styled("  ", Style::default())];
            spans.extend(wrapped.spans);
            let plain = spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            output.push(RenderedLine {
                message_id: message.id,
                plain,
                line: Line::from(spans),
            });
        }
    }
    if message.status == "streaming" {
        output.push(styled_line(
            message.id,
            "  ● responding".to_owned(),
            Style::default().fg(theme.muted),
        ));
    }
    output.push(styled_line(message.id, String::new(), Style::default()));
    output
}

fn markdown_lines(value: &str, theme: Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut spans = Vec::new();
    let mut style = Style::default().fg(theme.text);
    let mut prefix = String::new();
    let mut code: Option<(String, String)> = None;
    let mut table_cell = 0_usize;
    let mut in_table = false;
    for event in Parser::new_ext(value, Options::all()) {
        match event {
            Event::Start(Tag::Table(_)) => {
                flush_line(&mut lines, &mut spans, &mut prefix);
                in_table = true;
            }
            Event::End(TagEnd::Table) => {
                flush_line(&mut lines, &mut spans, &mut prefix);
                in_table = false;
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                flush_line(&mut lines, &mut spans, &mut prefix);
                table_cell = 0;
            }
            Event::End(TagEnd::TableHead) | Event::End(TagEnd::TableRow) => {
                flush_line(&mut lines, &mut spans, &mut prefix);
            }
            Event::Start(Tag::TableCell) if in_table => {
                if table_cell > 0 {
                    spans.push(Span::raw(" │ "));
                }
                table_cell += 1;
            }
            Event::End(TagEnd::TableCell) if in_table => {}
            Event::Start(Tag::Heading { .. }) => {
                style = style.add_modifier(Modifier::BOLD).fg(theme.accent)
            }
            Event::End(TagEnd::Heading(_)) | Event::End(TagEnd::Paragraph) => {
                flush_line(&mut lines, &mut spans, &mut prefix)
            }
            Event::Start(Tag::Strong) => style = style.add_modifier(Modifier::BOLD),
            Event::End(TagEnd::Strong) => style = style.remove_modifier(Modifier::BOLD),
            Event::Start(Tag::Emphasis) => style = style.add_modifier(Modifier::ITALIC),
            Event::End(TagEnd::Emphasis) => style = style.remove_modifier(Modifier::ITALIC),
            Event::Start(Tag::Item) => prefix = "• ".to_owned(),
            Event::End(TagEnd::Item) => flush_line(&mut lines, &mut spans, &mut prefix),
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    CodeBlockKind::Fenced(value) => value
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    CodeBlockKind::Indented => String::new(),
                };
                code = Some((language, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((language, value)) = code.take() {
                    flush_line(&mut lines, &mut spans, &mut prefix);
                    lines.extend(highlight_code(&value, &language, theme));
                }
            }
            Event::Text(text) => {
                if let Some((_, value)) = &mut code {
                    value.push_str(&text);
                    continue;
                }
                for (index, part) in text.split('\n').enumerate() {
                    if index > 0 {
                        flush_line(&mut lines, &mut spans, &mut prefix);
                    }
                    if !part.is_empty() {
                        spans.push(Span::styled(part.to_owned(), style));
                    }
                }
            }
            Event::Code(code) => spans.push(Span::styled(
                code.to_string(),
                Style::default().fg(theme.warning).bg(theme.panel),
            )),
            Event::SoftBreak => spans.push(Span::raw(" ")),
            Event::HardBreak | Event::Rule => flush_line(&mut lines, &mut spans, &mut prefix),
            _ => {}
        }
    }
    flush_line(&mut lines, &mut spans, &mut prefix);
    if lines.is_empty() {
        lines.push(Line::default());
    }
    lines
}

fn highlight_code(value: &str, language: &str, theme: Theme) -> Vec<Line<'static>> {
    static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
    static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);
    let syntax = SYNTAXES
        .find_syntax_by_token(language)
        .unwrap_or_else(|| SYNTAXES.find_syntax_plain_text());
    let syntax_theme = &THEMES.themes["base16-ocean.dark"];
    let mut highlighter = HighlightLines::new(syntax, syntax_theme);
    let mut output = Vec::new();
    for source_line in LinesWithEndings::from(value) {
        let highlighted = highlighter
            .highlight_line(source_line.trim_end_matches(['\r', '\n']), &SYNTAXES)
            .unwrap_or_default();
        let spans = highlighted
            .into_iter()
            .map(|(style, text)| {
                Span::styled(
                    text.to_owned(),
                    Style::default()
                        .fg(ratatui::style::Color::Rgb(
                            style.foreground.r,
                            style.foreground.g,
                            style.foreground.b,
                        ))
                        .bg(theme.panel),
                )
            })
            .collect::<Vec<_>>();
        output.push(Line::from(spans));
    }
    if output.is_empty() {
        output.push(Line::styled(" ", Style::default().bg(theme.panel)));
    }
    output
}

fn flush_line(lines: &mut Vec<Line<'static>>, spans: &mut Vec<Span<'static>>, prefix: &mut String) {
    if !prefix.is_empty() {
        spans.insert(0, Span::raw(std::mem::take(prefix)));
    }
    if !spans.is_empty() {
        lines.push(Line::from(std::mem::take(spans)));
    }
}

fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let units = line
        .spans
        .iter()
        .flat_map(|span| {
            span.content
                .graphemes(true)
                .map(move |grapheme| (grapheme.to_owned(), span.style))
        })
        .collect::<Vec<_>>();
    let mut output = Vec::new();
    let mut current: Vec<(String, Style)> = Vec::new();
    let mut used = 0_usize;

    for (grapheme, span_style) in units {
        let columns = UnicodeWidthStr::width(grapheme.as_str()).max(1);
        if used > 0 && used + columns > width && !grapheme.chars().all(char::is_whitespace) {
            if let Some(break_at) = current
                .iter()
                .rposition(|(value, _)| value.chars().all(char::is_whitespace))
            {
                let mut remainder = current.split_off(break_at + 1);
                while current
                    .last()
                    .is_some_and(|(value, _)| value.chars().all(char::is_whitespace))
                {
                    current.pop();
                }
                output.push(line_from_units(&current));
                current.clear();
                used = 0;
                while remainder
                    .first()
                    .is_some_and(|(value, _)| value.chars().all(char::is_whitespace))
                {
                    remainder.remove(0);
                }
                for (value, value_style) in remainder {
                    used += UnicodeWidthStr::width(value.as_str()).max(1);
                    current.push((value, value_style));
                }
            } else {
                output.push(line_from_units(&current));
                current.clear();
                used = 0;
            }
        }
        if current.is_empty() && grapheme.chars().all(char::is_whitespace) {
            continue;
        }
        current.push((grapheme, span_style));
        used += columns;
    }
    if !current.is_empty() || output.is_empty() {
        output.push(line_from_units(&current));
    }
    output
}

fn line_from_units(units: &[(String, Style)]) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (value, style) in units {
        if let Some(last) = spans.last_mut()
            && last.style == *style
        {
            last.content.to_mut().push_str(value);
            continue;
        }
        spans.push(Span::styled(value.clone(), *style));
    }
    Line::from(spans)
}

fn styled_line(message_id: i64, plain: String, style: Style) -> RenderedLine {
    RenderedLine {
        message_id,
        line: Line::styled(plain.clone(), style),
        plain,
    }
}

fn ordered(left: DocumentPoint, right: DocumentPoint) -> (DocumentPoint, DocumentPoint) {
    if left <= right {
        (left, right)
    } else {
        (right, left)
    }
}

fn slice_columns(value: &str, from: usize, to: usize) -> String {
    let mut column = 0;
    value
        .graphemes(true)
        .filter(|grapheme| {
            let start = column;
            column += UnicodeWidthStr::width(*grapheme).max(1);
            column > from && start < to
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn message(id: i64, content: &str) -> ViewMessage {
        ViewMessage {
            id,
            kind: MessageKind::Assistant,
            content: content.to_owned(),
            status: "complete".to_owned(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn manual_scroll_is_not_displaced_by_streaming() {
        let mut document =
            TranscriptDocument::new((0..100).map(|id| message(id, "message\nline")).collect());
        document.relayout(40, 10, Theme::named("archpilot"));
        document.page_up();
        let top = document.top();
        document.append_to_message(99, " more");
        assert_eq!(document.top(), top);
        assert!(!document.is_following_tail());
        assert_eq!(document.unread(), 1);
    }

    #[test]
    fn markdown_tables_preserve_cell_boundaries() {
        let lines = markdown_lines(
            "| Finding | Severity | Entity |\n| --- | --- | --- |\n| Circular dependency | Critical | checkout |",
            Theme::named("archpilot"),
        );
        let rendered = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert!(
            rendered
                .iter()
                .any(|line| line.contains("Finding │ Severity │ Entity"))
        );
        assert!(
            rendered
                .iter()
                .any(|line| line.contains("Circular dependency │ Critical │ checkout"))
        );
    }

    #[test]
    fn wrapping_prefers_word_boundaries() {
        let line = Line::from("Finding Severity Entity Explanation");
        let wrapped = wrap_line(&line, 18);
        let rendered = wrapped
            .iter()
            .map(|item| {
                item.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert_eq!(rendered, vec!["Finding Severity", "Entity Explanation"]);
    }

    #[test]
    fn resize_preserves_message_anchor() {
        let mut document = TranscriptDocument::new(
            (0..20)
                .map(|id| message(id, "a long message that wraps several times"))
                .collect(),
        );
        document.relayout(20, 8, Theme::named("archpilot"));
        document.page_up();
        let id = document.lines[document.top].message_id;
        document.relayout(50, 8, Theme::named("archpilot"));
        assert_eq!(document.lines[document.top].message_id, id);
    }

    #[test]
    fn ten_thousand_messages_have_bounded_navigation_and_incremental_tail_updates() {
        let mut document = TranscriptDocument::new(
            (0..10_000)
                .map(|id| message(id, "small cached message"))
                .collect(),
        );
        document.relayout(80, 30, Theme::named("archpilot"));
        document.go_to_top();
        assert_eq!(document.top(), 0);
        document.scroll_lines(isize::MAX);
        assert!(document.is_following_tail());
        let count = document.total_lines();
        document.append_to_message(9_999, " with a streaming delta");
        assert!(document.total_lines() >= count);
        assert!(document.is_following_tail());
    }
}

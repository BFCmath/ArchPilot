use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Style};
use ratatui::widgets::Block;
use tui_textarea::{CursorMove, Input, TextArea, WrapMode};
use unicode_width::UnicodeWidthStr;

pub struct PromptEditor {
    area: TextArea<'static>,
    history: Vec<String>,
    history_index: Option<usize>,
    draft: String,
}

impl PromptEditor {
    #[must_use]
    pub fn new(history: Vec<String>) -> Self {
        let mut area = TextArea::default();
        area.set_wrap_mode(WrapMode::Word);
        area.set_max_histories(200);
        Self {
            area,
            history,
            history_index: None,
            draft: String::new(),
        }
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.area.lines().join("\n")
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.area.is_empty()
    }

    pub fn set(&mut self, value: &str) {
        self.area = TextArea::new(value.split('\n').map(str::to_owned).collect());
        self.area.set_wrap_mode(WrapMode::Word);
        self.area.set_max_histories(200);
        self.area.move_cursor(CursorMove::Bottom);
        self.area.move_cursor(CursorMove::End);
    }

    pub fn clear(&mut self) {
        self.set("");
    }

    pub fn replace_history(&mut self, history: Vec<String>) {
        self.history = history;
        self.history_index = None;
        self.draft.clear();
        self.clear();
    }

    pub fn submit(&mut self) -> Option<String> {
        let value = self.text();
        if value.trim().is_empty() {
            return None;
        }
        if self.history.last() != Some(&value) {
            self.history.push(value.clone());
        }
        self.history_index = None;
        self.draft.clear();
        self.clear();
        Some(value)
    }

    pub fn insert_newline(&mut self) {
        self.area.insert_newline();
    }
    pub fn paste(&mut self, value: &str) {
        self.area.insert_str(value);
    }

    pub fn input(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Up && self.area.cursor().0 == 0 && !self.history.is_empty() {
            self.history_previous();
            return;
        }
        let last_row = self.area.lines().len().saturating_sub(1);
        if key.code == KeyCode::Down
            && self.area.cursor().0 == last_row
            && self.history_index.is_some()
        {
            self.history_next();
            return;
        }
        self.history_index = None;
        self.area.input(Input::from(key));
    }

    fn history_previous(&mut self) {
        if self.history_index.is_none() {
            self.draft = self.text();
        }
        let index = self
            .history_index
            .map_or(self.history.len() - 1, |index| index.saturating_sub(1));
        self.history_index = Some(index);
        let value = self.history[index].clone();
        self.set(&value);
        self.history_index = Some(index);
    }

    fn history_next(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 < self.history.len() {
            self.history_index = Some(index + 1);
            let value = self.history[index + 1].clone();
            self.set(&value);
            self.history_index = Some(index + 1);
        } else {
            self.history_index = None;
            let value = self.draft.clone();
            self.set(&value);
        }
    }

    #[must_use]
    pub fn height(&self, width: u16) -> u16 {
        let width = usize::from(width.saturating_sub(4).max(1));
        let rows = self
            .area
            .lines()
            .iter()
            .map(|line| UnicodeWidthStr::width(line.as_str()).max(1).div_ceil(width))
            .sum::<usize>();
        u16::try_from(rows.saturating_add(2).clamp(3, 10)).unwrap_or(10)
    }

    #[must_use]
    pub fn textarea(&self) -> &TextArea<'static> {
        &self.area
    }

    pub fn set_block(&mut self, block: Block<'static>, text: Color, selection: Color) {
        self.area.set_block(block);
        self.area.set_style(Style::default().fg(text));
        self.area
            .set_selection_style(Style::default().bg(selection));
        self.area
            .set_cursor_style(Style::default().fg(text).bg(selection));
    }

    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let ((start_row, start_column), (end_row, end_column)) = self.area.selection_range()?;
        let mut value = String::new();
        for row in start_row..=end_row {
            let line = &self.area.lines()[row];
            let left = if row == start_row { start_column } else { 0 };
            let right = if row == end_row {
                end_column
            } else {
                line.chars().count()
            };
            value.extend(line.chars().skip(left).take(right.saturating_sub(left)));
            if row != end_row {
                value.push('\n');
            }
        }
        (!value.is_empty()).then_some(value)
    }

    pub fn cancel_selection(&mut self) {
        self.area.cancel_selection();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_round_trip_and_multiline_height() {
        let mut prompt = PromptEditor::new(vec!["first".to_owned()]);
        prompt.input(KeyEvent::new(
            KeyCode::Up,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(prompt.text(), "first");
        prompt.set("a\nb\nc");
        assert!(prompt.height(20) >= 5);
    }

    #[test]
    fn unicode_and_graphemes_survive_editing() {
        let mut prompt = PromptEditor::new(Vec::new());
        prompt.set("架构 👨‍👩‍👧‍👦 café");
        assert_eq!(prompt.text(), "架构 👨‍👩‍👧‍👦 café");
        assert!(prompt.height(12) >= 3);
    }
}

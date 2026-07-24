use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};

use crate::keymap::HELP;
use crate::model::{DialogItem, DialogKind, DialogState};
use crate::theme::Theme;

#[derive(Debug, Clone)]
pub enum DialogOutcome {
    None,
    Close,
    Selected(DialogKind, String),
}

pub fn handle_key(dialog: &mut DialogState, key: KeyEvent) -> DialogOutcome {
    let count = dialog.filtered().len();
    match key.code {
        KeyCode::Esc => DialogOutcome::Close,
        KeyCode::Up => {
            dialog.selected = dialog.selected.saturating_sub(1);
            DialogOutcome::None
        }
        KeyCode::Down => {
            dialog.selected = (dialog.selected + 1).min(count.saturating_sub(1));
            DialogOutcome::None
        }
        KeyCode::PageUp => {
            dialog.selected = dialog.selected.saturating_sub(8);
            DialogOutcome::None
        }
        KeyCode::PageDown => {
            dialog.selected = (dialog.selected + 8).min(count.saturating_sub(1));
            DialogOutcome::None
        }
        KeyCode::Home => {
            dialog.selected = 0;
            DialogOutcome::None
        }
        KeyCode::End => {
            dialog.selected = count.saturating_sub(1);
            DialogOutcome::None
        }
        KeyCode::Backspace => {
            dialog.query.pop();
            dialog.selected = 0;
            DialogOutcome::None
        }
        KeyCode::Char(character)
            if !key
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL) =>
        {
            dialog.query.push(character);
            dialog.selected = 0;
            DialogOutcome::None
        }
        KeyCode::Enter => dialog
            .filtered()
            .get(dialog.selected)
            .map_or(DialogOutcome::None, |item| {
                DialogOutcome::Selected(dialog.kind, item.id.clone())
            }),
        _ => DialogOutcome::None,
    }
}

#[must_use]
pub fn help() -> DialogState {
    state(
        DialogKind::Help,
        "Help & keybindings",
        HELP.iter()
            .map(|(key, description)| DialogItem {
                id: (*key).to_owned(),
                title: (*key).to_owned(),
                description: (*description).to_owned(),
            })
            .collect(),
    )
}

#[must_use]
pub fn palette() -> DialogState {
    let commands = command_items();
    state(DialogKind::Palette, "Commands", commands)
}

#[must_use]
pub fn command_items() -> Vec<DialogItem> {
    let commands = [
        ("/summary", "Repository architecture summary"),
        ("/components", "List architecture components"),
        ("/risks", "Show health findings"),
        ("/risk", "Open ranked risks and usage guidance"),
        ("/risk ", "Inspect a risk by number, name, or ID"),
        ("/impact ", "Analyze a feature/change intent"),
        ("/blast ", "Trace forward and reverse dependencies"),
        ("/methods", "List indexed semantic methods"),
        ("/methods ", "Search qualified method identities"),
        ("/definitions ", "Inspect recorded LSP definitions"),
        ("/references ", "Inspect recorded LSP references"),
        ("/callpath ", "Find a grounded semantic call path"),
        ("/hierarchy", "Inspect inheritance and implementation"),
        ("/packages", "Inspect package dependencies"),
        ("/provenance", "Inspect relation provenance and call sites"),
        ("/diagnostics", "Inspect LSP and degradation diagnostics"),
        ("/abstraction", "Inspect validated component abstraction"),
        ("/enrich", "Authorize one validated component abstraction"),
        ("/evidence", "Inspect current evidence"),
        ("/evidence all", "Browse the complete evidence index"),
        ("/json", "Show formatted architecture snapshot"),
        ("/json raw", "Show machine-copyable raw JSON"),
        ("/graph", "Open the local graph in your browser"),
        ("/refresh", "Incremental architecture refresh"),
        ("/refresh full", "Full architecture refresh"),
        ("/refresh_status", "Show freshness and refresh state"),
        ("/model", "Choose model"),
        ("/sessions", "Switch durable session"),
        ("/cancel", "Cancel active response"),
        ("/exit", "Exit ArchPilot"),
    ];
    commands
        .into_iter()
        .map(|(id, description)| DialogItem {
            id: id.to_owned(),
            title: id.to_owned(),
            description: description.to_owned(),
        })
        .collect()
}

#[must_use]
pub fn state(kind: DialogKind, title: &str, items: Vec<DialogItem>) -> DialogState {
    DialogState {
        kind,
        title: title.to_owned(),
        query: String::new(),
        items,
        selected: 0,
    }
}

pub fn render(frame: &mut Frame<'_>, dialog: &DialogState, theme: Theme) -> Rect {
    let area = centered(
        frame.area(),
        Constraint::Percentage(68),
        Constraint::Percentage(70),
    );
    frame.render_widget(Clear, area);
    let block = Block::default()
        .title(Line::from(vec![
            Span::styled(" ", Style::default()),
            Span::styled(
                &dialog.title,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ]))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.elevated).fg(theme.text));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);
    frame.render_widget(
        Paragraph::new(format!("  {}", dialog.query)).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(Style::default().fg(theme.border)),
        ),
        chunks[0],
    );
    let filtered = dialog.filtered();
    let items = filtered
        .iter()
        .map(|item| {
            ListItem::new(vec![
                Line::styled(
                    format!("  {}", item.title),
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
                Line::styled(
                    format!("  {}", item.description),
                    Style::default().fg(theme.muted),
                ),
            ])
        })
        .collect::<Vec<_>>();
    let mut list_state = ListState::default().with_selected(
        (!items.is_empty()).then_some(dialog.selected.min(items.len().saturating_sub(1))),
    );
    frame.render_stateful_widget(
        List::new(items)
            .highlight_style(Style::default().bg(theme.selection).fg(theme.text))
            .highlight_symbol("› "),
        chunks[1],
        &mut list_state,
    );
    frame.render_widget(
        Paragraph::new(" ↑↓ navigate   Enter select   Esc close ")
            .alignment(Alignment::Right)
            .style(Style::default().fg(theme.muted)),
        chunks[2],
    );
    area
}

fn centered(area: Rect, horizontal: Constraint, vertical: Constraint) -> Rect {
    let [area] = Layout::horizontal([horizontal])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([vertical]).flex(Flex::Center).areas(area);
    area
}

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Palette,
    Help,
    ToggleSidebar,
    ToggleScrollbar,
    Sessions,
    Models,
    Theme,
    Evidence,
    Graph,
    Diagnostics,
    Queue,
    CopyMessage,
    CopyTranscript,
    PageUp,
    PageDown,
    HalfPageUp,
    HalfPageDown,
    LineUp,
    LineDown,
    First,
    Last,
    PreviousMessage,
    NextMessage,
}

pub const LEADER: KeyEvent = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);

#[must_use]
pub fn global(key: KeyEvent) -> Option<Action> {
    let modifiers = key.modifiers;
    match key.code {
        KeyCode::Char('p') if modifiers == KeyModifiers::CONTROL => Some(Action::Palette),
        KeyCode::PageUp => Some(Action::PageUp),
        KeyCode::PageDown => Some(Action::PageDown),
        KeyCode::Char('b') if modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT => {
            Some(Action::PageUp)
        }
        KeyCode::Char('f') if modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT => {
            Some(Action::PageDown)
        }
        KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT => {
            Some(Action::HalfPageUp)
        }
        KeyCode::Char('d') if modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT => {
            Some(Action::HalfPageDown)
        }
        KeyCode::Char('y') if modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT => {
            Some(Action::LineUp)
        }
        KeyCode::Char('e') if modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT => {
            Some(Action::LineDown)
        }
        KeyCode::Char('g') if modifiers == KeyModifiers::CONTROL => Some(Action::First),
        KeyCode::Char('g') if modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT => {
            Some(Action::Last)
        }
        KeyCode::Up if modifiers == KeyModifiers::ALT => Some(Action::PreviousMessage),
        KeyCode::Down if modifiers == KeyModifiers::ALT => Some(Action::NextMessage),
        _ => None,
    }
}

#[must_use]
pub fn after_leader(key: KeyEvent) -> Option<Action> {
    match key.code {
        KeyCode::Char('b') => Some(Action::ToggleSidebar),
        KeyCode::Char('r') => Some(Action::ToggleScrollbar),
        KeyCode::Char('l') => Some(Action::Sessions),
        KeyCode::Char('m') => Some(Action::Models),
        KeyCode::Char('t') => Some(Action::Theme),
        KeyCode::Char('y') => Some(Action::CopyMessage),
        KeyCode::Char('x') => Some(Action::CopyTranscript),
        KeyCode::Char('e') => Some(Action::Evidence),
        KeyCode::Char('g') => Some(Action::Graph),
        KeyCode::Char('s') => Some(Action::Diagnostics),
        KeyCode::Char('q') => Some(Action::Queue),
        KeyCode::Char('?') => Some(Action::Help),
        _ => None,
    }
}

pub const HELP: &[(&str, &str)] = &[
    ("Ctrl+P", "Command palette"),
    ("Ctrl+X B", "Toggle sidebar"),
    ("Ctrl+X R", "Toggle scrollbar"),
    ("Ctrl+X L", "Sessions"),
    ("Ctrl+X M", "Models"),
    ("Ctrl+X T", "Theme"),
    ("Ctrl+X Y", "Copy last assistant message"),
    ("Ctrl+X X", "Copy transcript"),
    ("PgUp / PgDn", "Scroll transcript"),
    ("Ctrl+Alt+Y / E", "Scroll one line"),
    ("Ctrl+Alt+U / D", "Scroll quarter page"),
    ("Ctrl+G / Ctrl+Alt+G", "First / last message"),
    ("Home / End", "First / last message when prompt is empty"),
    ("Alt+↑ / Alt+↓", "Previous / next message"),
    ("Shift+Enter / Ctrl+J", "Prompt newline"),
    ("Escape", "Close dialog or cancel response"),
];

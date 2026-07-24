use crate::keymap::Action;
use crate::model::AppState;
use crate::theme::SidebarMode;

pub fn apply_action(app: &mut AppState, action: Action) -> bool {
    match action {
        Action::ToggleSidebar => {
            app.preferences.sidebar = match app.preferences.sidebar {
                SidebarMode::Hidden => SidebarMode::Auto,
                _ => SidebarMode::Hidden,
            }
        }
        Action::ToggleScrollbar => app.preferences.scrollbar = !app.preferences.scrollbar,
        Action::PageUp => app.transcript.page_up(),
        Action::PageDown => app.transcript.page_down(),
        Action::HalfPageUp => app.transcript.half_page_up(),
        Action::HalfPageDown => app.transcript.half_page_down(),
        Action::LineUp => app.transcript.scroll_lines(-1),
        Action::LineDown => app.transcript.scroll_lines(1),
        Action::First => app.transcript.go_to_top(),
        Action::Last => app.transcript.go_to_bottom(),
        Action::PreviousMessage => app.transcript.previous_message(),
        Action::NextMessage => app.transcript.next_message(),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use crate::model::{MessageKind, ViewMessage};
    use crate::transcript::TranscriptDocument;
    use chrono::Utc;

    #[test]
    fn navigation_disables_sticky_tail() {
        let mut document = TranscriptDocument::new(
            (0..50)
                .map(|id| ViewMessage {
                    id,
                    kind: MessageKind::Assistant,
                    content: "line".repeat(4),
                    status: "complete".to_owned(),
                    created_at: Utc::now(),
                })
                .collect(),
        );
        document.relayout(20, 5, crate::theme::Theme::named("archpilot"));
        document.page_up();
        assert!(!document.is_following_tail());
    }
}

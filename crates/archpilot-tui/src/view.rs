use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, Gauge, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};

use crate::dialog;
use crate::model::AppState;
use crate::theme::SidebarMode;
use crate::transcript::TranscriptWidget;

pub fn draw(frame: &mut Frame<'_>, app: &mut AppState) {
    let theme = app.theme;
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.background).fg(theme.text)),
        frame.area(),
    );
    let prompt_height = app.prompt.height(frame.area().width.saturating_sub(4));
    let vertical = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(3),
        Constraint::Length(prompt_height),
        Constraint::Length(1),
    ])
    .split(frame.area());
    render_header(frame, vertical[0], app);

    let show_sidebar = match app.preferences.sidebar {
        SidebarMode::Hidden => false,
        SidebarMode::Visible => true,
        SidebarMode::Auto => frame.area().width >= 120,
    };
    let main = if show_sidebar && frame.area().width >= 82 {
        let sections =
            Layout::horizontal([Constraint::Min(40), Constraint::Length(42)]).split(vertical[1]);
        render_sidebar(frame, sections[1], app);
        sections[0]
    } else {
        vertical[1]
    };
    let transcript = main.inner(Margin {
        horizontal: 2,
        vertical: 0,
    });
    app.transcript_area = transcript;
    app.transcript
        .relayout(transcript.width, transcript.height, theme);
    frame.render_widget(
        TranscriptWidget {
            document: &app.transcript,
            theme,
        },
        transcript,
    );
    if app.preferences.scrollbar && app.transcript.total_lines() > app.transcript.viewport_height()
    {
        let mut state = ScrollbarState::new(app.transcript.total_lines())
            .position(app.transcript.top())
            .viewport_content_length(app.transcript.viewport_height());
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .thumb_style(Style::default().fg(theme.muted))
                .track_style(Style::default().fg(theme.border)),
            main,
            &mut state,
        );
    }
    render_prompt(frame, vertical[2], app);
    render_slash_completion(frame, vertical[2], app);
    render_footer(frame, vertical[3], app);
    if show_sidebar && frame.area().width < 82 {
        render_sidebar_overlay(frame, app);
    }
    if let Some(dialog) = &app.dialog {
        app.dialog_area = dialog::render(frame, dialog, theme);
    } else {
        app.dialog_area = Rect::default();
    }
    if let Some(toast) = &app.toast {
        render_toast(frame, toast.text.as_str(), toast.error, theme);
    }
}

fn render_slash_completion(frame: &mut Frame<'_>, prompt_area: Rect, app: &AppState) {
    let value = app.prompt.text();
    if !value.starts_with('/') || value.contains('\n') || app.dialog.is_some() {
        return;
    }
    let matches = dialog::command_items()
        .into_iter()
        .filter(|item| item.id.starts_with(&value))
        .take(6)
        .collect::<Vec<_>>();
    if matches.is_empty() || matches.iter().any(|item| item.id == value) {
        return;
    }
    let height = u16::try_from(matches.len()).unwrap_or(6).saturating_add(2);
    let width = prompt_area.width.min(54);
    let area = Rect::new(
        prompt_area.x,
        prompt_area.y.saturating_sub(height),
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let lines = matches
        .into_iter()
        .map(|item| {
            Line::from(vec![
                Span::styled(
                    format!(" {:<18}", item.id),
                    Style::default()
                        .fg(app.theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(item.description, Style::default().fg(app.theme.muted)),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(" Tab to complete ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(app.theme.border))
                .style(Style::default().bg(app.theme.elevated)),
        ),
        area,
    );
}

fn render_header(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let root = app
        .root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repository");
    let model = if app.offline {
        "offline"
    } else {
        app.model.as_deref().unwrap_or("no model")
    };
    let operation = if app.busy { " ● working" } else { "" };
    let head = app
        .git_head
        .as_deref()
        .map(|value| value.get(..value.len().min(8)).unwrap_or(value))
        .unwrap_or("no-git");
    let line = Line::from(vec![
        Span::styled(
            " ARCHPILOT ",
            Style::default()
                .bg(app.theme.accent)
                .fg(app.theme.background)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {root}"),
            Style::default()
                .fg(app.theme.text)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  {head}  {model}  {:?}  {:.0}%{operation}",
                app.freshness,
                app.snapshot.health.overall_score * 100.0
            ),
            Style::default().fg(app.theme.muted),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(line).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(Style::default().fg(app.theme.border)),
        ),
        area,
    );
}

fn render_prompt(frame: &mut Frame<'_>, area: Rect, app: &mut AppState) {
    let border = if app.busy {
        app.theme.warning
    } else {
        app.theme.accent
    };
    app.prompt.set_block(
        Block::default()
            .title(" Prompt ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border))
            .style(Style::default().bg(app.theme.panel).fg(app.theme.text)),
        app.theme.text,
        app.theme.selection,
    );
    frame.render_widget(app.prompt.textarea(), area);
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let unread = if app.transcript.unread() > 0 {
        format!("  ↓ {} new", app.transcript.unread())
    } else if !app.transcript.is_following_tail() {
        "  ↑ history".to_owned()
    } else {
        String::new()
    };
    let queue = if app.queued.is_empty() {
        String::new()
    } else {
        format!("  queue:{}", app.queued.len())
    };
    let status = format!(" {}{unread}{queue}", app.status);
    frame.render_widget(
        Paragraph::new(status).style(Style::default().bg(app.theme.panel).fg(app.theme.muted)),
        area,
    );
    frame.render_widget(
        Paragraph::new("Ctrl+P commands  Ctrl+X leader  PgUp/PgDn scroll ")
            .alignment(Alignment::Right)
            .style(Style::default().bg(app.theme.panel).fg(app.theme.muted)),
        area,
    );
}

fn render_sidebar(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });
    frame.render_widget(
        Block::default()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(app.theme.border))
            .style(Style::default().bg(app.theme.panel)),
        area,
    );
    let chunks = Layout::new(
        Direction::Vertical,
        [
            Constraint::Length(5),
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(5),
        ],
    )
    .split(inner);
    let title = vec![
        Line::styled(
            &app.session.title,
            Style::default()
                .fg(app.theme.text)
                .add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            short_id(&app.session.id),
            Style::default().fg(app.theme.muted),
        ),
        Line::styled(
            format!(
                "{} files · {} symbols",
                app.snapshot.files.len(),
                app.snapshot.symbols.len()
            ),
            Style::default().fg(app.theme.muted),
        ),
    ];
    frame.render_widget(Paragraph::new(title), chunks[0]);
    frame.render_widget(
        Gauge::default()
            .ratio(app.snapshot.health.overall_score.clamp(0.0, 1.0))
            .label(format!(
                "health {:.0}%",
                app.snapshot.health.overall_score * 100.0
            ))
            .gauge_style(
                Style::default()
                    .fg(app.theme.success)
                    .bg(app.theme.elevated),
            ),
        chunks[1],
    );
    let selected = format!(
        "Selection\n component  {}\n risk       {}\n evidence   {}",
        short_option(app.selection.component.as_deref()),
        short_option(app.selection.risk.as_deref()),
        app.selection.evidence_set.len()
    );
    frame.render_widget(
        Paragraph::new(selected)
            .style(Style::default().fg(app.theme.muted))
            .wrap(ratatui::widgets::Wrap { trim: false }),
        chunks[2],
    );
    let degraded = if app.snapshot.health.degraded_checks.is_empty() {
        "none".to_owned()
    } else {
        app.snapshot.health.degraded_checks.join(", ")
    };
    frame.render_widget(
        Paragraph::new(format!(
            "Components  {}\nFindings    {}\nDegraded    {degraded}",
            app.snapshot.components.len(),
            app.snapshot.health.findings.len()
        ))
        .style(Style::default().fg(app.theme.muted))
        .wrap(ratatui::widgets::Wrap { trim: true }),
        chunks[3],
    );
}

fn render_sidebar_overlay(frame: &mut Frame<'_>, app: &AppState) {
    let width = frame.area().width.min(42);
    let area = Rect::new(
        frame.area().right().saturating_sub(width),
        2,
        width,
        frame.area().height.saturating_sub(3),
    );
    frame.render_widget(Clear, area);
    render_sidebar(frame, area, app);
}

fn render_toast(frame: &mut Frame<'_>, text: &str, error: bool, theme: crate::theme::Theme) {
    let width = u16::try_from(text.chars().count())
        .unwrap_or(60)
        .saturating_add(4)
        .min(frame.area().width.saturating_sub(4));
    let area = Rect::new(
        frame.area().right().saturating_sub(width + 2),
        frame.area().bottom().saturating_sub(5),
        width,
        3,
    );
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(text).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(if error { theme.error } else { theme.success }))
                .style(Style::default().bg(theme.elevated).fg(theme.text)),
        ),
        area,
    );
}

fn short_id(value: &str) -> &str {
    value.get(..value.len().min(20)).unwrap_or(value)
}
fn short_option(value: Option<&str>) -> &str {
    value.map(short_id).unwrap_or("—")
}

#[allow(dead_code)]
fn _path_name(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repository")
}

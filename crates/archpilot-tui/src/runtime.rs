use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::io::{Error as IoError, ErrorKind as IoErrorKind};
use std::path::Path;
use std::process::Command as ProcessCommand;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use archpilot_agent::{
    AbstractionValidation, AgentIntent, AgentReply, ArchitectureAgent, Command, apply_validated_abstraction,
};
use archpilot_analysis::{AnalysisOptions, Analyzer, ArtifactStore};
use archpilot_core::{
    AbstractionMetadata, AnalysisDiagnostic, EnrichmentPolicy, Freshness, Severity,
};
use archpilot_provider::{
    ChatMessage, HttpProvider, ModelEvent, ProviderAdapter, Role, available_providers, catalog,
};
use archpilot_session::{MessageRecord, SessionRecord, SessionStore};
use chrono::Utc;
use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use futures_util::StreamExt;
use tokio::sync::mpsc;

use crate::ChatOptions;
use crate::clipboard::{ClipboardBackend, SystemClipboard};
use crate::dialog::{self, DialogOutcome};
use crate::keymap::{self, Action};
use crate::model::{AppState, DialogItem, DialogKind, MessageKind, RuntimeEvent, ViewMessage};
use crate::prompt::PromptEditor;
use crate::reducer;
use crate::terminal::TerminalGuard;
use crate::theme::{Theme, TuiPreferences};
use crate::transcript::TranscriptDocument;
use crate::view;

pub async fn run(options: ChatOptions) -> Result<()> {
    let root = options
        .repository
        .canonicalize()
        .context("canonicalize repository")?;
    let mut terminal = TerminalGuard::enter()?;
    terminal
        .terminal()
        .draw(|frame| render_loading(frame, "Loading architecture knowledge…"))?;
    let artifacts = ArtifactStore::new(&root);
    let loaded = artifacts.load().context("load architecture knowledge")?;
    let current_analysis_options = AnalysisOptions {
        full: false,
        max_file_bytes: options.max_file_bytes,
        allow_unsandboxed_lsp: options.allow_unsandboxed_lsp,
    };
    let (snapshot, freshness, git_head) = if let Some(loaded) = loaded {
        let freshness =
            if loaded.manifest.config_hash == current_analysis_options.configuration_hash() {
                loaded.freshness
            } else {
                Freshness::Incompatible
            };
        (loaded.snapshot, freshness, loaded.manifest.git_head)
    } else {
        terminal
            .terminal()
            .draw(|frame| render_loading(frame, "Analyzing repository for the first time…"))?;
        let analyzer = Analyzer::new(&root)?;
        let (mut snapshot, manifest) = analyzer.analyze(
            &AnalysisOptions {
                full: true,
                max_file_bytes: options.max_file_bytes,
                allow_unsandboxed_lsp: options.allow_unsandboxed_lsp,
            },
            |_| {},
        )?;
        maybe_apply_architecture_abstraction(
            &mut snapshot,
            &root,
            options.model.as_deref(),
            options.enrichment,
            options.offline,
        )
        .await;
        artifacts.persist(&snapshot, &manifest)?;
        (snapshot, Freshness::Fresh, manifest.git_head)
    };

    let store = SessionStore::open_default().context("open durable session store")?;
    let session = select_session(&store, &snapshot.repository_id, &root, &options)?;
    let recovered = store.recover_pending(&session.id)?;
    let records = store.messages(&session.id)?;
    let history = records
        .iter()
        .filter(|message| message.role == "user" && message.status != "queued")
        .map(|message| message.content.clone())
        .collect();
    let queued = recovered
        .into_iter()
        .map(|(id, content)| (content, id))
        .collect::<VecDeque<_>>();
    let preferences = store
        .preference::<TuiPreferences>("tui")?
        .unwrap_or_default();
    let theme = Theme::named(&preferences.theme);
    let messages = records.into_iter().map(view_message).collect();
    let model = options.model.clone().or_else(|| session.model.clone());
    let selection = session.selection.clone();
    let mut app = AppState {
        root,
        snapshot,
        freshness,
        git_head,
        session,
        transcript: TranscriptDocument::new(messages),
        prompt: PromptEditor::new(history),
        model,
        offline: options.offline,
        max_file_bytes: options.max_file_bytes,
        allow_unsandboxed_lsp: options.allow_unsandboxed_lsp,
        enrichment: options.enrichment,
        busy: false,
        active_message_id: None,
        operation: 0,
        active_task: None,
        queued,
        selection,
        status: "Ready".to_owned(),
        preferences,
        theme,
        dialog: None,
        toast: None,
        leader_pending: false,
        exit_armed: false,
        should_exit: false,
        transcript_area: ratatui::layout::Rect::default(),
        dialog_area: ratatui::layout::Rect::default(),
    };
    let mut events = EventStream::new();
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    let mut clipboard: Box<dyn ClipboardBackend> = Box::new(SystemClipboard);

    while !app.should_exit {
        app.expire_toast();
        terminal
            .terminal()
            .draw(|frame| view::draw(frame, &mut app))?;
        tokio::select! {
            terminal_event = events.next() => {
                if let Some(Ok(event)) = terminal_event {
                    handle_terminal_event(event, &mut app, &store, clipboard.as_mut(), &runtime_tx).await?;
                }
            }
            Some(event) = runtime_rx.recv() => handle_runtime_event(event, &mut app, &store, &runtime_tx).await?,
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        if !app.busy {
            if let Some((prompt, id)) = app.queued.pop_front() {
                store.update_message(id, &prompt, "complete")?;
                process_prompt(prompt, &mut app, &store, &runtime_tx).await?;
            }
        }
    }
    store.set_preference("tui", &app.preferences)?;
    Ok(())
}

fn render_loading(frame: &mut ratatui::Frame<'_>, text: &str) {
    use ratatui::layout::{Alignment, Constraint, Flex, Layout};
    use ratatui::style::{Modifier, Style};
    use ratatui::widgets::{Block, Borders, Paragraph};
    let [area] = Layout::horizontal([Constraint::Percentage(70)])
        .flex(Flex::Center)
        .areas(frame.area());
    let [area] = Layout::vertical([Constraint::Length(5)])
        .flex(Flex::Center)
        .areas(area);
    frame.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .style(Style::default().add_modifier(Modifier::BOLD))
            .block(Block::default().title(" ArchPilot ").borders(Borders::ALL)),
        area,
    );
}

async fn handle_terminal_event(
    event: Event,
    app: &mut AppState,
    store: &SessionStore,
    clipboard: &mut dyn ClipboardBackend,
    runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>,
) -> Result<()> {
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press || key.kind == KeyEventKind::Repeat => {
            handle_key(key, app, store, clipboard, runtime_tx).await
        }
        Event::Mouse(mouse) => {
            if let Some(dialog) = &mut app.dialog {
                let count = dialog.filtered().len();
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        dialog.selected = dialog.selected.saturating_sub(3);
                    }
                    MouseEventKind::ScrollDown => {
                        dialog.selected = (dialog.selected + 3).min(count.saturating_sub(1));
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if app
                            .dialog_area
                            .contains(ratatui::layout::Position::new(mouse.column, mouse.row)) =>
                    {
                        let list_start = app.dialog_area.y.saturating_add(4);
                        if mouse.row >= list_start {
                            let index = usize::from(mouse.row - list_start) / 2;
                            dialog.selected = index.min(count.saturating_sub(1));
                        }
                    }
                    _ => {}
                }
                return Ok(());
            }
            let in_transcript = app
                .transcript_area
                .contains(ratatui::layout::Position::new(mouse.column, mouse.row));
            if in_transcript {
                match mouse.kind {
                    MouseEventKind::ScrollUp => app
                        .transcript
                        .scroll_lines(-isize::try_from(app.preferences.scroll_speed).unwrap_or(3)),
                    MouseEventKind::ScrollDown => app
                        .transcript
                        .scroll_lines(isize::try_from(app.preferences.scroll_speed).unwrap_or(3)),
                    MouseEventKind::Down(MouseButton::Left) => {
                        app.transcript
                            .begin_selection(app.transcript_area, mouse.column, mouse.row)
                    }
                    MouseEventKind::Drag(MouseButton::Left) => app.transcript.extend_selection(
                        app.transcript_area,
                        mouse.column,
                        mouse.row,
                    ),
                    MouseEventKind::Up(MouseButton::Left) => {
                        app.transcript.extend_selection(
                            app.transcript_area,
                            mouse.column,
                            mouse.row,
                        );
                        app.transcript.finish_selection();
                        if app.preferences.copy_on_select {
                            copy_selection(app, clipboard);
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        Event::Paste(value) => {
            app.prompt.paste(&value);
            Ok(())
        }
        Event::Resize(_, _) => Ok(()),
        _ => Ok(()),
    }
}

async fn handle_key(
    key: KeyEvent,
    app: &mut AppState,
    store: &SessionStore,
    clipboard: &mut dyn ClipboardBackend,
    runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>,
) -> Result<()> {
    if let Some(dialog) = &mut app.dialog {
        let outcome = dialog::handle_key(dialog, key);
        return handle_dialog_outcome(outcome, app, store).await;
    }
    if key == keymap::LEADER {
        app.leader_pending = true;
        app.status = "Leader: b sidebar · l sessions · m models · t theme · y copy · x transcript"
            .to_owned();
        return Ok(());
    }
    if app.leader_pending {
        app.leader_pending = false;
        if let Some(action) = keymap::after_leader(key) {
            return handle_action(action, app, store, clipboard).await;
        }
        app.status = "Unknown leader key".to_owned();
        return Ok(());
    }
    if let Some(action) = keymap::global(key) {
        return handle_action(action, app, store, clipboard).await;
    }
    if app.prompt.is_empty() && matches!(key.code, KeyCode::Home | KeyCode::End) {
        if key.code == KeyCode::Home {
            app.transcript.go_to_top();
        } else {
            app.transcript.go_to_bottom();
        }
        return Ok(());
    }
    if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c') {
        if app.transcript.has_selection() {
            copy_selection(app, clipboard);
            return Ok(());
        }
        if let Some(value) = app.prompt.selected_text() {
            copy_value(app, clipboard, &value);
            app.prompt.cancel_selection();
            return Ok(());
        }
        if app.busy {
            cancel(app, store)?;
            return Ok(());
        }
        if !app.prompt.is_empty() {
            app.prompt.clear();
            return Ok(());
        }
        app.should_exit = true;
        return Ok(());
    }
    match key.code {
        KeyCode::Tab if app.prompt.text().starts_with('/') => {
            let value = app.prompt.text();
            if let Some(item) = dialog::command_items()
                .into_iter()
                .find(|item| item.id.starts_with(&value))
            {
                app.prompt.set(&item.id);
            }
        }
        KeyCode::Esc => {
            if app.transcript.has_selection() {
                app.transcript.clear_selection();
                app.exit_armed = false;
            } else if app.busy {
                cancel(app, store)?;
                app.exit_armed = false;
            } else if app.exit_armed {
                app.should_exit = true;
            } else {
                app.exit_armed = true;
                app.status = "Press Escape again to exit".to_owned();
            }
        }
        KeyCode::Enter
            if key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL) =>
        {
            app.prompt.insert_newline()
        }
        KeyCode::Enter => {
            if let Some(value) = app.prompt.submit() {
                app.transcript.go_to_bottom();
                app.exit_armed = false;
                if app.busy && !bypasses_prompt_queue(&value) {
                    let id = store.append_message(&app.session.id, "user", &value, "queued")?;
                    app.push_message(ViewMessage {
                        id,
                        kind: MessageKind::User,
                        content: value.clone(),
                        status: "queued".to_owned(),
                        created_at: Utc::now(),
                    });
                    app.queued.push_back((value, id));
                    app.notify("Prompt queued", false);
                } else {
                    let id = store.append_message(&app.session.id, "user", &value, "complete")?;
                    app.push_message(ViewMessage {
                        id,
                        kind: MessageKind::User,
                        content: value.clone(),
                        status: "complete".to_owned(),
                        created_at: Utc::now(),
                    });
                    process_prompt(value, app, store, runtime_tx).await?;
                }
            }
        }
        KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL => app.prompt.insert_newline(),
        _ => {
            app.prompt.input(key);
            app.exit_armed = false;
        }
    }
    Ok(())
}

async fn handle_action(
    action: Action,
    app: &mut AppState,
    store: &SessionStore,
    clipboard: &mut dyn ClipboardBackend,
) -> Result<()> {
    if reducer::apply_action(app, action) {
        if matches!(action, Action::ToggleSidebar | Action::ToggleScrollbar) {
            store.set_preference("tui", &app.preferences)?;
        }
        return Ok(());
    }
    match action {
        Action::Palette => app.dialog = Some(dialog::palette()),
        Action::Help => app.dialog = Some(dialog::help()),
        Action::Sessions => open_sessions(app, store)?,
        Action::Models => open_models(app),
        Action::Theme => {
            app.dialog = Some(dialog::state(
                DialogKind::Theme,
                "Theme",
                vec![
                    item("archpilot", "ArchPilot dark", "Dark high-contrast theme"),
                    item("light", "Light", "Light terminal theme"),
                ],
            ))
        }
        Action::Evidence => open_evidence(app),
        Action::Graph => open_graph(app),
        Action::Diagnostics => open_diagnostics(app),
        Action::Queue => open_queue(app),
        Action::CopyMessage => {
            if let Some(value) = app.transcript.last_assistant_text().map(str::to_owned) {
                copy_value(app, clipboard, &value);
            } else {
                app.notify("No assistant message to copy", true);
            }
        }
        Action::CopyTranscript => {
            let value = app.transcript.complete_text();
            copy_value(app, clipboard, &value);
        }
        _ => {}
    }
    Ok(())
}

async fn handle_dialog_outcome(
    outcome: DialogOutcome,
    app: &mut AppState,
    store: &SessionStore,
) -> Result<()> {
    match outcome {
        DialogOutcome::None => {}
        DialogOutcome::Close => app.dialog = None,
        DialogOutcome::Selected(kind, id) => {
            app.dialog = None;
            match kind {
                DialogKind::Palette => app.prompt.set(&id),
                DialogKind::Sessions if app.busy => {
                    app.notify(
                        "Cancel the active operation before switching sessions",
                        true,
                    );
                    open_sessions(app, store)?;
                }
                DialogKind::Sessions => switch_session(app, store, &id)?,
                DialogKind::Models if app.busy => {
                    app.notify("Cancel the active operation before changing models", true);
                    open_models(app);
                }
                DialogKind::Models => {
                    if let Err(error) = set_model(app, store, &id) {
                        app.notify(error.to_string(), true);
                        open_models(app);
                    }
                }
                DialogKind::Theme => {
                    app.preferences.theme = id;
                    app.theme = Theme::named(&app.preferences.theme);
                    store.set_preference("tui", &app.preferences)?;
                }
                DialogKind::Graph => {
                    if let Some(component) =
                        app.snapshot.components.iter().find(|item| item.id == id)
                    {
                        app.selection.component = Some(component.id.clone());
                        app.selection.file = None;
                        store.save_selection(&app.session.id, &app.selection)?;
                        let details = format!(
                            "## {}\n\n- Responsibility: {}\n- Files: {}\n- Symbols: {}\n- Dependencies: {}\n- Dependents: {}\n- Component ID: `{}`",
                            component.name,
                            component.responsibility,
                            component.file_ids.len(),
                            component.symbol_ids.len(),
                            labels_for_ids(&app.snapshot, &component.dependencies),
                            labels_for_ids(&app.snapshot, &component.dependents),
                            component.id,
                        );
                        append_assistant(app, store, &details, "complete")?;
                    }
                }
                DialogKind::Evidence => {
                    if let Some(evidence) = app.snapshot.evidence.iter().find(|item| item.id == id)
                    {
                        app.selection.evidence_set = vec![evidence.id.clone()];
                        store.save_selection(&app.session.id, &app.selection)?;
                        let location = evidence.span.as_ref().map_or_else(
                            || evidence.path.clone(),
                            |span| {
                                format!(
                                    "{}:{}:{}",
                                    evidence.path, span.start_line, span.start_column
                                )
                            },
                        );
                        let details = format!(
                            "## Evidence\n\n- Location: `{location}`\n- Summary: {}\n- Provenance: `{:?}`\n- Evidence ID: `{}`",
                            evidence.summary, evidence.provenance, evidence.id,
                        );
                        append_assistant(app, store, &details, "complete")?;
                    }
                }
                DialogKind::Diagnostics => {
                    if let Ok(index) = id.parse::<usize>() {
                        if let Some(diagnostic) = app.snapshot.diagnostics.get(index) {
                            let location = diagnostic.path.as_deref().unwrap_or("repository-wide");
                            let details = format!(
                                "## Diagnostic\n\n- Location: `{location}`\n- Severity: `{:?}`\n- Source: `{}`\n- Message: {}",
                                diagnostic.severity, diagnostic.source, diagnostic.message,
                            );
                            append_assistant(app, store, &details, "complete")?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

async fn process_prompt(
    input: String,
    app: &mut AppState,
    store: &SessionStore,
    runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>,
) -> Result<()> {
    let intent = ArchitectureAgent::classify(&input, &app.selection);
    match intent {
        AgentIntent::CommandError(error) => {
            append_assistant(app, store, &format!("**Command error:** {error}"), "error")?;
            app.notify(error, true);
        }
        AgentIntent::Command(Command::Exit) => app.should_exit = true,
        AgentIntent::Command(Command::Cancel) => cancel(app, store)?,
        AgentIntent::Command(Command::Refresh { .. }) if app.busy => {
            let message = "Cancel the active operation before refreshing.";
            append_assistant(app, store, message, "error")?;
            app.notify(message, true);
        }
        AgentIntent::Command(Command::Sessions | Command::Model(_) | Command::Enrich)
            if app.busy =>
        {
            let message = "Cancel the active operation before changing sessions or models.";
            append_assistant(app, store, message, "error")?;
            app.notify(message, true);
        }
        AgentIntent::Command(Command::RefreshStatus) => {
            let message = format!(
                "## Refresh status\n\n- Freshness: `{:?}`\n- Operation: `{}`\n- Snapshot: `{}`\n- Generated: `{}`",
                app.freshness,
                if app.busy { "busy" } else { "idle" },
                app.snapshot.id,
                app.snapshot.generated_at,
            );
            append_assistant(app, store, &message, "complete")?;
        }
        AgentIntent::Command(Command::Sessions) => open_sessions(app, store)?,
        AgentIntent::Command(Command::Model(model)) => {
            if let Some(model) = model {
                if let Err(error) = set_model(app, store, &model) {
                    let message = format!("Model error: {error}");
                    append_assistant(app, store, &message, "error")?;
                    app.notify(message, true);
                }
            } else {
                open_models(app);
            }
        }
        AgentIntent::Command(Command::Refresh { full }) => refresh(app, full, runtime_tx),
        AgentIntent::Command(Command::Enrich) => {
            start_architecture_abstraction(app, store, runtime_tx)?
        }
        AgentIntent::Command(Command::Impact(intent)) if app.offline || app.model.is_none() => {
            let reply = ArchitectureAgent::new(&app.snapshot, &app.root)
                .execute(&Command::Impact(intent), &app.selection)?;
            app.selection = reply.selection;
            store.save_selection(&app.session.id, &app.selection)?;
            if let (Some(kind), Some(report)) = (&reply.report_kind, &reply.report) {
                store.save_report(&app.session.id, kind, &app.snapshot.id, report)?;
            }
            append_assistant(
                app,
                store,
                &format!(
                    "{}\n\n_Offline deterministic impact analysis; configure a model for semantic intent interpretation._",
                    reply.markdown
                ),
                "complete",
            )?;
        }
        AgentIntent::Command(Command::Impact(intent)) => {
            start_impact_enrichment(intent, app, store, runtime_tx)?;
        }
        AgentIntent::Command(Command::Graph) => open_graph_browser(app, store)?,
        AgentIntent::Command(command) => {
            let reply = ArchitectureAgent::new(&app.snapshot, &app.root)
                .execute(&command, &app.selection)?;
            app.selection = reply.selection;
            store.save_selection(&app.session.id, &app.selection)?;
            if let (Some(kind), Some(report)) = (&reply.report_kind, &reply.report) {
                store.save_report(&app.session.id, kind, &app.snapshot.id, report)?;
            }
            append_assistant(app, store, &reply.markdown, "complete")?;
        }
        AgentIntent::Explain(_) if app.offline || app.model.is_none() => {
            let reply = ArchitectureAgent::new(&app.snapshot, &app.root)
                .execute(&Command::Summary, &app.selection)?;
            append_assistant(
                app,
                store,
                &format!(
                    "{}\n\n_Offline deterministic response; configure a model for free-form explanation._",
                    reply.markdown
                ),
                "complete",
            )?;
        }
        AgentIntent::Explain(_) => start_provider(input, app, store, runtime_tx)?,
    }
    Ok(())
}

fn start_provider(
    input: String,
    app: &mut AppState,
    store: &SessionStore,
    runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>,
) -> Result<()> {
    let model = app
        .model
        .clone()
        .ok_or_else(|| anyhow!("no model configured"))?;
    let mut history = store
        .messages(&app.session.id)?
        .into_iter()
        .filter_map(|message| match message.role.as_str() {
            "user" => Some(ChatMessage {
                role: Role::User,
                content: message.content,
            }),
            "assistant" if message.status == "complete" => Some(ChatMessage {
                role: Role::Assistant,
                content: message.content,
            }),
            _ => None,
        })
        .collect::<Vec<_>>();
    if history
        .last()
        .is_some_and(|message| matches!(message.role, Role::User) && message.content == input)
    {
        history.pop();
    }
    let (provider, provider_model) = HttpProvider::from_model_reference(&model)?;
    let request = ArchitectureAgent::new(&app.snapshot, &app.root).grounded_model_request(
        &input,
        &history,
        &provider_model,
    );
    let id = store.append_message(&app.session.id, "assistant", "", "streaming")?;
    app.push_message(ViewMessage {
        id,
        kind: MessageKind::Assistant,
        content: String::new(),
        status: "streaming".to_owned(),
        created_at: Utc::now(),
    });
    app.busy = true;
    app.active_message_id = Some(id);
    app.operation = app.operation.wrapping_add(1);
    app.status = "Streaming response…".to_owned();
    let operation = app.operation;
    let tx = runtime_tx.clone();
    let snapshot = app.snapshot.clone();
    let root = app.root.clone();
    let task = tokio::spawn(async move {
        let result = async {
            let mut stream = provider.stream(request).await?;
            let mut first_event = true;
            let mut tool_calls = BTreeMap::<usize, (Option<String>, String)>::new();
            loop {
                let timeout = if first_event {
                    Duration::from_secs(60)
                } else {
                    Duration::from_secs(45)
                };
                let event = tokio::time::timeout(timeout, stream.next())
                    .await
                    .map_err(|_| {
                        anyhow!(
                            "provider stream timed out after {} seconds",
                            timeout.as_secs()
                        )
                    })?;
                let Some(event) = event else { break };
                first_event = false;
                match event? {
                    ModelEvent::TextDelta(value) => {
                        let _ = tx.send(RuntimeEvent::Delta { operation, value });
                    }
                    ModelEvent::ReasoningDelta(_) => {
                        let _ = tx.send(RuntimeEvent::Reasoning { operation });
                    }
                    ModelEvent::ToolCallDelta {
                        index,
                        name,
                        arguments,
                        ..
                    } => {
                        let entry = tool_calls.entry(index).or_default();
                        if name.is_some() {
                            entry.0 = name;
                        }
                        entry.1.push_str(&arguments);
                    }
                    ModelEvent::Usage { .. } | ModelEvent::Finished { .. } => {}
                }
            }
            if tool_calls.len() > 8 {
                return Err(anyhow!("provider requested too many semantic tools"));
            }
            let agent = ArchitectureAgent::new(&snapshot, &root);
            for (_, (name, arguments)) in tool_calls {
                let name = name.ok_or_else(|| anyhow!("provider emitted an unnamed tool call"))?;
                let arguments = serde_json::from_str(&arguments)
                    .with_context(|| format!("provider emitted invalid arguments for `{name}`"))?;
                let output = agent.execute_semantic_tool(&name, &arguments)?;
                let _ = tx.send(RuntimeEvent::Delta {
                    operation,
                    value: format!("\n\n{output}"),
                });
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        let _ = match result {
            Ok(()) => tx.send(RuntimeEvent::Complete { operation }),
            Err(error) => tx.send(RuntimeEvent::Failure {
                operation,
                error: error.to_string(),
            }),
        };
    });
    app.active_task = Some(task.abort_handle());
    Ok(())
}

fn open_graph_browser(app: &mut AppState, store: &SessionStore) -> Result<()> {
    let graph_path = ArtifactStore::new(&app.root).directory().join("graph.html");
    if !graph_path.is_file() {
        let message = "The graph artifact is missing. Run `/refresh full` and try `/graph` again.";
        append_assistant(app, store, message, "error")?;
        app.notify(message, true);
        return Ok(());
    }
    let graph_path = graph_path
        .canonicalize()
        .context("resolve local graph artifact")?;
    match launch_local_graph(&graph_path) {
        Ok(launcher) => {
            let message = format!(
                "## Architecture graph opened\n\nThe self-contained graph is open in your browser using `{launcher}`.\n\n`{}`",
                graph_path.display(),
            );
            append_assistant(app, store, &message, "complete")?;
            app.notify("Architecture graph opened in browser", false);
        }
        Err(error) => {
            let message = format!(
                "Could not launch the browser for the local graph: {error}.\n\nOpen this file manually:\n`{}`",
                graph_path.display()
            );
            append_assistant(app, store, &message, "error")?;
            app.notify("Could not launch browser", true);
        }
    }
    Ok(())
}

async fn maybe_apply_architecture_abstraction(
    snapshot: &mut archpilot_core::RepositorySnapshot,
    root: &Path,
    model: Option<&str>,
    policy: EnrichmentPolicy,
    offline: bool,
) {
    let unavailable_reason = if offline {
        Some("offline mode")
    } else if model.is_none() {
        Some("no model configured")
    } else {
        match policy {
            EnrichmentPolicy::Never => Some("LLM enrichment disabled by policy"),
            EnrichmentPolicy::Ask => Some("LLM enrichment awaits explicit user consent"),
            EnrichmentPolicy::Always => None,
        }
    };
    if let Some(reason) = unavailable_reason {
        snapshot.abstraction = Some(AbstractionMetadata {
            description: None,
            model: model.map(str::to_owned),
            context_limit: None,
            prompt_hash: None,
            validation_status: reason.to_owned(),
            attempts: 0,
            skipped_cluster_ids: Vec::new(),
            degraded: true,
        });
        return;
    }
    let Some(model) = model else {
        return;
    };
    let (provider, provider_model) = match HttpProvider::from_model_reference(model) {
        Ok(value) => value,
        Err(error) => {
            record_abstraction_fallback(snapshot, model, None, None, 0, &error.to_string());
            return;
        }
    };
    let context_limit = provider.capabilities(&provider_model).context_tokens;
    let mut last_error = String::new();
    let mut last_prompt_hash = None;
    let mut last_skipped = Vec::new();
    for attempt in 1..=2u8 {
        let (mut request, prompt_hash, skipped) = ArchitectureAgent::new(snapshot, root)
            .abstraction_request(&provider_model, context_limit);
        if attempt > 1 {
            request.messages.push(ChatMessage {
                role: Role::User,
                content: format!(
                    "Your previous output failed strict validation: {last_error}. Return one corrected JSON object only."
                ),
            });
        }
        last_prompt_hash = Some(prompt_hash.clone());
        last_skipped.clone_from(&skipped);
        let response = collect_model_text(&provider, request).await;
        let validated = response.and_then(|body| {
            let agent = ArchitectureAgent::new(snapshot, root);
            let output = ArchitectureAgent::parse_abstraction(&body)?;
            let output = agent.complete_abstraction_with_fallback(output, &skipped);
            agent.validate_abstraction(&output)?;
            Ok(AbstractionValidation {
                output,
                prompt_hash,
                model: model.to_owned(),
                context_limit,
                skipped_cluster_ids: skipped,
                attempts: attempt,
            })
        });
        match validated {
            Ok(validation) => {
                if let Err(error) = apply_validated_abstraction(snapshot, validation) {
                    last_error = error.to_string();
                    continue;
                }
                return;
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    record_abstraction_fallback(
        snapshot,
        model,
        Some(context_limit),
        last_prompt_hash,
        2,
        &last_error,
    );
    if let Some(metadata) = &mut snapshot.abstraction {
        metadata.skipped_cluster_ids = last_skipped;
    }
}

async fn collect_model_text(
    provider: &HttpProvider,
    request: archpilot_provider::ModelRequest,
) -> Result<String> {
    let mut stream = provider.stream(request).await?;
    let mut output = String::new();
    let mut first = true;
    loop {
        let wait = if first {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(30)
        };
        let event = tokio::time::timeout(wait, stream.next())
            .await
            .map_err(|_| anyhow!("architecture abstraction timed out"))?;
        let Some(event) = event else {
            break;
        };
        first = false;
        match event? {
            ModelEvent::TextDelta(value) => output.push_str(&value),
            ModelEvent::ReasoningDelta(_)
            | ModelEvent::ToolCallDelta { .. }
            | ModelEvent::Usage { .. }
            | ModelEvent::Finished { .. } => {}
        }
    }
    Ok(output)
}

fn record_abstraction_fallback(
    snapshot: &mut archpilot_core::RepositorySnapshot,
    model: &str,
    context_limit: Option<u64>,
    prompt_hash: Option<String>,
    attempts: u8,
    error: &str,
) {
    snapshot.abstraction = Some(AbstractionMetadata {
        description: None,
        model: Some(model.to_owned()),
        context_limit,
        prompt_hash,
        validation_status: format!("fallback: {error}"),
        attempts,
        skipped_cluster_ids: Vec::new(),
        degraded: true,
    });
    snapshot.diagnostics.push(AnalysisDiagnostic {
        language: None,
        path: None,
        severity: Severity::Warning,
        message: format!(
            "LLM architecture abstraction failed strict validation after {attempts} attempt(s); deterministic components retained: {error}"
        ),
        source: "llm-abstraction".to_owned(),
    });
}

fn launch_local_graph(path: &Path) -> std::io::Result<&'static str> {
    if let Ok(browser) = env::var("BROWSER") {
        if ProcessCommand::new(&browser)
            .arg(path)
            .status()
            .is_ok_and(|status| status.success())
        {
            return Ok("$BROWSER");
        }
    }
    for (program, label) in [("xdg-open", "xdg-open"), ("wslview", "wslview")] {
        let result = ProcessCommand::new(program).arg(path).status();
        if result.is_ok_and(|status| status.success()) {
            return Ok(label);
        }
    }

    // Windows launchers cannot reliably open a WSL/Linux path. Convert it to
    // a UNC path first and wait for the launcher to accept it before claiming
    // that the graph opened.
    let unix_path = path.to_string_lossy().into_owned();
    if let Ok(output) = ProcessCommand::new("wslpath")
        .args(["-w", unix_path.as_str()])
        .output()
    {
        if output.status.success() {
            let windows_path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if ProcessCommand::new("cmd.exe")
                .args(["/d", "/s", "/c", "start", ""])
                .arg(&windows_path)
                .status()
                .is_ok_and(|status| status.success())
            {
                return Ok("cmd.exe (converted WSL path)");
            }
            if ProcessCommand::new("explorer.exe")
                .arg(&windows_path)
                .status()
                .is_ok_and(|status| status.success())
            {
                return Ok("explorer.exe (WSL path)");
            }
        }
    }

    for (program, label) in [
        ("gio", "gio open"),
        ("sensible-browser", "sensible-browser"),
    ] {
        let result = if program == "gio" {
            ProcessCommand::new(program).arg("open").arg(path).status()
        } else {
            ProcessCommand::new(program).arg(path).status()
        };
        if result.is_ok_and(|status| status.success()) {
            return Ok(label);
        }
    }

    Err(IoError::new(
        IoErrorKind::NotFound,
        "no supported local browser launcher was found",
    ))
}

fn start_impact_enrichment(
    intent: String,
    app: &mut AppState,
    store: &SessionStore,
    runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>,
) -> Result<()> {
    let model = app
        .model
        .clone()
        .ok_or_else(|| anyhow!("no model configured"))?;
    let (provider, provider_model) = HttpProvider::from_model_reference(&model)?;
    let request = ArchitectureAgent::new(&app.snapshot, &app.root)
        .impact_intent_request(&intent, &provider_model);
    let id = store.append_message(
        &app.session.id,
        "assistant",
        "Interpreting the change request against the repository index…",
        "streaming",
    )?;
    app.push_message(ViewMessage {
        id,
        kind: MessageKind::Assistant,
        content: "Interpreting the change request against the repository index…".to_owned(),
        status: "streaming".to_owned(),
        created_at: Utc::now(),
    });
    app.busy = true;
    app.active_message_id = Some(id);
    app.operation = app.operation.wrapping_add(1);
    app.status = "Interpreting impact…".to_owned();
    let operation = app.operation;
    let tx = runtime_tx.clone();
    let task = tokio::spawn(async move {
        let body = async {
            let mut stream = provider.stream(request).await?;
            let mut output = String::new();
            let mut first_event = true;
            loop {
                let timeout = if first_event {
                    Duration::from_secs(45)
                } else {
                    Duration::from_secs(20)
                };
                let event = tokio::time::timeout(timeout, stream.next())
                    .await
                    .map_err(|_| {
                        anyhow!(
                            "impact interpreter timed out after {} seconds",
                            timeout.as_secs()
                        )
                    })?;
                let Some(event) = event else {
                    break;
                };
                first_event = false;
                match event? {
                    ModelEvent::TextDelta(value) => output.push_str(&value),
                    ModelEvent::ReasoningDelta(_)
                    | ModelEvent::ToolCallDelta { .. }
                    | ModelEvent::Usage { .. }
                    | ModelEvent::Finished { .. } => {}
                }
            }
            Ok::<String, anyhow::Error>(output)
        }
        .await
        .unwrap_or_default();
        let _ = tx.send(RuntimeEvent::ImpactEnrichment {
            operation,
            intent,
            body,
        });
    });
    app.active_task = Some(task.abort_handle());
    Ok(())
}

async fn handle_runtime_event(
    event: RuntimeEvent,
    app: &mut AppState,
    store: &SessionStore,
    _runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>,
) -> Result<()> {
    match event {
        RuntimeEvent::Delta { operation, value } if operation == app.operation && app.busy => {
            if let Some(id) = app.active_message_id {
                app.transcript.append_to_message(id, &value);
            }
            app.status = "Streaming response…".to_owned();
        }
        RuntimeEvent::Reasoning { operation } if operation == app.operation && app.busy => {
            app.status = "Model is reasoning…".to_owned();
        }
        RuntimeEvent::Complete { operation } if operation == app.operation => {
            finish_stream(app, store, "complete")?
        }
        RuntimeEvent::ImpactEnrichment {
            operation,
            intent,
            body,
        } if operation == app.operation && app.busy => {
            finish_impact_enrichment(app, store, &intent, &body)?;
        }
        RuntimeEvent::Failure { operation, error } if operation == app.operation => {
            finish_stream(app, store, "error")?;
            app.notify(error, true);
        }
        RuntimeEvent::RefreshProgress { operation, status }
            if operation == app.operation && app.busy =>
        {
            app.status = status;
        }
        RuntimeEvent::RefreshComplete {
            operation,
            snapshot,
            manifest,
        } if operation == app.operation => {
            let mut snapshot = *snapshot;
            maybe_apply_architecture_abstraction(
                &mut snapshot,
                &app.root,
                app.model.as_deref(),
                app.enrichment,
                app.offline,
            )
            .await;
            ArtifactStore::new(&app.root).persist(&snapshot, &manifest)?;
            app.snapshot = snapshot;
            app.git_head = manifest.git_head.clone();
            app.freshness = Freshness::Fresh;
            app.busy = false;
            app.active_task = None;
            app.status = "Ready".to_owned();
            append_assistant(
                app,
                store,
                "Architecture knowledge refreshed successfully.",
                "complete",
            )?;
        }
        RuntimeEvent::AbstractionComplete {
            operation,
            base_snapshot_id,
            snapshot,
        } if operation == app.operation => {
            let loaded = ArtifactStore::new(&app.root)
                .load()?
                .ok_or_else(|| anyhow!("architecture artifacts disappeared during enrichment"))?;
            if loaded.snapshot.id != base_snapshot_id || app.snapshot.id != base_snapshot_id {
                finish_stream(app, store, "error")?;
                let message = "Architecture knowledge changed during enrichment; the model output was discarded.";
                append_assistant(app, store, message, "error")?;
                app.notify(message, true);
                return Ok(());
            }
            ArtifactStore::new(&app.root).persist(&snapshot, &loaded.manifest)?;
            app.snapshot = *snapshot;
            app.busy = false;
            app.active_task = None;
            app.status = "Ready".to_owned();
            let status = app
                .snapshot
                .abstraction
                .as_ref()
                .map_or("unknown", |metadata| metadata.validation_status.as_str());
            append_assistant(
                app,
                store,
                &format!(
                    "Architecture abstraction finished with validation status `{status}`. The JSON, Markdown, and graph artifacts were regenerated from the validated snapshot."
                ),
                "complete",
            )?;
        }
        _ => {}
    }
    Ok(())
}

fn finish_impact_enrichment(
    app: &mut AppState,
    store: &SessionStore,
    intent: &str,
    body: &str,
) -> Result<()> {
    let agent = ArchitectureAgent::new(&app.snapshot, &app.root);
    let (mut reply, used_fallback) = match ArchitectureAgent::parse_impact_hints(body)
        .and_then(|hints| agent.execute_impact_with_hints(intent, &hints))
    {
        Ok(reply) => (reply, false),
        Err(_) => {
            let trimmed = body.trim();
            if !trimmed.is_empty() && (!trimmed.starts_with('{') || !trimmed.ends_with('}')) {
                (
                    AgentReply {
                        markdown: format!(
                            "# Feature impact evaluation\n\n{}\n\n_Evaluated semantically by the configured model._",
                            trimmed
                        ),
                        report_kind: Some("impact".to_owned()),
                        report: None,
                        selection: app.selection.clone(),
                    },
                    false,
                )
            } else {
                (
                    agent.execute(&Command::Impact(intent.to_owned()), &app.selection)?,
                    true,
                )
            }
        }
    };
    if used_fallback {
        reply.markdown.push_str(
            "\n\n_Semantic intent interpretation was unavailable or invalid; this report uses deterministic artifact matching._",
        );
    }
    app.selection = reply.selection;
    store.save_selection(&app.session.id, &app.selection)?;
    if let (Some(kind), Some(report)) = (&reply.report_kind, &reply.report) {
        store.save_report(&app.session.id, kind, &app.snapshot.id, report)?;
    }
    if let Some(id) = app.active_message_id.take() {
        app.transcript.replace_message_content(id, &reply.markdown);
        app.transcript.update_status(id, "complete");
        store.update_message(id, &reply.markdown, "complete")?;
    }
    app.busy = false;
    app.active_task = None;
    app.status = "Ready".to_owned();
    Ok(())
}

fn finish_stream(app: &mut AppState, store: &SessionStore, status: &str) -> Result<()> {
    if let Some(id) = app.active_message_id.take() {
        let content = app.transcript.message_content(id).unwrap_or("").to_owned();
        store.update_message(id, &content, status)?;
        app.transcript.update_status(id, status);
    }
    app.busy = false;
    app.active_task = None;
    app.status = if status == "complete" {
        "Ready"
    } else {
        "Response failed"
    }
    .to_owned();
    Ok(())
}

fn cancel(app: &mut AppState, store: &SessionStore) -> Result<()> {
    if !app.busy {
        app.notify("Nothing is running", false);
        return Ok(());
    }
    app.operation = app.operation.wrapping_add(1);
    if let Some(task) = app.active_task.take() {
        task.abort();
    }
    if let Some(id) = app.active_message_id.take() {
        let content = app.transcript.message_content(id).unwrap_or("").to_owned();
        store.update_message(id, &content, "cancelled")?;
        app.transcript.update_status(id, "cancelled");
    }
    app.busy = false;
    app.status = "Cancelled".to_owned();
    Ok(())
}

fn refresh(app: &mut AppState, full: bool, runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>) {
    app.status = if full {
        "Full refresh…"
    } else {
        "Incremental refresh…"
    }
    .to_owned();
    app.busy = true;
    app.operation = app.operation.wrapping_add(1);
    let operation = app.operation;
    let root = app.root.clone();
    let previous =
        (!full && app.freshness != Freshness::Incompatible).then(|| app.snapshot.clone());
    let max_file_bytes = app.max_file_bytes;
    let allow_unsandboxed_lsp = app.allow_unsandboxed_lsp;
    let tx = runtime_tx.clone();
    let task = tokio::task::spawn_blocking(move || {
        let result = Analyzer::new(&root).and_then(|analyzer| {
            analyzer.analyze_with_previous(
                &AnalysisOptions {
                    full,
                    max_file_bytes,
                    allow_unsandboxed_lsp,
                },
                previous.as_ref(),
                |progress| {
                    let _ = tx.send(RuntimeEvent::RefreshProgress {
                        operation,
                        status: format_refresh_progress(&progress),
                    });
                },
            )
        });
        let _ = match result {
            Ok((snapshot, manifest)) => tx.send(RuntimeEvent::RefreshComplete {
                operation,
                snapshot: Box::new(snapshot),
                manifest: Box::new(manifest),
            }),
            Err(error) => tx.send(RuntimeEvent::Failure {
                operation,
                error: error.to_string(),
            }),
        };
    });
    app.active_task = Some(task.abort_handle());
}

fn start_architecture_abstraction(
    app: &mut AppState,
    store: &SessionStore,
    runtime_tx: &mpsc::UnboundedSender<RuntimeEvent>,
) -> Result<()> {
    if app.offline {
        let message = "Architecture enrichment is unavailable in offline mode.";
        append_assistant(app, store, message, "error")?;
        app.notify(message, true);
        return Ok(());
    }
    let Some(model) = app.model.clone() else {
        let message = "Choose a model with `/model` before running `/enrich`.";
        append_assistant(app, store, message, "error")?;
        app.notify(message, true);
        return Ok(());
    };
    app.status = "Validating architecture abstraction…".to_owned();
    app.busy = true;
    app.operation = app.operation.wrapping_add(1);
    let operation = app.operation;
    let base_snapshot_id = app.snapshot.id.clone();
    let mut snapshot = app.snapshot.clone();
    let root = app.root.clone();
    let tx = runtime_tx.clone();
    let task = tokio::spawn(async move {
        maybe_apply_architecture_abstraction(
            &mut snapshot,
            &root,
            Some(&model),
            EnrichmentPolicy::Always,
            false,
        )
        .await;
        let _ = tx.send(RuntimeEvent::AbstractionComplete {
            operation,
            base_snapshot_id,
            snapshot: Box::new(snapshot),
        });
    });
    app.active_task = Some(task.abort_handle());
    Ok(())
}

fn format_refresh_progress(progress: &archpilot_analysis::ScanProgress) -> String {
    match progress {
        archpilot_analysis::ScanProgress::Discovering => "Discovering source files…".to_owned(),
        archpilot_analysis::ScanProgress::Parsing {
            current,
            total,
            path,
        } => format!("Parsing {current}/{total}: {path}"),
        archpilot_analysis::ScanProgress::Resolving => {
            "Resolving architecture relations…".to_owned()
        }
        archpilot_analysis::ScanProgress::Clustering => "Clustering components…".to_owned(),
        archpilot_analysis::ScanProgress::Health => "Evaluating architecture health…".to_owned(),
        archpilot_analysis::ScanProgress::Complete => {
            "Finalizing architecture knowledge…".to_owned()
        }
    }
}

fn bypasses_prompt_queue(input: &str) -> bool {
    matches!(
        input.split_whitespace().next(),
        Some("/cancel" | "/exit" | "/quit")
    )
}

fn append_assistant(
    app: &mut AppState,
    store: &SessionStore,
    content: &str,
    status: &str,
) -> Result<()> {
    let id = store.append_message(&app.session.id, "assistant", content, status)?;
    app.push_message(ViewMessage {
        id,
        kind: MessageKind::Assistant,
        content: content.to_owned(),
        status: status.to_owned(),
        created_at: Utc::now(),
    });
    Ok(())
}

fn select_session(
    store: &SessionStore,
    repository_id: &str,
    root: &Path,
    options: &ChatOptions,
) -> Result<SessionRecord> {
    if let Some(id) = &options.session_id {
        let session = store
            .session(id)?
            .ok_or_else(|| anyhow!("session not found: {id}"))?;
        anyhow::ensure!(
            session.repository_id == repository_id,
            "session belongs to a different repository"
        );
        return Ok(session);
    }
    if options.continue_latest {
        if let Some(session) = store.latest_session(repository_id)? {
            return Ok(session);
        }
    }
    store.create_session(repository_id, root, options.model.as_deref())
}

fn switch_session(app: &mut AppState, store: &SessionStore, id: &str) -> Result<()> {
    let session = store
        .session(id)?
        .ok_or_else(|| anyhow!("session not found"))?;
    let recovered = store.recover_pending(id)?;
    let records = store.messages(id)?;
    let history = records
        .iter()
        .filter(|message| message.role == "user" && message.status != "queued")
        .map(|message| message.content.clone())
        .collect();
    app.selection = session.selection.clone();
    app.model = session.model.clone();
    app.session = session;
    app.prompt.replace_history(history);
    app.transcript
        .replace(records.into_iter().map(view_message).collect());
    app.queued = recovered
        .into_iter()
        .map(|(id, value)| (value, id))
        .collect();
    app.status = "Session restored".to_owned();
    Ok(())
}

fn open_sessions(app: &mut AppState, store: &SessionStore) -> Result<()> {
    let items = store
        .list_sessions(&app.snapshot.repository_id, 100)?
        .into_iter()
        .map(|session| DialogItem {
            id: session.id,
            title: session.title,
            description: format!(
                "{} · {}",
                session.updated_at.format("%Y-%m-%d %H:%M"),
                session.model.as_deref().unwrap_or("offline")
            ),
        })
        .collect();
    app.dialog = Some(dialog::state(DialogKind::Sessions, "Sessions", items));
    Ok(())
}

fn open_models(app: &mut AppState) {
    let defaults = [
        ("openai/gpt-4.1", "OpenAI"),
        ("anthropic/claude-sonnet-4", "Anthropic"),
        ("google/gemini-2.5-pro", "Google"),
        ("openrouter/auto", "OpenRouter"),
        ("ollama/qwen3", "Ollama"),
    ];
    let available = available_providers();
    let mut items = defaults
        .into_iter()
        .map(|(id, name)| {
            let provider = id.split('/').next().unwrap_or_default();
            item(
                id,
                id,
                if available.get(provider).copied().unwrap_or(false) {
                    name
                } else {
                    "credential not detected"
                },
            )
        })
        .collect::<Vec<_>>();
    if let Some(model) = &app.model {
        if !items.iter().any(|item| item.id == *model) {
            items.insert(0, item(model, model, "Current model"));
        }
    }
    app.dialog = Some(dialog::state(DialogKind::Models, "Models", items));
}

fn set_model(app: &mut AppState, store: &SessionStore, model: &str) -> Result<()> {
    let (provider, _) = model
        .split_once('/')
        .ok_or_else(|| anyhow!("invalid model reference `{model}`; expected provider/model"))?;
    if !catalog().iter().any(|spec| spec.id == provider) {
        anyhow::bail!("unknown provider `{provider}` in model reference `{model}`");
    }
    if !app.offline {
        HttpProvider::from_model_reference(model)
            .with_context(|| format!("validate model reference `{model}`"))?;
    }
    app.model = Some(model.to_owned());
    app.session.model = Some(model.to_owned());
    store.update_session_model(&app.session.id, Some(model))?;
    app.notify(format!("Model set to {model}"), false);
    Ok(())
}

fn open_evidence(app: &mut AppState) {
    let ids = &app.selection.evidence_set;
    let items = app
        .snapshot
        .evidence
        .iter()
        .filter(|evidence| ids.is_empty() || ids.contains(&evidence.id))
        .take(500)
        .map(|evidence| DialogItem {
            id: evidence.id.clone(),
            title: evidence.path.clone(),
            description: evidence.summary.clone(),
        })
        .collect();
    app.dialog = Some(dialog::state(DialogKind::Evidence, "Evidence", items));
}

fn open_graph(app: &mut AppState) {
    let items = app
        .snapshot
        .components
        .iter()
        .map(|component| DialogItem {
            id: component.id.clone(),
            title: component.name.clone(),
            description: format!(
                "{} · {} files",
                component.responsibility,
                component.file_ids.len()
            ),
        })
        .collect();
    app.dialog = Some(dialog::state(DialogKind::Graph, "Component graph", items));
}

fn open_diagnostics(app: &mut AppState) {
    let items = app
        .snapshot
        .diagnostics
        .iter()
        .enumerate()
        .map(|(index, diagnostic)| DialogItem {
            id: index.to_string(),
            title: diagnostic
                .path
                .clone()
                .unwrap_or_else(|| diagnostic.source.clone()),
            description: format!("{:?}: {}", diagnostic.severity, diagnostic.message),
        })
        .collect();
    app.dialog = Some(dialog::state(DialogKind::Diagnostics, "Diagnostics", items));
}

fn open_queue(app: &mut AppState) {
    let items = app
        .queued
        .iter()
        .map(|(value, id)| DialogItem {
            id: id.to_string(),
            title: value.lines().next().unwrap_or("queued prompt").to_owned(),
            description: "Waiting for current operation".to_owned(),
        })
        .collect();
    app.dialog = Some(dialog::state(DialogKind::Queue, "Queued prompts", items));
}

fn item(id: &str, title: &str, description: &str) -> DialogItem {
    DialogItem {
        id: id.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
    }
}

fn labels_for_ids(snapshot: &archpilot_core::RepositorySnapshot, ids: &[String]) -> String {
    if ids.is_empty() {
        return "none resolved".to_owned();
    }
    let graph = archpilot_analysis::KnowledgeGraph::new(snapshot);
    ids.iter()
        .map(|id| graph.label(id))
        .collect::<Vec<_>>()
        .join(", ")
}

fn copy_selection(app: &mut AppState, clipboard: &mut dyn ClipboardBackend) {
    if let Some(value) = app.transcript.selected_text() {
        copy_value(app, clipboard, &value);
    }
}

fn copy_value(app: &mut AppState, clipboard: &mut dyn ClipboardBackend, value: &str) {
    match clipboard.copy(value) {
        Ok(()) => app.notify("Copied to clipboard", false),
        Err(error) => app.notify(format!("Copy failed: {error}"), true),
    }
}

fn view_message(message: MessageRecord) -> ViewMessage {
    let kind = match message.role.as_str() {
        "user" => MessageKind::User,
        "tool" => MessageKind::Tool,
        "system" => MessageKind::Warning,
        _ if message.status == "error" => MessageKind::Error,
        _ => MessageKind::Assistant,
    };
    ViewMessage {
        id: message.id,
        kind,
        content: message.content,
        status: message.status,
        created_at: message.created_at,
    }
}

#[cfg(test)]
mod command_admission_tests {
    use super::bypasses_prompt_queue;

    #[test]
    fn cancellation_and_exit_bypass_busy_prompt_queue() {
        assert!(bypasses_prompt_queue("/cancel"));
        assert!(bypasses_prompt_queue("/exit"));
        assert!(bypasses_prompt_queue("/quit"));
        assert!(!bypasses_prompt_queue("/summary"));
        assert!(!bypasses_prompt_queue("explain this"));
    }
}

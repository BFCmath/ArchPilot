use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use archpilot_core::{
    ConversationSelection, EnrichmentPolicy, Freshness, KnowledgeManifest, RepositorySnapshot,
};
use archpilot_session::SessionRecord;
use ratatui::layout::Rect;

use crate::prompt::PromptEditor;
use crate::theme::{Theme, TuiPreferences};
use crate::transcript::TranscriptDocument;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    User,
    Assistant,
    Tool,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct ViewMessage {
    pub id: i64,
    pub kind: MessageKind,
    pub content: String,
    pub status: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
pub struct DialogItem {
    pub id: String,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    Palette,
    Help,
    Sessions,
    Models,
    Evidence,
    Graph,
    Diagnostics,
    Queue,
    Theme,
}

#[derive(Debug, Clone)]
pub struct DialogState {
    pub kind: DialogKind,
    pub title: String,
    pub query: String,
    pub items: Vec<DialogItem>,
    pub selected: usize,
}

impl DialogState {
    #[must_use]
    pub fn filtered(&self) -> Vec<&DialogItem> {
        let query = self.query.to_lowercase();
        self.items
            .iter()
            .filter(|item| {
                query.is_empty()
                    || fuzzy_matches(&item.title, &query)
                    || fuzzy_matches(&item.description, &query)
            })
            .collect()
    }
}

fn fuzzy_matches(candidate: &str, query: &str) -> bool {
    let mut query = query.chars();
    let mut expected = query.next();
    for character in candidate.to_lowercase().chars() {
        if expected == Some(character) {
            expected = query.next();
            if expected.is_none() {
                return true;
            }
        }
    }
    expected.is_none()
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub error: bool,
    pub expires: Instant,
}

pub struct AppState {
    pub root: PathBuf,
    pub snapshot: RepositorySnapshot,
    pub freshness: Freshness,
    pub git_head: Option<String>,
    pub session: SessionRecord,
    pub transcript: TranscriptDocument,
    pub prompt: PromptEditor,
    pub model: Option<String>,
    pub offline: bool,
    pub max_file_bytes: u64,
    pub allow_unsandboxed_lsp: bool,
    pub enrichment: EnrichmentPolicy,
    pub busy: bool,
    pub active_message_id: Option<i64>,
    pub operation: u64,
    pub active_task: Option<tokio::task::AbortHandle>,
    pub queued: VecDeque<(String, i64)>,
    pub selection: ConversationSelection,
    pub status: String,
    pub preferences: TuiPreferences,
    pub theme: Theme,
    pub dialog: Option<DialogState>,
    pub toast: Option<Toast>,
    pub leader_pending: bool,
    pub exit_armed: bool,
    pub should_exit: bool,
    pub transcript_area: Rect,
    pub dialog_area: Rect,
}

impl AppState {
    pub fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            error,
            expires: Instant::now() + Duration::from_secs(3),
        });
    }

    pub fn expire_toast(&mut self) {
        if self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.expires <= Instant::now())
        {
            self.toast = None;
        }
    }

    pub fn push_message(&mut self, message: ViewMessage) {
        self.transcript.push(message);
    }
}

#[derive(Debug)]
pub enum RuntimeEvent {
    Delta {
        operation: u64,
        value: String,
    },
    Reasoning {
        operation: u64,
    },
    Complete {
        operation: u64,
    },
    ImpactEnrichment {
        operation: u64,
        intent: String,
        body: String,
    },
    Failure {
        operation: u64,
        error: String,
    },
    RefreshProgress {
        operation: u64,
        status: String,
    },
    RefreshComplete {
        operation: u64,
        snapshot: Box<RepositorySnapshot>,
        manifest: Box<KnowledgeManifest>,
    },
    AbstractionComplete {
        operation: u64,
        base_snapshot_id: String,
        snapshot: Box<RepositorySnapshot>,
    },
}

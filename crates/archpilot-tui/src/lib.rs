#![forbid(unsafe_code)]

mod clipboard;
mod dialog;
mod keymap;
mod model;
mod prompt;
mod reducer;
mod runtime;
mod terminal;
mod theme;
mod transcript;
mod view;

use archpilot_core::EnrichmentPolicy;
use std::path::PathBuf;

pub use runtime::run;

#[derive(Debug, Clone)]
pub struct ChatOptions {
    pub repository: PathBuf,
    pub continue_latest: bool,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub offline: bool,
    pub max_file_bytes: u64,
    pub allow_unsandboxed_lsp: bool,
    pub enrichment: EnrichmentPolicy,
}

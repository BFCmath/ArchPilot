#![forbid(unsafe_code)]

mod adapters;
mod artifacts;
mod differential;
mod graph;
mod lsp;
mod parser;
mod scanner;
mod semantic;
mod symbol_table;

pub use adapters::{EdgeStrategy, LanguageAdapter, Readiness, adapter};
pub use artifacts::{ArtifactStore, LoadedKnowledge};
pub use differential::{
    DifferentialReferenceMetadata, DifferentialReport, IncrementalIdentityReport,
    SemanticSnapshotReport, compare_analysis_artifacts, compare_incremental_identity,
    differential_fixture_digest, validate_reference_capture, validate_semantic_snapshot,
};
pub use graph::{KnowledgeGraph, analyze_blast_radius, analyze_impact, analyze_impact_from_seeds};
pub use lsp::{
    LaunchPolicy, LspAvailability, LspClient, LspDiagnostic, LspError, LspTool, ManagedLaunch,
    SandboxAvailability, VersionProbe, install_lsp_tool, lsp_tools, sandbox_availability,
};
pub use scanner::{AnalysisOptions, Analyzer, ScanProgress};
pub use semantic::{SemanticEnrichment, SemanticLsp, enrich_language};
pub use symbol_table::{SemanticSymbolCandidate, SymbolTable};

use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AnalysisError {
    #[error("repository does not exist or is not a directory: {0}")]
    InvalidRepository(PathBuf),
    #[error("repository path cannot be represented safely: {0}")]
    InvalidPath(PathBuf),
    #[error("artifact schema {found} is incompatible with required schema {expected}")]
    IncompatibleSchema { found: u32, expected: u32 },
    #[error("analysis failed: {0}")]
    Other(#[from] anyhow::Error),
    #[error("I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SQLite failed: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub type Result<T> = std::result::Result<T, AnalysisError>;

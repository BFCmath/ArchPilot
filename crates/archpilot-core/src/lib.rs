#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SCHEMA_VERSION: u32 = 2;

pub type EntityId = String;
pub type EvidenceId = String;
pub type SnapshotId = String;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("path is outside the repository: {0}")]
    OutsideRepository(PathBuf),
    #[error("absolute paths are not permitted: {0}")]
    AbsolutePath(PathBuf),
    #[error("unknown entity: {0}")]
    UnknownEntity(String),
    #[error("invalid report: {0}")]
    InvalidReport(String),
    #[error("configuration is invalid: {0}")]
    InvalidConfiguration(String),
    #[error("configuration I/O failed: {0}")]
    ConfigurationIo(#[from] std::io::Error),
    #[error("configuration TOML failed: {0}")]
    ConfigurationToml(#[from] toml::de::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnrichmentPolicy {
    Always,
    #[default]
    Ask,
    Never,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub model: Option<String>,
    pub enrichment: EnrichmentPolicy,
    pub max_file_bytes: u64,
    pub allow_unsandboxed_lsp: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            model: None,
            enrichment: EnrichmentPolicy::Ask,
            max_file_bytes: 4 * 1024 * 1024,
            allow_unsandboxed_lsp: false,
        }
    }
}

impl AppConfig {
    /// Loads global XDG configuration, then overlays the repository-local
    /// `.archpilot.toml`. Local configuration cannot contain secret-like keys.
    pub fn load(repository: &Path) -> Result<Self, CoreError> {
        dotenvy::dotenv().ok();
        let local_env = repository.join(".env");
        if local_env.is_file() {
            let _ = dotenvy::from_path_override(&local_env);
        }
        let mut config = Self::default();
        if let Some(path) = dirs::config_dir().map(|path| path.join("archpilot/config.toml")) {
            if path.is_file() {
                apply_config_patch(
                    &mut config,
                    toml::from_str(&std::fs::read_to_string(path)?)?,
                );
            }
        }
        let local = repository.join(".archpilot.toml");
        if local.is_file() {
            let text = std::fs::read_to_string(local)?;
            let value: toml::Value = toml::from_str(&text)?;
            reject_secret_keys(&value, "")?;
            apply_config_patch(&mut config, value.try_into()?);
        }
        if let Ok(model) = std::env::var("ARCHPILOT_MODEL") {
            if !model.trim().is_empty() {
                config.model = Some(model);
            }
        }
        Ok(config)
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ConfigPatch {
    model: Option<String>,
    enrichment: Option<EnrichmentPolicy>,
    max_file_bytes: Option<u64>,
    allow_unsandboxed_lsp: Option<bool>,
}

fn apply_config_patch(config: &mut AppConfig, patch: ConfigPatch) {
    if patch.model.is_some() {
        config.model = patch.model;
    }
    if let Some(value) = patch.enrichment {
        config.enrichment = value;
    }
    if let Some(value) = patch.max_file_bytes {
        config.max_file_bytes = value;
    }
    if let Some(value) = patch.allow_unsandboxed_lsp {
        config.allow_unsandboxed_lsp = value;
    }
}

fn reject_secret_keys(value: &toml::Value, prefix: &str) -> Result<(), CoreError> {
    if let toml::Value::Table(table) = value {
        for (key, value) in table {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            let lower = key.to_ascii_lowercase();
            if ["key", "token", "secret", "password", "credential"]
                .iter()
                .any(|part| lower.contains(part))
            {
                return Err(CoreError::InvalidConfiguration(format!(
                    "repository-local secret key `{path}` is forbidden"
                )));
            }
            reject_secret_keys(value, &path)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Python,
    TypeScript,
    JavaScript,
    Go,
    Java,
    Php,
    Rust,
    CSharp,
}

impl Language {
    #[must_use]
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "py" => Some(Self::Python),
            "ts" | "tsx" | "mts" | "cts" => Some(Self::TypeScript),
            "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "go" => Some(Self::Go),
            "java" => Some(Self::Java),
            "php" => Some(Self::Php),
            "rs" => Some(Self::Rust),
            "cs" => Some(Self::CSharp),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Go => "go",
            Self::Java => "java",
            Self::Php => "php",
            Self::Rust => "rust",
            Self::CSharp => "csharp",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SourceSpan {
    pub start_line: u32,
    pub start_column: u32,
    pub end_line: u32,
    pub end_column: u32,
}

impl SourceSpan {
    #[must_use]
    pub const fn line_count(&self) -> u32 {
        self.end_line.saturating_sub(self.start_line) + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Module,
    Namespace,
    Package,
    Class,
    Method,
    Function,
    Constructor,
    Interface,
    Struct,
    Enum,
    Trait,
    Property,
    Field,
    Variable,
    Constant,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    Import,
    Call,
    Reference,
    Inherits,
    Implements,
    Contains,
    PackageDependency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    TreeSitter,
    #[serde(rename = "lsp", alias = "language_server")]
    LanguageServer,
    Manifest,
    Graph,
    Llm,
    HealthCheck,
    UserSelection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: EntityId,
    pub path: String,
    pub language: Language,
    pub content_hash: String,
    pub size_bytes: u64,
    pub lines: u32,
    pub parse_errors: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Symbol {
    pub id: EntityId,
    pub name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub file_id: EntityId,
    pub path: String,
    pub span: SourceSpan,
    #[serde(default)]
    pub content_hash: String,
    pub parent_id: Option<EntityId>,
    pub provenance: Provenance,
    #[serde(default)]
    pub raw_lsp_name: Option<String>,
    #[serde(default)]
    pub selection_span: Option<SourceSpan>,
    #[serde(default)]
    pub parent_chain: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub declarations: Vec<SourceLocation>,
    #[serde(default)]
    pub definitions: Vec<SourceLocation>,
    #[serde(default)]
    pub references: Vec<SourceLocation>,
    #[serde(default)]
    pub provenances: Vec<Provenance>,
    #[serde(default)]
    pub diagnostic_ids: Vec<EntityId>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SourceLocation {
    pub path: String,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Relation {
    pub id: EntityId,
    pub source_id: EntityId,
    pub target_id: EntityId,
    pub kind: RelationKind,
    #[serde(default)]
    pub description: Option<String>,
    pub weight: f64,
    pub evidence_ids: Vec<EvidenceId>,
    #[serde(default)]
    pub source_edge_ids: Vec<EntityId>,
    pub provenance: Provenance,
    #[serde(default)]
    pub locations: Vec<SourceLocation>,
    #[serde(default)]
    pub call_sites: Vec<SourceLocation>,
    #[serde(default)]
    pub provenances: Vec<Provenance>,
    #[serde(default = "default_confidence")]
    pub confidence: f32,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub degradation_reason: Option<String>,
}

const fn default_confidence() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Component {
    pub id: EntityId,
    pub name: String,
    pub responsibility: String,
    pub symbol_ids: Vec<EntityId>,
    pub file_ids: Vec<EntityId>,
    pub dependencies: Vec<EntityId>,
    pub dependents: Vec<EntityId>,
    pub evidence_ids: Vec<EvidenceId>,
    #[serde(default)]
    pub source_cluster_ids: Vec<EntityId>,
    #[serde(default)]
    pub api_surfaces: Vec<EntityId>,
    #[serde(default)]
    pub lineage: ComponentLineage,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComponentLineage {
    pub previous_component_id: Option<EntityId>,
    pub overlap_score: f64,
    pub added_members: Vec<EntityId>,
    pub removed_members: Vec<EntityId>,
    pub events: Vec<ClusterLineageEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterLineageEvent {
    Created,
    SplitFrom(EntityId),
    MergedFrom(Vec<EntityId>),
    Renamed { from: String, to: String },
    Stable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphLevel {
    RawSymbol,
    ClassModule,
    File,
    Package,
    LeidenCluster,
    ArchitectureComponent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphLayer {
    pub level: GraphLevel,
    pub node_ids: Vec<EntityId>,
    pub edge_ids: Vec<EntityId>,
    pub coverage: f64,
    pub degraded_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthFinding {
    pub id: EntityId,
    pub check: String,
    pub formula_version: u32,
    pub severity: Severity,
    pub title: String,
    pub explanation: String,
    pub measured_value: f64,
    pub threshold: f64,
    pub entity_ids: Vec<EntityId>,
    #[serde(default)]
    pub source_spans: Vec<SourceLocation>,
    pub evidence_ids: Vec<EvidenceId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthReport {
    pub schema_version: u32,
    pub snapshot_id: SnapshotId,
    pub overall_score: f64,
    #[serde(default)]
    pub aggregation_formula: String,
    #[serde(default)]
    pub check_scores: Vec<HealthCheckScore>,
    pub degraded_checks: Vec<String>,
    pub findings: Vec<HealthFinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckScore {
    pub check: String,
    pub formula_version: u32,
    pub score: f64,
    pub weight: f64,
    pub total_entities_checked: usize,
    pub finding_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub id: EvidenceId,
    pub entity_id: EntityId,
    pub path: String,
    pub span: Option<SourceSpan>,
    pub relation_path: Vec<EntityId>,
    pub provenance: Provenance,
    pub snapshot_id: SnapshotId,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    Fact,
    Inference,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Confidence(pub f32);

impl Confidence {
    pub const LOW: Self = Self(0.3);
    pub const MEDIUM: Self = Self(0.6);
    pub const HIGH: Self = Self(0.9);

    #[must_use]
    pub fn clamped(value: f32) -> Self {
        Self(value.clamp(0.0, 1.0))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claim {
    pub text: String,
    pub kind: ClaimKind,
    pub confidence: Confidence,
    pub evidence_ids: Vec<EvidenceId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpactLevel {
    Direct,
    Probable,
    Indirect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactItem {
    pub entity_id: EntityId,
    pub level: ImpactLevel,
    pub rationale: String,
    pub graph_paths: Vec<Vec<EntityId>>,
    pub evidence_ids: Vec<EvidenceId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactReport {
    pub schema_version: u32,
    pub snapshot_id: SnapshotId,
    pub intent: String,
    pub interpretation: String,
    pub items: Vec<ImpactItem>,
    pub risks: Vec<EntityId>,
    pub unknowns: Vec<String>,
    pub confidence: Confidence,
    pub evidence_ids: Vec<EvidenceId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlastRadiusReport {
    pub schema_version: u32,
    pub snapshot_id: SnapshotId,
    pub target_id: EntityId,
    pub dependencies: Vec<EntityId>,
    pub dependents: Vec<EntityId>,
    pub transitive_paths: Vec<Vec<EntityId>>,
    pub cycles: Vec<Vec<EntityId>>,
    pub validation_areas: Vec<String>,
    pub evidence_ids: Vec<EvidenceId>,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConversationSelection {
    pub component: Option<EntityId>,
    pub risk: Option<EntityId>,
    pub file: Option<EntityId>,
    pub report: Option<String>,
    pub evidence_set: Vec<EvidenceId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisDiagnostic {
    pub language: Option<Language>,
    pub path: Option<String>,
    pub severity: Severity,
    pub message: String,
    pub source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileCoverage {
    pub analyzed_files: Vec<String>,
    pub not_analyzed_files: Vec<FileCoverageExclusion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileCoverageExclusion {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepositorySnapshot {
    pub schema_version: u32,
    pub id: SnapshotId,
    pub repository_id: String,
    pub root: String,
    pub generated_at: DateTime<Utc>,
    #[serde(default)]
    pub file_coverage: FileCoverage,
    pub files: Vec<FileRecord>,
    pub symbols: Vec<Symbol>,
    pub relations: Vec<Relation>,
    pub components: Vec<Component>,
    #[serde(default)]
    pub graph_layers: Vec<GraphLayer>,
    #[serde(default)]
    pub abstraction: Option<AbstractionMetadata>,
    #[serde(default)]
    pub lsp_versions: BTreeMap<String, String>,
    pub evidence: Vec<EvidenceRef>,
    pub diagnostics: Vec<AnalysisDiagnostic>,
    pub health: HealthReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbstractionMetadata {
    #[serde(default)]
    pub description: Option<String>,
    pub model: Option<String>,
    pub context_limit: Option<u64>,
    pub prompt_hash: Option<String>,
    pub validation_status: String,
    pub attempts: u8,
    pub skipped_cluster_ids: Vec<EntityId>,
    pub degraded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub content_hash: String,
    pub size_bytes: u64,
    pub modified_ns: Option<u128>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeManifest {
    pub schema_version: u32,
    pub archpilot_version: String,
    pub repository_id: String,
    pub snapshot_id: SnapshotId,
    pub root: String,
    pub git_head: Option<String>,
    pub dirty_digest: Option<String>,
    pub config_hash: String,
    pub parser_versions: BTreeMap<String, String>,
    pub lsp_versions: BTreeMap<String, String>,
    pub generated_at: DateTime<Utc>,
    pub files: BTreeMap<String, FileFingerprint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Missing,
    Checking,
    Fresh,
    Stale,
    Incompatible,
}

#[must_use]
pub fn stable_id(prefix: &str, parts: &[&str]) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in parts {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{prefix}-{}", &hasher.finalize().to_hex()[..16])
}

pub fn resolve_repo_path(root: &Path, requested: &Path) -> Result<PathBuf, CoreError> {
    if requested.is_absolute() {
        return Err(CoreError::AbsolutePath(requested.to_path_buf()));
    }
    let root = root
        .canonicalize()
        .map_err(|_| CoreError::OutsideRepository(root.to_path_buf()))?;
    let target = root
        .join(requested)
        .canonicalize()
        .map_err(|_| CoreError::OutsideRepository(requested.to_path_buf()))?;
    if target == root || target.starts_with(&root) {
        return Ok(target);
    }
    Err(CoreError::OutsideRepository(target))
}

impl RepositorySnapshot {
    pub fn validate_evidence_ids<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a EvidenceId>,
    ) -> Result<(), CoreError> {
        for id in ids {
            if !self.evidence.iter().any(|evidence| &evidence.id == id) {
                return Err(CoreError::InvalidReport(format!(
                    "evidence {id} is not in snapshot {}",
                    self.id
                )));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn entity_exists(&self, id: &str) -> bool {
        self.files.iter().any(|item| item.id == id)
            || self.symbols.iter().any(|item| item.id == id)
            || self.components.iter().any(|item| item.id == id)
            || self.health.findings.iter().any(|item| item.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_ids_are_unambiguous() {
        assert_ne!(stable_id("x", &["ab", "c"]), stable_id("x", &["a", "bc"]));
        assert_eq!(stable_id("x", &["a"]), stable_id("x", &["a"]));
    }

    #[test]
    fn language_detection_covers_product_contract() {
        for extension in ["py", "ts", "js", "go", "java", "php", "rs", "cs"] {
            assert!(Language::from_extension(extension).is_some(), "{extension}");
        }
    }

    #[test]
    fn repository_configuration_rejects_secret_keys() {
        let value: toml::Value = toml::from_str("provider_api_key = 'secret'").expect("toml");
        assert!(reject_secret_keys(&value, "").is_err());
    }

    #[test]
    fn repository_env_file_loads_environment_variables() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            temp.path().join(".env"),
            "TEST_ARCHPILOT_DOTENV_KEY=custom_value\nARCHPILOT_MODEL=openrouter/owl-alpha\n",
        )
        .expect("write");
        let config = AppConfig::load(temp.path()).expect("load config");
        assert_eq!(config.model.as_deref(), Some("openrouter/owl-alpha"));
        assert_eq!(
            std::env::var("TEST_ARCHPILOT_DOTENV_KEY").as_deref(),
            Ok("custom_value")
        );
    }
}

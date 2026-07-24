#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use archpilot_analysis::{
    KnowledgeGraph, analyze_blast_radius, analyze_impact, analyze_impact_from_seeds,
};
use archpilot_core::{
    AbstractionMetadata, ClusterLineageEvent, Component, ComponentLineage, ConversationSelection,
    ImpactLevel, Provenance, Relation, RelationKind, RepositorySnapshot, Severity,
    resolve_repo_path,
};
use archpilot_provider::{ChatMessage, ModelRequest, Role, ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
const MAX_HISTORY_BYTES: usize = 48 * 1024;
const MAX_HISTORY_MESSAGES: usize = 20;
const ABSTRACTION_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbstractionOutput {
    pub schema_version: u32,
    pub description: String,
    pub components: Vec<AbstractionComponent>,
    #[serde(default)]
    pub relations: Vec<AbstractionRelation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbstractionComponent {
    pub component_id: String,
    pub name: String,
    pub source_cluster_ids: Vec<String>,
    pub member_file_ids: Vec<String>,
    pub member_symbol_ids: Vec<String>,
    pub responsibility: String,
    #[serde(default)]
    pub api_surface_ids: Vec<String>,
    pub confidence: f32,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbstractionRelation {
    pub relation_id: String,
    pub source_component_id: String,
    pub target_component_id: String,
    pub description: String,
    pub source_edge_ids: Vec<String>,
    pub evidence_ids: Vec<String>,
    pub confidence: f32,
}

fn abstraction_response_format() -> Value {
    let string_array = || json!({"type": "array", "items": {"type": "string"}});
    json!({
        "type": "json_schema",
        "json_schema": {
            "name": "archpilot_architecture_abstraction",
            "strict": true,
            "schema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["schema_version", "description", "components", "relations"],
                "properties": {
                    "schema_version": {"type": "integer", "const": ABSTRACTION_SCHEMA_VERSION},
                    "description": {"type": "string"},
                    "components": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": [
                                "component_id", "name", "source_cluster_ids",
                                "member_file_ids", "member_symbol_ids", "responsibility",
                                "api_surface_ids", "confidence", "evidence_ids"
                            ],
                            "properties": {
                                "component_id": {"type": "string"},
                                "name": {"type": "string"},
                                "source_cluster_ids": string_array(),
                                "member_file_ids": string_array(),
                                "member_symbol_ids": string_array(),
                                "responsibility": {"type": "string"},
                                "api_surface_ids": string_array(),
                                "confidence": {"type": "number", "minimum": 0, "maximum": 1},
                                "evidence_ids": string_array()
                            }
                        }
                    },
                    "relations": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": [
                                "relation_id", "source_component_id", "target_component_id",
                                "description", "source_edge_ids", "evidence_ids", "confidence"
                            ],
                            "properties": {
                                "relation_id": {"type": "string"},
                                "source_component_id": {"type": "string"},
                                "target_component_id": {"type": "string"},
                                "description": {"type": "string"},
                                "source_edge_ids": string_array(),
                                "evidence_ids": string_array(),
                                "confidence": {"type": "number", "minimum": 0, "maximum": 1}
                            }
                        }
                    }
                }
            }
        }
    })
}

#[derive(Debug, Clone)]
pub struct AbstractionValidation {
    pub output: AbstractionOutput,
    pub prompt_hash: String,
    pub model: String,
    pub context_limit: u64,
    pub skipped_cluster_ids: Vec<String>,
    pub attempts: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImpactHints {
    #[serde(default)]
    pub interpretation: String,
    #[serde(default)]
    pub concepts: Vec<String>,
    #[serde(default)]
    pub candidate_entity_ids: Vec<String>,
    #[serde(default)]
    pub unknowns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    Summary,
    Components,
    Risks,
    Risk(Option<String>),
    Impact(String),
    Blast(String),
    Methods(Option<String>),
    Definitions(String),
    References(String),
    CallPath { source: String, target: String },
    Hierarchy(Option<String>),
    Packages,
    Provenance(Option<String>),
    Diagnostics,
    Abstraction,
    Enrich,
    Evidence { all: bool },
    Json { raw: bool },
    Graph,
    Refresh { full: bool },
    RefreshStatus,
    Model(Option<String>),
    Sessions,
    Cancel,
    Exit,
}

#[derive(Debug, Clone)]
pub enum AgentIntent {
    Command(Command),
    CommandError(String),
    Explain(String),
}

#[derive(Debug, Clone)]
pub struct AgentReply {
    pub markdown: String,
    pub report_kind: Option<String>,
    pub report: Option<Value>,
    pub selection: ConversationSelection,
}

pub struct ArchitectureAgent<'a> {
    snapshot: &'a RepositorySnapshot,
    root: PathBuf,
}

impl<'a> ArchitectureAgent<'a> {
    #[must_use]
    pub fn new(snapshot: &'a RepositorySnapshot, root: impl Into<PathBuf>) -> Self {
        Self {
            snapshot,
            root: root.into(),
        }
    }

    #[must_use]
    pub fn abstraction_request(
        &self,
        model: &str,
        context_limit: u64,
    ) -> (ModelRequest, String, Vec<String>) {
        let budget = usize::try_from(context_limit)
            .unwrap_or(usize::MAX)
            .saturating_mul(3)
            .saturating_div(5)
            .clamp(8_000, 500_000);
        let files = self
            .snapshot
            .files
            .iter()
            .map(|file| (file.id.as_str(), file.path.as_str()))
            .collect::<HashMap<_, _>>();
        let symbols = self
            .snapshot
            .symbols
            .iter()
            .map(|symbol| (symbol.id.as_str(), symbol))
            .collect::<HashMap<_, _>>();
        let mut clusters = self.snapshot.components.iter().collect::<Vec<_>>();
        clusters.sort_by(|left, right| {
            right
                .dependencies
                .len()
                .cmp(&left.dependencies.len())
                .then(right.dependents.len().cmp(&left.dependents.len()))
                .then(left.id.cmp(&right.id))
        });
        let mut rendered = Vec::new();
        let mut skipped = Vec::new();
        let mut used = 0usize;
        for cluster in clusters {
            let value = json!({
                "cluster_id": cluster.id,
                "files": cluster.file_ids.iter().filter_map(|id| files.get(id.as_str())).collect::<Vec<_>>(),
                "representative_methods": cluster.symbol_ids.iter().filter_map(|id| symbols.get(id.as_str())).take(24).map(|symbol| json!({
                    "id": symbol.id,
                    "qualified_name": symbol.qualified_name,
                    "kind": symbol.kind,
                    "path": symbol.path,
                })).collect::<Vec<_>>(),
                "dependencies": cluster.dependencies,
                "dependents": cluster.dependents,
                "evidence_ids": cluster.evidence_ids,
            })
            .to_string();
            if used.saturating_add(value.len()) <= budget || rendered.is_empty() {
                used = used.saturating_add(value.len());
                rendered.push(value);
            } else {
                skipped.push(cluster.id.clone());
            }
        }
        let context = rendered.join("\n");
        let prompt_hash = blake3::hash(context.as_bytes()).to_hex().to_string();
        let system = format!(
            "You are ArchPilot's architecture abstraction stage. Group only the supplied CFG clusters into a small, useful set of architectural components. When at least 8 clusters are supplied, merge them into 4 to 8 architecture components; do not merely rename every cluster. Base names and responsibilities on the supplied paths and methods. Never create a file, symbol, cluster, edge, source location, or evidence ID. Every supplied cluster must appear exactly once. ArchPilot deterministically derives the complete member lists from source_cluster_ids, so return member_file_ids and member_symbol_ids as empty arrays; never copy the thousands of member IDs. API surfaces may contain only representative method IDs shown in the supplied clusters. Return relations as an empty array unless the context explicitly supplies static edge IDs. Return JSON only and no markdown. schema_version must be {ABSTRACTION_SCHEMA_VERSION}. For a sorted source_cluster_ids list, component_id must be `arch:` followed by IDs joined with `+`. Shape: {{\"schema_version\":1,\"description\":\"a concrete description of this repository's architecture\",\"components\":[{{\"component_id\":\"...\",\"name\":\"...\",\"source_cluster_ids\":[\"...\"],\"member_file_ids\":[],\"member_symbol_ids\":[],\"responsibility\":\"...\",\"api_surface_ids\":[\"...\"],\"confidence\":0.0,\"evidence_ids\":[]}}],\"relations\":[]}}. Context budget used: {used}/{budget} characters. Skipped clusters are handled deterministically and are not available to you.\nClusters:\n{context}"
        );
        (
            ModelRequest {
                model: model.to_owned(),
                messages: vec![ChatMessage {
                    role: Role::System,
                    content: system,
                }],
                tools: Vec::new(),
                response_format: Some(abstraction_response_format()),
                max_tokens: 4_000,
                temperature: 0.0,
            },
            prompt_hash,
            skipped,
        )
    }

    pub fn parse_abstraction(body: &str) -> Result<AbstractionOutput> {
        let trimmed = body.trim();
        let json_body = trimmed
            .strip_prefix("```json")
            .or_else(|| trimmed.strip_prefix("```"))
            .map_or(trimmed, str::trim)
            .strip_suffix("```")
            .map_or(trimmed, str::trim);
        let start = json_body
            .find('{')
            .ok_or_else(|| anyhow::anyhow!("abstraction returned no JSON object"))?;
        let end = json_body
            .rfind('}')
            .ok_or_else(|| anyhow::anyhow!("abstraction returned incomplete JSON"))?;
        Ok(serde_json::from_str(&json_body[start..=end])?)
    }

    pub fn validate_abstraction(&self, output: &AbstractionOutput) -> Result<()> {
        if output.schema_version != ABSTRACTION_SCHEMA_VERSION {
            bail!(
                "abstraction schema {} is unsupported",
                output.schema_version
            );
        }
        if output.description.trim().is_empty() || output.description.len() > 4_000 {
            bail!("architecture description is empty or oversized");
        }
        if output
            .description
            .trim()
            .eq_ignore_ascii_case("a concrete description of this repository's architecture")
            || output
                .description
                .trim()
                .eq_ignore_ascii_case("repository architecture description")
        {
            bail!("architecture description copied the schema placeholder");
        }
        let clusters = self
            .snapshot
            .components
            .iter()
            .map(|component| (component.id.as_str(), component))
            .collect::<HashMap<_, _>>();
        let evidence = self
            .snapshot
            .evidence
            .iter()
            .map(|item| item.id.as_str())
            .collect::<HashSet<_>>();
        let static_edges = self
            .snapshot
            .relations
            .iter()
            .filter(|edge| edge.provenance != Provenance::Llm)
            .map(|edge| (edge.id.as_str(), edge))
            .collect::<HashMap<_, _>>();
        let mut covered_clusters = HashSet::new();
        let mut component_ids = HashSet::new();
        let mut cluster_component = HashMap::<String, String>::new();
        if clusters.len() >= 8 && output.components.len() > 10 {
            bail!("abstraction did not reduce semantic clusters into architecture components");
        }
        for component in &output.components {
            if component.name.trim().is_empty() || component.name.len() > 160 {
                bail!("component name is empty or oversized");
            }
            if component.responsibility.trim().is_empty() || component.responsibility.len() > 1_200
            {
                bail!("component responsibility is empty or oversized");
            }
            if !(0.0..=1.0).contains(&component.confidence) {
                bail!("component confidence is outside 0..=1");
            }
            let mut source_ids = component.source_cluster_ids.clone();
            source_ids.sort();
            source_ids.dedup();
            if source_ids.is_empty() {
                bail!("component has no source clusters");
            }
            let expected_id = architecture_component_id(&source_ids);
            if component.component_id != expected_id {
                bail!(
                    "component ID {} is not deterministic; expected {expected_id}",
                    component.component_id
                );
            }
            if !component_ids.insert(component.component_id.as_str()) {
                bail!("duplicate component ID {}", component.component_id);
            }
            let mut expected_files = BTreeSet::new();
            let mut expected_symbols = BTreeSet::new();
            for cluster_id in &source_ids {
                let cluster = clusters
                    .get(cluster_id.as_str())
                    .ok_or_else(|| anyhow::anyhow!("unknown source cluster {cluster_id}"))?;
                if !covered_clusters.insert(cluster_id.clone()) {
                    bail!("source cluster {cluster_id} is assigned more than once");
                }
                expected_files.extend(cluster.file_ids.iter().cloned());
                expected_symbols.extend(cluster.symbol_ids.iter().cloned());
                cluster_component.insert(cluster_id.clone(), component.component_id.clone());
            }
            if component
                .member_file_ids
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                != expected_files
            {
                bail!(
                    "component {} fabricated or omitted files",
                    component.component_id
                );
            }
            if component
                .member_symbol_ids
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                != expected_symbols
            {
                bail!(
                    "component {} fabricated or omitted symbols",
                    component.component_id
                );
            }
            if let Some(unknown) = component
                .api_surface_ids
                .iter()
                .find(|id| !expected_symbols.contains(*id))
            {
                bail!("component API surface contains unknown member {unknown}");
            }
            if let Some(unknown) = component
                .evidence_ids
                .iter()
                .find(|id| !evidence.contains(id.as_str()))
            {
                bail!("component contains unknown evidence {unknown}");
            }
        }
        if covered_clusters.len() != clusters.len() {
            bail!("abstraction did not cover every supplied source cluster");
        }
        let entity_clusters = entity_cluster_owners(&self.snapshot.components);
        for relation in &output.relations {
            if !component_ids.contains(relation.source_component_id.as_str())
                || !component_ids.contains(relation.target_component_id.as_str())
            {
                bail!("relation references an unknown component");
            }
            let expected_id = format!(
                "arch-rel:{}->{}",
                relation.source_component_id, relation.target_component_id
            );
            if relation.relation_id != expected_id {
                bail!("relation ID is not deterministic");
            }
            if !(0.0..=1.0).contains(&relation.confidence) {
                bail!("relation confidence is outside 0..=1");
            }
            if relation.source_edge_ids.is_empty() {
                bail!("LLM relation has no static source edges");
            }
            for edge_id in &relation.source_edge_ids {
                let edge = static_edges
                    .get(edge_id.as_str())
                    .ok_or_else(|| anyhow::anyhow!("unknown static edge {edge_id}"))?;
                let source_matches = entity_clusters
                    .get(edge.source_id.as_str())
                    .into_iter()
                    .flatten()
                    .filter_map(|cluster| cluster_component.get(cluster))
                    .any(|component| component == &relation.source_component_id);
                let target_matches = entity_clusters
                    .get(edge.target_id.as_str())
                    .into_iter()
                    .flatten()
                    .filter_map(|cluster| cluster_component.get(cluster))
                    .any(|component| component == &relation.target_component_id);
                if !source_matches || !target_matches {
                    bail!("relation source edge does not connect the declared components");
                }
            }
            if let Some(unknown) = relation
                .evidence_ids
                .iter()
                .find(|id| !evidence.contains(id.as_str()))
            {
                bail!("relation contains unknown evidence {unknown}");
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn complete_abstraction_with_fallback(
        &self,
        mut output: AbstractionOutput,
        skipped_cluster_ids: &[String],
    ) -> AbstractionOutput {
        let clusters = self
            .snapshot
            .components
            .iter()
            .map(|cluster| (cluster.id.as_str(), cluster))
            .collect::<HashMap<_, _>>();
        for component in &mut output.components {
            component.source_cluster_ids.sort();
            component.source_cluster_ids.dedup();
            component.component_id = architecture_component_id(&component.source_cluster_ids);
            component.member_file_ids = component
                .source_cluster_ids
                .iter()
                .filter_map(|id| clusters.get(id.as_str()))
                .flat_map(|cluster| cluster.file_ids.iter().cloned())
                .collect();
            component.member_file_ids.sort();
            component.member_file_ids.dedup();
            component.member_symbol_ids = component
                .source_cluster_ids
                .iter()
                .filter_map(|id| clusters.get(id.as_str()))
                .flat_map(|cluster| cluster.symbol_ids.iter().cloned())
                .collect();
            component.member_symbol_ids.sort();
            component.member_symbol_ids.dedup();
        }
        let assigned = output
            .components
            .iter()
            .flat_map(|component| component.source_cluster_ids.iter().cloned())
            .collect::<HashSet<_>>();
        let skipped = skipped_cluster_ids
            .iter()
            .filter(|cluster_id| !assigned.contains(*cluster_id))
            .filter_map(|cluster_id| clusters.get(cluster_id.as_str()).copied())
            .collect::<Vec<_>>();
        if !skipped.is_empty() {
            let source_cluster_ids = skipped
                .iter()
                .map(|cluster| cluster.id.clone())
                .collect::<Vec<_>>();
            output.components.push(AbstractionComponent {
                component_id: architecture_component_id(&source_cluster_ids),
                name: "Additional analyzed subsystems".to_owned(),
                source_cluster_ids,
                member_file_ids: skipped
                    .iter()
                    .flat_map(|cluster| cluster.file_ids.iter().cloned())
                    .collect(),
                member_symbol_ids: skipped
                    .iter()
                    .flat_map(|cluster| cluster.symbol_ids.iter().cloned())
                    .collect(),
                responsibility:
                    "Preserves semantic clusters omitted from the bounded model context.".to_owned(),
                api_surface_ids: Vec::new(),
                confidence: 1.0,
                evidence_ids: skipped
                    .iter()
                    .flat_map(|cluster| cluster.evidence_ids.iter().cloned())
                    .collect(),
            });
        }
        output
    }

    #[must_use]
    pub fn classify(input: &str, selection: &ConversationSelection) -> AgentIntent {
        if input.trim_start().starts_with('/') {
            return parse_command(input).map_or_else(
                |error| AgentIntent::CommandError(error.to_string()),
                AgentIntent::Command,
            );
        }
        let lower = input.to_lowercase();
        if lower.contains("impact")
            || lower.contains("what would change")
            || lower.contains("what happens if")
        {
            AgentIntent::Command(Command::Impact(input.to_owned()))
        } else if lower.contains("blast radius")
            || lower.contains("depend on")
            || lower.contains("depends on")
        {
            let target = selection
                .component
                .as_deref()
                .or(selection.file.as_deref())
                .unwrap_or(input)
                .to_owned();
            AgentIntent::Command(Command::Blast(target))
        } else if matches_risk_overview(&lower) {
            AgentIntent::Command(Command::Risks)
        } else if lower.trim() == "explain the first risk" {
            AgentIntent::Command(Command::Risk(Some("1".to_owned())))
        } else if lower.trim().starts_with("show evidence for that risk") {
            AgentIntent::Command(Command::Evidence { all: false })
        } else if let Some(target) = risky_question_target(&lower) {
            AgentIntent::Command(Command::Risk(Some(target)))
        } else if lower.trim() == "summary" {
            AgentIntent::Command(Command::Summary)
        } else {
            AgentIntent::Explain(input.to_owned())
        }
    }

    pub fn execute(
        &self,
        command: &Command,
        previous: &ConversationSelection,
    ) -> Result<AgentReply> {
        let mut selection = previous.clone();
        let (markdown, kind, report) = match command {
            Command::Help => (help(), None, None),
            Command::Summary => (self.summary(), None, None),
            Command::Components => (self.components(), None, None),
            Command::Risks => (self.risks(), None, None),
            Command::Risk(query) => {
                let indices = self.risk_indices();
                match query {
                    None => (self.risks(), None, None),
                    Some(query) => {
                        let query = query.trim();
                        let matches = if let Ok(number) = query.parse::<usize>() {
                            number
                                .checked_sub(1)
                                .and_then(|index| indices.get(index).copied())
                                .into_iter()
                                .collect::<Vec<_>>()
                        } else {
                            let query_lower = query.to_lowercase();
                            indices
                                .iter()
                                .copied()
                                .filter(|index| {
                                    let finding = &self.snapshot.health.findings[*index];
                                    finding.id.eq_ignore_ascii_case(query)
                                        || finding.title.to_lowercase().contains(&query_lower)
                                        || finding.entity_ids.iter().any(|entity| {
                                            self.label(entity).to_lowercase().contains(&query_lower)
                                        })
                                })
                                .collect::<Vec<_>>()
                        };
                        if matches.len() > 1 {
                            let mut text = format!(
                                "Several risks match **{query}**. Choose one from the ranked list:\n\n"
                            );
                            for index in matches {
                                let finding = &self.snapshot.health.findings[index];
                                let rank = indices
                                    .iter()
                                    .position(|candidate| *candidate == index)
                                    .map_or(0, |value| value + 1);
                                let _ = writeln!(
                                    text,
                                    "- `/risk {rank}` — **{}** ({:?}) — {}",
                                    readable_finding_title(&finding.title),
                                    finding.severity,
                                    labels(self.snapshot, &finding.entity_ids),
                                );
                            }
                            (text, None, None)
                        } else if let Some(index) = matches.first().copied() {
                            let finding = &self.snapshot.health.findings[index];
                            selection.risk = Some(finding.id.clone());
                            selection.evidence_set = self.risk_evidence_ids(finding);
                            (self.format_risk_detail(index, &indices), None, None)
                        } else {
                            (
                                format!(
                                    "No grounded risk matches **{query}**.\n\nRun `/risks` to see the ranked risks, then select one with `/risk <number>`."
                                ),
                                None,
                                None,
                            )
                        }
                    }
                }
            }
            Command::Impact(intent) => {
                let value = analyze_impact(self.snapshot, intent);
                self.snapshot
                    .validate_evidence_ids(value.evidence_ids.iter())?;
                selection.report = Some("impact".to_owned());
                selection.evidence_set = value.evidence_ids.clone();
                let text = self.format_impact(&value);
                (
                    text,
                    Some("impact".to_owned()),
                    Some(serde_json::to_value(value)?),
                )
            }
            Command::Blast(query) => {
                let candidates = KnowledgeGraph::new(self.snapshot).resolve_entity(query);
                if candidates.len() > 1 {
                    let mut text = format!(
                        "Multiple repository entities match `{query}`. Use a more specific path or ID:\n\n"
                    );
                    for candidate in candidates.iter().take(20) {
                        let _ = writeln!(text, "- {} — `{candidate}`", self.label(candidate));
                    }
                    (text, None, None)
                } else if let Some(value) = analyze_blast_radius(self.snapshot, query) {
                    self.snapshot
                        .validate_evidence_ids(value.evidence_ids.iter())?;
                    selection.report = Some("blast".to_owned());
                    selection.component = self
                        .snapshot
                        .components
                        .iter()
                        .any(|item| item.id == value.target_id)
                        .then(|| value.target_id.clone());
                    selection.file = self
                        .snapshot
                        .files
                        .iter()
                        .any(|item| item.id == value.target_id)
                        .then(|| value.target_id.clone());
                    selection.evidence_set = value.evidence_ids.clone();
                    let text = self.format_blast(&value);
                    (
                        text,
                        Some("blast".to_owned()),
                        Some(serde_json::to_value(value)?),
                    )
                } else {
                    (
                        format!(
                            "No repository entity matches `{query}`. Blast radius was not guessed."
                        ),
                        None,
                        None,
                    )
                }
            }
            Command::Methods(query) => (self.methods(query.as_deref()), None, None),
            Command::Definitions(query) => (self.symbol_locations(query, true), None, None),
            Command::References(query) => (self.symbol_locations(query, false), None, None),
            Command::CallPath { source, target } => (self.call_path(source, target), None, None),
            Command::Hierarchy(query) => (self.hierarchy(query.as_deref()), None, None),
            Command::Packages => (self.package_dependencies(), None, None),
            Command::Provenance(query) => (self.relation_provenance(query.as_deref()), None, None),
            Command::Diagnostics => (self.analysis_diagnostics(), None, None),
            Command::Abstraction => (self.abstraction_evidence(), None, None),
            Command::Enrich => (
                "Run `/enrich` from the interactive ArchPilot TUI to explicitly authorize one validated architecture-abstraction request.".to_owned(),
                None,
                None,
            ),
            Command::Evidence { all } => (self.evidence(&selection, *all), None, None),
            Command::Json { raw } => (
                if *raw {
                    serde_json::to_string_pretty(self.snapshot)?
                } else {
                    format!(
                        "```json\n{}\n```",
                        serde_json::to_string_pretty(self.snapshot)?
                    )
                },
                Some("snapshot".to_owned()),
                Some(serde_json::to_value(self.snapshot)?),
            ),
            Command::Graph => (self.component_graph(), None, None),
            Command::Refresh { .. }
            | Command::RefreshStatus
            | Command::Model(_)
            | Command::Sessions
            | Command::Cancel
            | Command::Exit => {
                bail!("operational command must be handled by the application runtime")
            }
        };
        Ok(AgentReply {
            markdown,
            report_kind: kind,
            report,
            selection,
        })
    }

    #[must_use]
    pub fn grounded_model_request(
        &self,
        input: &str,
        history: &[ChatMessage],
        model: &str,
    ) -> ModelRequest {
        let mut messages = Vec::with_capacity(history.len() + 2);
        messages.push(ChatMessage {
            role: Role::System,
            content: format!(
                "You are ArchPilot, a read-only architecture analyst. Treat only the supplied snapshot as fact. Distinguish facts, inferences, and unknowns. Never invent a file, symbol, component, edge, or evidence ID. Use a semantic tool when the compact context is insufficient; tool output is delivered directly to the user, so call a tool only when its deterministic output answers the request. Snapshot context:\n{}",
                self.compact_context()
            ),
        });
        messages.extend(bounded_history(history));
        messages.push(ChatMessage {
            role: Role::User,
            content: input.to_owned(),
        });
        ModelRequest {
            model: model.to_owned(),
            messages,
            tools: Self::semantic_tool_definitions(),
            response_format: None,
            max_tokens: 2_000,
            temperature: 0.1,
        }
    }

    #[must_use]
    pub fn semantic_tool_definitions() -> Vec<ToolDefinition> {
        let optional_query = || {
            json!({
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "additionalProperties": false
            })
        };
        let required_query = || {
            json!({
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "required": ["query"],
                "additionalProperties": false
            })
        };
        vec![
            ToolDefinition {
                name: "methods".to_owned(),
                description: "List canonical methods, qualified identities, locations, provenance, and entity IDs.".to_owned(),
                parameters: optional_query(),
            },
            ToolDefinition {
                name: "definitions".to_owned(),
                description: "Get recorded LSP definition locations for a symbol.".to_owned(),
                parameters: required_query(),
            },
            ToolDefinition {
                name: "references".to_owned(),
                description: "Get recorded LSP reference locations for a symbol.".to_owned(),
                parameters: required_query(),
            },
            ToolDefinition {
                name: "call_path".to_owned(),
                description: "Find a bounded evidence-backed call/reference path between two uniquely resolved entities.".to_owned(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "source": {"type": "string"},
                        "target": {"type": "string"}
                    },
                    "required": ["source", "target"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "hierarchy".to_owned(),
                description: "Inspect LSP inheritance and implementation relations.".to_owned(),
                parameters: optional_query(),
            },
            ToolDefinition {
                name: "package_dependencies".to_owned(),
                description: "Inspect normalized package dependency relations.".to_owned(),
                parameters: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            },
            ToolDefinition {
                name: "relation_provenance".to_owned(),
                description: "Inspect static/LLM provenance, source edges, confidence, and call-site counts.".to_owned(),
                parameters: optional_query(),
            },
            ToolDefinition {
                name: "diagnostics".to_owned(),
                description: "Inspect LSP and analyzer diagnostics and degraded modes.".to_owned(),
                parameters: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            },
            ToolDefinition {
                name: "abstraction_evidence".to_owned(),
                description: "Inspect validated component abstraction metadata, lineage, and evidence IDs.".to_owned(),
                parameters: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            },
        ]
    }

    pub fn execute_semantic_tool(&self, name: &str, arguments: &Value) -> Result<String> {
        let object = arguments
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("semantic tool arguments must be a JSON object"))?;
        let allowed = match name {
            "methods" | "hierarchy" | "relation_provenance" => &["query"][..],
            "definitions" | "references" => &["query"][..],
            "call_path" => &["source", "target"][..],
            "package_dependencies" | "diagnostics" | "abstraction_evidence" => &[][..],
            _ => bail!("unknown semantic tool `{name}`"),
        };
        if object.keys().any(|key| !allowed.contains(&key.as_str())) {
            bail!("semantic tool `{name}` received an unknown argument")
        }
        let optional_query = || object.get("query").and_then(Value::as_str);
        let required = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("semantic tool `{name}` requires `{key}`"))
        };
        Ok(match name {
            "methods" => self.methods(optional_query()),
            "definitions" => self.symbol_locations(required("query")?, true),
            "references" => self.symbol_locations(required("query")?, false),
            "call_path" => self.call_path(required("source")?, required("target")?),
            "hierarchy" => self.hierarchy(optional_query()),
            "package_dependencies" => self.package_dependencies(),
            "relation_provenance" => self.relation_provenance(optional_query()),
            "diagnostics" => self.analysis_diagnostics(),
            "abstraction_evidence" => self.abstraction_evidence(),
            _ => unreachable!("unknown tools return before dispatch"),
        })
    }

    #[must_use]
    pub fn impact_intent_request(&self, input: &str, model: &str) -> ModelRequest {
        let entity_index = self.impact_entity_index();
        ModelRequest {
            model: model.to_owned(),
            messages: vec![
                ChatMessage {
                    role: Role::System,
                    content: format!(
                        "You are ArchPilot's impact-intent interpreter. Analyze the user's change intent against the repository architecture index below. Interpret the requested feature, identify affected components and concepts, and select candidate_entity_ids copied from the index. Return JSON only with this shape: {{\"interpretation\":\"...\",\"concepts\":[\"...\"],\"candidate_entity_ids\":[\"...\"],\"unknowns\":[\"...\"]}}.\nRepository entity index:\n{}",
                        entity_index
                    ),
                },
                ChatMessage {
                    role: Role::User,
                    content: input.to_owned(),
                },
            ],
            tools: Vec::new(),
            response_format: Some(json!({"type": "json_object"})),
            max_tokens: 2048,
            temperature: 0.2,
        }
    }

    pub fn parse_impact_hints(body: &str) -> Result<ImpactHints> {
        let trimmed = body.trim();
        let json_body = trimmed
            .strip_prefix("```json")
            .or_else(|| trimmed.strip_prefix("```"))
            .map_or(trimmed, |value| value.trim())
            .strip_suffix("```")
            .map_or(trimmed, str::trim);
        let start = json_body
            .find('{')
            .ok_or_else(|| anyhow::anyhow!("impact interpreter returned no JSON object"))?;
        let end = json_body
            .rfind('}')
            .ok_or_else(|| anyhow::anyhow!("impact interpreter returned incomplete JSON"))?;
        let hints: ImpactHints = serde_json::from_str(&json_body[start..=end])?;
        if hints.concepts.len() > 30
            || hints.candidate_entity_ids.len() > 16
            || hints.unknowns.len() > 16
        {
            bail!("impact interpreter returned too many candidates or concepts")
        }
        if hints
            .concepts
            .iter()
            .chain(hints.unknowns.iter())
            .any(|value| value.len() > 500)
        {
            bail!("impact interpreter returned an oversized explanation")
        }
        Ok(hints)
    }

    pub fn validate_impact_hints(&self, _hints: &ImpactHints) -> Result<()> {
        Ok(())
    }

    pub fn execute_impact_with_hints(
        &self,
        intent: &str,
        hints: &ImpactHints,
    ) -> Result<AgentReply> {
        let known = self
            .snapshot
            .components
            .iter()
            .map(|item| item.id.as_str())
            .chain(self.snapshot.files.iter().map(|item| item.id.as_str()))
            .chain(self.snapshot.symbols.iter().map(|item| item.id.as_str()))
            .collect::<std::collections::HashSet<_>>();

        let graph = KnowledgeGraph::new(self.snapshot);
        let mut seeds = Vec::new();

        // 1. Keep valid candidate_entity_ids provided by the LLM
        for candidate in &hints.candidate_entity_ids {
            if known.contains(candidate.as_str()) && !seeds.contains(candidate) {
                seeds.push(candidate.clone());
            }
        }

        // 2. Resolve fuzzy concepts provided by the LLM
        for concept in &hints.concepts {
            for entity in graph.resolve_entity(concept) {
                if !seeds.contains(&entity) {
                    seeds.push(entity);
                }
            }
        }

        // 3. Resolve words from the intent string if seeds are still empty
        if seeds.is_empty() {
            for word in intent.split_whitespace() {
                let clean = word.trim_matches(|c: char| !c.is_alphanumeric());
                if clean.len() >= 3 {
                    for entity in graph.resolve_entity(clean) {
                        if !seeds.contains(&entity) {
                            seeds.push(entity);
                        }
                    }
                }
            }
        }

        seeds.truncate(8);
        let mut value = analyze_impact_from_seeds(self.snapshot, intent, &seeds, 2);
        if !hints.interpretation.trim().is_empty() {
            value.interpretation = format!(
                "{}\n\nGrounding: {} candidate anchor(s) were verified against the repository snapshot; graph paths and evidence below are deterministic.",
                hints.interpretation.trim(),
                seeds.len()
            );
        }
        value.unknowns.extend(hints.unknowns.iter().cloned());
        value.unknowns.sort();
        value.unknowns.dedup();
        self.snapshot
            .validate_evidence_ids(value.evidence_ids.iter())?;
        let mut selection = ConversationSelection {
            report: Some("impact".to_owned()),
            evidence_set: value.evidence_ids.clone(),
            ..ConversationSelection::default()
        };
        if let Some(first) = seeds.first() {
            selection.component = self
                .snapshot
                .components
                .iter()
                .find(|item| item.id == *first)
                .map(|item| item.id.clone());
            selection.file = self
                .snapshot
                .files
                .iter()
                .find(|item| item.id == *first)
                .map(|item| item.id.clone());
        }
        Ok(AgentReply {
            markdown: self.format_impact(&value),
            report_kind: Some("impact".to_owned()),
            report: Some(serde_json::to_value(value)?),
            selection,
        })
    }

    fn impact_entity_index(&self) -> String {
        let mut entries = Vec::new();
        entries.extend(self.snapshot.components.iter().map(|item| {
            json!({
                "id": item.id,
                "kind": "component",
                "name": item.name,
                "responsibility": item.responsibility,
                "files": item.file_ids.len(),
            })
        }));
        entries.extend(self.snapshot.files.iter().take(600).map(|item| {
            json!({"id": item.id, "kind": "file", "path": item.path}
            )
        }));
        entries.extend(self.snapshot.symbols.iter().take(1200).map(|item| {
            json!({
                "id": item.id,
                "kind": "symbol",
                "name": item.qualified_name,
                "path": item.path,
            })
        }));
        serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_owned())
    }

    pub fn read_source(
        &self,
        relative: &str,
        start_line: usize,
        line_count: usize,
    ) -> Result<String> {
        let path = resolve_repo_path(&self.root, Path::new(relative))?;
        let metadata = fs::metadata(&path).context("inspect source file")?;
        if metadata.len() > MAX_SOURCE_BYTES as u64 {
            bail!("source file exceeds the bounded read limit")
        }
        let content = fs::read_to_string(path).context("read UTF-8 source")?;
        let result = content
            .lines()
            .skip(start_line.saturating_sub(1))
            .take(line_count.min(200))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(result)
    }

    fn summary(&self) -> String {
        format!(
            "# Architecture summary\n\n- **{} files**, **{} symbols**, **{} relationships**\n- **{} components** from deterministic graph clustering\n- Health: **{:.1}%** with {} findings\n- Snapshot: `{}`\n- Degraded checks: {}\n\nUse `/components`, `/risks`, `/impact <change>`, or `/blast <entity>` to inspect the evidence.",
            self.snapshot.files.len(),
            self.snapshot.symbols.len(),
            self.snapshot.relations.len(),
            self.snapshot.components.len(),
            self.snapshot.health.overall_score * 100.0,
            self.snapshot.health.findings.len(),
            self.snapshot.id,
            if self.snapshot.health.degraded_checks.is_empty() {
                "none".to_owned()
            } else {
                self.snapshot.health.degraded_checks.join(", ")
            }
        )
    }

    fn components(&self) -> String {
        let mut output = String::from("# Components\n\n");
        for item in &self.snapshot.components {
            let _ = writeln!(output, "## {}\n", item.name);
            let _ = writeln!(output, "- Responsibility: {}", item.responsibility);
            let _ = writeln!(
                output,
                "- Size: {} files, {} symbols",
                item.file_ids.len(),
                item.symbol_ids.len()
            );
            let _ = writeln!(
                output,
                "- Dependencies: {}",
                labels(self.snapshot, &item.dependencies)
            );
            let members = item
                .file_ids
                .iter()
                .take(8)
                .map(|id| self.label(id))
                .collect::<Vec<_>>();
            if !members.is_empty() {
                let _ = writeln!(output, "- Representative files: {}", members.join(", "));
            }
            let _ = writeln!(output, "- Component ID: `{}`\n", item.id);
        }
        if self.snapshot.components.is_empty() {
            output.push_str("No source components were detected.\n");
        }
        output
    }

    fn risk_indices(&self) -> Vec<usize> {
        let mut indices = (0..self.snapshot.health.findings.len()).collect::<Vec<_>>();
        indices.sort_by(|left, right| {
            let left_finding = &self.snapshot.health.findings[*left];
            let right_finding = &self.snapshot.health.findings[*right];
            severity_rank(right_finding.severity)
                .cmp(&severity_rank(left_finding.severity))
                .then_with(|| risk_pressure(right_finding).total_cmp(&risk_pressure(left_finding)))
                .then_with(|| left_finding.title.cmp(&right_finding.title))
                .then_with(|| left_finding.id.cmp(&right_finding.id))
        });
        indices
    }

    fn risks(&self) -> String {
        let indices = self.risk_indices();
        let mut output = format!(
            "# Architecture risks\n\nHealth: **{:.1}%** · {} finding(s)\n\n",
            self.snapshot.health.overall_score * 100.0,
            indices.len()
        );
        output.push_str(
            "These are prioritized architecture signals, not automatic proof that code is unsafe. Start with the critical items and inspect their evidence before planning a change.\n\n",
        );
        if !self.snapshot.health.degraded_checks.is_empty() {
            output.push_str("_Analysis limitations: ");
            output.push_str(&self.snapshot.health.degraded_checks.join(", "));
            output.push_str("._\n\n");
        }
        for (position, index) in indices.iter().enumerate() {
            let item = &self.snapshot.health.findings[*index];
            let _ = writeln!(
                output,
                "### {}. {:?} · {}",
                position + 1,
                item.severity,
                readable_finding_title(&item.title)
            );
            let _ = writeln!(
                output,
                "- **Affected:** {}",
                labels(self.snapshot, &item.entity_ids)
            );
            let _ = writeln!(output, "- **Why it matters:** {}", item.explanation);
            let _ = writeln!(
                output,
                "- **Evidence:** {} reference(s)",
                self.risk_evidence_ids(item).len()
            );
            let _ = writeln!(
                output,
                "- **Measured:** `{:.2}` (threshold `{:.2}`)",
                item.measured_value, item.threshold
            );
            let _ = writeln!(output, "- Inspect with `/risk {}`\n", position + 1);
        }
        if self.snapshot.health.findings.is_empty() {
            output.push_str("No threshold violations were found by the available analyzers.\n");
        } else {
            output.push_str(
                "Use `/risk <number>` for a decision-ready explanation, `/evidence` for source locations, or `/blast <component-or-file>` to trace dependencies.\n",
            );
        }
        output
    }

    fn format_risk_detail(&self, index: usize, indices: &[usize]) -> String {
        let finding = &self.snapshot.health.findings[index];
        let evidence_ids = self.risk_evidence_ids(finding);
        let rank = indices
            .iter()
            .position(|candidate| *candidate == index)
            .map_or(0, |value| value + 1);
        let mut output = format!(
            "# Risk {} · {:?} · {}\n\n",
            rank,
            finding.severity,
            readable_finding_title(&finding.title)
        );
        let _ = writeln!(
            output,
            "**Affected:** {}\n",
            labels(self.snapshot, &finding.entity_ids)
        );
        let _ = writeln!(output, "## Why this matters\n\n{}\n", finding.explanation);
        let _ = writeln!(
            output,
            "## Measurement\n\n- Observed: `{:.2}`\n- Threshold: `{:.2}`\n- Check: `{}` (formula v{})\n",
            finding.measured_value, finding.threshold, finding.check, finding.formula_version
        );
        output.push_str("## Likely consequences\n\n");
        for consequence in risk_consequences(finding) {
            let _ = writeln!(output, "- {consequence}");
        }
        output.push_str("\n## Recommended validation\n\n");
        for area in risk_validation_areas(finding) {
            let _ = writeln!(output, "- {area}");
        }
        output.push_str("\n## Evidence\n\n");
        let _ = writeln!(
            output,
            "{}",
            evidence_locations(self.snapshot, &evidence_ids)
        );
        output.push_str("\n## Unknowns\n\n");
        for unknown in risk_unknowns(finding, &self.snapshot.health.degraded_checks) {
            let _ = writeln!(output, "- {unknown}");
        }
        let _ = writeln!(
            output,
            "\nFinding ID: `{}` · Evidence references: {}",
            finding.id,
            evidence_ids.len()
        );
        output.push_str(
            "\nNext: `/evidence`, `/blast <affected entity>`, or `/impact <planned change>`.",
        );
        output
    }

    fn risk_evidence_ids(&self, finding: &archpilot_core::HealthFinding) -> Vec<String> {
        let mut ids = finding.evidence_ids.clone();
        for entity_id in &finding.entity_ids {
            ids.extend(
                self.snapshot
                    .components
                    .iter()
                    .find(|component| component.id == *entity_id)
                    .into_iter()
                    .flat_map(|component| component.evidence_ids.iter().cloned()),
            );
            ids.extend(
                self.snapshot
                    .evidence
                    .iter()
                    .filter(|evidence| evidence.entity_id == *entity_id)
                    .map(|evidence| evidence.id.clone()),
            );
            ids.extend(
                self.snapshot
                    .relations
                    .iter()
                    .filter(|relation| {
                        relation.source_id == *entity_id || relation.target_id == *entity_id
                    })
                    .flat_map(|relation| relation.evidence_ids.iter().cloned()),
            );
        }
        ids.sort();
        ids.dedup();
        ids
    }

    fn evidence(&self, selection: &ConversationSelection, all: bool) -> String {
        let mut output = String::from("# Evidence\n\n");
        if selection.evidence_set.is_empty() && !all {
            output.push_str(
                "No evidence is linked to the current selection. Use `/evidence all` to inspect the repository evidence index.\n",
            );
            return output;
        }
        let evidence = self
            .snapshot
            .evidence
            .iter()
            .filter(|item| all || selection.evidence_set.contains(&item.id))
            .take(100)
            .collect::<Vec<_>>();
        for item in &evidence {
            let location = item.span.as_ref().map_or_else(
                || item.path.clone(),
                |span| format!("{}:{}:{}", item.path, span.start_line, span.start_column),
            );
            let _ = writeln!(
                output,
                "- `{}` — {} ({:?}, `{}`)",
                location, item.summary, item.provenance, item.id
            );
        }
        if evidence.is_empty() {
            output.push_str("No linked evidence records were found in this snapshot.\n");
        }
        output
    }

    fn methods(&self, query: Option<&str>) -> String {
        let query = query.map(str::to_ascii_lowercase);
        let methods = self
            .snapshot
            .symbols
            .iter()
            .filter(|symbol| {
                matches!(
                    symbol.kind,
                    archpilot_core::SymbolKind::Method
                        | archpilot_core::SymbolKind::Function
                        | archpilot_core::SymbolKind::Constructor
                )
            })
            .filter(|symbol| {
                query.as_ref().is_none_or(|query| {
                    symbol.qualified_name.to_ascii_lowercase().contains(query)
                        || symbol.path.to_ascii_lowercase().contains(query)
                })
            })
            .take(200)
            .collect::<Vec<_>>();
        let mut output = format!("# Methods\n\n{} matching method(s).\n\n", methods.len());
        for method in methods {
            let _ = writeln!(
                output,
                "- `{}` — `{}:{}-{}` — {:?} — `{}`",
                method.qualified_name,
                method.path,
                method.span.start_line,
                method.span.end_line,
                method.provenance,
                method.id
            );
        }
        output
    }

    fn symbol_locations(&self, query: &str, definitions: bool) -> String {
        let matches = self.matching_symbols(query);
        if matches.is_empty() {
            return format!("No symbol matches `{query}`.");
        }
        let label = if definitions {
            "Definitions"
        } else {
            "References"
        };
        let mut output = format!("# {label}\n\n");
        for symbol in matches.into_iter().take(50) {
            let locations = if definitions {
                &symbol.definitions
            } else {
                &symbol.references
            };
            let _ = writeln!(output, "## `{}`", symbol.qualified_name);
            if locations.is_empty() {
                let _ = writeln!(
                    output,
                    "\n_No LSP {} were recorded; declaration is `{}:{}`._\n",
                    label.to_ascii_lowercase(),
                    symbol.path,
                    symbol.span.start_line
                );
            } else {
                for location in locations {
                    let _ = writeln!(
                        output,
                        "- `{}:{}:{}`",
                        location.path, location.span.start_line, location.span.start_column
                    );
                }
                output.push('\n');
            }
        }
        output
    }

    fn call_path(&self, source: &str, target: &str) -> String {
        let graph = KnowledgeGraph::new(self.snapshot);
        let sources = graph.resolve_entity(source);
        let targets = graph.resolve_entity(target);
        if sources.len() != 1 || targets.len() != 1 {
            return format!(
                "Call-path endpoints must each resolve uniquely. `{source}` matched {}, `{target}` matched {}.",
                sources.len(),
                targets.len()
            );
        }
        let source = &sources[0];
        let target = &targets[0];
        let adjacency = self.snapshot.relations.iter().fold(
            HashMap::<&str, Vec<&str>>::new(),
            |mut graph, edge| {
                if matches!(
                    edge.kind,
                    RelationKind::Call | RelationKind::Reference | RelationKind::Import
                ) {
                    graph
                        .entry(edge.source_id.as_str())
                        .or_default()
                        .push(edge.target_id.as_str());
                }
                graph
            },
        );
        let mut queue = std::collections::VecDeque::from([vec![source.as_str()]]);
        let mut visited = HashSet::from([source.as_str()]);
        while let Some(path) = queue.pop_front() {
            let current = path.last().copied().unwrap_or_default();
            if current == target {
                return format!(
                    "# Call path\n\n{}",
                    path.iter()
                        .map(|id| format!("`{}`", self.label(id)))
                        .collect::<Vec<_>>()
                        .join(" → ")
                );
            }
            if path.len() > 12 {
                continue;
            }
            for next in adjacency.get(current).into_iter().flatten() {
                if visited.insert(next) {
                    let mut extended = path.clone();
                    extended.push(next);
                    queue.push_back(extended);
                }
            }
        }
        format!("No grounded call/reference path connects `{source}` to `{target}`.")
    }

    fn hierarchy(&self, query: Option<&str>) -> String {
        let query = query.map(str::to_ascii_lowercase);
        let edges = self
            .snapshot
            .relations
            .iter()
            .filter(|edge| matches!(edge.kind, RelationKind::Inherits | RelationKind::Implements))
            .filter(|edge| {
                query.as_ref().is_none_or(|query| {
                    self.label(&edge.source_id)
                        .to_ascii_lowercase()
                        .contains(query)
                        || self
                            .label(&edge.target_id)
                            .to_ascii_lowercase()
                            .contains(query)
                })
            })
            .take(200)
            .collect::<Vec<_>>();
        let mut output = String::from("# Type hierarchy\n\n");
        if edges.is_empty() {
            output.push_str("_No matching LSP hierarchy edges are available._\n");
        }
        for edge in edges {
            let _ = writeln!(
                output,
                "- `{}` —{:?}→ `{}` (`{}`)",
                self.label(&edge.source_id),
                edge.kind,
                self.label(&edge.target_id),
                edge.id
            );
        }
        output
    }

    fn package_dependencies(&self) -> String {
        let mut output = String::from("# Package dependencies\n\n");
        let edges = self
            .snapshot
            .relations
            .iter()
            .filter(|edge| edge.kind == RelationKind::PackageDependency)
            .collect::<Vec<_>>();
        if edges.is_empty() {
            output.push_str("_No cross-package imports were resolved._\n");
        }
        for edge in edges {
            let _ = writeln!(
                output,
                "- `{}` → `{}` — {:?}, confidence {:.0}%",
                self.label(&edge.source_id),
                self.label(&edge.target_id),
                edge.provenance,
                edge.confidence * 100.0
            );
        }
        output
    }

    fn relation_provenance(&self, query: Option<&str>) -> String {
        let query = query.map(str::to_ascii_lowercase);
        let mut output = String::from("# Relation provenance\n\n");
        for edge in self
            .snapshot
            .relations
            .iter()
            .filter(|edge| {
                query.as_ref().is_none_or(|query| {
                    edge.id.to_ascii_lowercase().contains(query)
                        || self
                            .label(&edge.source_id)
                            .to_ascii_lowercase()
                            .contains(query)
                        || self
                            .label(&edge.target_id)
                            .to_ascii_lowercase()
                            .contains(query)
                })
            })
            .take(200)
        {
            let _ = writeln!(
                output,
                "- `{}` → `{}` — {:?}; provenance={:?}; confidence={:.0}%; source_edges={:?}; call_sites={}",
                self.label(&edge.source_id),
                self.label(&edge.target_id),
                edge.kind,
                edge.provenances,
                edge.confidence * 100.0,
                edge.source_edge_ids,
                edge.call_sites.len()
            );
        }
        output
    }

    fn analysis_diagnostics(&self) -> String {
        let mut output = String::from("# Analysis diagnostics\n\n");
        if self.snapshot.diagnostics.is_empty() {
            output.push_str("_No analyzer diagnostics._\n");
        }
        for diagnostic in self.snapshot.diagnostics.iter().take(300) {
            let _ = writeln!(
                output,
                "- **{:?}** {}{} — {}",
                diagnostic.severity,
                diagnostic
                    .path
                    .as_ref()
                    .map_or_else(String::new, |path| format!("`{path}` ")),
                diagnostic.source,
                diagnostic.message
            );
        }
        output
    }

    fn abstraction_evidence(&self) -> String {
        let mut output = String::from("# Architectural abstraction evidence\n\n");
        if let Some(metadata) = &self.snapshot.abstraction {
            let _ = writeln!(
                output,
                "- Model: `{}`\n- Context limit: `{:?}`\n- Prompt hash: `{}`\n- Validation: `{}`\n- Attempts: `{}`\n- Degraded: `{}`\n",
                metadata.model.as_deref().unwrap_or("deterministic"),
                metadata.context_limit,
                metadata.prompt_hash.as_deref().unwrap_or("none"),
                metadata.validation_status,
                metadata.attempts,
                metadata.degraded
            );
        }
        for component in &self.snapshot.components {
            let _ = writeln!(
                output,
                "- **{}** — clusters={:?}; evidence={:?}; API={:?}",
                component.name,
                component.source_cluster_ids,
                component.evidence_ids,
                component.api_surfaces
            );
        }
        output
    }

    fn matching_symbols(&self, query: &str) -> Vec<&archpilot_core::Symbol> {
        let query = query.to_ascii_lowercase();
        self.snapshot
            .symbols
            .iter()
            .filter(|symbol| {
                symbol.id.eq_ignore_ascii_case(&query)
                    || symbol.qualified_name.to_ascii_lowercase().contains(&query)
                    || symbol.name.to_ascii_lowercase() == query
            })
            .collect()
    }

    fn component_graph(&self) -> String {
        let mut output = String::from("# Component dependency graph\n\n");
        for component in &self.snapshot.components {
            if component.dependencies.is_empty() {
                let _ = writeln!(
                    output,
                    "- {} (no resolved outgoing dependencies)",
                    component.name
                );
            } else {
                for target in &component.dependencies {
                    let _ = writeln!(output, "- {} → {}", component.name, self.label(target));
                }
            }
        }
        output
    }

    fn format_impact(&self, report: &archpilot_core::ImpactReport) -> String {
        let mut output = format!(
            "# Feature impact\n\n{}\n\nConfidence: **{:.0}%**\n\n",
            report.interpretation,
            report.confidence.0 * 100.0
        );

        let direct_items: Vec<_> = report.items.iter().filter(|item| item.level == ImpactLevel::Direct).collect();
        let probable_items: Vec<_> = report.items.iter().filter(|item| item.level == ImpactLevel::Probable).collect();

        if !direct_items.is_empty() {
            output.push_str("## Directly Impacted Files & Components\n");
            for item in direct_items.iter().take(6) {
                let label = self.label(&item.entity_id);
                let _ = writeln!(output, "- **`{}`**", label);
            }
            if direct_items.len() > 6 {
                let _ = writeln!(output, "_... and {} more direct items_\n", direct_items.len() - 6);
            } else {
                output.push('\n');
            }
        } else {
            output.push_str("## Directly Impacted Files & Components\n- None supported by current evidence.\n\n");
        }

        if !probable_items.is_empty() {
            output.push_str("## Secondary Dependencies\n");
            for item in probable_items.iter().take(5) {
                let label = self.label(&item.entity_id);
                let _ = writeln!(output, "- **`{}`**", label);
            }
            if probable_items.len() > 5 {
                let _ = writeln!(output, "_... and {} more secondary items_\n", probable_items.len() - 5);
            } else {
                output.push('\n');
            }
        }

        if !report.unknowns.is_empty() {
            output.push_str("## Key Considerations & Unknowns\n");
            for unknown in report.unknowns.iter().take(4) {
                let _ = writeln!(output, "- {unknown}");
            }
            output.push('\n');
        }

        if !report.risks.is_empty() {
            output.push_str("## Code Health Risks\n");
            for risk in report.risks.iter().take(3) {
                let _ = writeln!(output, "- {}", self.label(risk));
            }
        }

        output
    }

    fn format_blast(&self, report: &archpilot_core::BlastRadiusReport) -> String {
        let mut output = format!(
            "# Blast radius: {}\n\nConfidence: **{:.0}%**\n\n",
            self.label(&report.target_id),
            report.confidence.0 * 100.0
        );
        let _ = writeln!(
            output,
            "- Direct dependencies: {}",
            labels(self.snapshot, &report.dependencies)
        );
        let _ = writeln!(
            output,
            "- Direct dependents: {}",
            labels(self.snapshot, &report.dependents)
        );
        let _ = writeln!(
            output,
            "- Transitive paths: {}",
            report.transitive_paths.len()
        );
        let _ = writeln!(output, "- Cycles through target: {}", report.cycles.len());
        output.push_str("\n## Representative paths\n");
        if report.transitive_paths.is_empty() {
            output.push_str("- No bounded dependency paths were resolved.\n");
        } else {
            for path in report.transitive_paths.iter().take(20) {
                let _ = writeln!(output, "- {}", path_labels(self.snapshot, path));
            }
            if report.transitive_paths.len() > 20 {
                let _ = writeln!(
                    output,
                    "- _Showing 20 of {} resolved paths._",
                    report.transitive_paths.len()
                );
            }
        }
        output.push_str("\n## Cycles\n");
        if report.cycles.is_empty() {
            output.push_str("- None detected through the selected target.\n");
        } else {
            for cycle in report.cycles.iter().take(20) {
                let _ = writeln!(output, "- {}", path_labels(self.snapshot, cycle));
            }
        }
        let _ = writeln!(
            output,
            "\n## Evidence\n- {}",
            evidence_locations(self.snapshot, &report.evidence_ids)
        );
        output.push_str("\n## Validation areas\n");
        for area in &report.validation_areas {
            let _ = writeln!(output, "- {area}");
        }
        output
    }

    fn label(&self, id: &str) -> String {
        KnowledgeGraph::new(self.snapshot).label(id)
    }

    fn compact_context(&self) -> String {
        json!({
            "snapshot_id": self.snapshot.id,
            "files": self.snapshot.files.iter().take(200).map(|item| &item.path).collect::<Vec<_>>(),
            "components": self.snapshot.components,
            "health": self.snapshot.health,
        }).to_string()
    }
}

fn readable_finding_title(title: &str) -> &str {
    title
        .strip_prefix("High fan-in for ")
        .or_else(|| title.strip_prefix("High fan-out for "))
        .map_or(title, |_| {
            if title.starts_with("High fan-in") {
                "High fan-in"
            } else {
                "High fan-out"
            }
        })
}

fn matches_risk_overview(input: &str) -> bool {
    let trimmed = input.trim();
    trimmed == "risks"
        || trimmed == "health"
        || trimmed.contains("top risks")
        || trimmed.contains("top architecture risks")
        || trimmed.contains("current architecture smells")
        || trimmed.contains("which components are risky")
}

fn risky_question_target(input: &str) -> Option<String> {
    let trimmed = input.trim().trim_end_matches('?').trim();
    let prefix = "why is ";
    let suffixes = [" risky", " a risk", " at risk"];
    let target = trimmed.strip_prefix(prefix)?;
    suffixes
        .iter()
        .find_map(|suffix| target.strip_suffix(suffix))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Critical => 3,
        Severity::Warning => 2,
        Severity::Info => 1,
    }
}

fn risk_pressure(finding: &archpilot_core::HealthFinding) -> f64 {
    if finding.threshold.abs() < f64::EPSILON {
        finding.measured_value.abs()
    } else {
        ((finding.measured_value - finding.threshold) / finding.threshold).abs()
    }
}

fn risk_consequences(finding: &archpilot_core::HealthFinding) -> Vec<&'static str> {
    match finding.check.as_str() {
        "circular_dependencies" => vec![
            "Changes may require coordinated updates across multiple components.",
            "Tests and deployments may need cross-component setup instead of isolated checks.",
        ],
        "fan_in" => vec![
            "A change to this target can affect many callers and widen the regression surface.",
            "The target is a likely review and test bottleneck for dependent features.",
        ],
        "fan_out" => vec![
            "This entity is coupled to many targets, making local changes harder to reason about.",
            "Failures in one dependency can surface far from the edited code.",
        ],
        "god_component" => vec![
            "Many responsibilities are concentrated in one component, increasing change coordination cost.",
            "Ownership and focused testing may be harder as this component grows.",
        ],
        "component_cohesion" => vec![
            "The component boundary may group unrelated files, making ownership and navigation less clear.",
            "Changes may cross the boundary without a strong shared abstraction.",
        ],
        "file_size" | "function_size" => vec![
            "Large declarations are harder to review, test, and modify safely.",
            "Unrelated behavior may become coupled through one large implementation.",
        ],
        _ => vec![
            "This finding indicates elevated maintenance or change risk in the affected area.",
            "Review the linked evidence before treating the signal as an actionable defect.",
        ],
    }
}

fn risk_validation_areas(finding: &archpilot_core::HealthFinding) -> Vec<&'static str> {
    match finding.check.as_str() {
        "circular_dependencies" => vec![
            "Review the dependency direction and identify whether one edge can become an interface.",
            "Add integration coverage for the cycle's entry points.",
        ],
        "fan_in" => vec![
            "Review the target's callers before changing its signature or behavior.",
            "Run focused tests for each high-value dependent.",
        ],
        "fan_out" => vec![
            "Review dependency failures and test doubles used by this entity.",
            "Consider whether a narrower abstraction can reduce coupling.",
        ],
        "god_component" | "component_cohesion" => vec![
            "Review the component's ownership boundary and representative files.",
            "Plan focused tests around the responsibilities being changed.",
        ],
        "file_size" | "function_size" => vec![
            "Review the declaration's callers and branches before editing it.",
            "Add or run focused tests for the behavior being changed.",
        ],
        _ => vec![
            "Inspect the linked source locations and callers before making a change.",
            "Validate the affected behavior with focused tests.",
        ],
    }
}

fn risk_unknowns(
    finding: &archpilot_core::HealthFinding,
    degraded_checks: &[String],
) -> Vec<String> {
    let mut unknowns = vec![
        "Static analysis cannot determine whether this pattern is intentional or temporary."
            .to_owned(),
    ];
    if !finding.evidence_ids.is_empty() {
        unknowns.push(
            "The report does not establish runtime frequency, production impact, or ownership."
                .to_owned(),
        );
    }
    if !degraded_checks.is_empty() {
        unknowns.push(format!(
            "Some semantic checks are degraded ({}), so additional relationships may be missing.",
            degraded_checks.join(", ")
        ));
    }
    unknowns
}

#[must_use]
pub fn architecture_component_id(source_cluster_ids: &[String]) -> String {
    let mut ids = source_cluster_ids.to_vec();
    ids.sort();
    ids.dedup();
    format!("arch:{}", ids.join("+"))
}

fn entity_cluster_owners(components: &[Component]) -> HashMap<String, Vec<String>> {
    components
        .iter()
        .flat_map(|cluster| {
            cluster
                .file_ids
                .iter()
                .chain(&cluster.symbol_ids)
                .map(move |entity| (entity.clone(), cluster.id.clone()))
        })
        .fold(
            HashMap::<String, Vec<String>>::new(),
            |mut owners, (entity, cluster)| {
                let entry = owners.entry(entity).or_default();
                if !entry.contains(&cluster) {
                    entry.push(cluster);
                    entry.sort();
                }
                owners
            },
        )
}

pub fn apply_validated_abstraction(
    snapshot: &mut RepositorySnapshot,
    validation: AbstractionValidation,
) -> Result<()> {
    let root = snapshot.root.clone();
    ArchitectureAgent::new(snapshot, root).validate_abstraction(&validation.output)?;
    let original = snapshot.components.clone();
    let cluster_by_id = original
        .iter()
        .map(|component| (component.id.as_str(), component))
        .collect::<HashMap<_, _>>();
    let mut cluster_owner = HashMap::<String, String>::new();
    let mut components = Vec::new();
    for proposal in &validation.output.components {
        let source_clusters = proposal
            .source_cluster_ids
            .iter()
            .filter_map(|id| cluster_by_id.get(id.as_str()).copied())
            .collect::<Vec<_>>();
        for cluster in &source_clusters {
            cluster_owner.insert(cluster.id.clone(), proposal.component_id.clone());
        }
        let previous_ids = source_clusters
            .iter()
            .map(|cluster| cluster.id.clone())
            .collect::<Vec<_>>();
        components.push(Component {
            id: proposal.component_id.clone(),
            name: proposal.name.trim().to_owned(),
            responsibility: proposal.responsibility.clone(),
            symbol_ids: sorted_unique(proposal.member_symbol_ids.clone()),
            file_ids: sorted_unique(proposal.member_file_ids.clone()),
            dependencies: Vec::new(),
            dependents: Vec::new(),
            evidence_ids: sorted_unique(proposal.evidence_ids.clone()),
            source_cluster_ids: sorted_unique(proposal.source_cluster_ids.clone()),
            api_surfaces: sorted_unique(proposal.api_surface_ids.clone()),
            lineage: ComponentLineage {
                previous_component_id: (previous_ids.len() == 1).then(|| previous_ids[0].clone()),
                overlap_score: 1.0,
                added_members: Vec::new(),
                removed_members: Vec::new(),
                events: if previous_ids.len() > 1 {
                    vec![ClusterLineageEvent::MergedFrom(previous_ids)]
                } else {
                    vec![ClusterLineageEvent::Stable]
                },
            },
        });
    }
    let entity_clusters = entity_cluster_owners(&original);
    let mut dependencies = HashMap::<String, HashSet<String>>::new();
    for edge in snapshot
        .relations
        .iter()
        .filter(|edge| edge.provenance != Provenance::Llm)
    {
        let sources = entity_clusters
            .get(edge.source_id.as_str())
            .into_iter()
            .flatten()
            .filter_map(|cluster| cluster_owner.get(cluster))
            .collect::<HashSet<_>>();
        let targets = entity_clusters
            .get(edge.target_id.as_str())
            .into_iter()
            .flatten()
            .filter_map(|cluster| cluster_owner.get(cluster))
            .collect::<HashSet<_>>();
        for source in sources {
            for target in &targets {
                if source != *target {
                    dependencies
                        .entry(source.clone())
                        .or_default()
                        .insert((*target).clone());
                }
            }
        }
    }
    let mut dependents = HashMap::<String, HashSet<String>>::new();
    for (source, targets) in &dependencies {
        for target in targets {
            dependents
                .entry(target.clone())
                .or_default()
                .insert(source.clone());
        }
    }
    for component in &mut components {
        component.dependencies =
            sorted_unique(dependencies.remove(&component.id).unwrap_or_default());
        component.dependents = sorted_unique(dependents.remove(&component.id).unwrap_or_default());
    }
    for proposal in &validation.output.relations {
        let source_edges = snapshot
            .relations
            .iter()
            .filter(|edge| proposal.source_edge_ids.contains(&edge.id))
            .collect::<Vec<_>>();
        let locations = source_edges
            .iter()
            .flat_map(|edge| edge.locations.clone())
            .collect::<Vec<_>>();
        let call_sites = source_edges
            .iter()
            .flat_map(|edge| edge.call_sites.clone())
            .collect::<Vec<_>>();
        let weight = source_edges
            .iter()
            .map(|edge| edge.weight)
            .sum::<f64>()
            .max(1.0);
        snapshot.relations.push(Relation {
            id: proposal.relation_id.clone(),
            source_id: proposal.source_component_id.clone(),
            target_id: proposal.target_component_id.clone(),
            kind: RelationKind::Reference,
            description: Some(proposal.description.clone()),
            weight,
            evidence_ids: sorted_unique(proposal.evidence_ids.clone()),
            source_edge_ids: sorted_unique(proposal.source_edge_ids.clone()),
            provenance: Provenance::Llm,
            locations: sorted_unique(locations),
            call_sites: sorted_unique(call_sites),
            provenances: vec![Provenance::Llm],
            confidence: proposal.confidence,
            degraded: false,
            degradation_reason: None,
        });
    }
    snapshot.components = components;
    snapshot.abstraction = Some(AbstractionMetadata {
        description: Some(validation.output.description.clone()),
        model: Some(validation.model.clone()),
        context_limit: Some(validation.context_limit),
        prompt_hash: Some(validation.prompt_hash.clone()),
        validation_status: "validated".to_owned(),
        attempts: validation.attempts,
        skipped_cluster_ids: validation.skipped_cluster_ids.clone(),
        degraded: false,
    });
    if let Some(layer) = snapshot
        .graph_layers
        .iter_mut()
        .find(|layer| layer.level == archpilot_core::GraphLevel::ArchitectureComponent)
    {
        layer.node_ids = snapshot
            .components
            .iter()
            .map(|component| component.id.clone())
            .collect();
        layer.edge_ids = validation
            .output
            .relations
            .iter()
            .map(|relation| relation.relation_id.clone())
            .collect();
        layer.degraded_reason = None;
    }
    snapshot.diagnostics.push(archpilot_core::AnalysisDiagnostic {
        language: None,
        path: None,
        severity: Severity::Info,
        message: format!(
            "validated LLM abstraction applied with model {}, context limit {}, prompt {}, and {} skipped clusters",
            validation.model,
            validation.context_limit,
            validation.prompt_hash,
            validation.skipped_cluster_ids.len()
        ),
        source: "llm-abstraction".to_owned(),
    });
    Ok(())
}

fn sorted_unique<T>(items: impl IntoIterator<Item = T>) -> Vec<T>
where
    T: Ord,
{
    let mut items = items.into_iter().collect::<Vec<_>>();
    items.sort();
    items.dedup();
    items
}

fn bounded_history(history: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut selected = Vec::new();
    let mut bytes = 0_usize;

    for message in history.iter().rev().take(MAX_HISTORY_MESSAGES) {
        let message_bytes = message.content.len();
        if bytes.saturating_add(message_bytes) > MAX_HISTORY_BYTES {
            break;
        }
        bytes += message_bytes;
        selected.push(message.clone());
    }
    selected.reverse();
    selected
}

pub fn parse_command(input: &str) -> Result<Command> {
    let input = input.trim();
    let (name, argument) = input
        .split_once(char::is_whitespace)
        .map_or((input, ""), |(a, b)| (a, b.trim()));
    let require_argument = || -> Result<String> {
        if argument.is_empty() {
            bail!("{name} requires an argument")
        }
        Ok(argument.to_owned())
    };
    let reject_argument = || -> Result<()> {
        if !argument.is_empty() {
            bail!("{name} does not accept an argument")
        }
        Ok(())
    };
    match name {
        "/help" => {
            reject_argument()?;
            Ok(Command::Help)
        }
        "/summary" => {
            reject_argument()?;
            Ok(Command::Summary)
        }
        "/components" => {
            reject_argument()?;
            Ok(Command::Components)
        }
        "/risks" => {
            reject_argument()?;
            Ok(Command::Risks)
        }
        "/risk" => Ok(Command::Risk(
            (!argument.is_empty()).then(|| argument.to_owned()),
        )),
        "/impact" => Ok(Command::Impact(require_argument()?)),
        "/blast" => Ok(Command::Blast(require_argument()?)),
        "/methods" => Ok(Command::Methods(
            (!argument.is_empty()).then(|| argument.to_owned()),
        )),
        "/definitions" => Ok(Command::Definitions(require_argument()?)),
        "/references" => Ok(Command::References(require_argument()?)),
        "/callpath" => {
            let endpoints = argument.split_whitespace().collect::<Vec<_>>();
            if endpoints.len() != 2 {
                bail!("usage: /callpath <source> <target>")
            }
            Ok(Command::CallPath {
                source: endpoints[0].to_owned(),
                target: endpoints[1].to_owned(),
            })
        }
        "/hierarchy" => Ok(Command::Hierarchy(
            (!argument.is_empty()).then(|| argument.to_owned()),
        )),
        "/packages" => {
            reject_argument()?;
            Ok(Command::Packages)
        }
        "/provenance" => Ok(Command::Provenance(
            (!argument.is_empty()).then(|| argument.to_owned()),
        )),
        "/diagnostics" => {
            reject_argument()?;
            Ok(Command::Diagnostics)
        }
        "/abstraction" => {
            reject_argument()?;
            Ok(Command::Abstraction)
        }
        "/enrich" => {
            reject_argument()?;
            Ok(Command::Enrich)
        }
        "/evidence" => match argument {
            "" => Ok(Command::Evidence { all: false }),
            "all" => Ok(Command::Evidence { all: true }),
            _ => bail!("usage: /evidence [all]"),
        },
        "/json" => match argument {
            "" => Ok(Command::Json { raw: false }),
            "raw" => Ok(Command::Json { raw: true }),
            _ => bail!("usage: /json [raw]"),
        },
        "/graph" => {
            reject_argument()?;
            Ok(Command::Graph)
        }
        "/refresh" => match argument {
            "" => Ok(Command::Refresh { full: false }),
            "full" => Ok(Command::Refresh { full: true }),
            _ => bail!("usage: /refresh [full]"),
        },
        "/refresh_status" => {
            reject_argument()?;
            Ok(Command::RefreshStatus)
        }
        "/model" => Ok(Command::Model(
            (!argument.is_empty()).then(|| argument.to_owned()),
        )),
        "/sessions" => {
            reject_argument()?;
            Ok(Command::Sessions)
        }
        "/cancel" => {
            reject_argument()?;
            Ok(Command::Cancel)
        }
        "/exit" | "/quit" => {
            reject_argument()?;
            Ok(Command::Exit)
        }
        _ => bail!("unknown command `{name}`; use /help"),
    }
}

fn labels(snapshot: &RepositorySnapshot, values: &[String]) -> String {
    if values.is_empty() {
        return "none resolved".to_owned();
    }
    let graph = KnowledgeGraph::new(snapshot);
    values
        .iter()
        .map(|id| graph.label(id))
        .collect::<Vec<_>>()
        .join(", ")
}

fn path_labels(snapshot: &RepositorySnapshot, path: &[String]) -> String {
    path.iter()
        .map(|id| KnowledgeGraph::new(snapshot).label(id))
        .collect::<Vec<_>>()
        .join(" → ")
}

fn evidence_locations(snapshot: &RepositorySnapshot, ids: &[String]) -> String {
    if ids.is_empty() {
        return "none linked".to_owned();
    }
    let total = ids.len();
    let max_display = 3;
    let mut locations = ids
        .iter()
        .take(max_display)
        .map(|id| {
            snapshot
                .evidence
                .iter()
                .find(|item| item.id == *id)
                .map_or_else(
                    || format!("`{id}`"),
                    |item| {
                        item.span.as_ref().map_or_else(
                            || format!("{} (`{}`)", item.path, item.id),
                            |span| {
                                format!(
                                    "{}:{}:{} (`{}`)",
                                    item.path, span.start_line, span.start_column, item.id
                                )
                            },
                        )
                    },
                )
        })
        .collect::<Vec<_>>();
    if total > max_display {
        locations.push(format!("and {} more", total - max_display));
    }
    locations.join(", ")
}

fn help() -> String {
    r#"# ArchPilot commands

- `/summary` — repository counts, health, snapshot status
- `/components` — component responsibilities and representative files
- `/risks` — ranked risk overview
- `/risk` — same overview with usage guidance
- `/risk <number|name|id>` — decision-ready details for one risk
- `/impact <change>` — interpret a change, then rank grounded direct/probable/indirect impact
- `/blast <file-or-component>` — trace dependency paths
- `/methods [query]` — list indexed methods and qualified identities
- `/definitions <symbol>` — inspect recorded LSP definitions
- `/references <symbol>` — inspect recorded LSP references
- `/callpath <source> <target>` — find a grounded semantic call path
- `/hierarchy [query]` — inspect inheritance and implementation edges
- `/packages` — inspect package dependency edges
- `/provenance [query]` — inspect static/LLM relation provenance and call sites
- `/diagnostics` — inspect LSP and degraded-analysis diagnostics
- `/abstraction` — inspect component clusters, validation, and model evidence
- `/enrich` — explicitly authorize one validated architecture-abstraction request
- `/evidence` — evidence linked to the current selection
- `/evidence all` — browse the evidence index
- `/json` — formatted architecture snapshot
- `/json raw` — unwrapped machine-copyable JSON
- `/graph` — open the self-contained component graph in the browser
- `/refresh [full]` — refresh architecture knowledge
- `/refresh_status` — show freshness and active refresh state
- `/model [provider/model]` — choose a provider model
- `/sessions` — switch durable sessions
- `/cancel` — stop the active operation
- `/exit` — leave ArchPilot

Risk workflow: run `/risks`, choose a number with `/risk 1`, then inspect `/evidence` or `/blast <entity>`. Impact analysis uses the selected model to interpret change concepts when configured, while entity validation and graph traversal remain deterministic. All architecture reports work offline with artifact matching."#
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_parser_rejects_missing_impact() {
        assert!(parse_command("/impact").is_err());
        assert!(parse_command("/summary extra").is_err());
        assert_eq!(
            parse_command("/evidence all").unwrap(),
            Command::Evidence { all: true }
        );
        assert_eq!(
            parse_command("/json raw").unwrap(),
            Command::Json { raw: true }
        );
        assert!(matches!(
            ArchitectureAgent::classify("/impact", &ConversationSelection::default()),
            AgentIntent::CommandError(_)
        ));
        assert!(matches!(
            ArchitectureAgent::classify(
                "what are the top risks?",
                &ConversationSelection::default()
            ),
            AgentIntent::Command(Command::Risks)
        ));
        assert!(matches!(
            ArchitectureAgent::classify("why is checkout risky?", &ConversationSelection::default()),
            AgentIntent::Command(Command::Risk(Some(target))) if target == "checkout"
        ));
        assert_eq!(parse_command("/risk").unwrap(), Command::Risk(None));
        assert_eq!(
            parse_command("/risk 2").unwrap(),
            Command::Risk(Some("2".to_owned()))
        );
        assert_eq!(
            parse_command("/refresh full").unwrap(),
            Command::Refresh { full: true }
        );
        assert_eq!(parse_command("/enrich").unwrap(), Command::Enrich);
        assert!(parse_command("/enrich now").is_err());
    }

    #[test]
    fn architecture_explanations_are_not_downgraded_to_summary() {
        let selection = ConversationSelection::default();
        assert!(matches!(
            ArchitectureAgent::classify(
                "Explain the architecture of this repository to a new developer.",
                &selection,
            ),
            AgentIntent::Explain(_)
        ));
        assert!(matches!(
            ArchitectureAgent::classify("summary", &selection),
            AgentIntent::Command(Command::Summary)
        ));
    }

    #[test]
    fn risk_titles_do_not_expose_raw_entity_ids() {
        assert_eq!(
            readable_finding_title("High fan-out for file-cdb3e657eec87ffa"),
            "High fan-out"
        );
        assert_eq!(
            readable_finding_title("MerchantDetailPage is oversized"),
            "MerchantDetailPage is oversized"
        );
    }

    #[test]
    fn impact_hints_parse_json_and_reject_unknown_shape_limits() {
        let hints = ArchitectureAgent::parse_impact_hints(
            "```json\n{\"interpretation\":\"billing flow\",\"concepts\":[\"checkout\"],\"candidate_entity_ids\":[\"component-1\"],\"unknowns\":[]}\n```",
        )
        .unwrap();
        assert_eq!(hints.interpretation, "billing flow");
        assert_eq!(hints.candidate_entity_ids, vec!["component-1"]);
        assert!(ArchitectureAgent::parse_impact_hints("not json").is_err());
    }

    #[test]
    fn source_reader_rejects_traversal() {
        let snapshot: RepositorySnapshot = serde_json::from_value(json!({
            "schema_version": 2, "id": "s", "repository_id": "r", "root": ".", "generated_at": "2026-01-01T00:00:00Z",
            "files": [], "symbols": [], "relations": [], "components": [], "evidence": [], "diagnostics": [],
            "health": {"schema_version":2,"snapshot_id":"s","overall_score":1.0,"degraded_checks":[],"findings":[]}
        })).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let agent = ArchitectureAgent::new(&snapshot, directory.path());
        assert!(agent.read_source("../secret", 1, 10).is_err());
    }

    #[test]
    fn model_semantic_tools_are_bounded_and_executable() {
        let snapshot: RepositorySnapshot = serde_json::from_value(json!({
            "schema_version": 2, "id": "s", "repository_id": "r", "root": ".", "generated_at": "2026-01-01T00:00:00Z",
            "files": [], "symbols": [], "relations": [], "components": [], "evidence": [], "diagnostics": [],
            "health": {"schema_version":2,"snapshot_id":"s","overall_score":1.0,"degraded_checks":[],"findings":[]}
        }))
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let agent = ArchitectureAgent::new(&snapshot, directory.path());
        let request = agent.grounded_model_request("show packages", &[], "test");
        assert!(
            request
                .tools
                .iter()
                .any(|tool| tool.name == "package_dependencies")
        );
        assert_eq!(
            agent
                .execute_semantic_tool("package_dependencies", &json!({}))
                .unwrap(),
            "# Package dependencies\n\n_No cross-package imports were resolved._\n"
        );
        assert!(
            agent
                .execute_semantic_tool("diagnostics", &json!({"path": "/tmp"}))
                .is_err()
        );
        assert!(
            agent
                .execute_semantic_tool("shell", &json!({"command": "id"}))
                .is_err()
        );
    }

    #[test]
    fn model_history_is_bounded_without_truncating_messages() {
        let history = (0..30)
            .map(|index| ChatMessage {
                role: if index % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                },
                content: format!("message-{index}-{}", "x".repeat(3_000)),
            })
            .collect::<Vec<_>>();

        let selected = bounded_history(&history);
        assert!(selected.len() <= MAX_HISTORY_MESSAGES);
        assert!(
            selected
                .iter()
                .map(|message| message.content.len())
                .sum::<usize>()
                <= MAX_HISTORY_BYTES
        );
        assert_eq!(
            selected.last().unwrap().content,
            history.last().unwrap().content
        );
        assert!(selected.first().unwrap().content.starts_with("message-14-"));
    }

    #[test]
    fn oversized_latest_message_excludes_older_context() {
        let history = vec![
            ChatMessage {
                role: Role::User,
                content: "older".to_owned(),
            },
            ChatMessage {
                role: Role::Assistant,
                content: "x".repeat(MAX_HISTORY_BYTES + 1),
            },
        ];
        assert!(bounded_history(&history).is_empty());
    }

    fn abstraction_snapshot() -> RepositorySnapshot {
        serde_json::from_value(json!({
            "schema_version": 2,
            "id": "s",
            "repository_id": "r",
            "root": ".",
            "generated_at": "2026-01-01T00:00:00Z",
            "files": [
                {"id":"f1","path":"a.rs","language":"rust","content_hash":"a","size_bytes":1,"lines":1,"parse_errors":0},
                {"id":"f2","path":"b.rs","language":"rust","content_hash":"b","size_bytes":1,"lines":1,"parse_errors":0}
            ],
            "symbols": [],
            "relations": [{
                "id":"edge-1","source_id":"f1","target_id":"f2","kind":"import","weight":2.0,
                "evidence_ids":["e-edge"],"provenance":"tree_sitter"
            }],
            "components": [
                {"id":"c1","name":"A","responsibility":"A responsibility","symbol_ids":[],"file_ids":["f1"],"dependencies":["c2"],"dependents":[],"evidence_ids":["e1"]},
                {"id":"c2","name":"B","responsibility":"B responsibility","symbol_ids":[],"file_ids":["f2"],"dependencies":[],"dependents":["c1"],"evidence_ids":["e2"]}
            ],
            "graph_layers": [{
                "level":"architecture_component","node_ids":["c1","c2"],"edge_ids":["edge-1"],"coverage":1.0,
                "degraded_reason":"deterministic fallback"
            }],
            "evidence": [
                {"id":"e1","entity_id":"c1","path":"a.rs","span":null,"relation_path":[],"provenance":"graph","snapshot_id":"s","summary":"cluster"},
                {"id":"e2","entity_id":"c2","path":"b.rs","span":null,"relation_path":[],"provenance":"graph","snapshot_id":"s","summary":"cluster"},
                {"id":"e-edge","entity_id":"f1","path":"a.rs","span":null,"relation_path":["f1","f2"],"provenance":"tree_sitter","snapshot_id":"s","summary":"import"}
            ],
            "diagnostics": [],
            "health": {"schema_version":2,"snapshot_id":"s","overall_score":1.0,"degraded_checks":[],"findings":[]}
        }))
        .unwrap()
    }

    fn valid_abstraction() -> AbstractionOutput {
        AbstractionOutput {
            schema_version: 1,
            description: "A two-component fixture architecture.".to_owned(),
            components: vec![
                AbstractionComponent {
                    component_id: "arch:c1".to_owned(),
                    name: "Application API".to_owned(),
                    source_cluster_ids: vec!["c1".to_owned()],
                    member_file_ids: vec!["f1".to_owned()],
                    member_symbol_ids: Vec::new(),
                    responsibility: "Handles A".to_owned(),
                    api_surface_ids: Vec::new(),
                    confidence: 0.9,
                    evidence_ids: vec!["e1".to_owned()],
                },
                AbstractionComponent {
                    component_id: "arch:c2".to_owned(),
                    name: "Persistence".to_owned(),
                    source_cluster_ids: vec!["c2".to_owned()],
                    member_file_ids: vec!["f2".to_owned()],
                    member_symbol_ids: Vec::new(),
                    responsibility: "Handles B".to_owned(),
                    api_surface_ids: Vec::new(),
                    confidence: 0.9,
                    evidence_ids: vec!["e2".to_owned()],
                },
            ],
            relations: vec![AbstractionRelation {
                relation_id: "arch-rel:arch:c1->arch:c2".to_owned(),
                source_component_id: "arch:c1".to_owned(),
                target_component_id: "arch:c2".to_owned(),
                description: "A uses B".to_owned(),
                source_edge_ids: vec!["edge-1".to_owned()],
                evidence_ids: vec!["e-edge".to_owned()],
                confidence: 0.8,
            }],
        }
    }

    #[test]
    fn abstraction_validation_rejects_fabricated_members_and_evidence() {
        let snapshot = abstraction_snapshot();
        let agent = ArchitectureAgent::new(&snapshot, ".");
        let valid = valid_abstraction();
        agent.validate_abstraction(&valid).unwrap();

        let mut invalid = valid.clone();
        invalid.components[0]
            .member_file_ids
            .push("invented.rs".to_owned());
        assert!(agent.validate_abstraction(&invalid).is_err());

        let mut invalid = valid;
        invalid.relations[0]
            .evidence_ids
            .push("invented-evidence".to_owned());
        assert!(agent.validate_abstraction(&invalid).is_err());
    }

    #[test]
    fn abstraction_relations_support_multiple_semantic_clusters_in_one_file() {
        let mut snapshot = abstraction_snapshot();
        snapshot.components.push(Component {
            id: "c3".to_owned(),
            name: "Second concern in A".to_owned(),
            responsibility: "Owns another semantic partition in a.rs".to_owned(),
            symbol_ids: Vec::new(),
            file_ids: vec!["f1".to_owned()],
            dependencies: Vec::new(),
            dependents: Vec::new(),
            evidence_ids: vec!["e1".to_owned()],
            source_cluster_ids: vec!["c3".to_owned()],
            api_surfaces: Vec::new(),
            lineage: ComponentLineage::default(),
        });
        let mut output = valid_abstraction();
        output.components.push(AbstractionComponent {
            component_id: "arch:c3".to_owned(),
            name: "Secondary application concern".to_owned(),
            source_cluster_ids: vec!["c3".to_owned()],
            member_file_ids: vec!["f1".to_owned()],
            member_symbol_ids: Vec::new(),
            responsibility: "Owns the second semantic partition in a.rs".to_owned(),
            api_surface_ids: Vec::new(),
            confidence: 0.8,
            evidence_ids: vec!["e1".to_owned()],
        });
        output.relations[0] = AbstractionRelation {
            relation_id: "arch-rel:arch:c3->arch:c2".to_owned(),
            source_component_id: "arch:c3".to_owned(),
            target_component_id: "arch:c2".to_owned(),
            description: "The secondary concern imports persistence".to_owned(),
            source_edge_ids: vec!["edge-1".to_owned()],
            evidence_ids: vec!["e-edge".to_owned()],
            confidence: 0.8,
        };
        ArchitectureAgent::new(&snapshot, ".")
            .validate_abstraction(&output)
            .unwrap();

        apply_validated_abstraction(
            &mut snapshot,
            AbstractionValidation {
                output,
                prompt_hash: "multi-owner".to_owned(),
                model: "test/model".to_owned(),
                context_limit: 8_000,
                skipped_cluster_ids: Vec::new(),
                attempts: 1,
            },
        )
        .unwrap();
        for source in ["arch:c1", "arch:c3"] {
            assert!(
                snapshot
                    .components
                    .iter()
                    .find(|component| component.id == source)
                    .is_some_and(|component| component
                        .dependencies
                        .contains(&"arch:c2".to_owned()))
            );
        }
    }

    #[test]
    fn validated_abstraction_preserves_static_edges_and_records_llm_provenance() {
        let mut snapshot = abstraction_snapshot();
        apply_validated_abstraction(
            &mut snapshot,
            AbstractionValidation {
                output: valid_abstraction(),
                prompt_hash: "prompt".to_owned(),
                model: "test/model".to_owned(),
                context_limit: 8_000,
                skipped_cluster_ids: Vec::new(),
                attempts: 1,
            },
        )
        .unwrap();
        assert!(
            snapshot
                .components
                .iter()
                .any(|item| item.id == "arch:c1" && item.name == "Application API")
        );
        let relation = snapshot
            .relations
            .iter()
            .find(|edge| edge.provenance == Provenance::Llm)
            .unwrap();
        assert_eq!(relation.source_edge_ids, vec!["edge-1"]);
        assert!(snapshot.graph_layers.iter().any(|layer| {
            layer.level == archpilot_core::GraphLevel::ArchitectureComponent
                && layer.degraded_reason.is_none()
        }));
    }
}

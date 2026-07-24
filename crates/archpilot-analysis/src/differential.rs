use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use archpilot_core::{Language, Provenance, RepositorySnapshot, Severity};

use crate::lsp_tools;

const FILE_COVERAGE_GATE: f64 = 0.95;
const PHYSICAL_METHOD_COVERAGE_GATE: f64 = 0.90;
const QUALIFIED_METHOD_COVERAGE_GATE: f64 = 0.85;
const RELATION_COVERAGE_GATE: f64 = 0.80;
const CALL_SITE_COVERAGE_GATE: f64 = 0.80;
const PROVENANCE_COVERAGE_GATE: f64 = 0.80;
const SPECIALIZED_EDGE_COVERAGE_GATE: f64 = 0.80;
const CLUSTER_MEMBERSHIP_COVERAGE_GATE: f64 = 0.75;
const HEALTH_COVERAGE_GATE: f64 = 0.80;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DifferentialReferenceMetadata {
    pub schema_version: u32,
    pub language: String,
    pub upstream_repository: String,
    pub upstream_commit: String,
    pub fixture_source_digest: String,
    pub generation_command: Vec<String>,
    pub generated_at: DateTime<Utc>,
    pub capture_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DifferentialReport {
    pub reference_files: usize,
    pub candidate_files: usize,
    pub file_coverage: f64,
    pub reference_methods: usize,
    pub candidate_methods: usize,
    pub physical_method_coverage: f64,
    pub qualified_method_coverage: f64,
    pub reference_component_relations: usize,
    pub candidate_component_relations: usize,
    pub reference_source_edges: usize,
    pub candidate_source_edges: usize,
    pub source_edge_coverage: Option<f64>,
    pub reference_call_sites: usize,
    pub candidate_call_sites: usize,
    pub call_site_coverage: Option<f64>,
    pub reference_provenance_edges: usize,
    pub candidate_provenance_edges: usize,
    pub provenance_coverage: Option<f64>,
    pub reference_hierarchy_edges: usize,
    pub candidate_hierarchy_edges: usize,
    pub hierarchy_edge_coverage: Option<f64>,
    pub reference_package_edges: usize,
    pub candidate_package_edges: usize,
    pub package_edge_coverage: Option<f64>,
    pub reference_health_findings: usize,
    pub candidate_health_findings: usize,
    pub health_finding_coverage: Option<f64>,
    pub component_membership_coverage: Option<f64>,
    pub candidate_components_with_lineage: usize,
    pub passes_acceptance: bool,
    pub acceptance_failures: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncrementalIdentityReport {
    pub before_components: usize,
    pub after_components: usize,
    pub matched_lineages: usize,
    pub stable_component_ids: usize,
    pub old_path_removed: bool,
    pub new_path_added: bool,
    pub passes_acceptance: bool,
    pub acceptance_failures: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticSnapshotReport {
    pub language: Language,
    pub expected_tool: String,
    pub expected_version: String,
    pub lsp_symbols: usize,
    pub lsp_relations: usize,
    pub launch_failures: usize,
    pub passes_acceptance: bool,
    pub acceptance_failures: Vec<String>,
}

#[must_use]
pub fn validate_semantic_snapshot(
    snapshot: &RepositorySnapshot,
    language: Language,
) -> SemanticSnapshotReport {
    let tool = lsp_tools()
        .iter()
        .find(|tool| {
            tool.language == language
                || (language == Language::JavaScript && tool.language == Language::TypeScript)
        })
        .expect("the owned LSP manifest covers every supported language");
    let language_files = snapshot
        .files
        .iter()
        .filter(|file| file.language == language)
        .map(|file| file.id.as_str())
        .collect::<BTreeSet<_>>();
    let language_symbols = snapshot
        .symbols
        .iter()
        .filter(|symbol| language_files.contains(symbol.file_id.as_str()))
        .collect::<Vec<_>>();
    let entity_ids = language_files
        .iter()
        .copied()
        .chain(language_symbols.iter().map(|symbol| symbol.id.as_str()))
        .collect::<BTreeSet<_>>();
    let lsp_symbols = language_symbols
        .iter()
        .filter(|symbol| symbol.provenances.contains(&Provenance::LanguageServer))
        .count();
    let lsp_relations = snapshot
        .relations
        .iter()
        .filter(|relation| {
            relation.provenances.contains(&Provenance::LanguageServer)
                && (entity_ids.contains(relation.source_id.as_str())
                    || entity_ids.contains(relation.target_id.as_str()))
        })
        .count();
    let launch_failures = snapshot
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.language == Some(language)
                && diagnostic.source == "lsp-launch-policy"
                && diagnostic.severity != Severity::Info
        })
        .count();
    let mut acceptance_failures = Vec::new();
    if language_files.is_empty() {
        acceptance_failures.push(format!(
            "snapshot contains no {} source files",
            language.as_str()
        ));
    }
    if snapshot.lsp_versions.get(tool.id).map(String::as_str) != Some(tool.version) {
        acceptance_failures.push(format!(
            "{} does not record pinned {} {} completion",
            language.as_str(),
            tool.id,
            tool.version
        ));
    }
    if lsp_symbols == 0 {
        acceptance_failures.push(format!(
            "{} contains no language-server-derived symbols",
            language.as_str()
        ));
    }
    if lsp_relations == 0 {
        acceptance_failures.push(format!(
            "{} contains no language-server-derived semantic relations",
            language.as_str()
        ));
    }
    if launch_failures > 0 {
        acceptance_failures.push(format!(
            "{} contains {launch_failures} language-server launch failures",
            language.as_str()
        ));
    }
    SemanticSnapshotReport {
        language,
        expected_tool: tool.id.to_owned(),
        expected_version: tool.version.to_owned(),
        lsp_symbols,
        lsp_relations,
        launch_failures,
        passes_acceptance: acceptance_failures.is_empty(),
        acceptance_failures,
    }
}

#[must_use]
pub fn compare_incremental_identity(
    before: &RepositorySnapshot,
    after: &RepositorySnapshot,
    old_path: &str,
    new_path: &str,
) -> IncrementalIdentityReport {
    let before_ids = before
        .components
        .iter()
        .map(|component| component.id.as_str())
        .collect::<BTreeSet<_>>();
    let matched = after
        .components
        .iter()
        .filter_map(|component| {
            component
                .lineage
                .previous_component_id
                .as_deref()
                .filter(|id| before_ids.contains(id))
                .map(|previous| (component, previous))
        })
        .collect::<Vec<_>>();
    let stable_component_ids = matched
        .iter()
        .filter(|(component, previous)| component.id.as_str() == *previous)
        .count();
    let old_path_removed = !after.files.iter().any(|file| file.path == old_path);
    let new_path_added = after.files.iter().any(|file| file.path == new_path);
    let mut acceptance_failures = Vec::new();
    if matched.is_empty() {
        acceptance_failures
            .push("no component lineage maps the refreshed graph to the prior graph".to_owned());
    }
    if stable_component_ids == 0 {
        acceptance_failures
            .push("no maximum-overlap component preserved its stable ID across refresh".to_owned());
    }
    if !old_path_removed {
        acceptance_failures.push(format!(
            "renamed source `{old_path}` remains in the snapshot"
        ));
    }
    if !new_path_added {
        acceptance_failures.push(format!(
            "renamed source `{new_path}` is absent from the snapshot"
        ));
    }
    IncrementalIdentityReport {
        before_components: before.components.len(),
        after_components: after.components.len(),
        matched_lineages: matched.len(),
        stable_component_ids,
        old_path_removed,
        new_path_added,
        passes_acceptance: acceptance_failures.is_empty(),
        acceptance_failures,
    }
}

#[must_use]
pub fn compare_analysis_artifacts(reference: &Value, candidate: &Value) -> DifferentialReport {
    let reference_files = object_keys(reference.get("files"));
    let candidate_files = object_keys(candidate.get("files"));
    let reference_physical = method_signatures(reference, false);
    let candidate_physical = method_signatures(candidate, false);
    let reference_qualified = method_signatures(reference, true);
    let candidate_qualified = method_signatures(candidate, true);
    let reference_edges = edge_records(reference);
    let candidate_edges = edge_records(candidate);
    let reference_edge_signatures = edge_signatures(&reference_edges);
    let candidate_edge_signatures = edge_signatures(&candidate_edges);
    let reference_call_sites = call_site_signatures(&reference_edges);
    let candidate_call_sites = call_site_signatures(&candidate_edges);
    let reference_provenance = provenance_signatures(&reference_edges);
    let candidate_provenance = provenance_signatures(&candidate_edges);
    let reference_hierarchy = specialized_edges(&reference_edges, EdgeCategory::Hierarchy);
    let candidate_hierarchy = specialized_edges(&candidate_edges, EdgeCategory::Hierarchy);
    let reference_packages = specialized_edges(&reference_edges, EdgeCategory::Package);
    let candidate_packages = specialized_edges(&candidate_edges, EdgeCategory::Package);
    let reference_health = health_signatures(reference);
    let candidate_health = health_signatures(candidate);
    let component_membership_coverage = component_membership_coverage(reference, candidate);
    let mut report = DifferentialReport {
        reference_files: reference_files.len(),
        candidate_files: candidate_files.len(),
        file_coverage: coverage(&reference_files, &candidate_files),
        reference_methods: reference_physical.len(),
        candidate_methods: candidate_physical.len(),
        physical_method_coverage: coverage(&reference_physical, &candidate_physical),
        qualified_method_coverage: coverage(&reference_qualified, &candidate_qualified),
        reference_component_relations: array_len(reference.get("components_relations")),
        candidate_component_relations: array_len(candidate.get("components_relations")),
        reference_source_edges: reference_edge_signatures.len(),
        candidate_source_edges: candidate_edge_signatures.len(),
        source_edge_coverage: optional_coverage(
            &reference_edge_signatures,
            &candidate_edge_signatures,
        ),
        reference_call_sites: reference_call_sites.len(),
        candidate_call_sites: candidate_call_sites.len(),
        call_site_coverage: optional_coverage(&reference_call_sites, &candidate_call_sites),
        reference_provenance_edges: reference_provenance.len(),
        candidate_provenance_edges: candidate_provenance.len(),
        provenance_coverage: optional_coverage(&reference_provenance, &candidate_provenance),
        reference_hierarchy_edges: reference_hierarchy.len(),
        candidate_hierarchy_edges: candidate_hierarchy.len(),
        hierarchy_edge_coverage: optional_coverage(&reference_hierarchy, &candidate_hierarchy),
        reference_package_edges: reference_packages.len(),
        candidate_package_edges: candidate_packages.len(),
        package_edge_coverage: optional_coverage(&reference_packages, &candidate_packages),
        reference_health_findings: reference_health.len(),
        candidate_health_findings: candidate_health.len(),
        health_finding_coverage: optional_coverage(&reference_health, &candidate_health),
        component_membership_coverage,
        candidate_components_with_lineage: components_with_lineage(candidate),
        passes_acceptance: false,
        acceptance_failures: Vec::new(),
    };
    report.acceptance_failures = acceptance_failures(&report);
    report.passes_acceptance = report.acceptance_failures.is_empty();
    report
}

pub fn validate_reference_capture(
    reference_bytes: &[u8],
    metadata_bytes: &[u8],
    fixture_root: &Path,
    expected_language: &str,
) -> Result<DifferentialReferenceMetadata> {
    let metadata: DifferentialReferenceMetadata =
        serde_json::from_slice(metadata_bytes).context("parse differential reference metadata")?;
    if metadata.schema_version != 1 {
        bail!(
            "unsupported differential reference metadata schema {}",
            metadata.schema_version
        );
    }
    if metadata.language != expected_language {
        bail!(
            "reference language {} does not match expected {expected_language}",
            metadata.language
        );
    }
    if metadata.upstream_repository != "https://github.com/ArchPilot/ArchPilot" {
        bail!("reference metadata names an unexpected upstream repository");
    }
    if metadata.upstream_commit.len() != 40
        || !metadata
            .upstream_commit
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        bail!("reference metadata has no full hexadecimal upstream commit");
    }
    if metadata.generation_command.is_empty()
        || metadata
            .generation_command
            .iter()
            .any(|argument| argument.trim().is_empty())
    {
        bail!("reference metadata has no complete generation command");
    }
    let capture_sha256 = format!("{:x}", Sha256::digest(reference_bytes));
    if metadata.capture_sha256 != capture_sha256 {
        bail!(
            "reference capture SHA-256 does not match metadata (metadata {}, actual {capture_sha256})",
            metadata.capture_sha256
        );
    }
    let fixture_source_digest = differential_fixture_digest(fixture_root)?;
    if metadata.fixture_source_digest != fixture_source_digest {
        bail!(
            "fixture source-tree digest does not match reference metadata (metadata {}, actual {fixture_source_digest})",
            metadata.fixture_source_digest
        );
    }
    Ok(metadata)
}

pub fn differential_fixture_digest(root: &Path) -> Result<String> {
    let root = root
        .canonicalize()
        .with_context(|| format!("canonicalize differential fixture {}", root.display()))?;
    let mut entries = Vec::<(String, Vec<u8>)>::new();
    for entry in WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(false)
        .git_exclude(false)
        .filter_entry(|entry| entry.file_name() != ".archpilot")
        .build()
    {
        let entry = entry.context("walk differential fixture")?;
        let path = entry.path();
        if path == root {
            continue;
        }
        let relative = path
            .strip_prefix(&root)
            .context("fixture entry escaped canonical root")?
            .to_string_lossy()
            .replace('\\', "/");
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            entries.push((
                format!("file:{relative}"),
                fs::read(path).with_context(|| format!("read fixture file {relative}"))?,
            ));
        } else if entry.file_type().is_some_and(|kind| kind.is_symlink()) {
            entries.push((
                format!("symlink:{relative}"),
                fs::read_link(path)
                    .with_context(|| format!("read fixture symlink {relative}"))?
                    .to_string_lossy()
                    .as_bytes()
                    .to_vec(),
            ));
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let mut digest = Sha256::new();
    for (path, content) in entries {
        digest.update((path.len() as u64).to_be_bytes());
        digest.update(path.as_bytes());
        digest.update((content.len() as u64).to_be_bytes());
        digest.update(content);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn object_keys(value: Option<&Value>) -> BTreeSet<String> {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|object| object.keys().cloned())
        .collect()
}

fn method_signatures(analysis: &Value, qualified: bool) -> BTreeSet<String> {
    analysis
        .get("methods_index")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|methods| methods.values())
        .filter_map(|method| {
            let path = method.get("file_path")?.as_str()?;
            let start = method.get("start_line")?.as_u64()?;
            let end = method.get("end_line")?.as_u64()?;
            let node_type = method
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let name = qualified
                .then(|| method.get("qualified_name").and_then(Value::as_str))
                .flatten()
                .unwrap_or_default();
            Some(format!("{path}|{start}|{end}|{node_type}|{name}"))
        })
        .collect()
}

#[derive(Debug)]
struct EdgeRecord {
    source: String,
    target: String,
    kind: String,
    provenance: Vec<String>,
    call_sites: Vec<String>,
}

#[derive(Clone, Copy)]
enum EdgeCategory {
    Hierarchy,
    Package,
}

fn edge_records(analysis: &Value) -> Vec<EdgeRecord> {
    let mut edges = Vec::new();
    let endpoint_map = method_endpoint_map(analysis);
    collect_component_edges(
        analysis.get("components").and_then(Value::as_array),
        &endpoint_map,
        &mut edges,
    );
    collect_relation_edges(
        analysis
            .get("components_relations")
            .and_then(Value::as_array),
        &endpoint_map,
        &mut edges,
    );
    edges
}

fn method_endpoint_map(analysis: &Value) -> BTreeMap<String, String> {
    analysis
        .get("methods_index")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|methods| methods.iter())
        .filter_map(|(key, method)| {
            let path = method.get("file_path")?.as_str()?;
            let start = method.get("start_line")?.as_u64()?;
            let end = method.get("end_line")?.as_u64()?;
            let node_type = method
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            Some((
                key.clone(),
                format!("method:{path}|{start}|{end}|{node_type}"),
            ))
        })
        .collect()
}

fn collect_component_edges(
    components: Option<&Vec<Value>>,
    endpoint_map: &BTreeMap<String, String>,
    output: &mut Vec<EdgeRecord>,
) {
    for component in components.into_iter().flatten() {
        collect_relation_edges(
            component
                .get("components_relations")
                .and_then(Value::as_array),
            endpoint_map,
            output,
        );
        collect_component_edges(
            component.get("components").and_then(Value::as_array),
            endpoint_map,
            output,
        );
    }
}

fn collect_relation_edges(
    relations: Option<&Vec<Value>>,
    endpoint_map: &BTreeMap<String, String>,
    output: &mut Vec<EdgeRecord>,
) {
    for relation in relations.into_iter().flatten() {
        let relation_provenance = string_values(relation.get("edge_provenance"));
        for edge in relation
            .get("all_edges")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(source) = edge.get("source").and_then(Value::as_str) else {
                continue;
            };
            let Some(target) = edge.get("target").and_then(Value::as_str) else {
                continue;
            };
            let kind = ["description", "relation", "kind", "type"]
                .into_iter()
                .find_map(|field| edge.get(field).and_then(Value::as_str))
                .map(normalize_relation_kind)
                .unwrap_or_default();
            let mut provenance = string_values(edge.get("provenance"));
            if provenance.is_empty() {
                provenance.clone_from(&relation_provenance);
            }
            if provenance.is_empty() {
                provenance = relation
                    .get("is_static")
                    .and_then(Value::as_bool)
                    .map_or_else(Vec::new, |is_static| {
                        vec![if is_static { "static" } else { "llm" }.to_owned()]
                    });
            }
            let call_sites = edge
                .get("call_sites")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(location_signature)
                .collect();
            output.push(EdgeRecord {
                source: endpoint_map
                    .get(source)
                    .cloned()
                    .unwrap_or_else(|| source.to_owned()),
                target: endpoint_map
                    .get(target)
                    .cloned()
                    .unwrap_or_else(|| target.to_owned()),
                kind,
                provenance,
                call_sites,
            });
        }
    }
}

fn string_values(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(value)) => vec![normalize_provenance(value)],
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .map(normalize_provenance)
            .collect(),
        _ => Vec::new(),
    }
}

fn normalize_relation_kind(value: &str) -> String {
    let value = value.to_ascii_lowercase();
    [
        (["package"].as_slice(), "package_dependency"),
        (["implement"].as_slice(), "implementation"),
        (["inherit", "extend"].as_slice(), "inheritance"),
        (["call", "invoke"].as_slice(), "call"),
        (["import"].as_slice(), "import"),
        (["reference", "refer"].as_slice(), "reference"),
        (["contain", "member"].as_slice(), "containment"),
        (["hierarchy"].as_slice(), "hierarchy"),
    ]
    .into_iter()
    .find_map(|(needles, normalized)| {
        needles
            .iter()
            .any(|needle| value.contains(needle))
            .then_some(normalized.to_owned())
    })
    .unwrap_or(value)
}

fn normalize_provenance(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "llm" | "model" => "llm".to_owned(),
        "lsp" | "tree_sitter" | "tree-sitter" | "graph" | "static" => "static".to_owned(),
        other => other.to_owned(),
    }
}

fn location_signature(value: &Value) -> Option<String> {
    let path = ["file_path", "path", "file"]
        .into_iter()
        .find_map(|field| value.get(field).and_then(Value::as_str))?;
    let line = ["line", "start_line"]
        .into_iter()
        .find_map(|field| value.get(field).and_then(Value::as_u64))?;
    let column = ["column", "start_column"]
        .into_iter()
        .find_map(|field| value.get(field).and_then(Value::as_u64))
        .unwrap_or_default();
    Some(format!("{path}|{line}|{column}"))
}

fn edge_signatures(edges: &[EdgeRecord]) -> BTreeSet<String> {
    edges
        .iter()
        .map(|edge| format!("{}|{}|{}", edge.source, edge.target, edge.kind))
        .collect()
}

fn call_site_signatures(edges: &[EdgeRecord]) -> BTreeSet<String> {
    edges
        .iter()
        .flat_map(|edge| {
            edge.call_sites
                .iter()
                .map(|site| format!("{}|{}|{}|{site}", edge.source, edge.target, edge.kind))
        })
        .collect()
}

fn provenance_signatures(edges: &[EdgeRecord]) -> BTreeSet<String> {
    edges
        .iter()
        .flat_map(|edge| {
            edge.provenance.iter().map(|provenance| {
                format!("{}|{}|{}|{provenance}", edge.source, edge.target, edge.kind)
            })
        })
        .collect()
}

fn specialized_edges(edges: &[EdgeRecord], category: EdgeCategory) -> BTreeSet<String> {
    edges
        .iter()
        .filter(|edge| match category {
            EdgeCategory::Hierarchy => {
                edge.kind.contains("inherit")
                    || edge.kind.contains("implement")
                    || edge.kind.contains("hierarchy")
                    || edge.kind.contains("extend")
            }
            EdgeCategory::Package => edge.kind.contains("package"),
        })
        .map(|edge| format!("{}|{}|{}", edge.source, edge.target, edge.kind))
        .collect()
}

fn health_signatures(analysis: &Value) -> BTreeSet<String> {
    let endpoint_map = method_endpoint_map(analysis);
    analysis
        .get("health")
        .and_then(|health| health.get("findings"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|finding| {
            let check = ["check", "kind", "formula_version"]
                .into_iter()
                .find_map(|field| finding.get(field).and_then(Value::as_str))
                .unwrap_or_default();
            let entities = ["affected_entity_ids", "entity_ids"]
                .into_iter()
                .find_map(|field| finding.get(field).and_then(Value::as_array))
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|entity| endpoint_map.get(entity).map_or(entity, String::as_str))
                .collect::<Vec<_>>()
                .join(",");
            format!("{check}|{entities}")
        })
        .collect()
}

fn component_membership_coverage(reference: &Value, candidate: &Value) -> Option<f64> {
    let reference = component_memberships(reference);
    if reference.is_empty() {
        return None;
    }
    let candidate = component_memberships(candidate);
    let total = reference
        .iter()
        .map(|reference_members| {
            candidate
                .iter()
                .map(|candidate_members| jaccard(reference_members, candidate_members))
                .fold(0.0, f64::max)
        })
        .sum::<f64>();
    Some(total / reference.len() as f64)
}

fn component_memberships(analysis: &Value) -> Vec<BTreeSet<String>> {
    let method_endpoints = method_endpoint_map(analysis);
    analysis
        .get("components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|component| {
            let mut members = component
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|path| format!("file:{path}"))
                .collect::<BTreeSet<_>>();
            for group in component
                .get("file_methods")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let path = group
                    .get("file_path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                members.extend(
                    group
                        .get("methods")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(|method| {
                            method_endpoints
                                .get(method)
                                .cloned()
                                .unwrap_or_else(|| format!("method:{path}|{method}"))
                        }),
                );
            }
            members
        })
        .filter(|members| !members.is_empty())
        .collect()
}

fn jaccard(left: &BTreeSet<String>, right: &BTreeSet<String>) -> f64 {
    let union = left.union(right).count();
    if union == 0 {
        1.0
    } else {
        left.intersection(right).count() as f64 / union as f64
    }
}

fn components_with_lineage(analysis: &Value) -> usize {
    analysis
        .get("components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|component| {
            component
                .get("lineage")
                .is_some_and(|lineage| !lineage.is_null())
        })
        .count()
}

fn array_len(value: Option<&Value>) -> usize {
    value.and_then(Value::as_array).map_or(0, Vec::len)
}

fn coverage(reference: &BTreeSet<String>, candidate: &BTreeSet<String>) -> f64 {
    if reference.is_empty() {
        return 1.0;
    }
    reference.intersection(candidate).count() as f64 / reference.len() as f64
}

fn optional_coverage(reference: &BTreeSet<String>, candidate: &BTreeSet<String>) -> Option<f64> {
    (!reference.is_empty()).then(|| coverage(reference, candidate))
}

fn acceptance_failures(report: &DifferentialReport) -> Vec<String> {
    let mut failures = Vec::new();
    if report.reference_files == 0 {
        failures.push("reference contains no files; file coverage is unverifiable".to_owned());
    }
    if report.reference_methods == 0 {
        failures.push("reference contains no methods; method coverage is unverifiable".to_owned());
    }
    require_metric(
        &mut failures,
        "file coverage",
        report.file_coverage,
        FILE_COVERAGE_GATE,
    );
    require_metric(
        &mut failures,
        "physical method coverage",
        report.physical_method_coverage,
        PHYSICAL_METHOD_COVERAGE_GATE,
    );
    require_metric(
        &mut failures,
        "qualified method coverage",
        report.qualified_method_coverage,
        QUALIFIED_METHOD_COVERAGE_GATE,
    );
    required_optional_metric(
        &mut failures,
        "source-edge coverage",
        report.source_edge_coverage,
        RELATION_COVERAGE_GATE,
    );
    required_optional_metric(
        &mut failures,
        "call-site coverage",
        report.call_site_coverage,
        CALL_SITE_COVERAGE_GATE,
    );
    required_optional_metric(
        &mut failures,
        "provenance coverage",
        report.provenance_coverage,
        PROVENANCE_COVERAGE_GATE,
    );
    required_optional_metric(
        &mut failures,
        "hierarchy-edge coverage",
        report.hierarchy_edge_coverage,
        SPECIALIZED_EDGE_COVERAGE_GATE,
    );
    required_optional_metric(
        &mut failures,
        "package-edge coverage",
        report.package_edge_coverage,
        SPECIALIZED_EDGE_COVERAGE_GATE,
    );
    required_optional_metric(
        &mut failures,
        "component membership coverage",
        report.component_membership_coverage,
        CLUSTER_MEMBERSHIP_COVERAGE_GATE,
    );
    required_optional_metric(
        &mut failures,
        "health-finding coverage",
        report.health_finding_coverage,
        HEALTH_COVERAGE_GATE,
    );
    if report.reference_component_relations > 0 && report.candidate_components_with_lineage == 0 {
        failures.push(
            "candidate components contain no lineage; stable identity is unverifiable".to_owned(),
        );
    }
    failures
}

fn require_metric(failures: &mut Vec<String>, name: &str, value: f64, threshold: f64) {
    if value < threshold {
        failures.push(format!("{name} {value:.3} is below {threshold:.3}"));
    }
}

fn required_optional_metric(
    failures: &mut Vec<String>,
    name: &str,
    value: Option<f64>,
    threshold: f64,
) {
    match value {
        Some(value) => require_metric(failures, name, value, threshold),
        None => failures.push(format!(
            "{name} is unverifiable because reference evidence is absent"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AnalysisOptions, Analyzer};
    use serde_json::json;

    #[test]
    fn differential_report_measures_physical_and_qualified_coverage() {
        let reference = json!({
            "files": {"a.rs": {}, "b.rs": {}},
            "methods_index": {
                "a|old": {"file_path":"a.rs","qualified_name":"a::run","start_line":1,"end_line":2,"type":"FUNCTION"},
                "b|old": {"file_path":"b.rs","qualified_name":"b::run","start_line":4,"end_line":5,"type":"FUNCTION"}
            },
            "components": [{
                "files": ["a.rs", "b.rs"],
                "file_methods": [{"file_path":"a.rs","methods":["a::run"]}]
            }],
            "components_relations": [{
                "edge_provenance": ["lsp"],
                "all_edges": [
                    {"source":"a|old","target":"b|old","description":"call","provenance":"lsp","call_sites":[{"file_path":"a.rs","line":2,"column":4}]},
                    {"source":"a|old","target":"b|old","description":"implementation","provenance":"lsp"},
                    {"source":"a|old","target":"b|old","description":"package_dependency","provenance":"graph"}
                ]
            }],
            "health": {"findings":[{"check":"fan_out","affected_entity_ids":["a|old"]}]}
        });
        let candidate = json!({
            "files": {"a.rs": {}},
            "methods_index": {
                "a|new": {"file_path":"a.rs","qualified_name":"renamed::run","start_line":1,"end_line":2,"type":"FUNCTION"}
            },
            "components": [{
                "files": ["a.rs"],
                "file_methods": [{"file_path":"a.rs","methods":["renamed::run"]}],
                "lineage": {"previous_cluster_id":"old"}
            }],
            "components_relations": [{
                "all_edges": [
                    {"source":"a|old","target":"b|old","description":"call","provenance":"tree_sitter","call_sites":[{"file_path":"a.rs","line":2,"column":4}]}
                ]
            }],
            "health": {"findings":[]}
        });
        let report = compare_analysis_artifacts(&reference, &candidate);
        assert_eq!(report.file_coverage, 0.5);
        assert_eq!(report.physical_method_coverage, 0.5);
        assert_eq!(report.qualified_method_coverage, 0.0);
        assert_eq!(report.source_edge_coverage, Some(0.0));
        assert_eq!(report.call_site_coverage, Some(0.0));
        assert_eq!(report.provenance_coverage, Some(0.0));
        assert_eq!(report.hierarchy_edge_coverage, Some(0.0));
        assert_eq!(report.package_edge_coverage, Some(0.0));
        assert_eq!(report.health_finding_coverage, Some(0.0));
        assert_eq!(report.candidate_components_with_lineage, 1);
        assert!(!report.passes_acceptance);
        assert!(!report.acceptance_failures.is_empty());

        let mut accepted_candidate = reference.clone();
        accepted_candidate["components"][0]["lineage"] =
            json!({"previous_cluster_id":"cluster-before-refresh"});
        let accepted = compare_analysis_artifacts(&reference, &accepted_candidate);
        assert!(
            accepted.passes_acceptance,
            "{:?}",
            accepted.acceptance_failures
        );
    }

    #[test]
    fn reference_metadata_binds_capture_language_commit_and_fixture_tree() {
        let fixture = tempfile::tempdir().unwrap();
        fs::write(fixture.path().join("fixture.rs"), "pub fn fixture() {}\n").unwrap();
        let reference = br#"{"metadata":{"schema_version":1}}"#;
        let metadata = json!({
            "schema_version": 1,
            "language": "rust",
            "upstream_repository": "https://github.com/ArchPilot/ArchPilot",
            "upstream_commit": "0123456789abcdef0123456789abcdef01234567",
            "fixture_source_digest": differential_fixture_digest(fixture.path()).unwrap(),
            "generation_command": ["archpilot", "analyze", "fixture"],
            "generated_at": "2026-07-24T00:00:00Z",
            "capture_sha256": format!("{:x}", Sha256::digest(reference))
        });
        let metadata = serde_json::to_vec(&metadata).unwrap();
        assert!(validate_reference_capture(reference, &metadata, fixture.path(), "rust").is_ok());
        assert!(
            validate_reference_capture(b"tampered", &metadata, fixture.path(), "rust").is_err()
        );
        assert!(validate_reference_capture(reference, &metadata, fixture.path(), "java").is_err());
        fs::write(fixture.path().join("fixture.rs"), "pub fn changed() {}\n").unwrap();
        assert!(validate_reference_capture(reference, &metadata, fixture.path(), "rust").is_err());
    }

    #[test]
    fn incremental_identity_report_requires_real_rename_and_stable_overlap() {
        let fixture = tempfile::tempdir().unwrap();
        fs::create_dir(fixture.path().join("old")).unwrap();
        fs::write(
            fixture.path().join("old/service.rs"),
            "pub fn service() {}\npub fn helper() { service(); }\n",
        )
        .unwrap();
        let analyzer = Analyzer::new(fixture.path()).unwrap();
        let (before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        fs::rename(fixture.path().join("old"), fixture.path().join("renamed")).unwrap();
        let (after, _) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .unwrap();
        let report =
            compare_incremental_identity(&before, &after, "old/service.rs", "renamed/service.rs");
        assert!(report.passes_acceptance, "{:?}", report.acceptance_failures);
        assert!(report.matched_lineages > 0);
        assert!(report.stable_component_ids > 0);

        let failed = compare_incremental_identity(&before, &after, "missing.rs", "also-missing.rs");
        assert!(!failed.passes_acceptance);
    }

    #[test]
    fn semantic_snapshot_gate_rejects_fallback_only_analysis() {
        let fixture = tempfile::tempdir().unwrap();
        fs::write(
            fixture.path().join("main.rs"),
            "fn target() {}\nfn caller() { target(); }\n",
        )
        .unwrap();
        let (mut snapshot, _) = Analyzer::new(fixture.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let fallback = validate_semantic_snapshot(&snapshot, Language::Rust);
        assert!(!fallback.passes_acceptance);
        for symbol in &mut snapshot.symbols {
            if !symbol.provenances.contains(&Provenance::LanguageServer) {
                symbol.provenances.push(Provenance::LanguageServer);
            }
        }
        snapshot.relations[0]
            .provenances
            .push(Provenance::LanguageServer);
        let tool = lsp_tools()
            .iter()
            .find(|tool| tool.language == Language::Rust)
            .unwrap();
        snapshot
            .lsp_versions
            .insert(tool.id.to_owned(), tool.version.to_owned());
        snapshot.diagnostics.retain(|diagnostic| {
            !(diagnostic.language == Some(Language::Rust)
                && diagnostic.source == "lsp-launch-policy")
        });
        let semantic = validate_semantic_snapshot(&snapshot, Language::Rust);
        assert!(
            semantic.passes_acceptance,
            "{:?}",
            semantic.acceptance_failures
        );
    }
}

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use archpilot_core::{
    Freshness, KnowledgeManifest, RelationKind, RepositorySnapshot, SCHEMA_VERSION,
};
use chrono::Utc;
use fs2::FileExt;
use rusqlite::{Connection, params};

use crate::{AnalysisError, Result};

const LEGACY_ARTIFACTS: &[&str] = &[
    "analysis.json",
    "architecture_graph.json",
    "health_report.json",
    "summary.md",
    "diagram.mmd",
    "graph.html",
    "graph.md",
    "document.mdx",
    "sphinx_docs.rst",
];
const ARTIFACT_TRANSACTION: &str = ".artifact-transaction.json";
const NATIVE_ARTIFACTS: &[&str] = &[
    "manifest.json",
    "snapshot.json",
    "analysis.json",
    "cluster_cache.json",
    "architecture_graph.json",
    "health_report.json",
    "summary.md",
    "diagram.mmd",
    "graph.html",
    "knowledge.sqlite3",
];

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ArtifactTransaction {
    rollback_directory: String,
    names: Vec<String>,
    existing_names: BTreeSet<String>,
}

struct ArtifactDirectoryLock {
    file: fs::File,
}

impl Drop for ArtifactDirectoryLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

pub struct LoadedKnowledge {
    pub snapshot: RepositorySnapshot,
    pub manifest: KnowledgeManifest,
    pub freshness: Freshness,
}

pub struct ArtifactStore {
    root: PathBuf,
    directory: PathBuf,
}

impl ArtifactStore {
    #[must_use]
    pub fn new(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        Self {
            directory: root.join(".archpilot"),
            root,
        }
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn load(&self) -> Result<Option<LoadedKnowledge>> {
        if !self.directory.is_dir() {
            return Ok(None);
        }
        let _lock = self.acquire_lock()?;
        self.recover_interrupted_commit()?;
        let manifest_path = self.directory.join("manifest.json");
        let snapshot_path = self.directory.join("snapshot.json");
        let analysis_path = if snapshot_path.exists() {
            snapshot_path
        } else {
            self.directory.join("analysis.json")
        };
        if !manifest_path.exists() || !analysis_path.exists() {
            return Ok(None);
        }
        let manifest: KnowledgeManifest = serde_json::from_slice(&fs::read(manifest_path)?)?;
        if manifest.schema_version != SCHEMA_VERSION {
            return Err(AnalysisError::IncompatibleSchema {
                found: manifest.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        let snapshot: RepositorySnapshot = serde_json::from_slice(&fs::read(analysis_path)?)?;
        if snapshot.schema_version != SCHEMA_VERSION || snapshot.id != manifest.snapshot_id {
            return Err(AnalysisError::IncompatibleSchema {
                found: snapshot.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        let cluster_cache_path = self.directory.join("cluster_cache.json");
        let cluster_cache_valid = fs::read(cluster_cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|cache| cache == cluster_cache_document(&snapshot, &manifest));
        let freshness = if cluster_cache_valid {
            self.check_freshness(&manifest)?
        } else {
            Freshness::Incompatible
        };
        Ok(Some(LoadedKnowledge {
            snapshot,
            manifest,
            freshness,
        }))
    }

    pub fn check_freshness(&self, manifest: &KnowledgeManifest) -> Result<Freshness> {
        if manifest.schema_version != SCHEMA_VERSION {
            return Ok(Freshness::Incompatible);
        }
        let current = source_metadata(&self.root)?;
        if current.len() != manifest.files.len() {
            return Ok(Freshness::Stale);
        }
        for (path, fingerprint) in &manifest.files {
            let Some((size, modified_ns)) = current.get(path) else {
                return Ok(Freshness::Stale);
            };
            if *size != fingerprint.size_bytes || *modified_ns != fingerprint.modified_ns {
                return Ok(Freshness::Stale);
            }
            if fingerprint.content_hash.len() == 64
                && fingerprint
                    .content_hash
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                let bytes = fs::read(self.root.join(path))?;
                if blake3::hash(&bytes).to_hex().as_str() != fingerprint.content_hash {
                    return Ok(Freshness::Stale);
                }
            }
        }
        Ok(Freshness::Fresh)
    }

    pub fn persist(
        &self,
        snapshot: &RepositorySnapshot,
        manifest: &KnowledgeManifest,
    ) -> Result<()> {
        fs::create_dir_all(&self.directory)?;
        let _lock = self.acquire_lock()?;
        self.recover_interrupted_commit()?;
        self.archive_legacy_if_needed()?;
        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&self.directory)
            .map_err(AnalysisError::Io)?;
        write_json(&staging.path().join("manifest.json"), manifest)?;
        write_json(&staging.path().join("snapshot.json"), snapshot)?;
        write_json(
            &staging.path().join("analysis.json"),
            &unified_analysis(snapshot),
        )?;
        write_json(
            &staging.path().join("cluster_cache.json"),
            &cluster_cache_document(snapshot, manifest),
        )?;
        write_json(
            &staging.path().join("architecture_graph.json"),
            &graph_document(snapshot),
        )?;
        write_json(&staging.path().join("health_report.json"), &snapshot.health)?;
        write_text(&staging.path().join("summary.md"), &summary(snapshot))?;
        write_text(&staging.path().join("diagram.mmd"), &mermaid(snapshot))?;
        write_text(&staging.path().join("graph.html"), &graph_html(snapshot)?)?;
        write_sqlite(&staging.path().join("knowledge.sqlite3"), snapshot)?;

        self.commit_files(staging.path(), NATIVE_ARTIFACTS)?;
        sync_directory(&self.directory)?;
        Ok(())
    }

    fn commit_files(&self, staging: &Path, names: &[&str]) -> Result<()> {
        let rollback = tempfile::Builder::new()
            .prefix(".rollback-")
            .tempdir_in(&self.directory)
            .map_err(AnalysisError::Io)?;
        let rollback_directory = rollback
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow::anyhow!("rollback directory has no safe file name"))?
            .to_owned();
        let existing_names = names
            .iter()
            .filter(|name| self.directory.join(name).is_file())
            .map(|name| (*name).to_owned())
            .collect::<BTreeSet<_>>();
        let transaction = ArtifactTransaction {
            rollback_directory,
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            existing_names,
        };
        write_json(&self.directory.join(ARTIFACT_TRANSACTION), &transaction)?;
        sync_directory(&self.directory)?;
        for name in names {
            let destination = self.directory.join(name);
            if destination.exists()
                && let Err(error) = fs::rename(&destination, rollback.path().join(name))
            {
                self.recover_interrupted_commit()?;
                return Err(AnalysisError::Io(error));
            }
        }
        for name in names {
            let destination = self.directory.join(name);
            if let Err(error) = fs::rename(staging.join(name), &destination) {
                self.recover_interrupted_commit()?;
                return Err(AnalysisError::Io(error));
            }
        }
        if let Err(error) = sync_directory(&self.directory) {
            self.recover_interrupted_commit()?;
            return Err(error);
        }
        if let Err(error) = fs::remove_file(self.directory.join(ARTIFACT_TRANSACTION)) {
            self.recover_interrupted_commit()?;
            return Err(AnalysisError::Io(error));
        }
        sync_directory(&self.directory)?;
        Ok(())
    }

    fn acquire_lock(&self) -> Result<ArtifactDirectoryLock> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.directory.join(".artifact.lock"))?;
        file.lock_exclusive()?;
        Ok(ArtifactDirectoryLock { file })
    }

    fn recover_interrupted_commit(&self) -> Result<()> {
        let marker = self.directory.join(ARTIFACT_TRANSACTION);
        if !marker.is_file() {
            return self.cleanup_orphan_transaction_directories();
        }
        let marker_bytes = fs::read(&marker)?;
        let Ok(transaction) = serde_json::from_slice::<ArtifactTransaction>(&marker_bytes) else {
            fs::remove_file(marker)?;
            sync_directory(&self.directory)?;
            return self.cleanup_orphan_transaction_directories();
        };
        let rollback_name = Path::new(&transaction.rollback_directory);
        if rollback_name.components().count() != 1
            || !transaction.rollback_directory.starts_with(".rollback-")
        {
            return Err(
                anyhow::anyhow!("artifact transaction names an unsafe rollback directory").into(),
            );
        }
        let rollback = self.directory.join(rollback_name);
        for name in &transaction.names {
            if Path::new(name).components().count() != 1 {
                return Err(anyhow::anyhow!(
                    "artifact transaction contains an unsafe artifact name"
                )
                .into());
            }
            if !NATIVE_ARTIFACTS.contains(&name.as_str()) {
                return Err(anyhow::anyhow!(
                    "artifact transaction contains an unknown artifact name"
                )
                .into());
            }
            let destination = self.directory.join(name);
            let backup = rollback.join(name);
            if backup.is_file() {
                if destination.is_file() {
                    fs::remove_file(&destination)?;
                }
                fs::rename(&backup, &destination)?;
            } else if !transaction.existing_names.contains(name) && destination.is_file() {
                fs::remove_file(&destination)?;
            }
        }
        fs::remove_file(marker)?;
        if rollback.is_dir() {
            fs::remove_dir_all(rollback)?;
        }
        sync_directory(&self.directory)?;
        self.cleanup_orphan_transaction_directories()?;
        Ok(())
    }

    fn cleanup_orphan_transaction_directories(&self) -> Result<()> {
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with(".staging-") || name.starts_with(".rollback-") {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    fn archive_legacy_if_needed(&self) -> Result<()> {
        let manifest_path = self.directory.join("manifest.json");
        let is_native = fs::read(&manifest_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<KnowledgeManifest>(&bytes).ok())
            .is_some_and(|manifest| manifest.schema_version == SCHEMA_VERSION);
        if is_native
            || !LEGACY_ARTIFACTS
                .iter()
                .any(|name| self.directory.join(name).exists())
        {
            return Ok(());
        }
        let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let legacy = self.directory.join("legacy").join(stamp);
        fs::create_dir_all(&legacy)?;
        for name in LEGACY_ARTIFACTS {
            let source = self.directory.join(name);
            if source.is_file() {
                fs::rename(&source, legacy.join(name))?;
            }
        }
        Ok(())
    }
}

fn cluster_cache_document(
    snapshot: &RepositorySnapshot,
    manifest: &KnowledgeManifest,
) -> serde_json::Value {
    let languages = snapshot
        .files
        .iter()
        .map(|file| file.language.as_str())
        .collect::<BTreeSet<_>>();
    let source_fingerprints = manifest
        .files
        .iter()
        .map(|(path, file)| format!("{path}\0{}\0{}", file.content_hash, file.size_bytes))
        .collect::<Vec<_>>();
    let source_tree_digest = archpilot_core::stable_id(
        "source-tree",
        &source_fingerprints
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let algorithm_version = "semantic-multilevel-leiden-v3-leiden-rs-0.8.1-seed-42-weighted";
    let cache_key = archpilot_core::stable_id(
        "cluster-cache",
        &[
            &manifest.repository_id,
            &languages.iter().copied().collect::<Vec<_>>().join(","),
            &serde_json::to_string(&manifest.parser_versions).unwrap_or_default(),
            &serde_json::to_string(&manifest.lsp_versions).unwrap_or_default(),
            &source_tree_digest,
            &manifest.config_hash,
            algorithm_version,
        ],
    );
    serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "cache_key": cache_key,
        "repository_id": manifest.repository_id,
        "languages": languages,
        "parser_versions": manifest.parser_versions,
        "lsp_versions": manifest.lsp_versions,
        "source_tree_digest": source_tree_digest,
        "configuration_hash": manifest.config_hash,
        "graph_algorithm_version": algorithm_version,
        "seed": 42,
        "components": snapshot.components.iter().map(|component| serde_json::json!({
            "id": component.id,
            "source_cluster_ids": component.source_cluster_ids,
            "file_ids": component.file_ids,
            "symbol_ids": component.symbol_ids,
            "lineage": component.lineage,
        })).collect::<Vec<_>>(),
    })
}

fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let content = serde_json::to_vec_pretty(value)?;
    write_bytes(path, &content)
}

fn write_text(path: &Path, content: &str) -> Result<()> {
    write_bytes(path, content.as_bytes())
}

fn write_bytes(path: &Path, content: &[u8]) -> Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(content)?;
    file.sync_all()?;
    Ok(())
}

fn write_sqlite(path: &Path, snapshot: &RepositorySnapshot) -> Result<()> {
    let mut connection = Connection::open(path)?;
    connection.execute_batch(
        "PRAGMA journal_mode=DELETE;
         PRAGMA foreign_keys=ON;
         CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE files (id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, language TEXT NOT NULL, content_hash TEXT NOT NULL, lines INTEGER NOT NULL);
         CREATE TABLE symbols (id TEXT PRIMARY KEY, file_id TEXT NOT NULL REFERENCES files(id), name TEXT NOT NULL, qualified_name TEXT NOT NULL, kind TEXT NOT NULL, start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, content_hash TEXT NOT NULL, provenance TEXT NOT NULL, aliases_json TEXT NOT NULL, definitions_json TEXT NOT NULL, references_json TEXT NOT NULL);
         CREATE TABLE relations (id TEXT PRIMARY KEY, source_id TEXT NOT NULL, target_id TEXT NOT NULL, kind TEXT NOT NULL, description TEXT, weight REAL NOT NULL, provenance TEXT NOT NULL, confidence REAL NOT NULL, degraded INTEGER NOT NULL, evidence_ids_json TEXT NOT NULL, source_edge_ids_json TEXT NOT NULL, call_sites_json TEXT NOT NULL);
         CREATE TABLE components (id TEXT PRIMARY KEY, name TEXT NOT NULL, responsibility TEXT NOT NULL);
         CREATE TABLE evidence (id TEXT PRIMARY KEY, entity_id TEXT NOT NULL, path TEXT NOT NULL, start_line INTEGER, end_line INTEGER, provenance TEXT NOT NULL, summary TEXT NOT NULL);",
    )?;
    let transaction = connection.transaction()?;
    transaction.execute(
        "INSERT INTO metadata VALUES ('schema_version', ?1)",
        [SCHEMA_VERSION.to_string()],
    )?;
    transaction.execute(
        "INSERT INTO metadata VALUES ('snapshot_id', ?1)",
        [&snapshot.id],
    )?;
    for file in &snapshot.files {
        transaction.execute(
            "INSERT INTO files VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                file.id,
                file.path,
                file.language.as_str(),
                file.content_hash,
                file.lines
            ],
        )?;
    }
    for symbol in &snapshot.symbols {
        transaction.execute(
            "INSERT INTO symbols VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                symbol.id,
                symbol.file_id,
                symbol.name,
                symbol.qualified_name,
                format!("{:?}", symbol.kind).to_lowercase(),
                symbol.span.start_line,
                symbol.span.end_line,
                symbol.content_hash,
                format!("{:?}", symbol.provenance).to_ascii_lowercase(),
                serde_json::to_string(&symbol.aliases)?,
                serde_json::to_string(&symbol.definitions)?,
                serde_json::to_string(&symbol.references)?,
            ],
        )?;
    }
    let mut used_relation_ids = HashSet::new();
    for (index, relation) in snapshot.relations.iter().enumerate() {
        // Older scans could emit the same deterministic relation ID more than
        // once when two enrichment passes discovered the same edge. SQLite is
        // deliberately strict, so retain every row with a deterministic
        // collision suffix instead of making a refresh fail.
        let mut relation_id = relation.id.clone();
        if !used_relation_ids.insert(relation_id.clone()) {
            let kind = format!("{:?}", relation.kind).to_ascii_lowercase();
            relation_id = archpilot_core::stable_id(
                "sqlite-relation",
                &[
                    &relation.id,
                    &relation.source_id,
                    &relation.target_id,
                    &kind,
                    &index.to_string(),
                ],
            );
            let mut salt = 0usize;
            while !used_relation_ids.insert(relation_id.clone()) {
                salt += 1;
                relation_id = archpilot_core::stable_id(
                    "sqlite-relation",
                    &[
                        &relation.id,
                        &relation.source_id,
                        &relation.target_id,
                        &kind,
                        &index.to_string(),
                        &salt.to_string(),
                    ],
                );
            }
        }
        transaction.execute(
            "INSERT INTO relations VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                relation_id,
                relation.source_id,
                relation.target_id,
                format!("{:?}", relation.kind).to_lowercase(),
                relation.description,
                relation.weight,
                format!("{:?}", relation.provenance).to_ascii_lowercase(),
                relation.confidence,
                i64::from(relation.degraded),
                serde_json::to_string(&relation.evidence_ids)?,
                serde_json::to_string(&relation.source_edge_ids)?,
                serde_json::to_string(&relation.call_sites)?,
            ],
        )?;
    }
    for component in &snapshot.components {
        transaction.execute(
            "INSERT INTO components VALUES (?1, ?2, ?3)",
            params![component.id, component.name, component.responsibility],
        )?;
    }
    for evidence in &snapshot.evidence {
        transaction.execute(
            "INSERT INTO evidence VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                evidence.id,
                evidence.entity_id,
                evidence.path,
                evidence.span.as_ref().map(|span| span.start_line),
                evidence.span.as_ref().map(|span| span.end_line),
                format!("{:?}", evidence.provenance).to_lowercase(),
                evidence.summary,
            ],
        )?;
    }
    transaction.commit()?;
    connection.execute_batch("PRAGMA optimize;")?;
    drop(connection);
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

fn summary(snapshot: &RepositorySnapshot) -> String {
    let degraded = snapshot
        .abstraction
        .as_ref()
        .is_some_and(|item| item.degraded)
        || snapshot
            .diagnostics
            .iter()
            .any(|item| item.severity != archpilot_core::Severity::Info);
    let mut value = format!(
        "# Repository Architecture Summary\n\n- Snapshot: `{}`\n- Files: {} analyzed / {} excluded\n- Symbols: {}\n- Components: {}\n- Health: {:.1}%\n- Semantic status: {}\n\n## Architecture diagram\n\n```mermaid\n{}```\n\n## Components\n\n",
        snapshot.id,
        snapshot.files.len(),
        snapshot.file_coverage.not_analyzed_files.len(),
        snapshot.symbols.len(),
        snapshot.components.len(),
        snapshot.health.overall_score * 100.0,
        if degraded { "degraded" } else { "non-degraded" },
        mermaid(snapshot),
    );
    for component in &snapshot.components {
        value.push_str(&format!(
            "### {}\n\n{}\n\n- ID: `{}`\n- Source clusters: {}\n- Files: {}\n- Methods/symbols: {}\n- API surfaces: {}\n- Previous component: {}\n- Member overlap: {:.1}%\n\n",
            component.name,
            component.responsibility,
            component.id,
            component
                .source_cluster_ids
                .iter()
                .map(|id| format!("`{id}`"))
                .collect::<Vec<_>>()
                .join(", "),
            component.file_ids.len(),
            component.symbol_ids.len(),
            component.api_surfaces.len(),
            component
                .lineage
                .previous_component_id
                .as_deref()
                .map_or("none", |id| id),
            component.lineage.overlap_score * 100.0,
        ));
    }
    let graph = graph_document(snapshot);
    value.push_str("## Component relations\n\n");
    if graph["edges"].as_array().is_none_or(Vec::is_empty) {
        value.push_str("No cross-component relations were found.\n");
    } else {
        for edge in graph["edges"].as_array().into_iter().flatten() {
            value.push_str(&format!(
                "- `{}` → `{}` — {} (weight {:.1}, provenance: {})\n",
                edge["source"].as_str().unwrap_or_default(),
                edge["target"].as_str().unwrap_or_default(),
                edge["label"].as_str().unwrap_or("depends on"),
                edge["weight"].as_f64().unwrap_or_default(),
                edge["provenance"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>()
                    .join("+")
            ));
            for site in edge["call_sites"].as_array().into_iter().flatten().take(10) {
                value.push_str(&format!(
                    "  - Call site: `{}:{}:{}`\n",
                    site["path"].as_str().unwrap_or_default(),
                    site["span"]["start_line"].as_u64().unwrap_or_default(),
                    site["span"]["start_column"].as_u64().unwrap_or_default(),
                ));
            }
        }
    }
    value.push_str("\n## Highest-priority findings\n\n");
    if snapshot.health.findings.is_empty() {
        value.push_str("No threshold violations were found by the available checks.\n");
    } else {
        for finding in snapshot.health.findings.iter().take(20) {
            value.push_str(&format!(
                "- **{:?}** {} — {}\n",
                finding.severity, finding.title, finding.explanation
            ));
        }
    }
    value.push_str(&format!(
        "\n## Health aggregation\n\n`{}`\n",
        snapshot.health.aggregation_formula
    ));
    value
}

fn mermaid(snapshot: &RepositorySnapshot) -> String {
    let document = graph_document(snapshot);
    let mut value = String::from("graph LR\n");
    for node in document["nodes"].as_array().into_iter().flatten() {
        let id = node["id"].as_str().unwrap_or_default();
        let name = node["name"].as_str().unwrap_or(id);
        value.push_str(&format!(
            "  {}[\"{}\"]\n",
            mermaid_id(id),
            escape_mermaid(name)
        ));
    }
    for edge in document["edges"].as_array().into_iter().flatten() {
        let source = edge["source"].as_str().unwrap_or_default();
        let target = edge["target"].as_str().unwrap_or_default();
        let label = escape_mermaid(edge["label"].as_str().unwrap_or("depends on"));
        value.push_str(&format!(
            "  {} -->|{}| {}\n",
            mermaid_id(source),
            label,
            mermaid_id(target)
        ));
    }
    value
}

fn endpoint_key(
    id: &str,
    file_by_id: &HashMap<&str, &archpilot_core::FileRecord>,
    symbol_by_id: &HashMap<&str, &archpilot_core::Symbol>,
) -> Option<String> {
    symbol_by_id.get(id).map_or_else(
        || {
            file_by_id
                .get(id)
                .map(|file| format!("{}|<file>", file.path))
        },
        |symbol| {
            if method_index_kind(symbol.kind) {
                Some(canonical_method_key(symbol))
            } else {
                file_by_id
                    .get(symbol.file_id.as_str())
                    .map(|file| format!("{}|<file>", file.path))
            }
        },
    )
}

fn entity_file_id<'a>(
    id: &'a str,
    file_by_id: &HashMap<&'a str, &'a archpilot_core::FileRecord>,
    symbol_by_id: &HashMap<&'a str, &'a archpilot_core::Symbol>,
) -> Option<&'a str> {
    if file_by_id.contains_key(id) {
        Some(id)
    } else {
        symbol_by_id.get(id).map(|symbol| symbol.file_id.as_str())
    }
}

fn component_owner_map(snapshot: &RepositorySnapshot) -> HashMap<String, Vec<String>> {
    snapshot
        .components
        .iter()
        .flat_map(|component| {
            component
                .file_ids
                .iter()
                .chain(&component.symbol_ids)
                .chain(std::iter::once(&component.id))
                .map(move |entity| (entity.clone(), component.id.clone()))
        })
        .fold(
            HashMap::<String, Vec<String>>::new(),
            |mut owners, (entity, component)| {
                let entry = owners.entry(entity).or_default();
                if !entry.contains(&component) {
                    entry.push(component);
                    entry.sort();
                }
                owners
            },
        )
}

fn nested_relation(
    relation: &archpilot_core::Relation,
    source_id: String,
    target_id: String,
    source_name: &str,
    target_name: &str,
    file_by_id: &HashMap<&str, &archpilot_core::FileRecord>,
    symbol_by_id: &HashMap<&str, &archpilot_core::Symbol>,
) -> serde_json::Value {
    let call_sites = relation
        .call_sites
        .iter()
        .map(|site| {
            serde_json::json!({
                "file_path": site.path,
                "line": site.span.start_line,
                "column": site.span.start_column,
            })
        })
        .collect::<Vec<_>>();
    let all_edges = endpoint_key(&relation.source_id, file_by_id, symbol_by_id)
        .zip(endpoint_key(
            &relation.target_id,
            file_by_id,
            symbol_by_id,
        ))
        .map(|(source, target)| {
            vec![serde_json::json!({
                "source": source,
                "target": target,
                "call_sites": call_sites,
                "description": relation.description.clone().unwrap_or_else(|| relation_kind_name(relation.kind).to_owned()),
                "relation_id": relation.id,
                "provenance": relation.provenances,
            })]
        })
        .unwrap_or_default();
    let description = relation
        .description
        .clone()
        .unwrap_or_else(|| relation_kind_name(relation.kind).to_owned());
    serde_json::json!({
        "relation_id": archpilot_core::stable_id(
            "nested-relation",
            &[&source_id, &target_id, &relation.id],
        ),
        "src_id": source_id,
        "dst_id": target_id,
        "src_name": source_name,
        "dst_name": target_name,
        "description": description,
        "relation": description,
        "is_static": relation.provenance != archpilot_core::Provenance::Llm,
        "edge_count": all_edges.len(),
        "key_edges": all_edges.iter().take(5).cloned().collect::<Vec<_>>(),
        "all_edges": all_edges,
        "call_sites": call_sites,
        "edge_provenance": relation.provenances,
        "evidence_ids": relation.evidence_ids,
    })
}

fn nested_component_analysis(
    snapshot: &RepositorySnapshot,
    component: &archpilot_core::Component,
    file_by_id: &HashMap<&str, &archpilot_core::FileRecord>,
    symbol_by_id: &HashMap<&str, &archpilot_core::Symbol>,
) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    let file_ids = component.file_ids.iter().cloned().collect::<BTreeSet<_>>();
    let mut file_child_ids = HashMap::<&str, String>::new();
    let mut children = Vec::new();
    for file_id in &component.file_ids {
        let Some(file) = file_by_id.get(file_id.as_str()) else {
            continue;
        };
        let child_id = archpilot_core::stable_id("nested-file", &[&component.id, &file.id]);
        file_child_ids.insert(file.id.as_str(), child_id.clone());
        let symbols = component
            .symbol_ids
            .iter()
            .filter_map(|id| symbol_by_id.get(id.as_str()))
            .filter(|symbol| symbol.file_id == file.id)
            .collect::<Vec<_>>();
        let method_children = symbols
            .iter()
            .map(|symbol| {
                serde_json::json!({
                    "component_id": archpilot_core::stable_id("nested-symbol", &[&component.id, &symbol.id]),
                    "name": symbol.qualified_name,
                    "description": format!("{:?} declared in {}", symbol.kind, symbol.path),
                    "responsibility": format!("{:?} declared in {}", symbol.kind, symbol.path),
                    "source_cluster_ids": [],
                    "files": [symbol.path.clone()],
                    "file_methods": [{"file_path": symbol.path, "methods": [canonical_method_key(symbol)]}],
                    "api_surfaces": [],
                    "can_expand": false,
                    "expansion_state": "leaf",
                    "components": [],
                    "components_relations": [],
                    "evidence_ids": [],
                })
            })
            .collect::<Vec<_>>();
        let symbol_child_ids = symbols
            .iter()
            .map(|symbol| {
                (
                    symbol.id.as_str(),
                    archpilot_core::stable_id("nested-symbol", &[&component.id, &symbol.id]),
                )
            })
            .collect::<HashMap<_, _>>();
        let method_relations = deduplicate_nested_relations(
            snapshot
                .relations
                .iter()
                .filter_map(|relation| {
                    let source = symbol_child_ids.get(relation.source_id.as_str())?;
                    let target = symbol_child_ids.get(relation.target_id.as_str())?;
                    (source != target).then(|| {
                        nested_relation(
                            relation,
                            source.clone(),
                            target.clone(),
                            symbol_by_id
                                .get(relation.source_id.as_str())
                                .map_or(relation.source_id.as_str(), |symbol| {
                                    symbol.qualified_name.as_str()
                                }),
                            symbol_by_id
                                .get(relation.target_id.as_str())
                                .map_or(relation.target_id.as_str(), |symbol| {
                                    symbol.qualified_name.as_str()
                                }),
                            file_by_id,
                            symbol_by_id,
                        )
                    })
                })
                .collect::<Vec<_>>(),
        );
        children.push(serde_json::json!({
            "component_id": child_id,
            "name": file.path,
            "description": format!("{} source file", file.language.as_str()),
            "responsibility": format!("{} source file", file.language.as_str()),
            "source_cluster_ids": [],
            "files": [file.path.clone()],
            "file_methods": [{
                "file_path": file.path,
                "methods": symbols.iter().map(|symbol| canonical_method_key(symbol)).collect::<Vec<_>>()
            }],
            "api_surfaces": [],
            "can_expand": !method_children.is_empty(),
            "expansion_state": if method_children.is_empty() {"leaf"} else {"expanded"},
            "components": method_children,
            "components_relations": method_relations,
            "evidence_ids": [],
        }));
    }
    let relations = deduplicate_nested_relations(
        snapshot
            .relations
            .iter()
            .filter_map(|relation| {
                let source_file = entity_file_id(&relation.source_id, file_by_id, symbol_by_id)?;
                let target_file = entity_file_id(&relation.target_id, file_by_id, symbol_by_id)?;
                if source_file == target_file
                    || !file_ids.contains(source_file)
                    || !file_ids.contains(target_file)
                {
                    return None;
                }
                let source = file_child_ids.get(source_file)?;
                let target = file_child_ids.get(target_file)?;
                Some(nested_relation(
                    relation,
                    source.clone(),
                    target.clone(),
                    file_by_id
                        .get(source_file)
                        .map_or(source_file, |file| file.path.as_str()),
                    file_by_id
                        .get(target_file)
                        .map_or(target_file, |file| file.path.as_str()),
                    file_by_id,
                    symbol_by_id,
                ))
            })
            .collect::<Vec<_>>(),
    );
    (children, relations)
}

fn canonical_method_key(symbol: &archpilot_core::Symbol) -> String {
    format!(
        "{}|{}|{}:{}-{}:{}|{:?}",
        symbol.path,
        symbol.qualified_name,
        symbol.span.start_line,
        symbol.span.start_column,
        symbol.span.end_line,
        symbol.span.end_column,
        symbol.kind
    )
}

fn deduplicate_nested_relations(relations: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    relations
        .into_iter()
        .filter_map(|relation| {
            let id = relation["relation_id"].as_str()?.to_owned();
            Some((id, relation))
        })
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect()
}

fn unified_analysis(snapshot: &RepositorySnapshot) -> serde_json::Value {
    let file_by_id = snapshot
        .files
        .iter()
        .map(|file| (file.id.as_str(), file))
        .collect::<HashMap<_, _>>();
    let symbol_by_id = snapshot
        .symbols
        .iter()
        .map(|symbol| (symbol.id.as_str(), symbol))
        .collect::<HashMap<_, _>>();
    let methods_index = snapshot
        .symbols
        .iter()
        .filter(|symbol| method_index_kind(symbol.kind))
        .map(|symbol| {
            let method_key = canonical_method_key(symbol);
            let content_hash = if symbol.content_hash.is_empty() {
                file_by_id
                    .get(symbol.file_id.as_str())
                    .map_or_else(String::new, |file| file.content_hash.clone())
            } else {
                symbol.content_hash.clone()
            };
            (
                method_key.clone(),
                serde_json::json!({
                    "method_key": method_key,
                    "file_path": symbol.path,
                    "qualified_name": symbol.qualified_name,
                    "start_line": symbol.span.start_line,
                    "end_line": symbol.span.end_line,
                    "type": format!("{:?}", symbol.kind).to_ascii_uppercase(),
                    "content_hash": content_hash,
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();

    let files = snapshot
        .files
        .iter()
        .map(|file| {
            let keys = snapshot
                .symbols
                .iter()
                .filter(|symbol| symbol.file_id == file.id && method_index_kind(symbol.kind))
                .map(canonical_method_key)
                .collect::<Vec<_>>();
            (
                file.path.clone(),
                serde_json::json!({
                    "method_keys": keys,
                    "content_hash": file.content_hash,
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();

    let owners = component_owner_map(snapshot);

    #[derive(Default)]
    struct ComponentRelation {
        all_edges: Vec<serde_json::Value>,
        evidence_ids: BTreeSet<String>,
        provenances: BTreeSet<String>,
        descriptions: BTreeSet<String>,
        has_llm: bool,
    }
    let mut component_relations = BTreeMap::<(String, String), ComponentRelation>::new();
    for relation in &snapshot.relations {
        let Some(source_components) = owners.get(&relation.source_id) else {
            continue;
        };
        let Some(target_components) = owners.get(&relation.target_id) else {
            continue;
        };
        for source_component in source_components {
            for target_component in target_components {
                if source_component == target_component {
                    continue;
                }
                let entry = component_relations
                    .entry((source_component.clone(), target_component.clone()))
                    .or_default();
                let source_edges = if relation.source_edge_ids.is_empty() {
                    vec![relation]
                } else {
                    relation
                        .source_edge_ids
                        .iter()
                        .filter_map(|id| snapshot.relations.iter().find(|edge| edge.id == *id))
                        .collect::<Vec<_>>()
                };
                for source_edge in source_edges {
                    let Some(source) =
                        endpoint_key(&source_edge.source_id, &file_by_id, &symbol_by_id)
                    else {
                        continue;
                    };
                    let Some(target) =
                        endpoint_key(&source_edge.target_id, &file_by_id, &symbol_by_id)
                    else {
                        continue;
                    };
                    let call_sites = source_edge
                        .call_sites
                        .iter()
                        .map(|site| {
                            serde_json::json!({
                                "file_path": site.path,
                                "line": site.span.start_line,
                                "column": site.span.start_column,
                            })
                        })
                        .collect::<Vec<_>>();
                    let edge = serde_json::json!({
                        "source": source,
                        "target": target,
                        "call_sites": call_sites,
                        "description": format!("{:?}", source_edge.kind).to_ascii_lowercase(),
                        "relation_id": source_edge.id,
                        "provenance": format!("{:?}", source_edge.provenance).to_ascii_lowercase(),
                    });
                    if let Some(existing) = entry
                        .all_edges
                        .iter_mut()
                        .find(|existing| existing["relation_id"] == edge["relation_id"])
                    {
                        let mut sites = existing["call_sites"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .chain(edge["call_sites"].as_array().into_iter().flatten())
                            .cloned()
                            .map(|site| {
                                (
                                    format!(
                                        "{}:{}:{}",
                                        site["file_path"].as_str().unwrap_or_default(),
                                        site["line"].as_u64().unwrap_or_default(),
                                        site["column"].as_u64().unwrap_or_default()
                                    ),
                                    site,
                                )
                            })
                            .collect::<BTreeMap<_, _>>();
                        existing["call_sites"] = serde_json::Value::Array(
                            std::mem::take(&mut sites).into_values().collect(),
                        );
                    } else {
                        entry.all_edges.push(edge);
                    }
                }
                entry
                    .evidence_ids
                    .extend(relation.evidence_ids.iter().cloned());
                entry
                    .provenances
                    .insert(format!("{:?}", relation.provenance).to_ascii_lowercase());
                if let Some(description) = relation
                    .description
                    .as_deref()
                    .filter(|description| !description.trim().is_empty())
                {
                    entry.descriptions.insert(description.to_owned());
                }
                entry.has_llm |= relation.provenance == archpilot_core::Provenance::Llm;
            }
        }
    }

    let components = snapshot
        .components
        .iter()
        .map(|component| {
            let (nested_components, nested_relations) =
                nested_component_analysis(snapshot, component, &file_by_id, &symbol_by_id);
            let file_methods = component
                .file_ids
                .iter()
                .filter_map(|file_id| file_by_id.get(file_id.as_str()))
                .map(|file| {
                    let methods = component
                        .symbol_ids
                        .iter()
                        .filter_map(|id| symbol_by_id.get(id.as_str()))
                        .filter(|symbol| symbol.file_id == file.id)
                        .map(|symbol| canonical_method_key(symbol))
                        .collect::<Vec<_>>();
                    serde_json::json!({"file_path": file.path, "methods": methods})
                })
                .collect::<Vec<_>>();
            serde_json::json!({
                "component_id": component.id,
                "name": component.name,
                "description": component.responsibility,
                "responsibility": component.responsibility,
                "source_cluster_ids": component.source_cluster_ids,
                "files": component.file_ids.iter().filter_map(|id| file_by_id.get(id.as_str())).map(|file| file.path.clone()).collect::<Vec<_>>(),
                "file_methods": file_methods,
                "api_surfaces": component.api_surfaces,
                "lineage": component.lineage,
                "can_expand": !nested_components.is_empty(),
                "expansion_state": if nested_components.is_empty() {"leaf"} else {"expanded"},
                "components": nested_components,
                "components_relations": nested_relations,
                "evidence_ids": component.evidence_ids,
            })
        })
        .collect::<Vec<_>>();

    let relations = component_relations
        .into_iter()
        .map(|((source, target), mut relation)| {
            relation.all_edges.sort_by(|left, right| {
                left["relation_id"]
                    .as_str()
                    .cmp(&right["relation_id"].as_str())
            });
            relation
                .all_edges
                .dedup_by(|left, right| left["relation_id"] == right["relation_id"]);
            let key_edges = relation
                .all_edges
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>();
            let description = if relation.descriptions.is_empty() {
                "Static semantic dependency".to_owned()
            } else {
                relation
                    .descriptions
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let call_sites = relation
                .all_edges
                .iter()
                .flat_map(|edge| edge["call_sites"].as_array().into_iter().flatten())
                .cloned()
                .collect::<Vec<_>>();
            serde_json::json!({
                "relation_id": archpilot_core::stable_id("component-relation", &[&source, &target]),
                "src_id": source,
                "dst_id": target,
                "src_name": snapshot.components.iter().find(|component| component.id == source).map(|component| component.name.as_str()).unwrap_or(&source),
                "dst_name": snapshot.components.iter().find(|component| component.id == target).map(|component| component.name.as_str()).unwrap_or(&target),
                "description": description,
                "relation": description,
                "is_static": !relation.has_llm,
                "edge_count": relation.all_edges.len(),
                "key_edges": key_edges,
                "all_edges": relation.all_edges,
                "call_sites": call_sites,
                "edge_provenance": relation.provenances,
                "evidence_ids": relation.evidence_ids,
            })
        })
        .collect::<Vec<_>>();
    let not_analyzed_by_reason = snapshot.file_coverage.not_analyzed_files.iter().fold(
        BTreeMap::<String, usize>::new(),
        |mut reasons, file| {
            *reasons.entry(file.reason.clone()).or_default() += 1;
            reasons
        },
    );
    let total_files = snapshot.file_coverage.analyzed_files.len()
        + snapshot.file_coverage.not_analyzed_files.len();
    let description = snapshot
        .abstraction
        .as_ref()
        .and_then(|abstraction| abstraction.description.clone())
        .unwrap_or_else(|| {
            format!(
                "Repository architecture with {} analyzed files, {} semantic entities, and {} evidence-backed components.",
                snapshot.files.len(),
                snapshot.symbols.len(),
                snapshot.components.len()
            )
        });

    serde_json::json!({
        "metadata": {
            "schema_version": SCHEMA_VERSION,
            "generated_at": snapshot.generated_at,
            "source_tree_hash": snapshot_source_tree_hash(snapshot),
            "repo_name": Path::new(&snapshot.root).file_name().unwrap_or_default().to_string_lossy(),
            "depth_level": 3,
            "file_coverage_summary": {
                "total_files": total_files,
                "analyzed": snapshot.file_coverage.analyzed_files.len(),
                "not_analyzed": snapshot.file_coverage.not_analyzed_files.len(),
                "not_analyzed_by_reason": not_analyzed_by_reason,
            },
            "degraded": snapshot.abstraction.as_ref().is_some_and(|metadata| metadata.degraded)
                || snapshot.diagnostics.iter().any(|diagnostic| diagnostic.severity != archpilot_core::Severity::Info),
            "graph_layers": snapshot.graph_layers,
            "abstraction": snapshot.abstraction,
            "lsp_versions": snapshot.lsp_versions,
        },
        "description": description,
        "file_coverage": {
            "version": 1,
            "generated_at": snapshot.generated_at,
            "analyzed_files": snapshot.file_coverage.analyzed_files,
            "not_analyzed_files": snapshot.file_coverage.not_analyzed_files,
        },
        "files": files,
        "methods_index": methods_index,
        "components": components,
        "components_relations": relations,
        "health": snapshot.health,
        "diagnostics": snapshot.diagnostics,
    })
}

fn snapshot_source_tree_hash(snapshot: &RepositorySnapshot) -> String {
    let mut entries = snapshot
        .files
        .iter()
        .map(|file| format!("analyzed\0{}\0{}", file.path, file.content_hash))
        .chain(
            snapshot
                .file_coverage
                .not_analyzed_files
                .iter()
                .map(|file| format!("excluded\0{}\0{}", file.path, file.reason)),
        )
        .collect::<Vec<_>>();
    entries.sort();
    archpilot_core::stable_id(
        "source-tree",
        &entries.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

fn method_index_kind(kind: archpilot_core::SymbolKind) -> bool {
    matches!(
        kind,
        archpilot_core::SymbolKind::Class
            | archpilot_core::SymbolKind::Method
            | archpilot_core::SymbolKind::Function
            | archpilot_core::SymbolKind::Constructor
            | archpilot_core::SymbolKind::Interface
            | archpilot_core::SymbolKind::Struct
            | archpilot_core::SymbolKind::Enum
            | archpilot_core::SymbolKind::Trait
    )
}

/// Build the renderer-neutral architecture document used by JSON, Mermaid, and HTML.
///
/// The graph is intentionally component-level, but every node and edge retains the
/// underlying files, symbols, relation kinds, weights, and evidence summaries. This
/// preserves the separation between an evidence-rich analysis model and a
/// renderer-specific view.
fn graph_document(snapshot: &RepositorySnapshot) -> serde_json::Value {
    let owners = component_owner_map(snapshot);

    let files_by_id = snapshot
        .files
        .iter()
        .map(|file| (file.id.as_str(), file))
        .collect::<HashMap<_, _>>();
    let symbols_by_id = snapshot
        .symbols
        .iter()
        .map(|symbol| (symbol.id.as_str(), symbol))
        .collect::<HashMap<_, _>>();
    let evidence_by_id = snapshot
        .evidence
        .iter()
        .map(|evidence| (evidence.id.as_str(), evidence))
        .collect::<HashMap<_, _>>();

    let mut nodes = Vec::with_capacity(snapshot.components.len());
    for component in &snapshot.components {
        let (hierarchy, nested_relations) =
            nested_component_analysis(snapshot, component, &files_by_id, &symbols_by_id);
        let entity_ids = component
            .file_ids
            .iter()
            .chain(component.symbol_ids.iter())
            .chain(std::iter::once(&component.id))
            .collect::<BTreeSet<_>>();
        let files = component
            .file_ids
            .iter()
            .filter_map(|id| files_by_id.get(id.as_str()))
            .map(|file| {
                serde_json::json!({
                    "id": file.id,
                    "path": file.path,
                    "language": file.language.as_str(),
                    "lines": file.lines,
                    "parse_errors": file.parse_errors,
                })
            })
            .collect::<Vec<_>>();
        let symbols = component
            .symbol_ids
            .iter()
            .filter_map(|id| symbols_by_id.get(id.as_str()))
            .map(|symbol| {
                serde_json::json!({
                    "id": symbol.id,
                    "name": symbol.name,
                    "qualified_name": symbol.qualified_name,
                    "kind": format!("{:?}", symbol.kind).to_ascii_lowercase(),
                    "path": symbol.path,
                    "span": symbol.span,
                })
            })
            .collect::<Vec<_>>();
        let findings = snapshot
            .health
            .findings
            .iter()
            .filter(|finding| finding.entity_ids.iter().any(|id| entity_ids.contains(id)))
            .map(|finding| {
                serde_json::json!({
                    "id": finding.id,
                    "severity": format!("{:?}", finding.severity).to_ascii_lowercase(),
                    "title": finding.title,
                    "explanation": finding.explanation,
                })
            })
            .collect::<Vec<_>>();
        let evidence = component
            .evidence_ids
            .iter()
            .filter_map(|id| evidence_by_id.get(id.as_str()))
            .map(|item| {
                serde_json::json!({
                    "id": item.id,
                    "path": item.path,
                    "span": item.span,
                    "summary": item.summary,
                    "provenance": format!("{:?}", item.provenance).to_ascii_lowercase(),
                })
            })
            .collect::<Vec<_>>();
        nodes.push(serde_json::json!({
            "id": component.id,
            "name": component.name,
            "description": component.responsibility,
            "files": files,
            "symbols": symbols,
            "findings": findings,
            "evidence": evidence,
            "source_cluster_ids": component.source_cluster_ids,
            "api_surfaces": component.api_surfaces,
            "lineage": component.lineage,
            "hierarchy": hierarchy,
            "nested_relations": nested_relations,
        }));
    }

    #[derive(Default)]
    struct EdgeAccumulator {
        kinds: BTreeSet<String>,
        provenance: BTreeSet<String>,
        evidence_ids: BTreeSet<String>,
        evidence: BTreeSet<String>,
        weight: f64,
        count: usize,
        relations: Vec<serde_json::Value>,
        call_sites: BTreeSet<archpilot_core::SourceLocation>,
    }

    let mut edge_map = BTreeMap::<(String, String), EdgeAccumulator>::new();
    for relation in &snapshot.relations {
        let Some(sources) = owners.get(&relation.source_id) else {
            continue;
        };
        let Some(targets) = owners.get(&relation.target_id) else {
            continue;
        };
        for source in sources {
            for target in targets {
                if source == target {
                    continue;
                }
                let entry = edge_map
                    .entry((source.clone(), target.clone()))
                    .or_default();
                entry
                    .kinds
                    .insert(relation_kind_name(relation.kind).to_owned());
                entry
                    .provenance
                    .insert(format!("{:?}", relation.provenance).to_ascii_lowercase());
                entry
                    .evidence_ids
                    .extend(relation.evidence_ids.iter().cloned());
                for evidence_id in &relation.evidence_ids {
                    if let Some(item) = evidence_by_id.get(evidence_id.as_str()) {
                        entry.evidence.insert(item.summary.clone());
                    }
                }
                entry.weight += relation.weight;
                entry.count += 1;
                entry.relations.push(serde_json::json!({
                    "id": relation.id,
                    "kind": relation_kind_name(relation.kind),
                    "description": relation.description,
                    "provenance": relation.provenances,
                    "confidence": relation.confidence,
                    "degraded": relation.degraded,
                    "source_edge_ids": relation.source_edge_ids,
                }));
                entry.call_sites.extend(relation.call_sites.iter().cloned());
            }
        }
    }
    for component in &snapshot.components {
        for target in &component.dependencies {
            if target == &component.id || !snapshot.components.iter().any(|item| item.id == *target)
            {
                continue;
            }
            let entry = edge_map
                .entry((component.id.clone(), target.clone()))
                .or_default();
            entry.kinds.insert("dependency".to_owned());
            entry.provenance.insert("graph".to_owned());
            entry.weight = entry.weight.max(1.0);
            entry.count = entry.count.max(1);
        }
    }
    let edges = edge_map
        .into_iter()
        .map(|((source, target), edge)| {
            let kinds = edge.kinds.into_iter().collect::<Vec<_>>();
            serde_json::json!({
                "id": stable_edge_id(&source, &target),
                "source": source,
                "target": target,
                "label": relation_label(&kinds),
                "kinds": kinds,
                "provenance": edge.provenance,
                "weight": edge.weight,
                "evidence_count": edge.evidence_ids.len(),
                "evidence_ids": edge.evidence_ids,
                "evidence": edge.evidence.into_iter().take(8).collect::<Vec<_>>(),
                "relation_count": edge.count,
                "relations": edge.relations,
                "call_sites": edge.call_sites,
            })
        })
        .collect::<Vec<_>>();

    serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "snapshot_id": snapshot.id,
        "description": snapshot.abstraction.as_ref()
            .and_then(|abstraction| abstraction.description.clone())
            .unwrap_or_else(|| format!(
                "{} components and {} evidence-backed relationships",
                snapshot.components.len(), edges.len()
            )),
        "nodes": nodes,
        "edges": edges,
        "degraded": snapshot.abstraction.as_ref().is_some_and(|metadata| metadata.degraded)
            || snapshot.diagnostics.iter().any(|diagnostic| diagnostic.severity != archpilot_core::Severity::Info),
        "abstraction": snapshot.abstraction,
    })
}

fn relation_kind_name(kind: RelationKind) -> &'static str {
    match kind {
        RelationKind::Import => "import",
        RelationKind::Call => "call",
        RelationKind::Reference => "reference",
        RelationKind::Inherits => "inherits",
        RelationKind::Implements => "implements",
        RelationKind::Contains => "contains",
        RelationKind::PackageDependency => "package dependency",
    }
}

fn relation_label(kinds: &[String]) -> String {
    if kinds.is_empty() {
        return "depends on".to_owned();
    }
    kinds.join(" · ")
}

fn stable_edge_id(source: &str, target: &str) -> String {
    archpilot_core::stable_id("graph-edge", &[source, target])
}

fn graph_html(snapshot: &RepositorySnapshot) -> Result<String> {
    let graph = graph_document(snapshot);
    let data = serde_json::to_string(&graph)?.replace('<', "\\u003c");
    let template = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>ArchPilot Architecture Graph</title>
<style>
:root {
  color-scheme: dark;
  --bg: #0b0f19;
  --panel: rgba(15, 23, 42, 0.85);
  --panel2: rgba(30, 41, 59, 0.7);
  --line: rgba(51, 65, 85, 0.5);
  --text: #f8fafc;
  --muted: #94a3b8;
  --accent: #38bdf8;
  --accent-glow: rgba(56, 189, 248, 0.25);
  --edge: #64748b;
  --warning: #f59e0b;
  --critical: #f43f5e;
}
* { box-sizing: border-box; }
body {
  margin: 0;
  min-height: 100vh;
  overflow: hidden;
  background: var(--bg);
  color: var(--text);
  font-family: system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif;
}
header {
  height: 72px;
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 12px 24px;
  border-bottom: 1px solid var(--line);
  background: var(--panel);
  backdrop-filter: blur(16px);
  -webkit-backdrop-filter: blur(16px);
  position: relative;
  z-index: 10;
}
header h1 {
  margin: 0;
  font-size: 18px;
  font-weight: 700;
  background: linear-gradient(135deg, #38bdf8, #818cf8);
  -webkit-background-clip: text;
  -webkit-text-fill-color: transparent;
  letter-spacing: -0.02em;
}
header p { margin: 2px 0 0; color: var(--muted); font-size: 12px; font-weight: 500; }
header .controls { margin-left: auto; display: flex; gap: 10px; align-items: center; }

input, button, select {
  border: 1px solid var(--line);
  border-radius: 8px;
  background: var(--panel2);
  color: var(--text);
  padding: 7px 12px;
  font: inherit;
  font-size: 13px;
  transition: all 0.2s cubic-bezier(0.4, 0, 0.2, 1);
  outline: none;
}
input { width: 240px; }
input:focus, select:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px var(--accent-glow);
}
button { cursor: pointer; font-weight: 500; }
button:hover {
  background: rgba(56, 189, 248, 0.12);
  border-color: var(--accent);
  color: #fff;
  transform: translateY(-1px);
  box-shadow: 0 4px 12px rgba(56, 189, 248, 0.2);
}
button:active { transform: translateY(0); }

#layout { height: calc(100vh - 72px); display: grid; grid-template-columns: minmax(0, 1fr) 380px; }
#canvas {
  width: 100%;
  height: 100%;
  background: radial-gradient(circle at 50% 50%, rgba(30, 41, 59, 0.4) 0%, #0b0f19 100%), radial-gradient(rgba(51, 65, 85, 0.3) 1px, transparent 1px);
  background-size: 100% 100%, 28px 28px;
  cursor: grab;
}
#canvas.dragging { cursor: grabbing; }

#details {
  overflow-y: auto;
  padding: 24px;
  border-left: 1px solid var(--line);
  background: var(--panel);
  backdrop-filter: blur(16px);
  -webkit-backdrop-filter: blur(16px);
}
#details::-webkit-scrollbar { width: 6px; }
#details::-webkit-scrollbar-thumb { background: rgba(51, 65, 85, 0.6); border-radius: 3px; }

#details h2 { margin: 0 0 8px; font-size: 18px; font-weight: 700; color: #f8fafc; }
#details h3 { margin: 20px 0 8px; font-size: 12px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.08em; color: var(--accent); }
#details p { color: var(--muted); line-height: 1.6; font-size: 13px; }
#details a { color: var(--accent); text-decoration: none; font-weight: 500; }
#details a:hover { text-decoration: underline; }
#details code { color: #38bdf8; background: rgba(56, 189, 248, 0.1); padding: 2px 6px; border-radius: 4px; font-size: 12px; overflow-wrap: anywhere; }
#details ul { padding-left: 18px; line-height: 1.6; font-size: 13px; }

.finding { border-left: 3px solid var(--warning); padding: 8px 12px; margin: 10px 0; background: rgba(245, 158, 11, 0.08); border-radius: 0 6px 6px 0; font-size: 13px; }
.finding.critical { border-color: var(--critical); background: rgba(244, 63, 94, 0.08); }
.evidence { border: 1px solid var(--line); border-radius: 8px; padding: 10px 12px; margin: 8px 0; background: var(--panel2); color: var(--muted); font-size: 12px; }

#warning {
  display: none;
  padding: 6px 14px;
  background: rgba(245, 158, 11, 0.15);
  color: #fbbf24;
  border: 1px solid rgba(245, 158, 11, 0.35);
  border-radius: 20px;
  font-size: 12px;
  font-weight: 500;
}

.edge { fill: none; stroke: var(--edge); stroke-width: 2px; opacity: 0.65; marker-end: url(#arrow); cursor: pointer; transition: all 0.2s ease; }
.edge-hit { fill: none; stroke: transparent; stroke-width: 16px; cursor: pointer; }
.edge-label { fill: var(--muted); font-size: 11px; font-weight: 500; pointer-events: none; paint-order: stroke; stroke: var(--bg); stroke-width: 4px; stroke-linejoin: round; }
.edge-group.selected .edge { stroke: #fbbf24; stroke-width: 3px; opacity: 1; filter: drop-shadow(0 0 6px rgba(251, 191, 36, 0.6)); }
.edge-group:hover .edge { stroke: var(--accent); opacity: 1; stroke-width: 2.5px; }

.node rect { fill: #0f172a; stroke: rgba(56, 189, 248, 0.4); stroke-width: 1.5px; cursor: pointer; transition: all 0.2s cubic-bezier(0.4, 0, 0.2, 1); filter: drop-shadow(0 4px 12px rgba(0, 0, 0, 0.4)); }
.node:hover rect { stroke: var(--accent); fill: #1e293b; filter: drop-shadow(0 6px 20px rgba(56, 189, 248, 0.25)); }
.node.warning rect { stroke: rgba(245, 158, 11, 0.6); }
.node.critical rect { stroke: rgba(244, 63, 94, 0.8); stroke-width: 2.5px; }
.node .title { fill: var(--text); font-size: 14px; font-weight: 700; pointer-events: none; letter-spacing: -0.01em; }
.node .meta { fill: var(--muted); font-size: 11px; font-weight: 500; pointer-events: none; }
.node.selected rect { fill: #1e1b18; stroke: #fbbf24; stroke-width: 2.5px; filter: drop-shadow(0 0 16px rgba(251, 191, 36, 0.4)); }
.node.dim, .edge-group.dim { opacity: 0.10; }
.node.hidden, .edge-group.hidden { display: none; }

@media (max-width: 900px) { #layout { grid-template-columns: 1fr; } #details { display: none; } input { width: 180px; } }
</style>
</head>
<body>
<header>
  <div><h1>ArchPilot Architecture Graph</h1><p id="summary">Loading graph…</p></div>
  <div id="warning">Degraded analysis — inspect diagnostics and provenance before relying on missing semantics.</div>
  <div class="controls"><input id="search" type="search" placeholder="Search components, files, symbols…"><select id="relation-filter"><option value="">All relations</option><option value="call">Calls</option><option value="import">Imports</option><option value="inherits">Inheritance</option><option value="implements">Implementations</option></select><button id="isolates">Hide isolated</button><button id="labels">Hide labels</button><button id="mermaid">Copy Mermaid</button><button id="reset">Fit graph</button><button id="export">Export PNG</button></div>
</header>
<div id="layout">
  <svg id="canvas" viewBox="0 0 2200 1400" aria-label="Architecture dependency graph">
    <defs><marker id="arrow" markerWidth="8" markerHeight="8" refX="7" refY="4" orient="auto"><path d="M0,0 L8,4 L0,8 z" fill="#64748b"></path></marker></defs>
    <g id="scene"><g id="edges"></g><g id="nodes"></g></g>
  </svg>
  <aside id="details"><h2>Explore the graph</h2><p>Click a component or relationship to inspect semantic architecture evidence. Drag to pan and use the mouse wheel to zoom.</p></aside>
</div>
<script>
const data = __GRAPH_DATA__;
const svg = document.querySelector('#canvas');
const scene = document.querySelector('#scene');
const edgeLayer = document.querySelector('#edges');
const nodeLayer = document.querySelector('#nodes');
const details = document.querySelector('#details');
const byId = Object.fromEntries(data.nodes.map(node => [node.id, node]));
const width = 2200, height = 1400, nodeWidth = 270, nodeHeight = 88;
const nodes = data.nodes.map(node => ({...node, x:0, y:0, rank:0, row:0}));
const nodeById = Object.fromEntries(nodes.map(node => [node.id, node]));
const edges = data.edges.filter(edge => nodeById[edge.source] && nodeById[edge.target]);

function layoutGraph() {
  // Collapse strongly connected components before layering. A plain
  // topological pass leaves every member of a dependency cycle unresolved and
  // turns real architectures into arbitrary columns.
  const adjacency = Object.fromEntries(nodes.map(node => [node.id, []]));
  for (const edge of edges) adjacency[edge.source].push(edge.target);
  for (const targets of Object.values(adjacency)) targets.sort();
  let index = 0;
  const stack = [], onStack = new Set(), indices = {}, low = {}, components = [];
  function strongConnect(id) {
    indices[id] = index; low[id] = index; index += 1; stack.push(id); onStack.add(id);
    for (const target of adjacency[id]) {
      if (indices[target] === undefined) { strongConnect(target); low[id] = Math.min(low[id], low[target]); }
      else if (onStack.has(target)) low[id] = Math.min(low[id], indices[target]);
    }
    if (low[id] === indices[id]) {
      const component = [];
      while (stack.length) { const member=stack.pop(); onStack.delete(member); component.push(member); if (member === id) break; }
      component.sort(); components.push(component);
    }
  }
  for (const node of [...nodes].sort((a,b)=>a.id.localeCompare(b.id))) if (indices[node.id] === undefined) strongConnect(node.id);
  const componentOf = {};
  components.forEach((component, componentId) => component.forEach(id => componentOf[id] = componentId));
  const componentIncoming = components.map(() => 0), componentOutgoing = components.map(() => new Set()), componentRank = components.map(() => 0);
  for (const edge of edges) {
    const source=componentOf[edge.source], target=componentOf[edge.target];
    if (source !== target && !componentOutgoing[source].has(target)) { componentOutgoing[source].add(target); componentIncoming[target] += 1; }
  }
  const queue = components.map((_,id)=>id).filter(id=>componentIncoming[id]===0).sort((a,b)=>components[a][0].localeCompare(components[b][0]));
  while (queue.length) {
    const source=queue.shift();
    for (const target of [...componentOutgoing[source]].sort((a,b)=>components[a][0].localeCompare(components[b][0]))) {
      componentRank[target]=Math.max(componentRank[target],componentRank[source]+1);
      componentIncoming[target]-=1;
      if (componentIncoming[target]===0) queue.push(target);
    }
    queue.sort((a,b)=>components[a][0].localeCompare(components[b][0]));
  }
  for (const node of nodes) node.rank=componentRank[componentOf[node.id]];
  const columns = new Map();
  for (const node of nodes) { if (!columns.has(node.rank)) columns.set(node.rank, []); columns.get(node.rank).push(node); }
  // Repeated barycentric sweeps reduce crossings while preserving deterministic
  // ordering for ties.
  for (const column of columns.values()) {
    column.sort((a,b)=>a.name.localeCompare(b.name)||a.id.localeCompare(b.id));
    column.forEach((node,row)=>node.row=row);
  }
  for (let sweep=0; sweep<6; sweep++) {
    const ordered=[...columns.keys()].sort((a,b)=>sweep%2 ? b-a : a-b);
    for (const rank of ordered) {
      const column=columns.get(rank);
      const neighborRows = node => {
        const neighbors=edges.flatMap(edge => edge.source===node.id ? [nodeById[edge.target]] : edge.target===node.id ? [nodeById[edge.source]] : []).filter(other=>other.rank!==rank);
        return neighbors.length ? neighbors.reduce((sum,other)=>sum+(other.row||0),0)/neighbors.length : Number.MAX_SAFE_INTEGER;
      };
      column.sort((a,b)=>neighborRows(a)-neighborRows(b)||a.name.localeCompare(b.name)||a.id.localeCompare(b.id));
      column.forEach((node,row)=>node.row=row);
    }
  }
  // Keep dense cyclic architectures readable. A large SCC legitimately shares
  // one DAG rank, but placing every member in a single vertical column makes
  // fit-to-screen shrink the graph into an illegible strip. Wrap each rank
  // across bounded lanes while preserving left-to-right rank ordering.
  let columnX = 120;
  const maximumRows = 5;
  for (const [rank, column] of [...columns.entries()].sort((a,b) => a[0] - b[0])) {
    column.forEach((node, row) => {
      node.row = row;
      node.x = columnX + Math.floor(row / maximumRows) * 360;
      node.y = 100 + (row % maximumRows) * 150;
    });
    columnX += Math.max(1, Math.ceil(column.length / maximumRows)) * 360 + 90;
  }
}

layoutGraph();
const edgeElements = edges.map(edge => {
  const group = document.createElementNS('http://www.w3.org/2000/svg', 'g');
  group.classList.add('edge-group');
  const line = document.createElementNS('http://www.w3.org/2000/svg', 'path'); line.classList.add('edge'); group.append(line);
  const hit = document.createElementNS('http://www.w3.org/2000/svg', 'path'); hit.classList.add('edge-hit'); group.append(hit);
  const label = document.createElementNS('http://www.w3.org/2000/svg', 'text'); label.classList.add('edge-label'); label.textContent = edge.label; group.append(label);
  group.addEventListener('click', event => { event.stopPropagation(); selectEdge(edge, group); });
  edgeLayer.append(group); return {edge, group, line, hit, label};
});
if (edges.length > 18) {
  for (const item of edgeElements) item.label.style.display='none';
  document.querySelector('#labels').textContent='Show labels';
}
const nodeElements = nodes.map(node => {
  const group = document.createElementNS('http://www.w3.org/2000/svg', 'g');
  group.classList.add('node');
  if (node.findings.some(finding => finding.severity === 'critical')) group.classList.add('critical');
  else if (node.findings.length) group.classList.add('warning');
  const rect = document.createElementNS('http://www.w3.org/2000/svg', 'rect'); rect.setAttribute('width', nodeWidth); rect.setAttribute('height', nodeHeight); rect.setAttribute('rx', '10'); group.append(rect);
  const label = document.createElementNS('http://www.w3.org/2000/svg', 'text'); label.classList.add('title'); label.setAttribute('x', '14'); label.setAttribute('y', '27'); label.textContent = node.name; group.append(label);
  const meta = document.createElementNS('http://www.w3.org/2000/svg', 'text'); meta.classList.add('meta'); meta.setAttribute('x', '14'); meta.setAttribute('y', '50'); meta.textContent = `${node.files.length} files · ${node.symbols.length} symbols`; group.append(meta);
  const health = document.createElementNS('http://www.w3.org/2000/svg', 'text'); health.classList.add('meta'); health.setAttribute('x', '14'); health.setAttribute('y', '70'); health.textContent = `${node.findings.length} health findings · ${node.evidence.length} evidence`; group.append(health);
  const title = document.createElementNS('http://www.w3.org/2000/svg', 'title'); title.textContent = `${node.name}\n${node.description || ''}`; group.append(title);
  group.addEventListener('click', event => { event.stopPropagation(); selectNode(node, group); });
  nodeLayer.append(group); return {node, group};
});
function render() {
  for (const item of edgeElements) {
    const source=nodeById[item.edge.source], target=nodeById[item.edge.target];
    const forward=target.x>=source.x;
    const sx=forward ? source.x+nodeWidth : source.x, sy=source.y+nodeHeight/2;
    const tx=forward ? target.x : target.x+nodeWidth, ty=target.y+nodeHeight/2;
    const distance=Math.max(90,Math.abs(tx-sx)*.48);
    const bend=forward
      ? `M ${sx} ${sy} C ${sx+distance} ${sy}, ${tx-distance} ${ty}, ${tx} ${ty}`
      : `M ${sx} ${sy} C ${sx-distance} ${sy-80}, ${tx+distance} ${ty-80}, ${tx} ${ty}`;
    item.line.setAttribute('d',bend); item.hit.setAttribute('d',bend);
    item.label.setAttribute('x',(sx+tx)/2); item.label.setAttribute('y',(sy+ty)/2+(forward? -8:-72));
  }
  for (const item of nodeElements) { item.group.setAttribute('transform', `translate(${item.node.x} ${item.node.y})`); }
}
function sourceHref(path, line) { const encoded=String(path).split('/').map(encodeURIComponent).join('/'); return `../${encoded}${line ? `#L${line}` : ''}`; }
function nestedRelationList(relations) { if (!relations || !relations.length) return '<p>No relations at this level.</p>'; return `<ul>${relations.map(relation => { const provenance=(relation.edge_provenance || []).map(escapeHtml).join('+') || (relation.is_static ? 'static' : 'llm'); const sites=(relation.call_sites || []).map(site => `<a href="${sourceHref(site.file_path, site.line)}" target="_blank" rel="noreferrer">${escapeHtml(site.file_path)}:${site.line}:${site.column}</a>`).join(', '); return `<li><strong>${escapeHtml(relation.src_name)}</strong> → <strong>${escapeHtml(relation.dst_name)}</strong>: ${escapeHtml(relation.description)} <small>(${provenance})</small>${sites ? `<br><small>Call sites: ${sites}</small>` : ''}</li>`; }).join('')}</ul>`; }
function componentTree(components) { if (!components || !components.length) return '<p>No nested components.</p>'; return `<ul>${components.map(component => `<li><details><summary>${escapeHtml(component.name)} <small>(${component.file_methods?.reduce((count, group) => count + group.methods.length, 0) || 0} methods)</small></summary><p>${escapeHtml(component.description || '')}</p><h4>Relations</h4>${nestedRelationList(component.components_relations)}${componentTree(component.components)}</details></li>`).join('')}</ul>`; }
function selectNode(node, group) {
  document.querySelectorAll('.node.selected,.edge-group.selected').forEach(item => item.classList.remove('selected')); group.classList.add('selected');
  const outgoing = edges.filter(edge => edge.source === node.id), incomingEdges = edges.filter(edge => edge.target === node.id);
  const files = node.files.map(file => `<li><a href="${sourceHref(file.path)}" target="_blank" rel="noreferrer">${escapeHtml(file.path)}</a> <small>(${file.lines} lines)</small></li>`).join('');
  const findings = node.findings.map(finding => `<div class="finding ${finding.severity === 'critical' ? 'critical' : ''}"><strong>${escapeHtml(finding.severity)}: ${escapeHtml(finding.title)}</strong><br>${escapeHtml(finding.explanation)}</div>`).join('');
  const evidence = node.evidence.map(item => `<div class="evidence"><a href="${sourceHref(item.path, item.span?.start_line)}" target="_blank" rel="noreferrer">${escapeHtml(item.path)}</a>${item.span ? `:${item.span.start_line}` : ''}<br>${escapeHtml(item.summary)} <small>(${escapeHtml(item.provenance)})</small></div>`).join('');
  const methods = node.symbols.map(symbol => `<li><a href="${sourceHref(symbol.path, symbol.span.start_line)}" target="_blank" rel="noreferrer"><code>${escapeHtml(symbol.qualified_name)}</code></a> <small>${escapeHtml(symbol.kind)} · lines ${symbol.span.start_line}-${symbol.span.end_line}</small></li>`).join('');
  const apiSurfaces = (node.api_surfaces || []).map(id => node.symbols.find(symbol => symbol.id === id)).filter(Boolean).map(symbol => `<li><a href="${sourceHref(symbol.path, symbol.span.start_line)}" target="_blank" rel="noreferrer"><code>${escapeHtml(symbol.qualified_name)}</code></a></li>`).join('');
  const lineage = node.lineage ? `<ul><li>Previous: ${escapeHtml(node.lineage.previous_component_id || 'none')}</li><li>Overlap: ${Math.round(Number(node.lineage.overlap_score || 0) * 100)}%</li><li>Events: ${escapeHtml(JSON.stringify(node.lineage.events || []))}</li></ul>` : '<p>No previous lineage.</p>';
  details.innerHTML = `<h2>${escapeHtml(node.name)}</h2><p>${escapeHtml(node.description || 'No responsibility summary available.')}</p><p><code>${escapeHtml(node.id)}</code></p><ul><li>${node.files.length} files</li><li>${node.symbols.length} symbols</li><li>${outgoing.length} outgoing · ${incomingEdges.length} incoming relations</li><li>Source clusters: ${(node.source_cluster_ids || []).map(escapeHtml).join(', ') || 'none'}</li></ul><h3>Lineage</h3>${lineage}${findings ? `<h3>Health findings</h3>${findings}` : ''}<h3>API surfaces</h3><ul>${apiSurfaces || '<li>No API surfaces recorded.</li>'}</ul><h3>Component hierarchy</h3>${componentTree(node.hierarchy)}<h3>Nested relations</h3>${nestedRelationList(node.nested_relations)}<h3>Files</h3><ul>${files || '<li>No files recorded.</li>'}</ul><h3>Methods and symbols</h3><ul>${methods || '<li>No symbols recorded.</li>'}</ul>${evidence ? `<h3>Evidence</h3>${evidence}` : '<h3>Evidence</h3><p>No evidence attached.</p>'}<h3>Dependencies</h3>${relationList(outgoing, true)}${relationList(incomingEdges, false)}`;
}
function relationList(items, outgoing) { if (!items.length) return `<p>No ${outgoing ? 'outgoing' : 'incoming'} relations.</p>`; return `<ul>${items.map(edge => `<li><strong>${escapeHtml(edge.label)}</strong> — ${escapeHtml(byId[outgoing ? edge.target : edge.source]?.name || 'unknown')} <small>(${edge.relation_count} edges, weight ${Number(edge.weight).toFixed(1)})</small></li>`).join('')}</ul>`; }
function selectEdge(edge, group) { document.querySelectorAll('.node.selected,.edge-group.selected').forEach(item => item.classList.remove('selected')); group.classList.add('selected'); const relations=edge.relations.map(item=>`<li><code>${escapeHtml(item.id)}</code> — ${escapeHtml(item.kind)} · ${item.provenance.map(escapeHtml).join('+')} · ${Math.round(item.confidence*100)}%${item.degraded?' · degraded':''}</li>`).join(''); const sites=edge.call_sites.map(site=>`<li><a href="${sourceHref(site.path, site.span.start_line)}" target="_blank" rel="noreferrer">${escapeHtml(site.path)}:${site.span.start_line}:${site.span.start_column}</a></li>`).join(''); details.innerHTML = `<h2>${escapeHtml(edge.label)}</h2><p><strong>${escapeHtml(byId[edge.source]?.name || edge.source)}</strong> → <strong>${escapeHtml(byId[edge.target]?.name || edge.target)}</strong></p><ul><li>${edge.relation_count} underlying relations</li><li>weight ${Number(edge.weight).toFixed(1)}</li><li>${edge.evidence_count} evidence references</li></ul><h3>Relation provenance</h3><ul>${relations || '<li>graph aggregation</li>'}</ul><h3>Call sites</h3><ul>${sites || '<li>No call site reported.</li>'}</ul><h3>Evidence</h3>${edge.evidence.length ? `<ul>${edge.evidence.map(escapeHtml).map(value => `<li>${value}</li>`).join('')}</ul>` : '<p>No evidence summary was retained for this edge.</p>'}`; }
function escapeHtml(value) { return String(value).replace(/[&<>"']/g, character => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[character])); }
document.querySelector('#summary').textContent = `${data.description} · snapshot ${data.snapshot_id}`;
if (data.degraded) document.querySelector('#warning').style.display='block';
let hideIsolates=false;
function applyFilters() {
  const query=document.querySelector('#search').value.toLowerCase();
  const relation=document.querySelector('#relation-filter').value;
  const connected=new Set(edges.flatMap(edge=>[edge.source,edge.target]));
  const visible=new Set(nodes.filter(node => (!hideIsolates || connected.has(node.id)) && `${node.name} ${node.description} ${node.files.map(file => file.path).join(' ')} ${node.symbols.map(symbol => symbol.qualified_name).join(' ')}`.toLowerCase().includes(query)).map(node=>node.id));
  for (const item of nodeElements) { item.group.classList.toggle('hidden',hideIsolates&&!connected.has(item.node.id)); item.group.classList.toggle('dim',!visible.has(item.node.id)); }
  for (const item of edgeElements) {
    const relationMatch=!relation || item.edge.relations.some(item=>item.kind===relation);
    item.group.classList.toggle('hidden',!relationMatch);
    item.group.classList.toggle('dim',!visible.has(item.edge.source)||!visible.has(item.edge.target));
  }
}
document.querySelector('#search').addEventListener('input', applyFilters);
document.querySelector('#relation-filter').addEventListener('change', applyFilters);
document.querySelector('#isolates').addEventListener('click',event=>{hideIsolates=!hideIsolates;event.target.textContent=hideIsolates?'Show isolated':'Hide isolated';applyFilters();});
document.querySelector('#mermaid').addEventListener('click',async event=>{
  const safe=value=>String(value).replaceAll('"',"'").replaceAll('\n',' ');
  const ids=Object.fromEntries(nodes.map((node,index)=>[node.id,`C${index+1}`]));
  const source=['flowchart LR',...nodes.map(node=>`  ${ids[node.id]}["${safe(node.name)}"]`),...edges.map(edge=>`  ${ids[edge.source]} -->|"${safe(edge.label)}"| ${ids[edge.target]}`)].join('\n');
  try { await navigator.clipboard.writeText(source); event.target.textContent='Mermaid copied'; }
  catch (_) { const blob=new Blob([source],{type:'text/plain'}); const link=document.createElement('a'); link.href=URL.createObjectURL(blob); link.download=`archpilot-${data.snapshot_id}.mmd`; link.click(); URL.revokeObjectURL(link.href); event.target.textContent='Mermaid downloaded'; }
  setTimeout(()=>event.target.textContent='Copy Mermaid',1600);
});
let scale=1, panX=0, panY=0, dragging=false, lastX=0, lastY=0;
function transform() { scene.setAttribute('transform', `translate(${panX} ${panY}) scale(${scale})`); }
function fitGraph() {
  if (!nodes.length) { scale=1; panX=0; panY=0; transform(); return; }
  const minX = Math.min(...nodes.map(node => node.x)), maxX = Math.max(...nodes.map(node => node.x + nodeWidth));
  const minY = Math.min(...nodes.map(node => node.y)), maxY = Math.max(...nodes.map(node => node.y + nodeHeight));
  scale = Math.max(.25, Math.min(1.25, .88 * Math.min(width / Math.max(1, maxX - minX), height / Math.max(1, maxY - minY))));
  panX = width / 2 - ((minX + maxX) / 2) * scale;
  panY = height / 2 - ((minY + maxY) / 2) * scale;
  transform();
}
svg.addEventListener('wheel', event => { event.preventDefault(); scale=Math.max(.35, Math.min(3, scale * (event.deltaY < 0 ? 1.1 : .9))); transform(); }, {passive:false});
svg.addEventListener('pointerdown', event => { if (event.target.closest && event.target.closest('.node,.edge-group')) return; dragging=true; lastX=event.clientX; lastY=event.clientY; svg.classList.add('dragging'); svg.setPointerCapture(event.pointerId); });
svg.addEventListener('pointermove', event => { if (!dragging) return; panX += (event.clientX-lastX)*1.5; panY += (event.clientY-lastY)*1.5; lastX=event.clientX; lastY=event.clientY; transform(); });
svg.addEventListener('pointerup', event => { dragging=false; svg.classList.remove('dragging'); svg.releasePointerCapture(event.pointerId); });
for (const item of nodeElements) {
  let moving=false, moved=false, startX=0, startY=0;
  item.group.addEventListener('pointerdown',event=>{event.stopPropagation();moving=true;moved=false;startX=event.clientX;startY=event.clientY;item.group.setPointerCapture(event.pointerId);});
  item.group.addEventListener('pointermove',event=>{if(!moving)return;const dx=(event.clientX-startX)/scale,dy=(event.clientY-startY)/scale;if(Math.abs(dx)+Math.abs(dy)>2)moved=true;item.node.x+=dx;item.node.y+=dy;startX=event.clientX;startY=event.clientY;render();});
  item.group.addEventListener('pointerup',event=>{moving=false;item.group.releasePointerCapture(event.pointerId);if(moved)event.stopPropagation();});
}
svg.addEventListener('click', () => { document.querySelectorAll('.node.selected').forEach(item => item.classList.remove('selected')); });
document.querySelector('#reset').addEventListener('click', fitGraph);
document.querySelector('#export').addEventListener('click', () => { const copy=svg.cloneNode(true); copy.setAttribute('xmlns','http://www.w3.org/2000/svg'); const source=new XMLSerializer().serializeToString(copy); const image=new Image(); image.onload=()=>{ const canvas=document.createElement('canvas'); canvas.width=2200; canvas.height=1400; const context=canvas.getContext('2d'); context.fillStyle='#090d16'; context.fillRect(0,0,canvas.width,canvas.height); context.drawImage(image,0,0); const link=document.createElement('a'); link.download=`archpilot-${data.snapshot_id}.png`; link.href=canvas.toDataURL('image/png'); link.click(); URL.revokeObjectURL(image.src); }; image.src=URL.createObjectURL(new Blob([source],{type:'image/svg+xml'})); });
document.querySelector('#labels').addEventListener('click', event => { const firstLabel = document.querySelector('.edge-label'); const hidden = firstLabel ? firstLabel.style.display === 'none' : false; document.querySelectorAll('.edge-label').forEach(label => label.style.display = hidden ? '' : 'none'); event.target.textContent = hidden ? 'Hide labels' : 'Show labels'; });
render();
fitGraph();
</script>
</body>
</html>"##;
    Ok(template.replace("__GRAPH_DATA__", &data))
}

fn source_metadata(root: &Path) -> Result<BTreeMap<String, (u64, Option<u128>)>> {
    let mut files = BTreeMap::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .parents(true)
        .git_ignore(true)
        .filter_entry(|entry| {
            !matches!(
                entry.file_name().to_str(),
                Some(
                    ".git"
                        | ".archpilot"
                        | "node_modules"
                        | "target"
                        | ".venv"
                        | "vendor"
                        | "dist"
                        | "build"
                )
            )
        })
        .build();
    for entry in walker.flatten() {
        if !entry
            .file_type()
            .is_some_and(|kind| kind.is_file() || kind.is_symlink())
        {
            continue;
        }
        if entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(archpilot_core::Language::from_extension)
            .is_none()
        {
            continue;
        }
        let metadata = fs::metadata(entry.path()).ok();
        let size = metadata.as_ref().map_or(0, std::fs::Metadata::len);
        let modified = metadata
            .and_then(|value| value.modified().ok())
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map(|value| value.as_nanos());
        let path = entry
            .path()
            .strip_prefix(root)
            .map(|value| value.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        files.insert(path, (size, modified));
    }
    Ok(files)
}

fn sync_directory(path: &Path) -> Result<()> {
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

fn mermaid_id(id: &str) -> String {
    id.replace('-', "_")
}

fn escape_mermaid(value: &str) -> String {
    value.replace('"', "'").replace(['\n', '\r'], " ")
}

#[allow(dead_code)]
fn modified_ns(time: SystemTime) -> Option<u128> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|value| value.as_nanos())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AnalysisOptions, Analyzer};

    #[test]
    fn artifacts_round_trip_and_are_self_contained() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").expect("write");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (snapshot, manifest) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("analyze");
        let store = ArtifactStore::new(temp.path());
        store.persist(&snapshot, &manifest).expect("persist");
        let loaded = store.load().expect("load").expect("knowledge");
        assert_eq!(loaded.snapshot.id, snapshot.id);
        let html = fs::read_to_string(store.directory().join("graph.html")).expect("html");
        let graph: serde_json::Value = serde_json::from_slice(
            &fs::read(store.directory().join("architecture_graph.json")).expect("graph json"),
        )
        .expect("graph document");
        let analysis: serde_json::Value = serde_json::from_slice(
            &fs::read(store.directory().join("analysis.json")).expect("analysis json"),
        )
        .expect("unified analysis");
        assert!(!html.contains("https://"));
        assert!(html.contains("<svg id=\"canvas\""));
        assert!(html.contains("layoutGraph"));
        assert!(html.contains("edge-label"));
        assert!(html.contains("Fit graph"));
        assert!(html.contains("Export PNG"));
        assert!(html.contains("Degraded analysis"));
        assert!(html.contains("Methods and symbols"));
        assert!(html.contains("Component hierarchy"));
        assert!(html.contains("Call sites"));
        assert!(!html.contains("__GRAPH_DATA__"));
        assert!(html.contains(&serde_json::to_string(&graph).unwrap()));
        assert!(graph["nodes"].is_array());
        assert!(graph["edges"].is_array());
        assert!(analysis["metadata"].is_object());
        assert!(analysis["files"].is_object());
        assert!(analysis["methods_index"].is_object());
        assert!(
            analysis["methods_index"]
                .as_object()
                .unwrap()
                .values()
                .all(|method| method["type"]
                    .as_str()
                    .is_some_and(|kind| kind != "PACKAGE"))
        );
        let (method_key, method) = analysis["methods_index"]
            .as_object()
            .and_then(|methods| {
                methods
                    .iter()
                    .find(|(_, method)| method["qualified_name"] == "main")
            })
            .expect("indexed method");
        assert_eq!(method["method_key"].as_str(), Some(method_key.as_str()));
        assert_eq!(
            method["content_hash"],
            blake3::hash(b"fn main() {}").to_hex().to_string()
        );
        assert!(analysis["components"].is_array());
        assert!(analysis["components_relations"].is_array());
        assert!(analysis["health"]["findings"].is_array());
        assert!(analysis["health"]["aggregation_formula"].is_string());
        assert!(analysis["health"]["check_scores"].is_array());
        assert!(analysis["diagnostics"].is_array());
        assert_eq!(analysis["metadata"]["depth_level"], 3);
        let root_component = analysis["components"]
            .as_array()
            .and_then(|components| components.first())
            .expect("root component");
        assert_eq!(root_component["can_expand"], true);
        assert!(
            root_component["components"]
                .as_array()
                .is_some_and(|components| !components.is_empty())
        );
        assert!(
            root_component["components"][0]["components"]
                .as_array()
                .is_some_and(|components| !components.is_empty())
        );
        assert!(store.directory().join("snapshot.json").is_file());
        let cluster_cache: serde_json::Value = serde_json::from_slice(
            &fs::read(store.directory().join("cluster_cache.json")).expect("cluster cache"),
        )
        .expect("cluster cache json");
        assert_eq!(cluster_cache["seed"], 42);
        assert_eq!(
            cluster_cache["graph_algorithm_version"],
            "semantic-multilevel-leiden-v3-leiden-rs-0.8.1-seed-42-weighted"
        );
        assert!(cluster_cache["cache_key"].as_str().is_some());
        assert_eq!(loaded.freshness, Freshness::Fresh);
    }

    #[test]
    fn cluster_cache_digest_changes_when_identical_source_is_renamed() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("before.rs"), "fn stable() {}\n").unwrap();
        let (snapshot, manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let before = cluster_cache_document(&snapshot, &manifest);
        let mut renamed_manifest = manifest.clone();
        let fingerprint = renamed_manifest.files.remove("before.rs").unwrap();
        renamed_manifest
            .files
            .insert("after.rs".to_owned(), fingerprint);
        let after = cluster_cache_document(&snapshot, &renamed_manifest);
        assert_ne!(before["source_tree_digest"], after["source_tree_digest"]);
        assert_ne!(before["cache_key"], after["cache_key"]);
        let mut renamed_snapshot = snapshot.clone();
        renamed_snapshot.files[0].path = "after.rs".to_owned();
        assert_ne!(
            snapshot_source_tree_hash(&snapshot),
            snapshot_source_tree_hash(&renamed_snapshot)
        );
    }

    #[test]
    fn tampered_cluster_cache_is_never_accepted_for_incremental_reuse() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let (snapshot, manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let store = ArtifactStore::new(temp.path());
        store.persist(&snapshot, &manifest).unwrap();
        let cache_path = store.directory().join("cluster_cache.json");
        let mut cache: serde_json::Value =
            serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        cache["cache_key"] = serde_json::json!("tampered");
        fs::write(&cache_path, serde_json::to_vec_pretty(&cache).unwrap()).unwrap();
        assert_eq!(
            store.load().unwrap().unwrap().freshness,
            Freshness::Incompatible
        );
    }

    #[test]
    fn freshness_hash_rejects_same_size_metadata_collision() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("main.rs");
        fs::write(&source, "fn one() {}\n").unwrap();
        let (_, mut manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        fs::write(&source, "fn two() {}\n").unwrap();
        let metadata = fs::metadata(&source).unwrap();
        let fingerprint = manifest.files.get_mut("main.rs").unwrap();
        fingerprint.size_bytes = metadata.len();
        fingerprint.modified_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos());
        assert_eq!(
            ArtifactStore::new(temp.path())
                .check_freshness(&manifest)
                .unwrap(),
            Freshness::Stale
        );
    }

    #[test]
    fn unified_method_index_preserves_overloads_by_physical_span() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("Service.java"),
            "class Service { void run() {} void run(int value) {} }\n",
        )
        .unwrap();
        let (snapshot, _) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let overloads = snapshot
            .symbols
            .iter()
            .filter(|symbol| symbol.name == "run")
            .collect::<Vec<_>>();
        assert_eq!(overloads.len(), 2);
        assert_eq!(overloads[0].qualified_name, overloads[1].qualified_name);

        let analysis = unified_analysis(&snapshot);
        let methods = analysis["methods_index"].as_object().unwrap();
        let overload_keys = overloads
            .iter()
            .map(|symbol| canonical_method_key(symbol))
            .collect::<BTreeSet<_>>();
        assert_eq!(overload_keys.len(), 2);
        assert!(overload_keys.iter().all(|key| methods.contains_key(key)));
        let referenced = analysis["components"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|component| component["file_methods"].as_array().into_iter().flatten())
            .flat_map(|group| group["methods"].as_array().into_iter().flatten())
            .filter_map(serde_json::Value::as_str)
            .collect::<BTreeSet<_>>();
        assert!(
            overload_keys
                .iter()
                .all(|key| referenced.contains(key.as_str()))
        );
    }

    #[test]
    fn method_hashes_are_bound_to_analyzed_content_not_live_source() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() { old(); }\n").unwrap();
        let (snapshot, _) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let main = snapshot
            .symbols
            .iter()
            .find(|symbol| symbol.name == "main")
            .unwrap();
        let expected = blake3::hash(b"fn main() { old(); }").to_hex().to_string();
        assert_eq!(main.content_hash, expected);

        fs::write(temp.path().join("main.rs"), "fn main() { new(); }\n").unwrap();
        let analysis = unified_analysis(&snapshot);
        assert_eq!(
            analysis["methods_index"][canonical_method_key(main)]["content_hash"],
            expected
        );
    }

    #[test]
    fn sqlite_keeps_duplicate_relation_rows_without_unique_failure() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(
            temp.path().join("a.ts"),
            "import { b } from './b'; export function a() { return b(); }\n",
        )
        .expect("write a");
        fs::write(
            temp.path().join("b.ts"),
            "export function b() { return 1; }\n",
        )
        .expect("write b");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (mut snapshot, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("analyze");
        assert!(
            !snapshot.relations.is_empty(),
            "fixture should produce a relation"
        );
        snapshot.components = snapshot
            .files
            .iter()
            .map(|file| archpilot_core::Component {
                id: archpilot_core::stable_id("fixture-component", &[&file.id]),
                name: file.path.clone(),
                responsibility: "artifact relation fixture".to_owned(),
                symbol_ids: snapshot
                    .symbols
                    .iter()
                    .filter(|symbol| symbol.file_id == file.id)
                    .map(|symbol| symbol.id.clone())
                    .collect(),
                file_ids: vec![file.id.clone()],
                dependencies: Vec::new(),
                dependents: Vec::new(),
                evidence_ids: Vec::new(),
                source_cluster_ids: Vec::new(),
                api_surfaces: Vec::new(),
                lineage: Default::default(),
            })
            .collect();
        let shared_file = snapshot
            .files
            .iter()
            .find(|file| file.path == "a.ts")
            .unwrap();
        let shared_component_id = archpilot_core::stable_id("fixture-component", &["shared-file"]);
        snapshot.components.push(archpilot_core::Component {
            id: shared_component_id.clone(),
            name: "Shared file view".to_owned(),
            responsibility: "second semantic community in one physical file".to_owned(),
            symbol_ids: Vec::new(),
            file_ids: vec![shared_file.id.clone()],
            dependencies: Vec::new(),
            dependents: Vec::new(),
            evidence_ids: Vec::new(),
            source_cluster_ids: Vec::new(),
            api_surfaces: Vec::new(),
            lineage: Default::default(),
        });
        assert_eq!(
            component_owner_map(&snapshot)[&shared_file.id]
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                archpilot_core::stable_id("fixture-component", &[&shared_file.id]),
                shared_component_id.clone(),
            ])
        );
        let mut duplicate = {
            let files = snapshot
                .files
                .iter()
                .map(|file| (file.id.as_str(), file))
                .collect::<HashMap<_, _>>();
            let symbols = snapshot
                .symbols
                .iter()
                .map(|symbol| (symbol.id.as_str(), symbol))
                .collect::<HashMap<_, _>>();
            snapshot
                .relations
                .iter()
                .find(|relation| {
                    entity_file_id(&relation.source_id, &files, &symbols)
                        .zip(entity_file_id(&relation.target_id, &files, &symbols))
                        .is_some_and(|(source, target)| source != target)
                })
                .expect("cross-file fixture relation")
                .clone()
        };
        let duplicated_relation_id = duplicate.id.clone();
        duplicate.call_sites.push(archpilot_core::SourceLocation {
            path: "a.ts".to_owned(),
            span: archpilot_core::SourceSpan {
                start_line: 99,
                start_column: 7,
                end_line: 99,
                end_column: 8,
            },
        });
        snapshot.relations.push(duplicate);
        let path = temp.path().join("knowledge.sqlite3");
        write_sqlite(&path, &snapshot).expect("sqlite write");
        let connection = Connection::open(path).expect("open sqlite");
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM relations", [], |row| row.get(0))
            .expect("count relations");
        assert_eq!(count as usize, snapshot.relations.len());
        let relation_columns = connection
            .prepare("PRAGMA table_info(relations)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        for expected in [
            "provenance",
            "confidence",
            "degraded",
            "evidence_ids_json",
            "source_edge_ids_json",
            "call_sites_json",
        ] {
            assert!(relation_columns.iter().any(|column| column == expected));
        }

        let analysis = unified_analysis(&snapshot);
        let graph = graph_document(&snapshot);
        let analysis_component_edges = analysis["components_relations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|relation| {
                Some((
                    relation["src_id"].as_str()?.to_owned(),
                    relation["dst_id"].as_str()?.to_owned(),
                ))
            })
            .collect::<BTreeSet<_>>();
        let graph_component_edges = graph["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|edge| {
                Some((
                    edge["source"].as_str()?.to_owned(),
                    edge["target"].as_str()?.to_owned(),
                ))
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(graph_component_edges, analysis_component_edges);
        let import = snapshot
            .relations
            .iter()
            .find(|relation| {
                relation.kind == RelationKind::Import && relation.source_id == shared_file.id
            })
            .expect("file-level import relation");
        let import_target = component_owner_map(&snapshot)[&import.target_id][0].clone();
        assert!(
            analysis_component_edges.contains(&(shared_component_id, import_target)),
            "file-level relation must expand to every semantic component sharing that file"
        );
        let method_keys = analysis["methods_index"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let file_keys = analysis["files"]
            .as_object()
            .unwrap()
            .keys()
            .map(|path| format!("{path}|<file>"))
            .collect::<BTreeSet<_>>();
        for relation in analysis["components_relations"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for edge in relation["all_edges"].as_array().into_iter().flatten() {
                for endpoint in ["source", "target"] {
                    let endpoint = edge[endpoint].as_str().unwrap();
                    assert!(
                        method_keys.contains(endpoint) || file_keys.contains(endpoint),
                        "edge endpoint is absent from methods/files index: {endpoint}"
                    );
                }
            }
            let ids = relation["all_edges"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|edge| edge["relation_id"].as_str())
                .collect::<Vec<_>>();
            assert_eq!(
                ids.len(),
                ids.iter().copied().collect::<BTreeSet<_>>().len()
            );
            if ids.contains(&duplicated_relation_id.as_str()) {
                assert!(
                    relation["call_sites"]
                        .as_array()
                        .is_some_and(|sites| sites.iter().any(|site| site["line"] == 99))
                );
            }
        }
        fn assert_nested_ids_unique(component: &serde_json::Value) {
            let relations = component["components_relations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|relation| relation["relation_id"].as_str())
                .collect::<Vec<_>>();
            assert_eq!(
                relations.len(),
                relations.iter().copied().collect::<BTreeSet<_>>().len()
            );
            for child in component["components"].as_array().into_iter().flatten() {
                assert_nested_ids_unique(child);
            }
        }
        for component in analysis["components"].as_array().into_iter().flatten() {
            assert_nested_ids_unique(component);
        }
        assert!(summary(&snapshot).contains("a.ts:99:7"));
    }

    #[test]
    fn failed_refresh_preserves_the_last_complete_artifact_set() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").expect("write");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (snapshot, manifest) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("analyze");
        let store = ArtifactStore::new(temp.path());
        store
            .persist(&snapshot, &manifest)
            .expect("initial persist");
        let original_graph =
            fs::read(store.directory().join("architecture_graph.json")).expect("original graph");

        let mut invalid_snapshot = snapshot.clone();
        invalid_snapshot
            .symbols
            .first_mut()
            .expect("fixture symbol")
            .file_id = "missing-file".to_string();
        let error = store
            .persist(&invalid_snapshot, &manifest)
            .expect_err("foreign-key failure must abort refresh");
        assert!(error.to_string().contains("FOREIGN KEY constraint failed"));

        let loaded = store
            .load()
            .expect("load after failed refresh")
            .expect("preserved knowledge");
        assert_eq!(
            serde_json::to_value(&loaded.snapshot).expect("loaded snapshot JSON"),
            serde_json::to_value(&snapshot).expect("original snapshot JSON")
        );
        assert_eq!(
            fs::read(store.directory().join("architecture_graph.json")).expect("preserved graph"),
            original_graph
        );
    }

    #[test]
    fn interrupted_multi_file_commit_recovers_the_previous_generation_on_load() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let (snapshot, manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let store = ArtifactStore::new(temp.path());
        store.persist(&snapshot, &manifest).unwrap();
        let analysis_path = store.directory().join("analysis.json");
        let previous_analysis = fs::read(&analysis_path).unwrap();

        let rollback_name = ".rollback-crash-fixture";
        let rollback = store.directory().join(rollback_name);
        fs::create_dir(&rollback).unwrap();
        fs::rename(&analysis_path, rollback.join("analysis.json")).unwrap();
        fs::write(&analysis_path, b"{\"interrupted\":true}").unwrap();
        write_json(
            &store.directory().join(ARTIFACT_TRANSACTION),
            &ArtifactTransaction {
                rollback_directory: rollback_name.to_owned(),
                names: vec!["analysis.json".to_owned()],
                existing_names: BTreeSet::from(["analysis.json".to_owned()]),
            },
        )
        .unwrap();

        let loaded = store.load().unwrap().expect("recovered knowledge");
        assert_eq!(loaded.snapshot.id, snapshot.id);
        assert_eq!(fs::read(&analysis_path).unwrap(), previous_analysis);
        assert!(!store.directory().join(ARTIFACT_TRANSACTION).exists());
        assert!(!rollback.exists());
    }

    #[test]
    fn malformed_transaction_marker_is_removed_before_artifacts_are_exposed() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let (snapshot, manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let store = ArtifactStore::new(temp.path());
        store.persist(&snapshot, &manifest).unwrap();
        let previous_analysis = fs::read(store.directory().join("analysis.json")).unwrap();
        fs::write(store.directory().join(ARTIFACT_TRANSACTION), b"{").unwrap();
        let orphan_staging = store.directory().join(".staging-crash-fixture");
        let orphan_rollback = store.directory().join(".rollback-crash-fixture");
        fs::create_dir(&orphan_staging).unwrap();
        fs::create_dir(&orphan_rollback).unwrap();

        let loaded = store.load().unwrap().expect("preserved knowledge");

        assert_eq!(loaded.snapshot.id, snapshot.id);
        assert_eq!(
            fs::read(store.directory().join("analysis.json")).unwrap(),
            previous_analysis
        );
        assert!(!store.directory().join(ARTIFACT_TRANSACTION).exists());
        assert!(!orphan_staging.exists());
        assert!(!orphan_rollback.exists());
    }

    #[test]
    fn concurrent_artifact_writers_are_serialized_and_leave_a_loadable_generation() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        let (snapshot, manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let root = temp.path().to_path_buf();
        let snapshot = std::sync::Arc::new(snapshot);
        let manifest = std::sync::Arc::new(manifest);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let writers = (0..2)
            .map(|_| {
                let root = root.clone();
                let snapshot = std::sync::Arc::clone(&snapshot);
                let manifest = std::sync::Arc::clone(&manifest);
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    ArtifactStore::new(root).persist(&snapshot, &manifest)
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        for writer in writers {
            writer.join().unwrap().unwrap();
        }
        let loaded = ArtifactStore::new(&root)
            .load()
            .unwrap()
            .expect("loadable concurrent result");
        assert_eq!(loaded.snapshot.id, snapshot.id);
        assert!(
            !ArtifactStore::new(root)
                .directory()
                .join(ARTIFACT_TRANSACTION)
                .exists()
        );
    }
}

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use archpilot_core::{
    AnalysisDiagnostic, ClusterLineageEvent, Component, ComponentLineage, EvidenceRef,
    FileCoverage, FileCoverageExclusion, FileFingerprint, GraphLayer, GraphLevel, HealthCheckScore,
    HealthFinding, HealthReport, KnowledgeManifest, Language, Provenance, Relation, RelationKind,
    RepositorySnapshot, SCHEMA_VERSION, Severity, SnapshotId, SourceLocation, SourceSpan, Symbol,
    SymbolKind, stable_id,
};
use chrono::Utc;
use ignore::WalkBuilder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use leiden_rs::{Leiden, LeidenConfig, from_petgraph};
use petgraph::Undirected;
use petgraph::graph::{Graph, NodeIndex};

use crate::parser::{ParsedFile, parse_file, resolve_relations};
use crate::{
    AnalysisError, LaunchPolicy, LspClient, ManagedLaunch, Result, adapter, enrich_language,
    lsp_tools,
};

const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;
const DEFAULT_HEALTH_IGNORES: &[&str] = &[
    "**/__tests__/**",
    "**/tests/**",
    "**/test/**",
    "**/__test__/**",
    "**/testing/**",
    "**/testutil/**",
    "**/src/test/**",
    "**/src/testFixtures/**",
    "**/src/integration-test/**",
    "**/src/jmh/**",
    "**/src/contractTest/**",
    "**/osgi-tests/**",
    "*.test.*",
    "*.spec.*",
    "*_test.*",
    "*test_*.py",
    "test_*.py",
    "*Test.java",
    "*IT.java",
    "*Test.kt",
    "*IT.kt",
    "*Tests.java",
    "**/__mocks__/**",
    "**/mocks/**",
    "**/fixtures/**",
    "**/fixture/**",
    "**/stubs/**",
    "**/stub/**",
    "**/fakes/**",
    "**/fake/**",
    "**/e2e/**",
    "**/integration-tests/**",
    "**/integration_test*/**",
    "**/examples/**",
    "**/documentation/examples/**",
    "*.pb.go",
    "**/generated_parser*",
    "module-info.java",
    "*.bundle.js",
    "*.bundle.js.map",
    "*.min.js",
    "*.min.css",
    "*.chunk.js",
    "*.chunk.js.map",
    "esbuild*",
    "webpack*",
    "rollup*",
    "vite.config.*",
    "gulpfile*",
    "gruntfile*",
    "*.config.*",
];

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HealthSettings {
    function_size_max: u32,
    fan_out_max: usize,
    fan_in_max: usize,
    god_class_method_count_max: usize,
    god_class_loc_max: u32,
    god_class_fan_out_max: usize,
    god_module_method_count_max: usize,
    god_module_loc_max: u32,
    god_module_fan_out_max: usize,
    inheritance_depth_max: usize,
    instability_high: f64,
    cohesion_low: f64,
    check_weights: BTreeMap<String, f64>,
    check_severities: BTreeMap<String, Severity>,
}

impl Default for HealthSettings {
    fn default() -> Self {
        Self {
            function_size_max: 150,
            fan_out_max: 10,
            fan_in_max: 10,
            god_class_method_count_max: 25,
            god_class_loc_max: 400,
            god_class_fan_out_max: 30,
            god_module_method_count_max: 25,
            god_module_loc_max: 400,
            god_module_fan_out_max: 30,
            inheritance_depth_max: 5,
            instability_high: 0.8,
            cohesion_low: 0.1,
            check_weights: BTreeMap::new(),
            check_severities: BTreeMap::new(),
        }
    }
}

struct HealthPolicy {
    settings: HealthSettings,
    ignored: Gitignore,
}

impl HealthPolicy {
    fn load(root: &Path) -> (Self, Vec<AnalysisDiagnostic>) {
        let mut diagnostics = Vec::new();
        let settings_path = root.join(".archpilot-health.toml");
        let settings = if settings_path.is_file() {
            match fs::read_to_string(&settings_path)
                .ok()
                .and_then(|value| toml::from_str(&value).ok())
            {
                Some(settings) => settings,
                None => {
                    diagnostics.push(AnalysisDiagnostic {
                        language: None,
                        path: Some(".archpilot-health.toml".to_owned()),
                        severity: Severity::Warning,
                        message: "health configuration is invalid; defaults were used".to_owned(),
                        source: "health-config".to_owned(),
                    });
                    HealthSettings::default()
                }
            }
        } else {
            HealthSettings::default()
        };
        let mut builder = GitignoreBuilder::new(root);
        for pattern in DEFAULT_HEALTH_IGNORES {
            builder
                .add_line(None, pattern)
                .expect("built-in health ignore pattern is valid");
        }
        let ignore_path = root.join(".healthignore");
        if ignore_path.is_file()
            && let Ok(lines) = fs::read_to_string(&ignore_path)
        {
            for line in lines.lines() {
                if let Err(error) = builder.add_line(Some(ignore_path.clone()), line) {
                    diagnostics.push(AnalysisDiagnostic {
                        language: None,
                        path: Some(".healthignore".to_owned()),
                        severity: Severity::Warning,
                        message: format!("invalid health ignore pattern: {error}"),
                        source: "health-config".to_owned(),
                    });
                }
            }
        }
        let ignored = builder.build().unwrap_or_else(|_| {
            GitignoreBuilder::new(root)
                .build()
                .expect("empty ignore matcher is valid")
        });
        (Self { settings, ignored }, diagnostics)
    }

    fn ignores(&self, path: &str) -> bool {
        self.ignored
            .matched_path_or_any_parents(path, false)
            .is_ignore()
    }
}

#[derive(Debug, Clone)]
pub struct AnalysisOptions {
    pub full: bool,
    pub max_file_bytes: u64,
    pub allow_unsandboxed_lsp: bool,
}

impl Default for AnalysisOptions {
    fn default() -> Self {
        Self {
            full: false,
            max_file_bytes: MAX_SOURCE_BYTES,
            allow_unsandboxed_lsp: false,
        }
    }
}

impl AnalysisOptions {
    #[must_use]
    pub fn configuration_hash(&self) -> String {
        stable_id(
            "config",
            &[&format!(
                "max_file_bytes={};allow_unsandboxed_lsp={}",
                self.max_file_bytes, self.allow_unsandboxed_lsp
            )],
        )
    }
}

#[derive(Debug, Clone)]
pub enum ScanProgress {
    Discovering,
    Parsing {
        current: usize,
        total: usize,
        path: String,
    },
    Resolving,
    Clustering,
    Health,
    Complete,
}

struct SemanticTransaction<'a> {
    target: &'a mut [ParsedFile],
    staged: Vec<ParsedFile>,
}

impl<'a> SemanticTransaction<'a> {
    fn new(target: &'a mut [ParsedFile]) -> Self {
        Self {
            staged: target.to_vec(),
            target,
        }
    }

    fn staged_mut(&mut self) -> &mut [ParsedFile] {
        &mut self.staged
    }

    fn commit(self) {
        self.target.clone_from_slice(&self.staged);
    }
}

pub struct Analyzer {
    root: PathBuf,
}

impl Analyzer {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        if !root.is_dir() {
            return Err(AnalysisError::InvalidRepository(root.to_path_buf()));
        }
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn analyze(
        &self,
        options: &AnalysisOptions,
        mut progress: impl FnMut(ScanProgress),
    ) -> Result<(RepositorySnapshot, KnowledgeManifest)> {
        self.analyze_with_previous(options, None, &mut progress)
    }

    pub fn analyze_with_previous(
        &self,
        options: &AnalysisOptions,
        previous: Option<&RepositorySnapshot>,
        mut progress: impl FnMut(ScanProgress),
    ) -> Result<(RepositorySnapshot, KnowledgeManifest)> {
        self.analyze_internal(options, previous, &mut progress)
    }

    fn analyze_internal(
        &self,
        options: &AnalysisOptions,
        previous: Option<&RepositorySnapshot>,
        progress: &mut impl FnMut(ScanProgress),
    ) -> Result<(RepositorySnapshot, KnowledgeManifest)> {
        progress(ScanProgress::Discovering);
        let (sources, mut diagnostics) = self.discover(options.max_file_bytes)?;
        let repository_id = repository_id(&self.root);
        let generated_at = Utc::now();
        let snapshot_id = stable_id(
            "snapshot",
            &[
                &repository_id,
                &generated_at
                    .timestamp_nanos_opt()
                    .unwrap_or_default()
                    .to_string(),
            ],
        );

        let mut parsed = Vec::with_capacity(sources.len());
        let previous_files = previous
            .map(|snapshot| {
                snapshot
                    .files
                    .iter()
                    .map(|file| (file.path.as_str(), file))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let affected_paths = if options.full {
            HashSet::new()
        } else {
            incremental_affected_paths(&sources, &self.root, previous, &previous_files)
        };
        let mut reused_files = 0usize;
        for (index, (path, language)) in sources.iter().enumerate() {
            let relative = relative_string(&self.root, path)?;
            progress(ScanProgress::Parsing {
                current: index + 1,
                total: sources.len(),
                path: relative.clone(),
            });
            match fs::read(path) {
                Ok(bytes) => {
                    let content_hash = blake3::hash(&bytes).to_hex().to_string();
                    let reused = (!options.full)
                        .then(|| previous_files.get(relative.as_str()).copied())
                        .flatten()
                        .filter(|file| file.content_hash == content_hash)
                        .filter(|_| !affected_paths.contains(&relative))
                        .and(previous)
                        .map(|snapshot| reuse_previous_file(snapshot, &relative, &snapshot_id));
                    if let Some(reused) = reused {
                        reused_files += 1;
                        parsed.push(reused);
                    } else {
                        parsed.push(parse_file(&relative, *language, &bytes, &snapshot_id));
                    }
                }
                Err(error) => diagnostics.push(AnalysisDiagnostic {
                    language: Some(*language),
                    path: Some(relative),
                    severity: Severity::Warning,
                    message: format!("file could not be read: {error}"),
                    source: "scanner".to_owned(),
                }),
            }
        }
        if previous.is_some() && !options.full {
            diagnostics.push(AnalysisDiagnostic {
                language: None,
                path: None,
                severity: Severity::Info,
                message: format!(
                    "incremental refresh reused {reused_files} unchanged files, reparsed {} changed/dependent files, and invalidated a {}-file dependency region",
                    sources.len().saturating_sub(reused_files),
                    affected_paths.len()
                ),
                source: "incremental-cache".to_owned(),
            });
        }

        progress(ScanProgress::Resolving);
        resolve_relations(&mut parsed, &snapshot_id);
        let semantic_frontier = (previous.is_some() && !options.full).then_some(&affected_paths);
        let (mut semantic_diagnostics, mut lsp_versions) = enrich_semantics(
            &self.root,
            &mut parsed,
            options,
            &snapshot_id,
            semantic_frontier,
        );
        if !options.full
            && let Some(previous) = previous
        {
            let current_languages = parsed
                .iter()
                .map(|file| file.file.language)
                .collect::<HashSet<_>>();
            let refreshed_languages = parsed
                .iter()
                .filter(|file| affected_paths.contains(&file.file.path))
                .map(|file| file.file.language)
                .collect::<HashSet<_>>();
            let source_paths = parsed
                .iter()
                .map(|file| file.file.path.as_str())
                .collect::<HashSet<_>>();
            let mut current = semantic_diagnostics
                .iter()
                .map(diagnostic_identity)
                .collect::<HashSet<_>>();
            semantic_diagnostics.extend(
                previous
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.source.starts_with("lsp"))
                    .filter(|diagnostic| {
                        if let Some(path) = diagnostic
                            .path
                            .as_deref()
                            .filter(|path| source_paths.contains(path))
                        {
                            !affected_paths.contains(path)
                        } else {
                            diagnostic
                                .language
                                .is_some_and(|language| !refreshed_languages.contains(&language))
                        }
                    })
                    .filter(|diagnostic| current.insert(diagnostic_identity(diagnostic)))
                    .cloned(),
            );
            for (tool, version) in &previous.lsp_versions {
                let still_relevant = lsp_tools()
                    .iter()
                    .find(|manifest| manifest.id == tool)
                    .is_some_and(|manifest| {
                        current_languages.contains(&manifest.language)
                            || (manifest.language == Language::TypeScript
                                && current_languages.contains(&Language::JavaScript))
                    });
                if still_relevant {
                    lsp_versions
                        .entry(tool.clone())
                        .or_insert_with(|| version.clone());
                }
            }
        }
        diagnostics.extend(semantic_diagnostics);
        add_package_graph(&mut parsed, &snapshot_id);
        progress(ScanProgress::Clustering);
        let mut components = cluster_components_incremental(
            &parsed,
            &snapshot_id,
            &mut diagnostics,
            previous,
            &affected_paths,
            options.full,
        );
        stabilize_component_ids(&mut components, &parsed, previous, &snapshot_id);
        progress(ScanProgress::Health);
        let (health_policy, health_diagnostics) = HealthPolicy::load(&self.root);
        diagnostics.extend(health_diagnostics);
        let health = evaluate_health(
            &parsed,
            &components,
            &snapshot_id,
            &health_policy,
            &diagnostics,
        );

        let files = parsed
            .iter()
            .map(|item| item.file.clone())
            .collect::<Vec<_>>();
        let symbols = parsed
            .iter()
            .flat_map(|item| item.symbols.clone())
            .collect::<Vec<_>>();
        let relations = parsed
            .iter()
            .flat_map(|item| item.relations.clone())
            .collect::<Vec<_>>();
        let mut evidence = parsed
            .iter()
            .flat_map(|item| item.evidence.clone())
            .collect::<Vec<_>>();
        evidence.extend(component_evidence(&components, &files, &snapshot_id));
        // LSP diagnostics and cross-language semantic passes can independently
        // discover the same physical evidence. Evidence IDs are canonical
        // identities, so retain one row per ID before publishing to JSON/SQLite.
        evidence.sort_by(|left, right| left.id.cmp(&right.id));
        evidence.dedup_by(|left, right| left.id == right.id);
        diagnostics.extend(parsed.into_iter().flat_map(|item| item.diagnostics));
        let graph_layers =
            build_graph_layers(&files, &symbols, &relations, &components, &diagnostics);
        let analyzed_paths = files
            .iter()
            .map(|file| file.path.clone())
            .collect::<BTreeSet<_>>();
        let not_analyzed_files = diagnostics
            .iter()
            .filter_map(|diagnostic| {
                let path = diagnostic.path.as_ref()?;
                (!analyzed_paths.contains(path) && diagnostic.source == "scanner").then(|| {
                    FileCoverageExclusion {
                        path: path.clone(),
                        reason: diagnostic.message.clone(),
                    }
                })
            })
            .collect::<Vec<_>>();

        let snapshot = RepositorySnapshot {
            schema_version: SCHEMA_VERSION,
            id: snapshot_id.clone(),
            repository_id: repository_id.clone(),
            root: self.root.to_string_lossy().to_string(),
            generated_at,
            file_coverage: FileCoverage {
                analyzed_files: analyzed_paths.into_iter().collect(),
                not_analyzed_files,
            },
            files,
            symbols,
            relations,
            components,
            graph_layers,
            abstraction: None,
            lsp_versions: lsp_versions.clone(),
            evidence,
            diagnostics,
            health,
        };
        verify_analyzed_sources_unchanged(&self.root, &snapshot.files)?;
        let manifest = build_manifest(&self.root, &snapshot, options, lsp_versions)?;
        progress(ScanProgress::Complete);
        Ok((snapshot, manifest))
    }

    fn discover(
        &self,
        max_file_bytes: u64,
    ) -> Result<(Vec<(PathBuf, Language)>, Vec<AnalysisDiagnostic>)> {
        let mut sources = Vec::new();
        let mut diagnostics = Vec::new();
        let walker = WalkBuilder::new(&self.root)
            .hidden(false)
            .parents(true)
            .git_ignore(true)
            .git_exclude(true)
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
        for entry in walker {
            let Ok(entry) = entry else {
                continue;
            };
            if entry.file_type().is_some_and(|kind| kind.is_symlink()) {
                if let Some(language) = entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .and_then(Language::from_extension)
                {
                    diagnostics.push(AnalysisDiagnostic {
                        language: Some(language),
                        path: relative_string(&self.root, entry.path()).ok(),
                        severity: Severity::Info,
                        message: "source excluded: symbolic link".to_owned(),
                        source: "scanner".to_owned(),
                    });
                }
                continue;
            }
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let path = entry.path();
            let Some(language) = path
                .extension()
                .and_then(|extension| extension.to_str())
                .and_then(Language::from_extension)
            else {
                continue;
            };
            let size = entry
                .metadata()
                .map(|metadata| metadata.len())
                .unwrap_or_default();
            if size > max_file_bytes {
                diagnostics.push(AnalysisDiagnostic {
                    language: Some(language),
                    path: relative_string(&self.root, path).ok(),
                    severity: Severity::Info,
                    message: format!(
                        "source file exceeds analysis limit of {max_file_bytes} bytes"
                    ),
                    source: "scanner".to_owned(),
                });
                continue;
            }
            if let Some(reason) = source_exclusion_reason(path) {
                diagnostics.push(AnalysisDiagnostic {
                    language: Some(language),
                    path: relative_string(&self.root, path).ok(),
                    severity: Severity::Info,
                    message: format!("source excluded: {reason}"),
                    source: "scanner".to_owned(),
                });
                continue;
            }
            sources.push((path.to_path_buf(), language));
        }
        sources.sort_by(|left, right| left.0.cmp(&right.0));
        Ok((sources, diagnostics))
    }
}

fn verify_analyzed_sources_unchanged(
    root: &Path,
    files: &[archpilot_core::FileRecord],
) -> Result<()> {
    for file in files {
        let path = root.join(&file.path);
        let bytes = fs::read(&path)?;
        let current_hash = blake3::hash(&bytes).to_hex().to_string();
        if current_hash != file.content_hash {
            return Err(AnalysisError::Other(anyhow::anyhow!(
                "source changed during analysis; refusing mixed snapshot: {}",
                file.path
            )));
        }
    }
    Ok(())
}

fn source_exclusion_reason(path: &Path) -> Option<&'static str> {
    let mut prefix = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(16 * 1024)
        .read_to_end(&mut prefix)
        .ok()?;
    if prefix.contains(&0) {
        return Some("binary content contains NUL bytes");
    }
    let text = String::from_utf8_lossy(&prefix).to_ascii_lowercase();
    [
        "@generated",
        "<auto-generated",
        "code generated",
        "automatically generated",
        "do not edit this file",
    ]
    .iter()
    .any(|marker| text.contains(marker))
    .then_some("generated-code marker")
}

fn incremental_affected_paths(
    sources: &[(PathBuf, Language)],
    root: &Path,
    previous: Option<&RepositorySnapshot>,
    previous_files: &HashMap<&str, &archpilot_core::FileRecord>,
) -> HashSet<String> {
    let Some(previous) = previous else {
        return sources
            .iter()
            .filter_map(|(path, _)| relative_string(root, path).ok())
            .collect();
    };
    let current_paths = sources
        .iter()
        .filter_map(|(path, _)| {
            relative_string(root, path)
                .ok()
                .map(|relative| (relative, path))
        })
        .collect::<HashMap<_, _>>();
    let mut affected = current_paths
        .iter()
        .filter_map(|(relative, absolute)| {
            let changed = std::fs::read(absolute)
                .ok()
                .map(|bytes| blake3::hash(&bytes).to_hex().to_string())
                .is_none_or(|hash| {
                    previous_files
                        .get(relative.as_str())
                        .is_none_or(|file| file.content_hash != hash)
                });
            changed.then(|| relative.clone())
        })
        .collect::<HashSet<_>>();
    affected.extend(
        previous
            .files
            .iter()
            .filter(|file| !current_paths.contains_key(&file.path))
            .map(|file| file.path.clone()),
    );

    let entity_path = previous
        .files
        .iter()
        .map(|file| (file.id.as_str(), file.path.as_str()))
        .chain(
            previous
                .symbols
                .iter()
                .map(|symbol| (symbol.id.as_str(), symbol.path.as_str())),
        )
        .collect::<HashMap<_, _>>();
    loop {
        let before = affected.len();
        for relation in &previous.relations {
            let Some(target_path) = entity_path.get(relation.target_id.as_str()) else {
                continue;
            };
            if !affected.contains(*target_path) {
                continue;
            }
            if let Some(source_path) = entity_path.get(relation.source_id.as_str()) {
                affected.insert((*source_path).to_owned());
            }
        }
        if affected.len() == before {
            break;
        }
    }
    affected
}

fn enrich_semantics(
    root: &Path,
    parsed: &mut [ParsedFile],
    options: &AnalysisOptions,
    snapshot_id: &str,
    affected_paths: Option<&HashSet<String>>,
) -> (Vec<AnalysisDiagnostic>, BTreeMap<String, String>) {
    let languages = parsed
        .iter()
        .map(|file| file.file.language)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut diagnostics = Vec::new();
    let mut versions = BTreeMap::new();
    for language in languages {
        let adapter = adapter(language);
        let tool = lsp_tools().iter().find(|tool| {
            tool.language == language
                || (language == Language::JavaScript && tool.language == Language::TypeScript)
        });
        let Some(tool) = tool else {
            diagnostics.push(AnalysisDiagnostic {
                language: Some(language),
                path: None,
                severity: Severity::Warning,
                message: "no owned LSP tool manifest entry exists".to_owned(),
                source: "lsp-launch-policy".to_owned(),
            });
            continue;
        };
        let policy = if options.allow_unsandboxed_lsp {
            LaunchPolicy::AllowUnsandboxed
        } else {
            LaunchPolicy::SandboxedOnly
        };
        let mut projects = BTreeMap::<PathBuf, HashSet<String>>::new();
        for file in parsed.iter().filter(|file| {
            file.file.language == language
                && affected_paths.is_none_or(|paths| paths.contains(&file.file.path))
        }) {
            let source = root.join(&file.file.path);
            projects
                .entry(adapter.project_root(root, &source))
                .or_default()
                .insert(file.file.path.clone());
        }
        for (project_root, project_paths) in projects {
            let project_key =
                archpilot_core::stable_id("lsp-project", &[&project_root.to_string_lossy()]);
            let cache = root
                .join(".archpilot/lsp-cache")
                .join(language.as_str())
                .join(project_key);
            let run = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let runtime = tokio::runtime::Builder::new_multi_thread()
                            .worker_threads(2)
                            .enable_all()
                            .build()
                            .map_err(|error| error.to_string())?;
                        runtime.block_on(async {
                            let launch = ManagedLaunch::for_adapter(
                                adapter,
                                &project_root,
                                root,
                                &cache,
                                policy,
                            )
                            .map_err(|error| error.to_string())?;
                            let client = LspClient::launch(launch, adapter)
                                .await
                                .map_err(|error| error.to_string())?;
                            let analysis_timeout = adapter.analysis_timeout(project_paths.len());
                            let mut transaction = SemanticTransaction::new(parsed);
                            let enrichment = tokio::time::timeout(
                                analysis_timeout,
                                enrich_language(
                                    &client,
                                    adapter,
                                    root,
                                    transaction.staged_mut(),
                                    snapshot_id,
                                    Some(&project_paths),
                                ),
                            )
                            .await;
                            let stderr = client.stderr().await;
                            let shutdown = client.shutdown().await;
                            let enrichment = enrichment.map_err(|_| {
                                format!(
                                    "semantic analysis exceeded the {} second project budget",
                                    analysis_timeout.as_secs()
                                )
                            })?;
                            shutdown.map_err(|error| error.to_string())?;
                            transaction.commit();
                            Ok::<_, String>((enrichment, stderr))
                        })
                    })
                    .join()
            });
            let project_label = project_root
                .strip_prefix(root)
                .ok()
                .filter(|path| !path.as_os_str().is_empty())
                .map_or_else(
                    || ".".to_owned(),
                    |path| path.to_string_lossy().into_owned(),
                );
            match run {
                Ok(Ok((mut enrichment, stderr))) => {
                    remove_degraded_tree_call_edges(parsed, language, Some(&project_paths));
                    diagnostics.append(&mut enrichment.diagnostics);
                    if !stderr.trim().is_empty() {
                        diagnostics.push(AnalysisDiagnostic {
                            language: Some(language),
                            path: Some(project_label.clone()),
                            severity: Severity::Info,
                            message: format!(
                                "{} completed with captured server diagnostics: {}",
                                tool.id,
                                stderr.lines().take(3).collect::<Vec<_>>().join(" ")
                            ),
                            source: "lsp-stderr".to_owned(),
                        });
                    }
                    versions.insert(tool.id.to_owned(), tool.version.to_owned());
                    diagnostics.push(AnalysisDiagnostic {
                        language: Some(language),
                        path: Some(project_label),
                        severity: Severity::Info,
                        message: format!(
                            "{} {} semantic analysis completed: {} symbols, {} relations",
                            tool.id,
                            tool.version,
                            enrichment.symbols_discovered,
                            enrichment.relations_discovered
                        ),
                        source: "lsp".to_owned(),
                    });
                }
                Ok(Err(error)) => diagnostics.push(AnalysisDiagnostic {
                    language: Some(language),
                    path: Some(project_label),
                    severity: Severity::Warning,
                    message: format!(
                        "{} {} unavailable or failed; tree-sitter fallback retained: {error}",
                        tool.id, tool.version
                    ),
                    source: "lsp-launch-policy".to_owned(),
                }),
                Err(_) => diagnostics.push(AnalysisDiagnostic {
                    language: Some(language),
                    path: Some(project_label),
                    severity: Severity::Warning,
                    message: format!(
                        "{} {} semantic worker panicked; tree-sitter fallback retained",
                        tool.id, tool.version
                    ),
                    source: "lsp".to_owned(),
                }),
            }
        }
    }
    (diagnostics, versions)
}

fn diagnostic_identity(diagnostic: &AnalysisDiagnostic) -> String {
    stable_id(
        "diagnostic",
        &[
            diagnostic
                .language
                .map(Language::as_str)
                .unwrap_or_default(),
            diagnostic.path.as_deref().unwrap_or_default(),
            &diagnostic.source,
            &diagnostic.message,
        ],
    )
}

fn remove_degraded_tree_call_edges(
    parsed: &mut [ParsedFile],
    language: Language,
    affected_paths: Option<&HashSet<String>>,
) {
    let owned = parsed
        .iter()
        .filter(|file| {
            file.file.language == language
                && affected_paths.is_none_or(|paths| paths.contains(&file.file.path))
        })
        .flat_map(|file| {
            file.symbols
                .iter()
                .map(|symbol| symbol.id.clone())
                .chain(std::iter::once(file.file.id.clone()))
        })
        .collect::<HashSet<_>>();
    for file in parsed {
        file.relations.retain(|relation| {
            !(relation.kind == archpilot_core::RelationKind::Call
                && relation.provenance == Provenance::TreeSitter
                && owned.contains(&relation.source_id))
        });
    }
}

fn add_package_graph(parsed: &mut [ParsedFile], snapshot_id: &str) {
    let file_packages = parsed
        .iter()
        .map(|file| {
            let package = adapter(file.file.language).package_for_file(Path::new(&file.file.path));
            let id = stable_id("package", &[file.file.language.as_str(), package.as_str()]);
            (file.file.id.clone(), (id, package, file.file.language))
        })
        .collect::<HashMap<_, _>>();

    let mut package_owner = BTreeMap::<String, usize>::new();
    for (index, file) in parsed.iter().enumerate() {
        let Some((package_id, _, _)) = file_packages.get(&file.file.id) else {
            continue;
        };
        package_owner.entry(package_id.clone()).or_insert(index);
    }
    for (package_id, index) in package_owner {
        let (_, package_name, language) = file_packages
            .get(&parsed[index].file.id)
            .expect("package owner was derived from this file")
            .clone();
        if !parsed
            .iter()
            .flat_map(|file| &file.symbols)
            .any(|symbol| symbol.id == package_id)
        {
            parsed[index].symbols.push(Symbol {
                id: package_id.clone(),
                name: package_name
                    .split('.')
                    .next_back()
                    .unwrap_or(&package_name)
                    .to_owned(),
                qualified_name: package_name.clone(),
                kind: SymbolKind::Package,
                file_id: parsed[index].file.id.clone(),
                path: parsed[index].file.path.clone(),
                span: SourceSpan {
                    start_line: 1,
                    start_column: 1,
                    end_line: 1,
                    end_column: 1,
                },
                content_hash: stable_id("package-content", &[language.as_str(), &package_name]),
                parent_id: None,
                provenance: Provenance::Graph,
                raw_lsp_name: None,
                selection_span: None,
                parent_chain: Vec::new(),
                aliases: Vec::new(),
                declarations: Vec::new(),
                definitions: Vec::new(),
                references: Vec::new(),
                provenances: vec![Provenance::Graph],
                diagnostic_ids: Vec::new(),
            });
        }
        let members = file_packages
            .iter()
            .filter_map(|(file_id, (id, _, _))| (id == &package_id).then_some(file_id.clone()))
            .collect::<Vec<_>>();
        for file_id in members {
            let relation_id = stable_id("relation", &[&package_id, &file_id, "contains"]);
            if parsed[index]
                .relations
                .iter()
                .any(|relation| relation.id == relation_id)
            {
                continue;
            }
            parsed[index].relations.push(Relation {
                id: relation_id,
                source_id: package_id.clone(),
                target_id: file_id,
                kind: RelationKind::Contains,
                description: None,
                weight: 1.0,
                evidence_ids: Vec::new(),
                source_edge_ids: Vec::new(),
                provenance: Provenance::Graph,
                locations: Vec::new(),
                call_sites: Vec::new(),
                provenances: vec![Provenance::Graph],
                confidence: 1.0,
                degraded: false,
                degradation_reason: None,
            });
        }
        parsed[index].evidence.push(EvidenceRef {
            id: stable_id("evidence", &[&package_id, snapshot_id, "package"]),
            entity_id: package_id,
            path: parsed[index].file.path.clone(),
            span: None,
            relation_path: Vec::new(),
            provenance: Provenance::Graph,
            snapshot_id: snapshot_id.to_owned(),
            summary: format!(
                "{} package/module `{package_name}` derived from source layout",
                language.as_str()
            ),
        });
    }

    let imports = parsed
        .iter()
        .flat_map(|file| &file.relations)
        .filter(|relation| relation.kind == RelationKind::Import)
        .cloned()
        .collect::<Vec<_>>();
    for import in imports {
        let Some((source_package, _, _)) = file_packages.get(&import.source_id) else {
            continue;
        };
        let Some((target_package, _, _)) = file_packages.get(&import.target_id) else {
            continue;
        };
        if source_package == target_package {
            continue;
        }
        let id = stable_id(
            "relation",
            &[source_package, target_package, "package_dependency"],
        );
        let Some(source_file) = parsed
            .iter_mut()
            .find(|file| file.file.id == import.source_id)
        else {
            continue;
        };
        if let Some(existing) = source_file
            .relations
            .iter_mut()
            .find(|relation| relation.id == id)
        {
            existing
                .evidence_ids
                .extend(import.evidence_ids.iter().cloned());
            existing.evidence_ids.sort();
            existing.evidence_ids.dedup();
        } else {
            source_file.relations.push(Relation {
                id,
                source_id: source_package.clone(),
                target_id: target_package.clone(),
                kind: RelationKind::PackageDependency,
                description: None,
                weight: 2.0,
                evidence_ids: import.evidence_ids,
                source_edge_ids: vec![import.id],
                provenance: Provenance::Graph,
                locations: import.locations,
                call_sites: Vec::new(),
                provenances: vec![Provenance::Graph, import.provenance],
                confidence: import.confidence,
                degraded: import.degraded,
                degradation_reason: import.degradation_reason,
            });
        }
    }

    let external_imports = parsed
        .iter()
        .enumerate()
        .flat_map(|(index, file)| {
            file.imports
                .iter()
                .filter(|import| {
                    !file.relations.iter().any(|relation| {
                        relation.kind == RelationKind::Import
                            && relation.locations.iter().any(|location| {
                                location.path == file.file.path && location.span == import.span
                            })
                    })
                })
                .filter_map(move |import| {
                    let package =
                        adapter(file.file.language).package_for_import(import.text.as_str())?;
                    Some((
                        index,
                        file.file.language,
                        file.file.id.clone(),
                        file.file.path.clone(),
                        package,
                        import.clone(),
                    ))
                })
        })
        .collect::<Vec<_>>();
    let mut known_packages = parsed
        .iter()
        .flat_map(|file| &file.symbols)
        .filter(|symbol| symbol.kind == SymbolKind::Package)
        .map(|symbol| symbol.id.clone())
        .collect::<HashSet<_>>();
    for (index, language, file_id, path, package, import) in external_imports {
        let Some((source_package, _, _)) = file_packages.get(&file_id) else {
            continue;
        };
        let external_package = stable_id("package", &[language.as_str(), package.as_str()]);
        if source_package == &external_package {
            continue;
        }
        if known_packages.insert(external_package.clone()) {
            parsed[index].symbols.push(Symbol {
                id: external_package.clone(),
                name: package
                    .split(['.', '/', '\\'])
                    .next_back()
                    .unwrap_or(&package)
                    .to_owned(),
                qualified_name: package.clone(),
                kind: SymbolKind::Package,
                file_id: file_id.clone(),
                path: path.clone(),
                span: SourceSpan {
                    start_line: 1,
                    start_column: 1,
                    end_line: 1,
                    end_column: 1,
                },
                content_hash: stable_id("package-content", &[language.as_str(), &package]),
                parent_id: None,
                provenance: Provenance::Graph,
                raw_lsp_name: None,
                selection_span: None,
                parent_chain: Vec::new(),
                aliases: Vec::new(),
                declarations: Vec::new(),
                definitions: Vec::new(),
                references: Vec::new(),
                provenances: vec![Provenance::Graph, Provenance::TreeSitter],
                diagnostic_ids: Vec::new(),
            });
        }
        let import_relation_id = stable_id(
            "relation",
            &[&file_id, &external_package, "external_import"],
        );
        let package_relation_id = stable_id(
            "relation",
            &[source_package, &external_package, "package_dependency"],
        );
        let evidence_id = stable_id(
            "evidence",
            &[
                &import_relation_id,
                &path,
                &import.span.start_line.to_string(),
                &import.span.start_column.to_string(),
            ],
        );
        let location = SourceLocation {
            path: path.clone(),
            span: import.span,
        };
        merge_graph_relation(
            &mut parsed[index].relations,
            Relation {
                id: import_relation_id.clone(),
                source_id: file_id,
                target_id: external_package.clone(),
                kind: RelationKind::Import,
                description: Some(format!("imports external package `{package}`")),
                weight: 2.0,
                evidence_ids: vec![evidence_id.clone()],
                source_edge_ids: Vec::new(),
                provenance: Provenance::TreeSitter,
                locations: vec![location.clone()],
                call_sites: Vec::new(),
                provenances: vec![Provenance::TreeSitter, Provenance::Graph],
                confidence: 0.65,
                degraded: true,
                degradation_reason: Some(
                    "tree-sitter import could not be resolved to a repository file".to_owned(),
                ),
            },
        );
        merge_graph_relation(
            &mut parsed[index].relations,
            Relation {
                id: package_relation_id,
                source_id: source_package.clone(),
                target_id: external_package.clone(),
                kind: RelationKind::PackageDependency,
                description: Some(format!("depends on external package `{package}`")),
                weight: 2.0,
                evidence_ids: vec![evidence_id.clone()],
                source_edge_ids: vec![import_relation_id],
                provenance: Provenance::Graph,
                locations: vec![location.clone()],
                call_sites: Vec::new(),
                provenances: vec![Provenance::Graph, Provenance::TreeSitter],
                confidence: 0.65,
                degraded: true,
                degradation_reason: Some(
                    "external package identity was inferred from an unresolved source import"
                        .to_owned(),
                ),
            },
        );
        parsed[index].evidence.push(EvidenceRef {
            id: evidence_id,
            entity_id: source_package.clone(),
            path,
            span: Some(location.span),
            relation_path: vec![source_package.clone(), external_package],
            provenance: Provenance::TreeSitter,
            snapshot_id: snapshot_id.to_owned(),
            summary: "external package dependency from source import".to_owned(),
        });
    }
}

fn merge_graph_relation(relations: &mut Vec<Relation>, relation: Relation) {
    let Some(existing) = relations.iter_mut().find(|item| item.id == relation.id) else {
        relations.push(relation);
        return;
    };
    existing.evidence_ids.extend(relation.evidence_ids);
    existing.evidence_ids.sort();
    existing.evidence_ids.dedup();
    existing.source_edge_ids.extend(relation.source_edge_ids);
    existing.source_edge_ids.sort();
    existing.source_edge_ids.dedup();
    existing.locations.extend(relation.locations);
    existing.locations.sort();
    existing.locations.dedup();
    for provenance in relation.provenances {
        if !existing.provenances.contains(&provenance) {
            existing.provenances.push(provenance);
        }
    }
    existing.confidence = existing.confidence.max(relation.confidence);
}

fn reuse_previous_file(previous: &RepositorySnapshot, path: &str, snapshot_id: &str) -> ParsedFile {
    let file = previous
        .files
        .iter()
        .find(|file| file.path == path)
        .expect("fingerprint was obtained from this snapshot")
        .clone();
    let symbols = previous
        .symbols
        .iter()
        .filter(|symbol| symbol.file_id == file.id)
        .cloned()
        .collect::<Vec<_>>();
    let owned = symbols
        .iter()
        .map(|symbol| symbol.id.as_str())
        .chain(std::iter::once(file.id.as_str()))
        .collect::<HashSet<_>>();
    let relations = previous
        .relations
        .iter()
        .filter(|relation| owned.contains(relation.source_id.as_str()))
        .cloned()
        .collect();
    let evidence = previous
        .evidence
        .iter()
        .filter(|evidence| evidence.path == path || owned.contains(evidence.entity_id.as_str()))
        .cloned()
        .map(|mut evidence| {
            evidence.snapshot_id = snapshot_id.to_owned();
            evidence
        })
        .collect();
    let diagnostics = previous
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.path.as_deref() == Some(path))
        .cloned()
        .collect();
    ParsedFile {
        file,
        symbols,
        relations,
        evidence,
        diagnostics,
        imports: Vec::new(),
        calls: Vec::new(),
    }
}

fn cluster_components_incremental(
    parsed: &[ParsedFile],
    snapshot_id: &SnapshotId,
    diagnostics: &mut Vec<AnalysisDiagnostic>,
    previous: Option<&RepositorySnapshot>,
    affected_paths: &HashSet<String>,
    full: bool,
) -> Vec<Component> {
    let Some(previous) = previous.filter(|_| !full) else {
        return cluster_components(parsed, snapshot_id, diagnostics);
    };
    let previous_paths = previous
        .files
        .iter()
        .map(|file| (file.id.as_str(), file.path.as_str()))
        .collect::<HashMap<_, _>>();
    let current_files = parsed
        .iter()
        .map(|file| (file.file.id.as_str(), file))
        .collect::<HashMap<_, _>>();
    let mut region_paths = affected_paths.clone();
    for component in &previous.components {
        let component_touched = component.file_ids.iter().any(|id| {
            previous_paths
                .get(id.as_str())
                .is_some_and(|path| affected_paths.contains(*path))
        });
        if component_touched {
            region_paths.extend(
                component
                    .file_ids
                    .iter()
                    .filter_map(|id| previous_paths.get(id.as_str()))
                    .map(|path| (*path).to_owned()),
            );
        }
    }
    let region = parsed
        .iter()
        .filter(|file| region_paths.contains(&file.file.path))
        .cloned()
        .collect::<Vec<_>>();
    let region_file_ids = region
        .iter()
        .map(|file| file.file.id.as_str())
        .collect::<HashSet<_>>();
    let mut components = cluster_components(&region, snapshot_id, diagnostics);
    let mut reused = 0usize;
    for old in &previous.components {
        if old
            .file_ids
            .iter()
            .any(|id| region_file_ids.contains(id.as_str()))
        {
            continue;
        }
        let file_ids = old
            .file_ids
            .iter()
            .filter(|id| current_files.contains_key(id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        if file_ids.is_empty() {
            continue;
        }
        let file_id_set = file_ids.iter().cloned().collect::<HashSet<_>>();
        let mut component = old.clone();
        component.file_ids = file_ids;
        let current_symbol_ids = parsed
            .iter()
            .filter(|file| file_id_set.contains(&file.file.id))
            .flat_map(|file| file.symbols.iter().map(|symbol| symbol.id.as_str()))
            .collect::<HashSet<_>>();
        component
            .symbol_ids
            .retain(|symbol| current_symbol_ids.contains(symbol.as_str()));
        component.dependencies.clear();
        component.dependents.clear();
        components.push(component);
        reused += 1;
    }
    populate_component_edges(&mut components, parsed);
    components.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
    diagnostics.push(AnalysisDiagnostic {
        language: None,
        path: None,
        severity: Severity::Info,
        message: format!(
            "incremental clustering reclustered {} files in the dependency region and reused {reused} unaffected components",
            region.len()
        ),
        source: "incremental-clustering".to_owned(),
    });
    components
}

fn cluster_components(
    parsed: &[ParsedFile],
    snapshot_id: &SnapshotId,
    diagnostics: &mut Vec<AnalysisDiagnostic>,
) -> Vec<Component> {
    if parsed.is_empty() {
        return Vec::new();
    }
    let symbols_by_id = parsed
        .iter()
        .flat_map(|item| &item.symbols)
        .filter(|symbol| clusterable_symbol_kind(symbol.kind))
        .map(|symbol| (symbol.id.clone(), symbol))
        .collect::<HashMap<_, _>>();
    let mut raw_ids = symbols_by_id.keys().cloned().collect::<Vec<_>>();
    raw_ids.sort();
    let raw_id_set = raw_ids.iter().cloned().collect::<HashSet<_>>();
    let semantic_edges = parsed
        .iter()
        .flat_map(|item| &item.relations)
        .filter(|relation| {
            raw_id_set.contains(&relation.source_id)
                && raw_id_set.contains(&relation.target_id)
                && relation.source_id != relation.target_id
        })
        .map(|relation| {
            (
                relation.source_id.clone(),
                relation.target_id.clone(),
                relation.weight,
            )
        })
        .collect::<Vec<_>>();
    let mut file_ids = parsed
        .iter()
        .map(|item| item.file.id.clone())
        .collect::<Vec<_>>();
    file_ids.sort();
    let entity_files = parsed
        .iter()
        .flat_map(|item| {
            std::iter::once((item.file.id.clone(), item.file.id.clone())).chain(
                item.symbols
                    .iter()
                    .map(|symbol| (symbol.id.clone(), item.file.id.clone())),
            )
        })
        .collect::<HashMap<_, _>>();
    let file_edges = parsed
        .iter()
        .flat_map(|item| &item.relations)
        .filter_map(|relation| {
            let source = entity_files.get(&relation.source_id)?;
            let target = entity_files.get(&relation.target_id)?;
            (source != target).then(|| (source.clone(), target.clone(), relation.weight))
        })
        .collect::<Vec<_>>();

    let levels = [
        ("raw", raw_level_owners(&raw_ids)),
        ("class", class_level_owners(&raw_ids, &symbols_by_id)),
        ("file", file_level_owners(&raw_ids, &symbols_by_id)),
    ];
    let mut best = if raw_ids.is_empty() {
        ClusterCandidate {
            level: "file-fallback",
            coverage: 1.0,
            score: 1.0,
            ..ClusterCandidate::default()
        }
    } else {
        ClusterCandidate::default()
    };
    let mut failures = Vec::new();
    for (level, owners) in levels.into_iter().filter(|_| !raw_ids.is_empty()) {
        match leiden_candidate(&raw_ids, &semantic_edges, &owners) {
            Ok(candidate) => {
                if candidate.score > best.score {
                    best = ClusterCandidate { level, ..candidate };
                }
                if best.coverage >= 0.75 {
                    break;
                }
            }
            Err(error) => failures.push(format!("{level}: {error}")),
        }
    }
    // Project all evidence-backed relations onto files as an additional graph
    // level. LSP containment makes method coverage look excellent even when
    // cross-file connectivity is sparse; selecting solely on that coverage
    // degenerates into one component per unconnected source file.
    let maximum_file_community = (file_ids.len() / 8).clamp(12, 30);
    match leiden_candidate_with_limit(
        &file_ids,
        &file_edges,
        &raw_level_owners(&file_ids),
        maximum_file_community,
    ) {
        Ok(candidate) if candidate.coverage >= 0.5 && candidate.score > best.score => {
            best = ClusterCandidate {
                level: "file-relation",
                ..candidate
            };
        }
        Ok(_) => {}
        Err(error) => failures.push(format!("file-relation: {error}")),
    }
    if !failures.is_empty() {
        diagnostics.push(AnalysisDiagnostic {
            language: None,
            path: None,
            severity: Severity::Warning,
            message: format!(
                "Leiden clustering failed at graph levels {}; deterministic connected-component fallback remained available",
                failures.join(", ")
            ),
            source: "leiden".to_owned(),
        });
    }
    if best.groups.is_empty() && !raw_ids.is_empty() {
        best = connected_component_candidate(&raw_ids, &semantic_edges);
    }
    diagnostics.push(AnalysisDiagnostic {
        language: None,
        path: None,
        severity: if best.coverage >= 0.75 {
            Severity::Info
        } else {
            Severity::Warning
        },
        message: format!(
            "semantic clustering selected the {} graph level with {:.1}% non-singleton coverage (seed 42, weighted edges)",
            best.level,
            best.coverage * 100.0
        ),
        source: "leiden-coverage".to_owned(),
    });

    let selected_file_level = matches!(best.level, "file" | "file-relation");
    let mut grouped_symbols = best
        .groups
        .into_iter()
        .map(|members| {
            if best.level == "file" {
                let mut files = members
                    .iter()
                    .filter_map(|id| symbols_by_id.get(id).map(|symbol| symbol.file_id.clone()))
                    .collect::<Vec<_>>();
                files.sort();
                files.dedup();
                files
            } else {
                members
            }
        })
        .collect::<Vec<_>>();
    let covered = grouped_symbols
        .iter()
        .flatten()
        .cloned()
        .collect::<HashSet<_>>();
    if selected_file_level {
        let path_by_file = parsed
            .iter()
            .map(|item| (item.file.id.as_str(), item.file.path.as_str()))
            .collect::<HashMap<_, _>>();
        let mut fallback_areas = BTreeMap::<&str, Vec<String>>::new();
        for id in file_ids.iter().filter(|id| !covered.contains(*id)) {
            let area = path_by_file
                .get(id.as_str())
                .map_or("Application Core", |path| architecture_area(path));
            fallback_areas.entry(area).or_default().push(id.clone());
        }
        grouped_symbols.extend(fallback_areas.into_values());
    } else {
        grouped_symbols.extend(
            raw_ids
                .iter()
                .filter(|id| !covered.contains(*id))
                .map(|id| vec![id.clone()]),
        );
    }
    let clustered_file_ids = grouped_symbols
        .iter()
        .flatten()
        .filter_map(|id| symbols_by_id.get(id).map(|symbol| symbol.file_id.clone()))
        .collect::<HashSet<_>>();
    let mut groups = grouped_symbols;
    if !selected_file_level {
        groups.extend(
            parsed
                .iter()
                .filter(|item| !clustered_file_ids.contains(&item.file.id))
                .map(|item| vec![item.file.id.clone()]),
        );
    }
    for members in &mut groups {
        members.sort();
        members.dedup();
    }
    groups.sort();

    let files_by_id = parsed
        .iter()
        .map(|item| (item.file.id.as_str(), &item.file))
        .collect::<HashMap<_, _>>();
    let symbols_by_id_ref = symbols_by_id
        .iter()
        .map(|(id, symbol)| (id.as_str(), *symbol))
        .collect::<HashMap<_, _>>();
    let mut components = groups
        .into_iter()
        .map(|members| {
            let mut file_ids = members
                .iter()
                .filter(|id| files_by_id.contains_key(id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            file_ids.extend(members.iter().filter_map(|id| {
                symbols_by_id_ref
                    .get(id.as_str())
                    .map(|symbol| symbol.file_id.clone())
            }));
            file_ids.sort();
            file_ids.dedup();
            let mut symbol_ids = members
                .iter()
                .filter(|id| symbols_by_id_ref.contains_key(id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if selected_file_level {
                let file_id_set = file_ids.iter().cloned().collect::<HashSet<_>>();
                symbol_ids.extend(
                    symbols_by_id_ref
                        .values()
                        .filter(|symbol| file_id_set.contains(&symbol.file_id))
                        .map(|symbol| symbol.id.clone()),
                );
            }
            symbol_ids.sort();
            symbol_ids.dedup();
            let mut paths = file_ids
                .iter()
                .filter_map(|id| files_by_id.get(id.as_str()).map(|file| file.path.as_str()))
                .collect::<Vec<_>>();
            paths.sort();
            paths.dedup();
            let id_members = members.iter().map(String::as_str).collect::<Vec<_>>();
            let id = stable_id("component", &id_members);
            let name = component_name(&paths);
            Component {
                id: id.clone(),
                name: name.clone(),
                responsibility: format!(
                    "Owns {} semantic symbols across {} files grouped around {name}.",
                    symbol_ids.len(),
                    file_ids.len()
                ),
                symbol_ids,
                file_ids,
                dependencies: Vec::new(),
                dependents: Vec::new(),
                evidence_ids: vec![stable_id("evidence", &[&id, snapshot_id, "component"])],
                source_cluster_ids: vec![id.clone()],
                api_surfaces: Vec::new(),
                lineage: ComponentLineage {
                    events: vec![ClusterLineageEvent::Created],
                    ..ComponentLineage::default()
                },
            }
        })
        .collect::<Vec<_>>();
    populate_component_edges(&mut components, parsed);
    components.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
    components
}

#[derive(Default)]
struct ClusterCandidate {
    level: &'static str,
    groups: Vec<Vec<String>>,
    coverage: f64,
    score: f64,
}

fn raw_level_owners(raw_ids: &[String]) -> HashMap<String, String> {
    raw_ids.iter().map(|id| (id.clone(), id.clone())).collect()
}

fn class_level_owners(
    raw_ids: &[String],
    symbols: &HashMap<String, &Symbol>,
) -> HashMap<String, String> {
    raw_ids
        .iter()
        .map(|id| {
            let mut owner = id.clone();
            let mut current = symbols.get(id);
            let mut seen = HashSet::new();
            while let Some(symbol) = current {
                if class_owner_kind(symbol.kind) {
                    owner = symbol.id.clone();
                    break;
                }
                let Some(parent_id) = symbol.parent_id.as_ref() else {
                    break;
                };
                if !seen.insert(parent_id.clone()) {
                    break;
                }
                current = symbols.get(parent_id);
            }
            (id.clone(), owner)
        })
        .collect()
}

fn file_level_owners(
    raw_ids: &[String],
    symbols: &HashMap<String, &Symbol>,
) -> HashMap<String, String> {
    raw_ids
        .iter()
        .filter_map(|id| {
            symbols
                .get(id)
                .map(|symbol| (id.clone(), symbol.file_id.clone()))
        })
        .collect()
}

fn leiden_candidate(
    raw_ids: &[String],
    edges: &[(String, String, f64)],
    owners: &HashMap<String, String>,
) -> std::result::Result<ClusterCandidate, String> {
    leiden_candidate_with_limit(raw_ids, edges, owners, 0)
}

fn leiden_candidate_with_limit(
    raw_ids: &[String],
    edges: &[(String, String, f64)],
    owners: &HashMap<String, String>,
    maximum_community_size: usize,
) -> std::result::Result<ClusterCandidate, String> {
    let mut graph = Graph::<String, f64, Undirected>::new_undirected();
    let mut owner_ids = owners.values().cloned().collect::<Vec<_>>();
    owner_ids.sort();
    owner_ids.dedup();
    let indices = owner_ids
        .into_iter()
        .map(|id| {
            let index = graph.add_node(id.clone());
            (id, index)
        })
        .collect::<HashMap<_, _>>();
    for (source, target, weight) in edges {
        let (Some(source_owner), Some(target_owner)) = (owners.get(source), owners.get(target))
        else {
            continue;
        };
        if source_owner == target_owner {
            continue;
        }
        if let (Some(left), Some(right)) = (indices.get(source_owner), indices.get(target_owner)) {
            add_weighted_graph_edge(&mut graph, *left, *right, *weight);
        }
    }
    if graph.edge_count() == 0 {
        return Ok(ClusterCandidate::default());
    }
    let data = from_petgraph(&graph).map_err(|error| error.to_string())?;
    let output = Leiden::new(LeidenConfig {
        seed: Some(42),
        max_comm_size: maximum_community_size,
        ..LeidenConfig::default()
    })
    .run(&data)
    .map_err(|error| error.to_string())?;
    let owner_communities = graph
        .node_indices()
        .map(|node| {
            (
                graph[node].clone(),
                output.partition.community_of(node.index()),
            )
        })
        .collect::<HashMap<_, _>>();
    let mut groups = BTreeMap::<usize, Vec<String>>::new();
    for raw_id in raw_ids {
        if let Some(community) = owners
            .get(raw_id)
            .and_then(|owner| owner_communities.get(owner))
        {
            groups.entry(*community).or_default().push(raw_id.clone());
        }
    }
    Ok(score_candidate(
        raw_ids.len(),
        groups.into_values().collect(),
    ))
}

fn score_candidate(total: usize, mut groups: Vec<Vec<String>>) -> ClusterCandidate {
    groups.retain(|members| members.len() >= 2);
    for members in &mut groups {
        members.sort();
        members.dedup();
    }
    groups.sort();
    let covered = groups.iter().map(Vec::len).sum::<usize>();
    let coverage = if total == 0 {
        1.0
    } else {
        covered as f64 / total as f64
    };
    let ideal_min = (total / 20).max(2);
    let ideal_max = (total / 5).max(ideal_min + 1);
    let count = groups.len();
    let penalty = if count < ideal_min {
        count as f64 / ideal_min as f64
    } else if count > ideal_max {
        ideal_max as f64 / count as f64
    } else {
        1.0
    };
    ClusterCandidate {
        groups,
        coverage,
        score: coverage * penalty,
        ..ClusterCandidate::default()
    }
}

fn connected_component_candidate(
    raw_ids: &[String],
    edges: &[(String, String, f64)],
) -> ClusterCandidate {
    let mut adjacency = raw_ids
        .iter()
        .map(|id| (id.clone(), Vec::<String>::new()))
        .collect::<HashMap<_, _>>();
    for (source, target, _) in edges {
        if adjacency.contains_key(source) && adjacency.contains_key(target) {
            adjacency
                .get_mut(source)
                .expect("checked")
                .push(target.clone());
            adjacency
                .get_mut(target)
                .expect("checked")
                .push(source.clone());
        }
    }
    let mut remaining = raw_ids.iter().cloned().collect::<BTreeSet<_>>();
    let mut groups = Vec::new();
    while let Some(start) = remaining.pop_first() {
        let mut stack = vec![start];
        let mut group = Vec::new();
        while let Some(id) = stack.pop() {
            group.push(id.clone());
            if let Some(neighbors) = adjacency.get(&id) {
                for neighbor in neighbors {
                    if remaining.remove(neighbor) {
                        stack.push(neighbor.clone());
                    }
                }
            }
        }
        group.sort();
        groups.push(group);
    }
    ClusterCandidate {
        level: "connected-component",
        ..score_candidate(raw_ids.len(), groups)
    }
}

fn class_owner_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class
            | SymbolKind::Interface
            | SymbolKind::Trait
            | SymbolKind::Struct
            | SymbolKind::Enum
    )
}

fn add_weighted_graph_edge(
    graph: &mut Graph<String, f64, Undirected>,
    left: NodeIndex,
    right: NodeIndex,
    weight: f64,
) {
    if let Some(edge) = graph.find_edge(left, right) {
        if let Some(existing) = graph.edge_weight_mut(edge) {
            *existing += weight;
        }
    } else {
        graph.add_edge(left, right, weight);
    }
}

fn clusterable_symbol_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class
            | SymbolKind::Interface
            | SymbolKind::Trait
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Constructor
            | SymbolKind::Method
            | SymbolKind::Function
    )
}

fn build_graph_layers(
    files: &[archpilot_core::FileRecord],
    symbols: &[Symbol],
    relations: &[Relation],
    components: &[Component],
    diagnostics: &[AnalysisDiagnostic],
) -> Vec<GraphLayer> {
    let symbol_ids = symbols
        .iter()
        .filter(|symbol| clusterable_symbol_kind(symbol.kind))
        .map(|symbol| symbol.id.clone())
        .collect::<HashSet<_>>();
    let semantic_symbols = symbols
        .iter()
        .filter(|symbol| clusterable_symbol_kind(symbol.kind))
        .filter(|symbol| symbol.provenances.contains(&Provenance::LanguageServer))
        .count();
    let raw_edges = relations
        .iter()
        .filter(|relation| {
            symbol_ids.contains(&relation.source_id) && symbol_ids.contains(&relation.target_id)
        })
        .map(|relation| relation.id.clone())
        .collect::<Vec<_>>();

    let class_nodes = symbols
        .iter()
        .filter(|symbol| {
            matches!(
                symbol.kind,
                SymbolKind::Class
                    | SymbolKind::Interface
                    | SymbolKind::Trait
                    | SymbolKind::Struct
                    | SymbolKind::Module
                    | SymbolKind::Namespace
            )
        })
        .map(|symbol| symbol.id.clone())
        .collect::<HashSet<_>>();
    let class_edges = relations
        .iter()
        .filter(|relation| {
            class_nodes.contains(&relation.source_id) && class_nodes.contains(&relation.target_id)
        })
        .map(|relation| relation.id.clone())
        .collect::<Vec<_>>();

    let entity_file = files
        .iter()
        .map(|file| (file.id.as_str(), file.id.as_str()))
        .chain(
            symbols
                .iter()
                .map(|symbol| (symbol.id.as_str(), symbol.file_id.as_str())),
        )
        .collect::<HashMap<_, _>>();
    let file_edges = relations
        .iter()
        .filter(|relation| {
            matches!(
                (
                    entity_file.get(relation.source_id.as_str()),
                    entity_file.get(relation.target_id.as_str()),
                ),
                (Some(source), Some(target)) if source != target
            )
        })
        .map(|relation| relation.id.clone())
        .collect::<Vec<_>>();

    let package_nodes = symbols
        .iter()
        .filter(|symbol| symbol.kind == SymbolKind::Package)
        .map(|symbol| symbol.id.clone())
        .collect::<Vec<_>>();
    let package_edges = relations
        .iter()
        .filter(|relation| relation.kind == RelationKind::PackageDependency)
        .map(|relation| relation.id.clone())
        .collect::<Vec<_>>();
    let component_edges = components
        .iter()
        .flat_map(|component| {
            component.dependencies.iter().map(|target| {
                stable_id("component-edge", &[component.id.as_str(), target.as_str()])
            })
        })
        .collect::<Vec<_>>();
    let component_nodes = components
        .iter()
        .map(|component| component.id.clone())
        .collect::<Vec<_>>();
    let raw_coverage = if symbol_ids.is_empty() {
        1.0
    } else {
        semantic_symbols as f64 / symbol_ids.len() as f64
    };
    let clusterable_count = symbols
        .iter()
        .filter(|symbol| clusterable_symbol_kind(symbol.kind))
        .count();
    let clustered_non_singletons = components
        .iter()
        .filter(|component| component.symbol_ids.len() >= 2)
        .map(|component| component.symbol_ids.len())
        .sum::<usize>();
    let cluster_coverage = if clusterable_count == 0 {
        1.0
    } else {
        clustered_non_singletons as f64 / clusterable_count as f64
    };
    let lsp_degraded = diagnostics.iter().any(|diagnostic| {
        diagnostic.source.starts_with("lsp") && diagnostic.severity != Severity::Info
    });
    vec![
        GraphLayer {
            level: GraphLevel::RawSymbol,
            node_ids: sorted(symbol_ids),
            edge_ids: sorted(raw_edges),
            coverage: raw_coverage,
            degraded_reason: lsp_degraded
                .then(|| "one or more language servers were unavailable".to_owned()),
        },
        GraphLayer {
            level: GraphLevel::ClassModule,
            node_ids: sorted(class_nodes),
            edge_ids: sorted(class_edges),
            coverage: raw_coverage,
            degraded_reason: lsp_degraded
                .then(|| "class/module semantics include tree-sitter fallback".to_owned()),
        },
        GraphLayer {
            level: GraphLevel::File,
            node_ids: files.iter().map(|file| file.id.clone()).collect(),
            edge_ids: sorted(file_edges),
            coverage: 1.0,
            degraded_reason: None,
        },
        GraphLayer {
            level: GraphLevel::Package,
            node_ids: package_nodes,
            edge_ids: sorted(package_edges),
            coverage: 1.0,
            degraded_reason: None,
        },
        GraphLayer {
            level: GraphLevel::LeidenCluster,
            node_ids: component_nodes.clone(),
            edge_ids: component_edges.clone(),
            coverage: cluster_coverage,
            degraded_reason: (cluster_coverage < 0.75).then(|| {
                "less than 75% of semantic graph nodes belong to non-singleton clusters".to_owned()
            }),
        },
        GraphLayer {
            level: GraphLevel::ArchitectureComponent,
            node_ids: component_nodes,
            edge_ids: component_edges,
            coverage: 1.0,
            degraded_reason: Some(
                "deterministic components are active; validated LLM abstraction unavailable"
                    .to_owned(),
            ),
        },
    ]
}

fn sorted<T>(items: impl IntoIterator<Item = T>) -> Vec<T>
where
    T: Ord,
{
    let mut items = items.into_iter().collect::<Vec<_>>();
    items.sort();
    items.dedup();
    items
}

fn stabilize_component_ids(
    components: &mut [Component],
    parsed: &[ParsedFile],
    previous: Option<&RepositorySnapshot>,
    snapshot_id: &str,
) {
    let Some(previous) = previous else { return };
    let current_files = parsed
        .iter()
        .map(|item| (item.file.id.as_str(), &item.file))
        .collect::<HashMap<_, _>>();
    let current_symbols = parsed
        .iter()
        .flat_map(|item| &item.symbols)
        .map(|symbol| (symbol.id.as_str(), symbol))
        .collect::<HashMap<_, _>>();
    let mut previous_by_hash = HashMap::<&str, Vec<&archpilot_core::FileRecord>>::new();
    for file in &previous.files {
        previous_by_hash
            .entry(file.content_hash.as_str())
            .or_default()
            .push(file);
    }
    let mut member_translation = HashMap::<String, String>::new();
    for file in current_files.values() {
        if previous.files.iter().any(|old| old.id == file.id) {
            member_translation.insert(file.id.clone(), file.id.clone());
            continue;
        }
        let Some(candidates) = previous_by_hash.get(file.content_hash.as_str()) else {
            continue;
        };
        if candidates.len() == 1 {
            member_translation.insert(file.id.clone(), candidates[0].id.clone());
        }
    }
    for symbol in current_symbols.values() {
        if previous.symbols.iter().any(|old| old.id == symbol.id) {
            member_translation.insert(symbol.id.clone(), symbol.id.clone());
            continue;
        }
        let Some(previous_file_id) = member_translation.get(&symbol.file_id) else {
            continue;
        };
        let candidates = previous
            .symbols
            .iter()
            .filter(|old| {
                old.file_id == *previous_file_id
                    && old.name == symbol.name
                    && old.kind == symbol.kind
            })
            .collect::<Vec<_>>();
        let matched = if candidates.len() == 1 {
            candidates.first().copied()
        } else {
            let content_matches = candidates
                .iter()
                .copied()
                .filter(|old| {
                    !symbol.content_hash.is_empty() && old.content_hash == symbol.content_hash
                })
                .collect::<Vec<_>>();
            if content_matches.len() == 1 {
                content_matches.first().copied()
            } else {
                let span_matches = candidates
                    .iter()
                    .copied()
                    .filter(|old| old.span == symbol.span)
                    .collect::<Vec<_>>();
                (span_matches.len() == 1)
                    .then(|| span_matches.first().copied())
                    .flatten()
            }
        };
        if let Some(old) = matched {
            member_translation.insert(symbol.id.clone(), old.id.clone());
        }
    }
    let translated_members = components
        .iter()
        .map(|component| {
            component_lineage_members(component)
                .iter()
                .map(|id| member_translation.get(id).unwrap_or(id).clone())
                .collect::<HashSet<_>>()
        })
        .collect::<Vec<_>>();
    let previous_members = previous
        .components
        .iter()
        .map(|component| {
            component_lineage_members(component)
                .iter()
                .cloned()
                .collect::<HashSet<_>>()
        })
        .collect::<Vec<_>>();
    let current_overlaps = components
        .iter()
        .enumerate()
        .map(|(current_index, _)| {
            previous
                .components
                .iter()
                .enumerate()
                .filter(|(previous_index, _)| {
                    !translated_members[current_index]
                        .is_disjoint(&previous_members[*previous_index])
                })
                .map(|(_, old)| old.id.clone())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let previous_overlap_counts = previous
        .components
        .iter()
        .enumerate()
        .map(|(previous_index, old)| {
            (
                old.id.as_str(),
                components
                    .iter()
                    .enumerate()
                    .filter(|(current_index, _)| {
                        !translated_members[*current_index]
                            .is_disjoint(&previous_members[previous_index])
                    })
                    .count(),
            )
        })
        .collect::<HashMap<_, _>>();
    let mut remap = HashMap::new();
    for (current_index, previous_index) in
        maximum_overlap_matching(&translated_members, &previous_members)
    {
        let old = &previous.components[previous_index];
        let current_members = &translated_members[current_index];
        let old_members = &previous_members[previous_index];
        let overlap = current_members.intersection(old_members).count();
        let union = current_members.union(old_members).count();
        let mut events = Vec::new();
        if current_overlaps[current_index].len() > 1 {
            events.push(ClusterLineageEvent::MergedFrom(
                current_overlaps[current_index].clone(),
            ));
        }
        if previous_overlap_counts
            .get(old.id.as_str())
            .is_some_and(|count| *count > 1)
        {
            events.push(ClusterLineageEvent::SplitFrom(old.id.clone()));
        }
        if old.name != components[current_index].name {
            events.push(ClusterLineageEvent::Renamed {
                from: old.name.clone(),
                to: components[current_index].name.clone(),
            });
        }
        if events.is_empty() {
            events.push(ClusterLineageEvent::Stable);
        }
        components[current_index].lineage = ComponentLineage {
            previous_component_id: Some(old.id.clone()),
            overlap_score: if union == 0 {
                0.0
            } else {
                overlap as f64 / union as f64
            },
            added_members: current_members.difference(old_members).cloned().collect(),
            removed_members: old_members.difference(current_members).cloned().collect(),
            events,
        };
        components[current_index].lineage.added_members.sort();
        components[current_index].lineage.removed_members.sort();
        remap.insert(
            components[current_index].id.clone(),
            previous.components[previous_index].id.clone(),
        );
        components[current_index]
            .id
            .clone_from(&previous.components[previous_index].id);
    }
    for component in components {
        for id in component
            .dependencies
            .iter_mut()
            .chain(&mut component.dependents)
        {
            if let Some(stable) = remap.get(id) {
                id.clone_from(stable);
            }
        }
        component.dependencies.sort();
        component.dependencies.dedup();
        component.dependents.sort();
        component.dependents.dedup();
        component.evidence_ids = vec![stable_id(
            "evidence",
            &[&component.id, snapshot_id, "component"],
        )];
    }
}

fn maximum_overlap_matching(
    current: &[HashSet<String>],
    previous: &[HashSet<String>],
) -> Vec<(usize, usize)> {
    let size = current.len().max(previous.len());
    if size == 0 {
        return Vec::new();
    }
    let weights = (0..size)
        .map(|row| {
            (0..size)
                .map(|column| {
                    current
                        .get(row)
                        .zip(previous.get(column))
                        .map_or(0, |(left, right)| left.intersection(right).count() as i64)
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let maximum = weights.iter().flatten().copied().max().unwrap_or_default();
    let mut row_potential = vec![0_i64; size + 1];
    let mut column_potential = vec![0_i64; size + 1];
    let mut column_row = vec![0_usize; size + 1];
    let mut predecessor = vec![0_usize; size + 1];
    for row in 1..=size {
        column_row[0] = row;
        let mut column = 0;
        let mut minimum = vec![i64::MAX; size + 1];
        let mut used = vec![false; size + 1];
        loop {
            used[column] = true;
            let active_row = column_row[column];
            let mut delta = i64::MAX;
            let mut next_column = 0;
            for candidate_column in 1..=size {
                if used[candidate_column] {
                    continue;
                }
                let cost = maximum
                    - weights[active_row - 1][candidate_column - 1]
                    - row_potential[active_row]
                    - column_potential[candidate_column];
                if cost < minimum[candidate_column] {
                    minimum[candidate_column] = cost;
                    predecessor[candidate_column] = column;
                }
                if minimum[candidate_column] < delta {
                    delta = minimum[candidate_column];
                    next_column = candidate_column;
                }
            }
            for candidate_column in 0..=size {
                if used[candidate_column] {
                    row_potential[column_row[candidate_column]] += delta;
                    column_potential[candidate_column] -= delta;
                } else {
                    minimum[candidate_column] -= delta;
                }
            }
            column = next_column;
            if column_row[column] == 0 {
                break;
            }
        }
        loop {
            let previous_column = predecessor[column];
            column_row[column] = column_row[previous_column];
            column = previous_column;
            if column == 0 {
                break;
            }
        }
    }
    let mut matches = (1..=size)
        .filter_map(|column| {
            let row = column_row[column];
            (row > 0
                && row <= current.len()
                && column <= previous.len()
                && weights[row - 1][column - 1] > 0)
                .then_some((row - 1, column - 1))
        })
        .collect::<Vec<_>>();
    matches.sort();
    matches
}

fn component_lineage_members(component: &Component) -> &[String] {
    if component.symbol_ids.is_empty() {
        &component.file_ids
    } else {
        &component.symbol_ids
    }
}

fn populate_component_edges(components: &mut [Component], parsed: &[ParsedFile]) {
    let owners = components
        .iter()
        .flat_map(|component| {
            component
                .file_ids
                .iter()
                .chain(&component.symbol_ids)
                .map(move |id| (id.clone(), component.id.clone()))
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
        );
    let mut dependencies = HashMap::<String, HashSet<String>>::new();
    for relation in parsed.iter().flat_map(|item| &item.relations) {
        let Some(sources) = owners.get(&relation.source_id) else {
            continue;
        };
        let Some(targets) = owners.get(&relation.target_id) else {
            continue;
        };
        for source in sources {
            for target in targets {
                if source != target {
                    dependencies
                        .entry(source.clone())
                        .or_default()
                        .insert(target.clone());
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
    for component in components {
        component.dependencies = dependencies
            .remove(&component.id)
            .unwrap_or_default()
            .into_iter()
            .collect();
        component.dependents = dependents
            .remove(&component.id)
            .unwrap_or_default()
            .into_iter()
            .collect();
        component.dependencies.sort();
        component.dependents.sort();
    }
}

fn evaluate_health(
    parsed: &[ParsedFile],
    components: &[Component],
    snapshot_id: &SnapshotId,
    policy: &HealthPolicy,
    diagnostics: &[AnalysisDiagnostic],
) -> HealthReport {
    let settings = &policy.settings;
    let mut findings = Vec::new();
    let ignored_files = parsed
        .iter()
        .filter(|item| policy.ignores(&item.file.path))
        .map(|item| item.file.id.clone())
        .collect::<HashSet<_>>();
    let ignored_symbols = parsed
        .iter()
        .flat_map(|item| &item.symbols)
        .filter(|symbol| policy.ignores(&symbol.path) || policy.ignores(&symbol.qualified_name))
        .map(|symbol| symbol.id.clone())
        .collect::<HashSet<_>>();
    let eligible_entities = parsed
        .iter()
        .filter(|item| !ignored_files.contains(&item.file.id))
        .map(|item| item.file.id.clone())
        .chain(
            parsed
                .iter()
                .flat_map(|item| &item.symbols)
                .filter(|symbol| !ignored_symbols.contains(&symbol.id))
                .map(|symbol| symbol.id.clone()),
        )
        .collect::<HashSet<_>>();
    let ignored_components = components
        .iter()
        .filter(|component| {
            !component.file_ids.is_empty()
                && component
                    .file_ids
                    .iter()
                    .all(|file| ignored_files.contains(file))
        })
        .map(|component| component.id.clone())
        .collect::<HashSet<_>>();
    for item in parsed {
        for symbol in &item.symbols {
            if let Some(function_size) = health_function_size(symbol)
                && !ignored_symbols.contains(&symbol.id)
                && function_size >= settings.function_size_max
            {
                findings.push(finding(
                    "function_size",
                    health_severity(settings, "function_size", Severity::Warning),
                    format!("{} is oversized", symbol.qualified_name),
                    "The declaration exceeds the configured source-line threshold.",
                    f64::from(function_size),
                    f64::from(settings.function_size_max),
                    vec![symbol.id.clone()],
                    evidence_for(item, &symbol.id),
                ));
            }
        }
    }

    let relations = parsed
        .iter()
        .flat_map(|item| &item.relations)
        .collect::<Vec<_>>();
    let symbols = parsed
        .iter()
        .flat_map(|item| &item.symbols)
        .collect::<Vec<_>>();
    let callable_ids = symbols
        .iter()
        .filter(|symbol| health_callable(symbol.kind) && !ignored_symbols.contains(&symbol.id))
        .map(|symbol| symbol.id.clone())
        .collect::<HashSet<_>>();
    let mut fan_in_targets = HashMap::<String, HashSet<String>>::new();
    let mut fan_out_targets = HashMap::<String, HashSet<String>>::new();
    for relation in &relations {
        if relation.kind == RelationKind::Call
            && callable_ids.contains(&relation.source_id)
            && callable_ids.contains(&relation.target_id)
        {
            fan_out_targets
                .entry(relation.source_id.clone())
                .or_default()
                .insert(relation.target_id.clone());
            fan_in_targets
                .entry(relation.target_id.clone())
                .or_default()
                .insert(relation.source_id.clone());
        }
    }
    for (entity, value) in fan_in_targets
        .into_iter()
        .map(|(entity, callers)| (entity, callers.len()))
        .filter(|(_, value)| *value >= settings.fan_in_max)
    {
        findings.push(finding(
            "fan_in",
            health_severity(settings, "fan_in", Severity::Warning),
            format!("High fan-in for {entity}"),
            "Many analyzed entities depend on this target, increasing its blast radius.",
            value as f64,
            settings.fan_in_max as f64,
            vec![entity],
            Vec::new(),
        ));
    }
    for (entity, value) in fan_out_targets
        .into_iter()
        .map(|(entity, targets)| (entity, targets.len()))
        .filter(|(_, value)| *value >= settings.fan_out_max)
    {
        findings.push(finding(
            "fan_out",
            health_severity(settings, "fan_out", Severity::Warning),
            format!("High fan-out for {entity}"),
            "This entity depends on many analyzed targets and may be overly coupled.",
            value as f64,
            settings.fan_out_max as f64,
            vec![entity],
            Vec::new(),
        ));
    }
    let mut god_modules_checked = 0_usize;
    for item in parsed
        .iter()
        .filter(|item| !ignored_files.contains(&item.file.id))
    {
        let members = item
            .symbols
            .iter()
            .filter(|symbol| health_callable(symbol.kind) && !ignored_symbols.contains(&symbol.id))
            .map(|symbol| symbol.id.as_str())
            .collect::<HashSet<_>>();
        if members.len() < 2 {
            continue;
        }
        god_modules_checked += 1;
        let external_targets = relations
            .iter()
            .filter(|relation| {
                relation.kind == RelationKind::Call
                    && members.contains(relation.source_id.as_str())
                    && !members.contains(relation.target_id.as_str())
            })
            .map(|relation| relation.target_id.as_str())
            .collect::<HashSet<_>>();
        let violation = if members.len() >= settings.god_module_method_count_max {
            Some((
                members.len() as f64,
                settings.god_module_method_count_max as f64,
                "callable count",
            ))
        } else if item.file.lines >= settings.god_module_loc_max {
            Some((
                f64::from(item.file.lines),
                f64::from(settings.god_module_loc_max),
                "source lines",
            ))
        } else if external_targets.len() >= settings.god_module_fan_out_max {
            Some((
                external_targets.len() as f64,
                settings.god_module_fan_out_max as f64,
                "aggregate fan-out",
            ))
        } else {
            None
        };
        if let Some((measured, threshold, metric)) = violation {
            findings.push(finding(
                "god_module",
                health_severity(settings, "god_module", Severity::Warning),
                format!("{} exceeds god-module criteria", item.file.path),
                &format!("The module exceeds the configured {metric} threshold."),
                measured,
                threshold,
                vec![item.file.id.clone()],
                evidence_for(item, &item.file.id),
            ));
        }
    }
    let mut cohesion_components_checked = 0_usize;
    for component in components {
        if ignored_components.contains(&component.id) {
            continue;
        }
        let members = component
            .file_ids
            .iter()
            .chain(&component.symbol_ids)
            .collect::<HashSet<_>>();
        let internal = relations
            .iter()
            .filter(|relation| {
                relation.kind != RelationKind::Contains
                    && members.contains(&relation.source_id)
                    && members.contains(&relation.target_id)
            })
            .count();
        let external = relations
            .iter()
            .filter(|relation| {
                relation.kind != RelationKind::Contains
                    && (members.contains(&relation.source_id)
                        ^ members.contains(&relation.target_id))
            })
            .count();
        if internal + external > 0 {
            cohesion_components_checked += 1;
            let cohesion = internal as f64 / (internal + external) as f64;
            if cohesion <= settings.cohesion_low {
                findings.push(finding(
                    "component_cohesion",
                    health_severity(settings, "component_cohesion", Severity::Info),
                    format!("{} has weak measured cohesion", component.name),
                    "Few static relationships connect the files assigned to this component.",
                    cohesion,
                    settings.cohesion_low,
                    vec![component.id.clone()],
                    component.evidence_ids.clone(),
                ));
            }
        }
    }

    let class_symbols = symbols
        .iter()
        .copied()
        .filter(|symbol| {
            matches!(
                symbol.kind,
                SymbolKind::Class | SymbolKind::Interface | SymbolKind::Trait | SymbolKind::Struct
            ) && !ignored_symbols.contains(&symbol.id)
        })
        .collect::<Vec<_>>();
    let mut god_classes_checked = 0_usize;
    for class in &class_symbols {
        let members = symbols
            .iter()
            .filter(|symbol| {
                symbol.parent_id.as_deref() == Some(class.id.as_str())
                    && health_callable(symbol.kind)
                    && !ignored_symbols.contains(&symbol.id)
            })
            .map(|symbol| symbol.id.as_str())
            .collect::<HashSet<_>>();
        if members.len() < 2 {
            continue;
        }
        god_classes_checked += 1;
        let fan_out = relations
            .iter()
            .filter(|relation| {
                relation.kind == RelationKind::Call
                    && members.contains(relation.source_id.as_str())
                    && !members.contains(relation.target_id.as_str())
            })
            .map(|relation| relation.target_id.as_str())
            .collect::<HashSet<_>>()
            .len();
        let class_lines = class.span.end_line.saturating_sub(class.span.start_line);
        let violation = if members.len() >= settings.god_class_method_count_max {
            Some((
                members.len() as f64,
                settings.god_class_method_count_max as f64,
                "method count",
            ))
        } else if class_lines >= settings.god_class_loc_max {
            Some((
                f64::from(class_lines),
                f64::from(settings.god_class_loc_max),
                "source lines",
            ))
        } else if fan_out >= settings.god_class_fan_out_max {
            Some((
                fan_out as f64,
                settings.god_class_fan_out_max as f64,
                "aggregate fan-out",
            ))
        } else {
            None
        };
        if let Some((measured, threshold, metric)) = violation {
            findings.push(finding(
                "god_class",
                health_severity(settings, "god_class", Severity::Warning),
                format!("{} exceeds god-class criteria", class.qualified_name),
                &format!("The class exceeds the configured {metric} threshold."),
                measured,
                threshold,
                vec![class.id.clone()],
                parsed
                    .iter()
                    .flat_map(|file| evidence_for(file, &class.id))
                    .collect(),
            ));
        }
    }

    let inheritance_depths = inheritance_depths(&relations);
    for (entity, depth) in &inheritance_depths {
        if eligible_entities.contains(entity) && *depth >= settings.inheritance_depth_max {
            findings.push(finding(
                "inheritance_depth",
                health_severity(settings, "inheritance_depth", Severity::Warning),
                format!("Deep inheritance hierarchy for {entity}"),
                "The semantic type hierarchy reaches or exceeds the configured depth.",
                *depth as f64,
                settings.inheritance_depth_max as f64,
                vec![entity.clone()],
                Vec::new(),
            ));
        }
    }

    let package_edges = relations
        .iter()
        .filter(|relation| relation.kind == RelationKind::PackageDependency)
        .collect::<Vec<_>>();
    let package_ids = symbols
        .iter()
        .filter(|symbol| symbol.kind == SymbolKind::Package)
        .filter(|symbol| !ignored_symbols.contains(&symbol.id))
        .map(|symbol| symbol.id.clone())
        .collect::<HashSet<_>>();
    let mut coupled_packages = HashSet::new();
    for package in &package_ids {
        let ce = package_edges
            .iter()
            .filter(|edge| edge.source_id == *package)
            .map(|edge| edge.target_id.as_str())
            .collect::<HashSet<_>>()
            .len();
        let ca = package_edges
            .iter()
            .filter(|edge| edge.target_id == *package)
            .map(|edge| edge.source_id.as_str())
            .collect::<HashSet<_>>()
            .len();
        if ce + ca == 0 {
            continue;
        }
        coupled_packages.insert(package.clone());
        let instability = ce as f64 / (ce + ca) as f64;
        if instability >= settings.instability_high && ca > 0 {
            findings.push(finding(
                "package_instability",
                health_severity(settings, "package_instability", Severity::Warning),
                format!("Unstable depended-upon package {package}"),
                "Martin instability I = Ce / (Ca + Ce) is high although other packages depend on this package.",
                instability,
                settings.instability_high,
                vec![package.clone()],
                Vec::new(),
            ));
        }
    }

    let lsp_evidence = parsed
        .iter()
        .flat_map(|file| &file.evidence)
        .filter(|evidence| {
            evidence.provenance == Provenance::LanguageServer && {
                let message = evidence.summary.to_ascii_lowercase();
                message.contains("unused")
                    || message.contains("dead code")
                    || message.contains("unreachable")
            }
        })
        .collect::<Vec<_>>();
    for evidence in &lsp_evidence {
        findings.push(finding(
            "unused_code",
            health_severity(settings, "unused_code", Severity::Warning),
            format!("Unused code diagnostic at {}", evidence.path),
            &evidence.summary,
            1.0,
            0.0,
            vec![evidence.entity_id.clone()],
            vec![evidence.id.clone()],
        ));
    }

    let package_graph = package_ids
        .iter()
        .map(|package| {
            let targets = package_edges
                .iter()
                .filter(|edge| edge.source_id == *package)
                .filter(|edge| package_ids.contains(&edge.target_id))
                .map(|edge| edge.target_id.clone())
                .collect::<Vec<_>>();
            (package.clone(), targets)
        })
        .collect::<HashMap<_, _>>();
    let cycles = dependency_cycles(&package_graph);
    for cycle in cycles {
        findings.push(finding(
            "circular_dependencies",
            health_severity(settings, "circular_dependencies", Severity::Critical),
            "Circular package dependency".to_owned(),
            "The package import graph contains a dependency cycle.",
            cycle.len() as f64,
            0.0,
            cycle,
            Vec::new(),
        ));
    }
    let entity_paths = parsed
        .iter()
        .flat_map(|file| {
            std::iter::once((file.file.id.as_str(), file.file.path.as_str())).chain(
                file.symbols
                    .iter()
                    .map(|symbol| (symbol.id.as_str(), symbol.path.as_str())),
            )
        })
        .collect::<HashMap<_, _>>();
    let entity_names = parsed
        .iter()
        .flat_map(|file| {
            file.symbols
                .iter()
                .map(|symbol| (symbol.id.as_str(), symbol.qualified_name.as_str()))
        })
        .collect::<HashMap<_, _>>();
    findings.retain(|finding| {
        !finding.entity_ids.iter().any(|entity| {
            ignored_components.contains(entity)
                || entity_paths
                    .get(entity.as_str())
                    .is_some_and(|path| policy.ignores(path))
                || entity_names
                    .get(entity.as_str())
                    .is_some_and(|name| policy.ignores(name))
        })
    });
    let mut entity_locations = HashMap::<String, Vec<SourceLocation>>::new();
    let mut entity_evidence = HashMap::<String, Vec<String>>::new();
    for item in parsed {
        entity_locations.insert(
            item.file.id.clone(),
            vec![SourceLocation {
                path: item.file.path.clone(),
                span: SourceSpan {
                    start_line: 1,
                    start_column: 1,
                    end_line: item.file.lines.max(1),
                    end_column: 1,
                },
            }],
        );
        for symbol in &item.symbols {
            entity_locations.insert(
                symbol.id.clone(),
                vec![SourceLocation {
                    path: symbol.path.clone(),
                    span: symbol.span.clone(),
                }],
            );
        }
        for evidence in &item.evidence {
            entity_evidence
                .entry(evidence.entity_id.clone())
                .or_default()
                .push(evidence.id.clone());
        }
    }
    for component in components {
        let locations = component
            .symbol_ids
            .iter()
            .chain(&component.file_ids)
            .filter_map(|id| entity_locations.get(id))
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        entity_locations.insert(component.id.clone(), locations);
        entity_evidence.insert(component.id.clone(), component.evidence_ids.clone());
    }
    for finding in &mut findings {
        finding.source_spans = finding
            .entity_ids
            .iter()
            .filter_map(|id| entity_locations.get(id))
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        finding.evidence_ids.extend(
            finding
                .entity_ids
                .iter()
                .filter_map(|id| entity_evidence.get(id))
                .flatten()
                .cloned(),
        );
        finding.evidence_ids.sort();
        finding.evidence_ids.dedup();
    }
    findings.sort_by(|left, right| {
        severity_rank(right.severity)
            .cmp(&severity_rank(left.severity))
            .then(left.id.cmp(&right.id))
    });
    let denominators = BTreeMap::from([
        (
            "function_size",
            symbols
                .iter()
                .filter(|symbol| {
                    health_function_size(symbol).is_some() && !ignored_symbols.contains(&symbol.id)
                })
                .count(),
        ),
        ("fan_in", callable_ids.len()),
        ("fan_out", callable_ids.len()),
        ("god_class", god_classes_checked),
        ("god_module", god_modules_checked),
        ("component_cohesion", cohesion_components_checked),
        ("circular_dependencies", package_ids.len()),
        (
            "inheritance_depth",
            inheritance_depths
                .keys()
                .filter(|entity| eligible_entities.contains(*entity))
                .count(),
        ),
        ("package_instability", coupled_packages.len()),
        (
            "unused_code",
            symbols
                .iter()
                .filter(|symbol| {
                    matches!(
                        symbol.kind,
                        SymbolKind::Method
                            | SymbolKind::Function
                            | SymbolKind::Variable
                            | SymbolKind::Field
                    ) && !ignored_symbols.contains(&symbol.id)
                })
                .count(),
        ),
    ]);
    let check_scores = denominators
        .iter()
        .map(|(check, denominator)| {
            let finding_count = findings
                .iter()
                .filter(|finding| finding.check == *check)
                .count();
            HealthCheckScore {
                check: (*check).to_owned(),
                formula_version: 1,
                score: if *denominator == 0 {
                    1.0
                } else {
                    (1.0 - finding_count as f64 / *denominator as f64).clamp(0.0, 1.0)
                },
                weight: *denominator as f64
                    * settings.check_weights.get(*check).copied().unwrap_or(1.0),
                total_entities_checked: *denominator,
                finding_count,
            }
        })
        .collect::<Vec<_>>();
    let total_weight = check_scores.iter().map(|score| score.weight).sum::<f64>();
    let overall_score = if total_weight == 0.0 {
        1.0
    } else {
        check_scores
            .iter()
            .map(|score| score.score * score.weight)
            .sum::<f64>()
            / total_weight
    };
    let mut degraded_checks = BTreeSet::new();
    let has_lsp_symbols = symbols
        .iter()
        .any(|symbol| symbol.provenances.contains(&Provenance::LanguageServer));
    if !has_lsp_symbols
        || diagnostics
            .iter()
            .any(|diagnostic| diagnostic.source == "lsp-launch-policy")
    {
        degraded_checks.insert("inheritance_depth:lsp_unavailable".to_owned());
        degraded_checks.insert("unused_code:lsp_unavailable".to_owned());
    }
    if diagnostics.iter().any(|diagnostic| {
        diagnostic.source == "lsp-capability"
            && (diagnostic.message.contains("type hierarchy")
                || diagnostic.message.contains("implementation hierarchy"))
    }) {
        degraded_checks.insert("inheritance_depth:lsp_capability_unavailable".to_owned());
    }
    HealthReport {
        schema_version: SCHEMA_VERSION,
        snapshot_id: snapshot_id.clone(),
        overall_score,
        aggregation_formula:
            "sum(check_score * total_entities_checked * configured_check_weight) / sum(total_entities_checked * configured_check_weight)".to_owned(),
        check_scores,
        degraded_checks: degraded_checks.into_iter().collect(),
        findings,
    }
}

fn health_callable(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Method | SymbolKind::Function | SymbolKind::Constructor
    )
}

fn health_function_size(symbol: &Symbol) -> Option<u32> {
    if !health_callable(symbol.kind) {
        return None;
    }
    let size = symbol.span.end_line.saturating_sub(symbol.span.start_line);
    (size > 0).then_some(size)
}

fn finding(
    check: &str,
    severity: Severity,
    title: String,
    explanation: &str,
    measured_value: f64,
    threshold: f64,
    entity_ids: Vec<String>,
    evidence_ids: Vec<String>,
) -> HealthFinding {
    HealthFinding {
        id: stable_id("finding", &[check, &entity_ids.join(",")]),
        check: check.to_owned(),
        formula_version: 1,
        severity,
        title,
        explanation: explanation.to_owned(),
        measured_value,
        threshold,
        entity_ids,
        source_spans: Vec::new(),
        evidence_ids,
    }
}

fn health_severity(settings: &HealthSettings, check: &str, default: Severity) -> Severity {
    settings
        .check_severities
        .get(check)
        .copied()
        .unwrap_or(default)
}

fn inheritance_depths(relations: &[&Relation]) -> HashMap<String, usize> {
    let parents = relations
        .iter()
        .filter(|relation| relation.kind == RelationKind::Inherits)
        .fold(
            HashMap::<String, Vec<String>>::new(),
            |mut parents, relation| {
                parents
                    .entry(relation.source_id.clone())
                    .or_default()
                    .push(relation.target_id.clone());
                parents.entry(relation.target_id.clone()).or_default();
                parents
            },
        );
    fn depth(
        node: &str,
        parents: &HashMap<String, Vec<String>>,
        visiting: &mut HashSet<String>,
        cache: &mut HashMap<String, usize>,
    ) -> usize {
        if let Some(depth) = cache.get(node) {
            return *depth;
        }
        if !visiting.insert(node.to_owned()) {
            return 0;
        }
        let value = parents.get(node).map_or(0, |items| {
            items
                .iter()
                .map(|parent| 1 + depth(parent, parents, visiting, cache))
                .max()
                .unwrap_or_default()
        });
        visiting.remove(node);
        cache.insert(node.to_owned(), value);
        value
    }
    let mut cache = HashMap::new();
    for node in parents.keys() {
        depth(node, &parents, &mut HashSet::new(), &mut cache);
    }
    cache
}

fn evidence_for(item: &ParsedFile, entity_id: &str) -> Vec<String> {
    item.evidence
        .iter()
        .filter(|evidence| evidence.entity_id == entity_id)
        .map(|evidence| evidence.id.clone())
        .collect()
}

fn dependency_cycles(graph: &HashMap<String, Vec<String>>) -> Vec<Vec<String>> {
    let mut cycles = Vec::new();
    for start in graph.keys() {
        let mut stack = vec![(start.clone(), vec![start.clone()])];
        while let Some((node, path)) = stack.pop() {
            if path.len() > graph.len().min(12) {
                continue;
            }
            for next in graph.get(&node).into_iter().flatten() {
                if next == start && path.len() > 1 {
                    let mut cycle = path.clone();
                    cycle.push(start.clone());
                    if !cycles
                        .iter()
                        .any(|existing: &Vec<String>| same_cycle(existing, &cycle))
                    {
                        cycles.push(cycle);
                    }
                } else if !path.contains(next) {
                    let mut extended = path.clone();
                    extended.push(next.clone());
                    stack.push((next.clone(), extended));
                }
            }
        }
    }
    cycles
}

fn same_cycle(left: &[String], right: &[String]) -> bool {
    let left = left
        .iter()
        .take(left.len().saturating_sub(1))
        .collect::<HashSet<_>>();
    let right = right
        .iter()
        .take(right.len().saturating_sub(1))
        .collect::<HashSet<_>>();
    left == right
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Info => 0,
        Severity::Warning => 1,
        Severity::Critical => 2,
    }
}

fn component_name(paths: &[&str]) -> String {
    let Some(path) = paths.first() else {
        return "Root".to_owned();
    };
    if paths.len() > 1 {
        let mut areas = BTreeMap::<String, usize>::new();
        for path in paths {
            *areas.entry(architecture_area(path).to_owned()).or_default() += 1;
        }
        let mut ranked = areas.into_iter().collect::<Vec<_>>();
        ranked.sort_by(|(left_name, left_count), (right_name, right_count)| {
            right_count.cmp(left_count).then(left_name.cmp(right_name))
        });
        if let Some((primary, primary_count)) = ranked.first() {
            let secondary = ranked.get(1).filter(|(_, count)| {
                *count * 4 >= *primary_count || *primary_count * 5 < paths.len() * 3
            });
            return secondary.map_or_else(
                || primary.clone(),
                |(secondary, _)| format!("{primary} + {secondary}"),
            );
        }
    }
    let parts = Path::new(path)
        .components()
        .take(3)
        .map(|part| humanize_component_segment(&part.as_os_str().to_string_lossy()))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.is_empty() {
        "Root".to_owned()
    } else {
        parts.join(" / ")
    }
}

fn architecture_area(path: &str) -> &'static str {
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    if normalized.starts_with("server/controllers/") {
        "Backend Controllers"
    } else if normalized.starts_with("server/routes/") {
        "HTTP Routes"
    } else if normalized.starts_with("server/services/") {
        "Backend Services"
    } else if normalized.starts_with("server/middleware/") {
        "Request Middleware"
    } else if normalized.starts_with("server/tests/") {
        "Backend Tests"
    } else if normalized.starts_with("server/scripts/") {
        "Operations Scripts"
    } else if normalized.starts_with("server/utills/") || normalized.starts_with("server/utils/") {
        "Backend Utilities"
    } else if normalized.starts_with("server/") {
        "Backend Runtime"
    } else if normalized.starts_with("app/_zustand/") {
        "Client State"
    } else if normalized.starts_with("app/api/") {
        "Web API"
    } else if normalized.starts_with("app/(dashboard)/admin/") {
        "Admin UI"
    } else if normalized.starts_with("app/") {
        "Storefront Pages"
    } else if normalized.starts_with("components/") {
        "UI Components"
    } else if normalized.starts_with("hooks/") {
        "Client Hooks"
    } else if normalized.starts_with("lib/") {
        "Client Services"
    } else if normalized.starts_with("utils/") {
        "Shared Utilities"
    } else if normalized.starts_with("types/") || normalized.starts_with("typings.") {
        "Shared Types"
    } else if normalized.starts_with("helpers/") {
        "Helpers"
    } else if normalized.contains("config.") {
        "Project Configuration"
    } else {
        "Application Core"
    }
}

fn humanize_component_segment(segment: &str) -> String {
    let segment = segment.trim_matches(['(', ')', '[', ']', '{', '}']).trim();
    let segment = Path::new(segment)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(segment);
    let words = segment
        .split(['_', '-', '.', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        })
        .collect::<Vec<_>>();
    if words.is_empty() {
        segment.to_owned()
    } else {
        words.join(" ")
    }
}

fn component_evidence(
    components: &[Component],
    files: &[archpilot_core::FileRecord],
    snapshot_id: &SnapshotId,
) -> Vec<EvidenceRef> {
    let paths = files
        .iter()
        .map(|file| (&file.id, &file.path))
        .collect::<HashMap<_, _>>();
    components
        .iter()
        .map(|component| EvidenceRef {
            id: component.evidence_ids[0].clone(),
            entity_id: component.id.clone(),
            path: component
                .file_ids
                .first()
                .and_then(|id| paths.get(id))
                .map_or_else(String::new, |path| (*path).clone()),
            span: None,
            relation_path: component.file_ids.clone(),
            provenance: Provenance::Graph,
            snapshot_id: snapshot_id.clone(),
            summary: format!(
                "Leiden component containing {} files",
                component.file_ids.len()
            ),
        })
        .collect()
}

fn build_manifest(
    root: &Path,
    snapshot: &RepositorySnapshot,
    options: &AnalysisOptions,
    lsp_versions: BTreeMap<String, String>,
) -> Result<KnowledgeManifest> {
    let mut files = snapshot
        .files
        .iter()
        .map(|file| {
            let metadata = fs::metadata(root.join(&file.path)).ok();
            let modified_ns = metadata
                .as_ref()
                .and_then(|value| value.modified().ok())
                .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                .map(|value| value.as_nanos());
            (
                file.path.clone(),
                FileFingerprint {
                    content_hash: file.content_hash.clone(),
                    size_bytes: file.size_bytes,
                    modified_ns,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    for excluded in &snapshot.file_coverage.not_analyzed_files {
        let path = root.join(&excluded.path);
        let metadata = fs::metadata(&path).ok();
        let size_bytes = metadata.as_ref().map_or(0, fs::Metadata::len);
        let modified_ns = metadata
            .and_then(|value| value.modified().ok())
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map(|value| value.as_nanos());
        files.insert(
            excluded.path.clone(),
            FileFingerprint {
                content_hash: stable_id(
                    "excluded-source",
                    &[
                        &excluded.path,
                        &excluded.reason,
                        &size_bytes.to_string(),
                        &modified_ns.unwrap_or_default().to_string(),
                    ],
                ),
                size_bytes,
                modified_ns,
            },
        );
    }
    Ok(KnowledgeManifest {
        schema_version: SCHEMA_VERSION,
        archpilot_version: env!("CARGO_PKG_VERSION").to_owned(),
        repository_id: snapshot.repository_id.clone(),
        snapshot_id: snapshot.id.clone(),
        root: snapshot.root.clone(),
        git_head: read_git_head(root),
        dirty_digest: None,
        config_hash: options.configuration_hash(),
        parser_versions: BTreeMap::from([("tree-sitter".to_owned(), "0.25".to_owned())]),
        lsp_versions,
        generated_at: snapshot.generated_at,
        files,
    })
}

fn repository_id(root: &Path) -> String {
    stable_id("repository", &[&root.to_string_lossy()])
}

fn relative_string(root: &Path, path: &Path) -> Result<String> {
    path.strip_prefix(root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .map_err(|_| AnalysisError::InvalidPath(path.to_path_buf()))
}

fn read_git_head(root: &Path) -> Option<String> {
    let head = fs::read_to_string(root.join(".git/HEAD")).ok()?;
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref: ") {
        return fs::read_to_string(root.join(".git").join(reference))
            .ok()
            .map(|value| value.trim().to_owned());
    }
    (!head.is_empty()).then(|| head.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_configuration_hash_covers_reuse_affecting_policy() {
        let baseline = AnalysisOptions::default();
        let mut full = baseline.clone();
        full.full = true;
        assert_eq!(
            baseline.configuration_hash(),
            full.configuration_hash(),
            "full refresh is an execution choice, not a semantic cache policy"
        );
        let mut size = baseline.clone();
        size.max_file_bytes += 1;
        assert_ne!(baseline.configuration_hash(), size.configuration_hash());
        let mut unsafe_lsp = baseline.clone();
        unsafe_lsp.allow_unsandboxed_lsp = true;
        assert_ne!(
            baseline.configuration_hash(),
            unsafe_lsp.configuration_hash()
        );
    }

    #[test]
    fn semantic_edge_weights_accumulate_for_leiden_input() {
        let mut graph = Graph::<String, f64, Undirected>::new_undirected();
        let left = graph.add_node("left".to_owned());
        let right = graph.add_node("right".to_owned());
        add_weighted_graph_edge(&mut graph, left, right, 2.0);
        add_weighted_graph_edge(&mut graph, left, right, 3.5);
        let edge = graph.find_edge(left, right).unwrap();
        assert_eq!(graph.edge_weight(edge), Some(&5.5));
    }

    #[test]
    fn leiden_partitions_semantic_symbols_instead_of_only_files() {
        let snapshot_id = "snapshot".to_owned();
        let mut parsed = [
            (
                "hub.rs",
                b"pub fn alpha() {}\npub fn beta() {}\n".as_slice(),
            ),
            ("a.rs", b"pub fn a_side() {}\n".as_slice()),
            ("b.rs", b"pub fn b_side() {}\n".as_slice()),
        ]
        .into_iter()
        .map(|(path, source)| parse_file(path, Language::Rust, source, &snapshot_id))
        .collect::<Vec<_>>();
        let symbol_id = |name: &str| {
            parsed
                .iter()
                .flat_map(|file| &file.symbols)
                .find(|symbol| symbol.name == name)
                .unwrap()
                .id
                .clone()
        };
        let alpha = symbol_id("alpha");
        let beta = symbol_id("beta");
        let a_side = symbol_id("a_side");
        let b_side = symbol_id("b_side");
        for (source, target) in [(&alpha, &a_side), (&beta, &b_side)] {
            parsed[0].relations.push(Relation {
                id: stable_id("fixture-relation", &[source, target]),
                source_id: source.clone(),
                target_id: target.clone(),
                kind: RelationKind::Call,
                description: None,
                weight: 100.0,
                evidence_ids: Vec::new(),
                source_edge_ids: Vec::new(),
                provenance: Provenance::LanguageServer,
                locations: Vec::new(),
                call_sites: Vec::new(),
                provenances: vec![Provenance::LanguageServer],
                confidence: 1.0,
                degraded: false,
                degradation_reason: None,
            });
        }
        let mut diagnostics = Vec::new();
        let components = cluster_components(&parsed, &snapshot_id, &mut diagnostics);
        let repeated = cluster_components(&parsed, &snapshot_id, &mut Vec::new());
        assert_eq!(
            components
                .iter()
                .map(|component| (&component.id, &component.symbol_ids))
                .collect::<Vec<_>>(),
            repeated
                .iter()
                .map(|component| (&component.id, &component.symbol_ids))
                .collect::<Vec<_>>(),
            "seeded multilevel clustering must be deterministic"
        );
        let alpha_component = components
            .iter()
            .find(|component| component.symbol_ids.contains(&alpha))
            .unwrap();
        let beta_component = components
            .iter()
            .find(|component| component.symbol_ids.contains(&beta))
            .unwrap();
        assert_ne!(alpha_component.id, beta_component.id);
        assert_eq!(
            alpha_component
                .file_ids
                .iter()
                .filter(|file| *file == &parsed[0].file.id)
                .count(),
            1
        );
        assert!(beta_component.file_ids.contains(&parsed[0].file.id));
        assert!(
            component_lineage_members(alpha_component)
                .iter()
                .all(|member| !component_lineage_members(beta_component).contains(member)),
            "a shared physical file must not create a false semantic lineage overlap"
        );
    }

    #[test]
    fn cluster_scoring_reports_non_singleton_coverage_exactly() {
        let candidate = score_candidate(
            4,
            vec![
                vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
                vec!["orphan".to_owned()],
            ],
        );
        assert_eq!(candidate.groups, vec![vec!["a", "b", "c"]]);
        assert_eq!(candidate.coverage, 0.75);
    }

    #[test]
    fn lineage_matching_maximizes_total_member_overlap_globally() {
        let set = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<HashSet<_>>()
        };
        let current = [
            set(&[
                "xa1", "xa2", "xa3", "xa4", "xa5", "ya1", "ya2", "ya3", "ya4",
            ]),
            set(&["xb1", "xb2", "xb3", "xb4"]),
        ];
        let previous = [
            set(&[
                "xa1", "xa2", "xa3", "xa4", "xa5", "xb1", "xb2", "xb3", "xb4",
            ]),
            set(&["ya1", "ya2", "ya3", "ya4"]),
        ];
        assert_eq!(
            maximum_overlap_matching(&current, &previous),
            vec![(0, 1), (1, 0)],
            "greedy would retain only five members; global matching retains eight"
        );
    }

    #[test]
    fn class_level_maps_members_to_their_semantic_parent() {
        let snapshot_id = "snapshot".to_owned();
        let mut parsed = parse_file(
            "service.rs",
            Language::Rust,
            b"struct Service;\nimpl Service { fn run(&self) {} }\n",
            &snapshot_id,
        );
        let service_id = parsed
            .symbols
            .iter()
            .find(|symbol| symbol.name == "Service")
            .expect("struct")
            .id
            .clone();
        parsed
            .symbols
            .iter_mut()
            .find(|symbol| symbol.name == "run")
            .expect("method")
            .parent_id = Some(service_id);
        let symbols = parsed
            .symbols
            .iter()
            .filter(|symbol| clusterable_symbol_kind(symbol.kind))
            .map(|symbol| (symbol.id.clone(), symbol))
            .collect::<HashMap<_, _>>();
        let run = parsed
            .symbols
            .iter()
            .find(|symbol| symbol.name == "run")
            .expect("method");
        let owners = class_level_owners(std::slice::from_ref(&run.id), &symbols);
        let owner = symbols
            .get(owners.get(&run.id).expect("owner"))
            .expect("symbol");
        assert!(class_owner_kind(owner.kind));
        assert_ne!(owner.id, run.id);
    }

    #[test]
    fn semantic_transaction_commits_only_when_explicitly_completed() {
        let snapshot_id = "snapshot".to_owned();
        let mut parsed = vec![parse_file(
            "fixture.rs",
            Language::Rust,
            b"pub fn fixture() {}\n",
            &snapshot_id,
        )];
        let original_symbols = parsed[0].symbols.len();
        {
            let mut transaction = SemanticTransaction::new(&mut parsed);
            transaction.staged_mut()[0].symbols.clear();
        }
        assert_eq!(parsed[0].symbols.len(), original_symbols);

        let mut transaction = SemanticTransaction::new(&mut parsed);
        transaction.staged_mut()[0].symbols.clear();
        transaction.commit();
        assert!(parsed[0].symbols.is_empty());
    }

    #[test]
    fn source_change_during_analysis_rejects_a_mixed_snapshot() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("service.rs");
        fs::write(&path, "pub fn before() {}\n").expect("initial source");
        let bytes = fs::read(&path).expect("source bytes");
        let parsed = parse_file("service.rs", Language::Rust, &bytes, &"snapshot".to_owned());
        fs::write(&path, "pub fn after() {}\n").expect("concurrent source edit");
        let error = verify_analyzed_sources_unchanged(temp.path(), &[parsed.file])
            .expect_err("mixed generation must fail");
        assert!(error.to_string().contains("source changed during analysis"));
    }

    #[test]
    fn file_coverage_records_excluded_source_files_and_reasons() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        fs::write(temp.path().join("oversized.py"), "x".repeat(128)).unwrap();
        let (snapshot, manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(
                &AnalysisOptions {
                    max_file_bytes: 32,
                    ..AnalysisOptions::default()
                },
                |_| {},
            )
            .unwrap();
        assert_eq!(snapshot.file_coverage.analyzed_files, ["main.rs"]);
        assert_eq!(snapshot.file_coverage.not_analyzed_files.len(), 1);
        assert_eq!(
            snapshot.file_coverage.not_analyzed_files[0].path,
            "oversized.py"
        );
        assert!(
            snapshot.file_coverage.not_analyzed_files[0]
                .reason
                .contains("analysis limit")
        );
        assert_eq!(manifest.files.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn generated_binary_and_symlink_sources_are_explicitly_excluded() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("main.rs"), "fn main() {}\n").unwrap();
        fs::write(
            temp.path().join("generated.rs"),
            "// @generated — do not edit this file\nfn generated() {}\n",
        )
        .unwrap();
        fs::write(temp.path().join("binary.rs"), [b'f', b'n', b' ', 0, b'x']).unwrap();
        fs::write(outside.path().join("escaped.rs"), "fn escaped() {}\n").unwrap();
        symlink(
            outside.path().join("escaped.rs"),
            temp.path().join("linked.rs"),
        )
        .unwrap();

        let (snapshot, manifest) = Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        assert_eq!(snapshot.file_coverage.analyzed_files, ["main.rs"]);
        let excluded = snapshot
            .file_coverage
            .not_analyzed_files
            .iter()
            .map(|file| (file.path.as_str(), file.reason.as_str()))
            .collect::<BTreeMap<_, _>>();
        assert!(excluded["generated.rs"].contains("generated-code"));
        assert!(excluded["binary.rs"].contains("binary content"));
        assert!(excluded["linked.rs"].contains("symbolic link"));
        assert_eq!(manifest.files.len(), 4);
        assert_eq!(
            crate::ArtifactStore::new(temp.path())
                .check_freshness(&manifest)
                .unwrap(),
            archpilot_core::Freshness::Fresh
        );
    }

    #[test]
    fn scans_real_spans_and_imports() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(
            temp.path().join("a.py"),
            "from b import run\n\nclass A:\n    def go(self):\n        return run() + run()\n",
        )
        .expect("write");
        fs::write(temp.path().join("b.py"), "def run():\n    return 1\n").expect("write");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (snapshot, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("analysis");
        let class = snapshot
            .symbols
            .iter()
            .find(|symbol| symbol.name == "A")
            .expect("class");
        assert_eq!(class.span.start_line, 3);
        assert!(
            snapshot
                .relations
                .iter()
                .any(|relation| relation.kind == RelationKind::Import)
        );
        assert!(
            snapshot
                .relations
                .iter()
                .any(|relation| relation.kind == RelationKind::Call)
        );
        assert!(
            snapshot
                .symbols
                .iter()
                .any(|symbol| symbol.kind == SymbolKind::Package)
        );
        assert!(
            snapshot
                .relations
                .iter()
                .any(|relation| relation.kind == RelationKind::PackageDependency)
        );
        let calls = snapshot
            .relations
            .iter()
            .filter(|relation| relation.kind == RelationKind::Call)
            .collect::<Vec<_>>();
        assert_eq!(
            calls.len(),
            1,
            "repeated call sites must share one graph edge"
        );
        assert_eq!(
            calls[0].evidence_ids.len(),
            2,
            "each call site must retain evidence"
        );
        assert_eq!(
            calls[0].call_sites.len(),
            2,
            "deduplication must retain every distinct call site"
        );
        assert_eq!(snapshot.graph_layers.len(), 6);
        assert_eq!(snapshot.graph_layers[0].level, GraphLevel::RawSymbol);
        let raw_nodes = snapshot.graph_layers[0]
            .node_ids
            .iter()
            .collect::<HashSet<_>>();
        assert!(snapshot.symbols.iter().all(|symbol| {
            raw_nodes.contains(&symbol.id) == clusterable_symbol_kind(symbol.kind)
        }));
    }

    #[test]
    fn unresolved_external_imports_create_evidence_backed_package_edges() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(
            temp.path().join("main.rs"),
            "use serde::Serialize;\nfn main() {}\n",
        )
        .expect("source");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (snapshot, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("analysis");
        let external = snapshot
            .symbols
            .iter()
            .find(|symbol| symbol.kind == SymbolKind::Package && symbol.qualified_name == "serde")
            .expect("external package");
        let dependency = snapshot
            .relations
            .iter()
            .find(|relation| {
                relation.kind == RelationKind::PackageDependency
                    && relation.target_id == external.id
            })
            .expect("package dependency");
        assert!(!dependency.locations.is_empty());
        assert!(!dependency.evidence_ids.is_empty());
        assert!(dependency.provenances.contains(&Provenance::TreeSitter));
        assert!(dependency.provenances.contains(&Provenance::Graph));
        assert!(dependency.degraded);
        assert!(dependency.degradation_reason.is_some());
        assert!(snapshot.relations.iter().any(|relation| {
            relation.kind == RelationKind::Import
                && relation.target_id == external.id
                && relation.source_edge_ids.is_empty()
        }));
    }

    #[test]
    fn refresh_matches_component_ids_by_member_overlap() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("service.rs"), "pub fn run() {}\n").expect("write");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("initial analysis");
        fs::write(
            temp.path().join("service.rs"),
            "pub fn run() {}\npub fn stop() {}\n",
        )
        .expect("edit");
        let (after, _) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .expect("refresh");
        let stable = after
            .components
            .iter()
            .find(|component| component.id == before.components[0].id)
            .expect("overlap-matched component");
        assert_eq!(before.components[0].id, stable.id);
        assert_eq!(
            stable.lineage.previous_component_id,
            Some(before.components[0].id.clone())
        );
        assert!(stable.lineage.overlap_score > 0.0);
    }

    #[test]
    fn line_shift_preserves_component_identity_by_semantic_member_translation() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("service.rs"), "pub fn run() {}\n").expect("write");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("initial analysis");
        fs::write(
            temp.path().join("service.rs"),
            "// inserted documentation\n\npub fn run() {}\n",
        )
        .expect("line shift");
        let (after, _) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .expect("refresh");
        let matched = after
            .components
            .iter()
            .find(|component| component.id == before.components[0].id)
            .expect("stable component");
        assert_eq!(
            matched.lineage.previous_component_id.as_deref(),
            Some(before.components[0].id.as_str())
        );
        assert!(matched.lineage.overlap_score > 0.0);
    }

    #[test]
    fn incremental_refresh_reuses_unchanged_file_parse_results() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("stable.rs"), "pub fn stable() {}\n").expect("write");
        fs::write(temp.path().join("changed.rs"), "pub fn before() {}\n").expect("write");
        let analyzer = Analyzer::new(temp.path()).expect("analyzer");
        let (mut before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .expect("initial analysis");
        before.diagnostics.push(AnalysisDiagnostic {
            language: Some(Language::Rust),
            path: Some("stable.rs".to_owned()),
            severity: Severity::Warning,
            message: "unchanged document diagnostic".to_owned(),
            source: "lsp-diagnostic:fixture".to_owned(),
        });
        fs::write(temp.path().join("changed.rs"), "pub fn after() {}\n").expect("edit");
        let (after, _) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .expect("refresh");
        assert!(after.diagnostics.iter().any(|diagnostic| {
            diagnostic.source == "incremental-cache"
                && diagnostic.message.contains("reused 1 unchanged files")
                && diagnostic
                    .message
                    .contains("reparsed 1 changed/dependent files")
        }));
        let before_stable = before
            .files
            .iter()
            .find(|file| file.path == "stable.rs")
            .unwrap();
        let after_stable = after
            .files
            .iter()
            .find(|file| file.path == "stable.rs")
            .unwrap();
        assert_eq!(before_stable.content_hash, after_stable.content_hash);
        assert!(after.diagnostics.iter().any(|diagnostic| {
            diagnostic.path.as_deref() == Some("stable.rs")
                && diagnostic.message == "unchanged document diagnostic"
        }));
    }

    #[test]
    fn unchanged_incremental_refresh_preserves_semantic_analyzer_versions() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("stable.rs"), "pub fn stable() {}\n").unwrap();
        let analyzer = Analyzer::new(temp.path()).unwrap();
        let (mut before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        before
            .lsp_versions
            .insert("rust-analyzer".to_owned(), "pinned-fixture".to_owned());
        before.diagnostics.push(AnalysisDiagnostic {
            language: Some(Language::Rust),
            path: Some("stable.rs".to_owned()),
            severity: Severity::Warning,
            message: "fixture semantic diagnostic".to_owned(),
            source: "lsp-diagnostic:fixture".to_owned(),
        });
        let (after, manifest) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .unwrap();
        assert_eq!(after.lsp_versions, before.lsp_versions);
        assert_eq!(manifest.lsp_versions, before.lsp_versions);
        assert!(after.diagnostics.iter().any(|diagnostic| {
            diagnostic.source == "lsp-diagnostic:fixture"
                && diagnostic.message == "fixture semantic diagnostic"
        }));
        fs::remove_file(temp.path().join("stable.rs")).unwrap();
        let (without_rust, without_rust_manifest) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&after), |_| {})
            .unwrap();
        assert!(without_rust.lsp_versions.is_empty());
        assert!(without_rust_manifest.lsp_versions.is_empty());
    }

    #[test]
    fn incremental_refresh_reclusters_only_the_touched_component_region() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("alpha")).unwrap();
        fs::create_dir_all(temp.path().join("beta")).unwrap();
        fs::write(temp.path().join("alpha/stable.rs"), "pub fn stable() {}\n").unwrap();
        fs::write(temp.path().join("beta/changed.rs"), "pub fn before() {}\n").unwrap();
        let analyzer = Analyzer::new(temp.path()).unwrap();
        let (before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        assert_eq!(before.components.len(), 2);
        let stable_component = before
            .components
            .iter()
            .find(|component| {
                component.file_ids.iter().any(|id| {
                    before
                        .files
                        .iter()
                        .any(|file| file.id == *id && file.path == "alpha/stable.rs")
                })
            })
            .unwrap()
            .id
            .clone();
        fs::write(temp.path().join("beta/changed.rs"), "pub fn after() {}\n").unwrap();
        let (after, _) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .unwrap();
        assert!(after.diagnostics.iter().any(|diagnostic| {
            diagnostic.source == "incremental-clustering"
                && diagnostic.message.contains("reclustered 1 files")
                && diagnostic
                    .message
                    .contains("reused 1 unaffected components")
        }));
        assert!(after.components.iter().any(|component| {
            component.id == stable_component
                && component
                    .lineage
                    .events
                    .contains(&ClusterLineageEvent::Stable)
        }));
    }

    #[test]
    fn incremental_refresh_invalidates_reverse_dependency_region() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(
            temp.path().join("caller.py"),
            "from target import run\ndef call(): return run()\n",
        )
        .unwrap();
        fs::write(temp.path().join("target.py"), "def run(): return 1\n").unwrap();
        let analyzer = Analyzer::new(temp.path()).unwrap();
        let (before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        fs::write(temp.path().join("target.py"), "def run(): return 2\n").unwrap();
        let (after, _) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .unwrap();
        assert!(after.diagnostics.iter().any(|diagnostic| {
            diagnostic.source == "incremental-cache"
                && diagnostic
                    .message
                    .contains("invalidated a 2-file dependency region")
        }));
    }

    #[test]
    fn incremental_refresh_detects_rename_and_delete_with_component_lineage() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("old")).unwrap();
        fs::write(
            temp.path().join("old/service.rs"),
            "pub fn preserved() -> u8 { 1 }\n",
        )
        .unwrap();
        fs::write(temp.path().join("deleted.rs"), "pub fn removed() {}\n").unwrap();
        let analyzer = Analyzer::new(temp.path()).unwrap();
        let (before, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let old_file = before
            .files
            .iter()
            .find(|file| file.path == "old/service.rs")
            .unwrap();
        let old_component = before
            .components
            .iter()
            .find(|component| component.file_ids.contains(&old_file.id))
            .unwrap()
            .id
            .clone();

        fs::rename(temp.path().join("old"), temp.path().join("new")).unwrap();
        fs::remove_file(temp.path().join("deleted.rs")).unwrap();
        let (after, _) = analyzer
            .analyze_with_previous(&AnalysisOptions::default(), Some(&before), |_| {})
            .unwrap();
        assert!(after.files.iter().all(|file| file.path != "deleted.rs"));
        assert!(after.files.iter().all(|file| file.path != "old/service.rs"));
        let new_file = after
            .files
            .iter()
            .find(|file| file.path == "new/service.rs")
            .unwrap();
        let new_component = after
            .components
            .iter()
            .find(|component| component.file_ids.contains(&new_file.id))
            .unwrap();
        assert_eq!(new_component.id, old_component);
        assert_eq!(
            new_component.lineage.previous_component_id.as_deref(),
            Some(old_component.as_str())
        );
        assert!(new_component.lineage.overlap_score > 0.0);
        assert!(!new_component.lineage.added_members.contains(&new_file.id));
        assert!(!new_component.lineage.removed_members.contains(&old_file.id));
    }

    #[test]
    fn analysis_never_changes_repository_sources() {
        let temp = tempfile::tempdir().expect("tempdir");
        let source = temp.path().join("readonly.py");
        let content = b"def preserved():\n    return 42\n";
        fs::write(&source, content).expect("write");
        let before = blake3::hash(&fs::read(&source).unwrap());
        Analyzer::new(temp.path())
            .unwrap()
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let after = blake3::hash(&fs::read(&source).unwrap());
        assert_eq!(before, after);
    }

    #[test]
    fn health_thresholds_and_healthignore_are_applied() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("ignored.py"),
            "def oversized():\n    value = 1\n    return value\n",
        )
        .unwrap();
        fs::write(
            temp.path().join(".archpilot-health.toml"),
            "function_size_max = 2\ncheck_severities = { function_size = \"critical\" }\n",
        )
        .unwrap();
        let analyzer = Analyzer::new(temp.path()).unwrap();
        let (before_ignore, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        assert!(
            before_ignore
                .health
                .findings
                .iter()
                .any(|finding| finding.check == "function_size")
        );
        assert!(
            before_ignore
                .health
                .findings
                .iter()
                .filter(|finding| finding.check == "function_size")
                .all(|finding| {
                    finding.severity == Severity::Critical
                        && !finding.source_spans.is_empty()
                        && !finding.evidence_ids.is_empty()
                })
        );
        assert_eq!(
            before_ignore
                .health
                .check_scores
                .iter()
                .find(|score| score.check == "function_size")
                .unwrap()
                .total_entities_checked,
            1,
            "function-size denominator must count callable entities only"
        );
        fs::write(temp.path().join(".healthignore"), "ignored.py\n").unwrap();
        let (after_ignore, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        assert!(
            after_ignore
                .health
                .findings
                .iter()
                .all(|finding| finding.check != "function_size")
        );
        assert_eq!(
            after_ignore
                .health
                .check_scores
                .iter()
                .find(|score| score.check == "function_size")
                .unwrap()
                .total_entities_checked,
            0,
            "ignored callables must not remain in the denominator"
        );
    }

    #[test]
    fn health_defaults_exclude_test_and_fixture_code_from_denominators() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("tests")).unwrap();
        fs::write(
            temp.path().join("tests/oversized.py"),
            "def oversized():\n    value = 1\n    return value\n",
        )
        .unwrap();
        fs::write(
            temp.path().join(".archpilot-health.toml"),
            "function_size_max = 2\n",
        )
        .unwrap();
        let analyzer = Analyzer::new(temp.path()).unwrap();
        let (snapshot, _) = analyzer
            .analyze(&AnalysisOptions::default(), |_| {})
            .unwrap();
        let score = snapshot
            .health
            .check_scores
            .iter()
            .find(|score| score.check == "function_size")
            .unwrap();
        assert_eq!(score.total_entities_checked, 0);
        assert_eq!(score.finding_count, 0);
    }

    #[test]
    fn god_module_health_uses_configured_module_metrics() {
        let temp = tempfile::tempdir().unwrap();
        let snapshot_id = "snapshot".to_owned();
        let parsed = parse_file(
            "service.py",
            Language::Python,
            b"def first():\n    return 1\n\ndef second():\n    return 2\n",
            &snapshot_id,
        );
        let (mut policy, diagnostics) = HealthPolicy::load(temp.path());
        policy.settings.god_module_method_count_max = 2;
        policy.settings.god_module_loc_max = u32::MAX;
        policy.settings.god_module_fan_out_max = usize::MAX;
        let report = evaluate_health(&[parsed], &[], &snapshot_id, &policy, &diagnostics);
        let score = report
            .check_scores
            .iter()
            .find(|score| score.check == "god_module")
            .unwrap();
        assert_eq!(score.total_entities_checked, 1);
        assert_eq!(score.finding_count, 1);
        let finding = report
            .findings
            .iter()
            .find(|finding| finding.check == "god_module")
            .unwrap();
        assert_eq!(finding.measured_value, 2.0);
        assert_eq!(finding.threshold, 2.0);
        assert!(finding.explanation.contains("callable count"));
        assert!(
            report
                .check_scores
                .iter()
                .all(|score| !matches!(score.check.as_str(), "file_size" | "god_component"))
        );
    }

    #[test]
    fn lsp_unused_diagnostic_is_a_symbol_grounded_health_finding() {
        let temp = tempfile::tempdir().unwrap();
        let snapshot_id = "snapshot".to_owned();
        let mut parsed = parse_file(
            "unused.rs",
            Language::Rust,
            b"fn unused() {}\n",
            &snapshot_id,
        );
        let symbol_id = parsed.symbols[0].id.clone();
        let evidence_id = stable_id("diagnostic", &[&symbol_id, "unused"]);
        parsed.evidence.push(EvidenceRef {
            id: evidence_id.clone(),
            entity_id: symbol_id.clone(),
            path: "unused.rs".to_owned(),
            span: Some(parsed.symbols[0].span.clone()),
            relation_path: Vec::new(),
            provenance: Provenance::LanguageServer,
            snapshot_id: snapshot_id.clone(),
            summary: "unused-code LSP diagnostic: symbol can be removed".to_owned(),
        });
        let (policy, diagnostics) = HealthPolicy::load(temp.path());
        let report = evaluate_health(&[parsed], &[], &snapshot_id, &policy, &diagnostics);
        let finding = report
            .findings
            .iter()
            .find(|finding| finding.check == "unused_code")
            .expect("unused-code finding");
        assert_eq!(finding.entity_ids, vec![symbol_id]);
        assert!(finding.evidence_ids.contains(&evidence_id));
        assert!(!finding.source_spans.is_empty());
    }

    #[test]
    fn coupling_health_uses_only_callable_call_graph_edges() {
        let temp = tempfile::tempdir().unwrap();
        let snapshot_id = "snapshot".to_owned();
        let mut parsed = parse_file(
            "calls.rs",
            Language::Rust,
            b"fn caller() { callee(); }\nfn callee() {}\n",
            &snapshot_id,
        );
        let caller = parsed
            .symbols
            .iter()
            .find(|symbol| symbol.name == "caller")
            .unwrap()
            .id
            .clone();
        let callee = parsed
            .symbols
            .iter()
            .find(|symbol| symbol.name == "callee")
            .unwrap()
            .id
            .clone();
        parsed.relations = vec![
            Relation {
                id: stable_id("relation", &[&caller, &callee, "call"]),
                source_id: caller.clone(),
                target_id: callee.clone(),
                kind: RelationKind::Call,
                description: None,
                weight: 3.0,
                evidence_ids: Vec::new(),
                source_edge_ids: Vec::new(),
                provenance: Provenance::LanguageServer,
                locations: Vec::new(),
                call_sites: Vec::new(),
                provenances: vec![Provenance::LanguageServer],
                confidence: 1.0,
                degraded: false,
                degradation_reason: None,
            },
            Relation {
                id: stable_id("relation", &[&caller, &parsed.file.id, "import"]),
                source_id: caller.clone(),
                target_id: parsed.file.id.clone(),
                kind: RelationKind::Import,
                description: None,
                weight: 2.0,
                evidence_ids: Vec::new(),
                source_edge_ids: Vec::new(),
                provenance: Provenance::TreeSitter,
                locations: Vec::new(),
                call_sites: Vec::new(),
                provenances: vec![Provenance::TreeSitter],
                confidence: 0.8,
                degraded: false,
                degradation_reason: None,
            },
        ];
        let (mut policy, diagnostics) = HealthPolicy::load(temp.path());
        policy.settings.fan_in_max = 1;
        policy.settings.fan_out_max = 1;
        let mut components =
            cluster_components(std::slice::from_ref(&parsed), &snapshot_id, &mut Vec::new());
        let report = evaluate_health(
            std::slice::from_ref(&parsed),
            &components,
            &snapshot_id,
            &policy,
            &diagnostics,
        );
        for check in ["fan_in", "fan_out"] {
            let score = report
                .check_scores
                .iter()
                .find(|score| score.check == check)
                .unwrap();
            assert_eq!(score.total_entities_checked, 2);
            assert_eq!(score.finding_count, 1);
            let finding = report
                .findings
                .iter()
                .find(|finding| finding.check == check)
                .unwrap();
            assert_eq!(finding.measured_value, 1.0);
        }
        let measured_components = report
            .check_scores
            .iter()
            .find(|score| score.check == "component_cohesion")
            .unwrap()
            .total_entities_checked;
        let mut isolated = components[0].clone();
        isolated.id = "isolated-component".to_owned();
        isolated.file_ids.clear();
        isolated.symbol_ids.clear();
        components.push(isolated);
        let with_isolated = evaluate_health(
            std::slice::from_ref(&parsed),
            &components,
            &snapshot_id,
            &policy,
            &diagnostics,
        );
        assert_eq!(
            with_isolated
                .check_scores
                .iter()
                .find(|score| score.check == "component_cohesion")
                .unwrap()
                .total_entities_checked,
            measured_components,
            "components without dependency relations do not have a defined cohesion denominator"
        );
    }

    #[test]
    fn circular_dependency_health_uses_the_package_import_graph() {
        let temp = tempfile::tempdir().unwrap();
        let snapshot_id = "snapshot".to_owned();
        let mut parsed = vec![
            parse_file(
                "alpha/a.rs",
                Language::Rust,
                b"fn alpha() {}\n",
                &snapshot_id,
            ),
            parse_file("beta/b.rs", Language::Rust, b"fn beta() {}\n", &snapshot_id),
        ];
        let alpha_file = parsed[0].file.id.clone();
        let beta_file = parsed[1].file.id.clone();
        let import_relation = |source: &str, target: &str| Relation {
            id: stable_id("relation", &[source, target, "import"]),
            source_id: source.to_owned(),
            target_id: target.to_owned(),
            kind: RelationKind::Import,
            description: None,
            weight: 2.0,
            evidence_ids: Vec::new(),
            source_edge_ids: Vec::new(),
            provenance: Provenance::TreeSitter,
            locations: Vec::new(),
            call_sites: Vec::new(),
            provenances: vec![Provenance::TreeSitter],
            confidence: 0.8,
            degraded: false,
            degradation_reason: None,
        };
        parsed[0]
            .relations
            .push(import_relation(&alpha_file, &beta_file));
        parsed[1]
            .relations
            .push(import_relation(&beta_file, &alpha_file));
        add_package_graph(&mut parsed, &snapshot_id);
        let (policy, diagnostics) = HealthPolicy::load(temp.path());
        let report = evaluate_health(&parsed, &[], &snapshot_id, &policy, &diagnostics);
        let score = report
            .check_scores
            .iter()
            .find(|score| score.check == "circular_dependencies")
            .unwrap();
        assert_eq!(score.total_entities_checked, 2);
        assert_eq!(score.finding_count, 1);
        let finding = report
            .findings
            .iter()
            .find(|finding| finding.check == "circular_dependencies")
            .unwrap();
        assert_eq!(finding.entity_ids.len(), 3);
        assert_eq!(finding.entity_ids.first(), finding.entity_ids.last());
        assert!(finding.entity_ids.iter().all(|id| {
            parsed
                .iter()
                .flat_map(|file| &file.symbols)
                .any(|symbol| symbol.kind == SymbolKind::Package && symbol.id == *id)
        }));
    }
}

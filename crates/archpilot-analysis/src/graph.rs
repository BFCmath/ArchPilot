use std::collections::{HashMap, HashSet, VecDeque};

use archpilot_core::{
    BlastRadiusReport, Confidence, EntityId, ImpactItem, ImpactLevel, ImpactReport,
    RepositorySnapshot, SCHEMA_VERSION,
};

#[derive(Clone)]
pub struct KnowledgeGraph<'a> {
    snapshot: &'a RepositorySnapshot,
    forward: HashMap<&'a str, Vec<&'a str>>,
    reverse: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> KnowledgeGraph<'a> {
    #[must_use]
    pub fn new(snapshot: &'a RepositorySnapshot) -> Self {
        let mut forward = HashMap::<&str, Vec<&str>>::new();
        let mut reverse = HashMap::<&str, Vec<&str>>::new();
        for relation in &snapshot.relations {
            forward
                .entry(&relation.source_id)
                .or_default()
                .push(&relation.target_id);
            reverse
                .entry(&relation.target_id)
                .or_default()
                .push(&relation.source_id);
        }
        for component in &snapshot.components {
            for target in &component.dependencies {
                forward.entry(&component.id).or_default().push(target);
                reverse.entry(target).or_default().push(&component.id);
            }
        }
        for edges in forward.values_mut().chain(reverse.values_mut()) {
            edges.sort_unstable();
            edges.dedup();
        }
        Self {
            snapshot,
            forward,
            reverse,
        }
    }

    #[must_use]
    pub fn resolve_entity(&self, query: &str) -> Vec<EntityId> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        // 1. Direct ID match
        let id_matches = self
            .entities()
            .filter(|(id, _, _)| id.to_lowercase() == query)
            .map(|(id, _, _)| id.to_owned())
            .collect::<Vec<_>>();
        if !id_matches.is_empty() {
            return id_matches;
        }

        // 2. Exact file path or exact symbol/component name match
        let exact = self
            .entities()
            .filter(|(id, name, path)| {
                if id.starts_with("file-") {
                    path.to_lowercase() == query
                        || name.to_lowercase() == query
                        || path
                            .to_lowercase()
                            .rsplit('/')
                            .next()
                            .is_some_and(|base| base == query || base.split('.').next() == Some(&query))
                } else {
                    name.to_lowercase() == query
                }
            })
            .map(|(id, _, _)| id.to_owned())
            .collect::<Vec<_>>();
        if !exact.is_empty() {
            return exact;
        }

        // 3. Fallback partial match
        self.entities()
            .filter(|(_, name, path)| {
                name.to_lowercase().contains(&query) || path.to_lowercase().contains(&query)
            })
            .map(|(id, _, _)| id.to_owned())
            .take(20)
            .collect()
    }

    #[must_use]
    pub fn label(&self, id: &str) -> String {
        self.entities()
            .find(|(candidate, _, _)| *candidate == id)
            .map_or_else(
                || id.to_owned(),
                |(_, name, path)| {
                    if path.is_empty() || name == path {
                        name.to_owned()
                    } else {
                        format!("{name} ({path})")
                    }
                },
            )
    }

    fn entities(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.snapshot
            .components
            .iter()
            .map(|item| (item.id.as_str(), item.name.as_str(), ""))
            .chain(
                self.snapshot
                    .files
                    .iter()
                    .map(|item| (item.id.as_str(), item.path.as_str(), item.path.as_str())),
            )
            .chain(self.snapshot.symbols.iter().map(|item| {
                (
                    item.id.as_str(),
                    item.qualified_name.as_str(),
                    item.path.as_str(),
                )
            }))
            .chain(
                self.snapshot
                    .health
                    .findings
                    .iter()
                    .map(|item| (item.id.as_str(), item.title.as_str(), "")),
            )
    }

    fn paths(
        &self,
        start: &str,
        reverse: bool,
        max_depth: usize,
        max_results: usize,
    ) -> Vec<Vec<EntityId>> {
        let adjacency = if reverse {
            &self.reverse
        } else {
            &self.forward
        };
        let mut queue = VecDeque::from([(start.to_owned(), vec![start.to_owned()])]);
        let mut shortest = HashMap::<String, usize>::from([(start.to_owned(), 0)]);
        let mut results = Vec::new();
        while let Some((node, path)) = queue.pop_front() {
            if path.len() > max_depth + 1 || results.len() >= max_results {
                continue;
            }
            for next in adjacency.get(node.as_str()).into_iter().flatten() {
                if results.len() >= max_results {
                    break;
                }
                if path.iter().any(|part| part == next) {
                    continue;
                }
                let depth = path.len();
                if shortest.get(*next).is_some_and(|seen| *seen < depth) {
                    continue;
                }
                shortest.insert((*next).to_owned(), depth);
                let mut extended = path.clone();
                extended.push((*next).to_owned());
                results.push(extended.clone());
                queue.push_back(((*next).to_owned(), extended));
            }
        }
        results
    }

    fn cycles(&self, start: &str, max_depth: usize) -> Vec<Vec<EntityId>> {
        let mut cycles = Vec::new();
        let mut queue = VecDeque::from([(start.to_owned(), vec![start.to_owned()])]);
        let mut expansions = 0usize;
        while let Some((node, path)) = queue.pop_front() {
            if cycles.len() >= 20 || expansions >= 10_000 {
                break;
            }
            expansions += 1;
            if path.len() > max_depth {
                continue;
            }
            for next in self.forward.get(node.as_str()).into_iter().flatten() {
                if *next == start && path.len() > 1 {
                    let mut cycle = path.clone();
                    cycle.push(start.to_owned());
                    cycles.push(cycle);
                } else if !path.iter().any(|part| part == next) {
                    let mut extended = path.clone();
                    extended.push((*next).to_owned());
                    queue.push_back(((*next).to_owned(), extended));
                }
            }
        }
        cycles
    }

    fn evidence_for_path(&self, path: &[EntityId]) -> Vec<String> {
        let pairs = path.windows(2).collect::<Vec<_>>();
        self.snapshot
            .relations
            .iter()
            .filter(|relation| {
                pairs
                    .iter()
                    .any(|pair| relation.source_id == pair[0] && relation.target_id == pair[1])
            })
            .flat_map(|relation| relation.evidence_ids.clone())
            .chain(
                self.snapshot
                    .evidence
                    .iter()
                    .filter(|evidence| path.contains(&evidence.entity_id))
                    .map(|evidence| evidence.id.clone()),
            )
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    }
}

#[must_use]
pub fn analyze_blast_radius(
    snapshot: &RepositorySnapshot,
    query: &str,
) -> Option<BlastRadiusReport> {
    let graph = KnowledgeGraph::new(snapshot);
    let targets = graph.resolve_entity(query);
    let target = targets.first()?.clone();
    let dependency_paths = graph.paths(&target, false, 4, 100);
    let dependent_paths = graph.paths(&target, true, 4, 100);
    let dependencies = direct_targets(&dependency_paths);
    let dependents = direct_targets(&dependent_paths);
    let mut transitive_paths = dependency_paths;
    transitive_paths.extend(dependent_paths);
    let cycles = graph.cycles(&target, 10);
    let evidence_ids = transitive_paths
        .iter()
        .flat_map(|path| graph.evidence_for_path(path))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let validation_areas = validation_areas(snapshot, &target, &dependents);
    Some(BlastRadiusReport {
        schema_version: SCHEMA_VERSION,
        snapshot_id: snapshot.id.clone(),
        target_id: target,
        dependencies,
        dependents,
        transitive_paths,
        cycles,
        validation_areas,
        evidence_ids,
        confidence: if targets.len() == 1 {
            Confidence::HIGH
        } else {
            Confidence::MEDIUM
        },
    })
}

#[must_use]
pub fn analyze_impact(snapshot: &RepositorySnapshot, intent: &str) -> ImpactReport {
    let graph = KnowledgeGraph::new(snapshot);
    let terms = terms(intent);
    let mut scored = graph
        .entities()
        .filter_map(|(id, name, path)| {
            let haystack = format!("{} {}", name.to_lowercase(), path.to_lowercase());
            let score = terms
                .iter()
                .filter(|term| haystack.contains(term.as_str()))
                .count();
            (score > 0).then(|| (id.to_owned(), score))
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
    let max_score = scored.first().map_or(0, |(_, score)| *score);
    let seeds = scored
        .into_iter()
        .filter(|(_, score)| *score == max_score)
        .take(8)
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    analyze_impact_from_seeds(snapshot, intent, &seeds, max_score)
}

/// Calculates impact from entity IDs selected by an intent interpreter.
///
/// The caller is expected to validate that every seed belongs to the snapshot. The graph
/// traversal and every emitted relationship remain deterministic and evidence-backed.
#[must_use]
pub fn analyze_impact_from_seeds(
    snapshot: &RepositorySnapshot,
    intent: &str,
    seeds: &[EntityId],
    match_score: usize,
) -> ImpactReport {
    let graph = KnowledgeGraph::new(snapshot);
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for seed in seeds {
        seen.insert(seed.clone());
        let evidence = graph.evidence_for_path(std::slice::from_ref(seed));
        items.push(ImpactItem {
            entity_id: seed.clone(),
            level: ImpactLevel::Direct,
            rationale: "The repository entity directly matches terms in the requested change."
                .to_owned(),
            graph_paths: vec![vec![seed.clone()]],
            evidence_ids: evidence,
        });
        for path in graph
            .paths(seed, true, 2, 30)
            .into_iter()
            .chain(graph.paths(seed, false, 2, 30))
        {
            let Some(target) = path.last() else {
                continue;
            };
            if !seen.insert(target.clone()) {
                continue;
            }
            items.push(ImpactItem {
                entity_id: target.clone(),
                level: if path.len() == 2 {
                    ImpactLevel::Probable
                } else {
                    ImpactLevel::Indirect
                },
                rationale: if path.len() == 2 {
                    "A concrete one-hop static relationship connects this entity to a direct match."
                        .to_owned()
                } else {
                    "A bounded transitive static path connects this entity to a direct match."
                        .to_owned()
                },
                evidence_ids: graph.evidence_for_path(&path),
                graph_paths: vec![path],
            });
        }
    }
    let evidence_ids = items
        .iter()
        .flat_map(|item| item.evidence_ids.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let affected = items
        .iter()
        .map(|item| item.entity_id.as_str())
        .collect::<HashSet<_>>();
    let risks = snapshot
        .health
        .findings
        .iter()
        .filter(|finding| {
            finding
                .entity_ids
                .iter()
                .any(|entity| affected.contains(entity.as_str()))
        })
        .map(|finding| finding.id.clone())
        .collect();
    let has_seeds = !seeds.is_empty();
    ImpactReport {
        schema_version: SCHEMA_VERSION,
        snapshot_id: snapshot.id.clone(),
        intent: intent.to_owned(),
        interpretation: if has_seeds {
            format!(
                "Grounded {} repository entities from the change intent and analyzed graph relationships.",
                seeds.len()
            )
        } else {
            "No repository entity could be grounded from the supplied change intent.".to_owned()
        },
        items,
        risks,
        unknowns: if has_seeds {
            vec![
                "Runtime behavior and external integrations are not proven by static analysis."
                    .to_owned(),
            ]
        } else {
            vec!["Insufficient repository evidence to identify a direct impact target.".to_owned()]
        },
        confidence: if has_seeds && match_score > 1 {
            Confidence::HIGH
        } else if has_seeds {
            Confidence::MEDIUM
        } else {
            Confidence::LOW
        },
        evidence_ids,
    }
}

fn direct_targets(paths: &[Vec<EntityId>]) -> Vec<EntityId> {
    let mut result = paths
        .iter()
        .filter(|path| path.len() == 2)
        .filter_map(|path| path.last().cloned())
        .collect::<Vec<_>>();
    result.sort();
    result.dedup();
    result
}

fn validation_areas(
    snapshot: &RepositorySnapshot,
    target: &str,
    dependents: &[EntityId],
) -> Vec<String> {
    let mut areas = snapshot
        .files
        .iter()
        .filter(|file| {
            let lower = file.path.to_lowercase();
            (lower.contains("test") || lower.contains("spec"))
                && dependents.iter().any(|dependent| {
                    snapshot
                        .symbols
                        .iter()
                        .find(|symbol| symbol.id == *dependent)
                        .is_some_and(|symbol| lower.contains(&symbol.name.to_lowercase()))
                })
        })
        .map(|file| file.path.clone())
        .take(20)
        .collect::<Vec<_>>();
    if areas.is_empty() {
        areas.push(format!(
            "Validate callers and contracts connected to {target}."
        ));
    }
    areas
}

fn terms(input: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "what", "happens", "when", "add", "adding", "change", "changing", "feature", "with",
        "from", "into", "this", "that", "would", "could", "should", "login",
    ];
    let mut result = input
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .map(str::to_lowercase)
        .filter(|term| term.len() > 2 && !STOP.contains(&term.as_str()))
        .collect::<Vec<_>>();
    result.sort();
    result.dedup();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use archpilot_core::{Component, HealthReport, RepositorySnapshot};
    use chrono::Utc;

    fn empty_snapshot() -> RepositorySnapshot {
        RepositorySnapshot {
            schema_version: SCHEMA_VERSION,
            id: "snapshot".to_owned(),
            repository_id: "repo".to_owned(),
            root: "/repo".to_owned(),
            generated_at: Utc::now(),
            file_coverage: Default::default(),
            files: Vec::new(),
            symbols: Vec::new(),
            relations: Vec::new(),
            components: Vec::new(),
            graph_layers: Vec::new(),
            abstraction: None,
            lsp_versions: Default::default(),
            evidence: Vec::new(),
            diagnostics: Vec::new(),
            health: HealthReport {
                schema_version: SCHEMA_VERSION,
                snapshot_id: "snapshot".to_owned(),
                overall_score: 1.0,
                aggregation_formula:
                    "sum(check_score * total_entities_checked) / sum(total_entities_checked)"
                        .to_owned(),
                check_scores: Vec::new(),
                degraded_checks: Vec::new(),
                findings: Vec::new(),
            },
        }
    }

    #[test]
    fn resolve_entity_prioritizes_exact_paths_and_direct_ids() {
        let mut snapshot = empty_snapshot();
        snapshot.files.push(archpilot_core::FileRecord {
            id: "file-session-provider".to_owned(),
            path: "utils/SessionProvider.tsx".to_owned(),
            language: archpilot_core::Language::TypeScript,
            content_hash: "hash1".to_owned(),
            size_bytes: 100,
            lines: 20,
            parse_errors: 0,
        });
        snapshot.components.push(Component {
            id: "package-utils".to_owned(),
            name: "utils".to_owned(),
            responsibility: "Utility module".to_owned(),
            symbol_ids: Vec::new(),
            file_ids: vec!["file-session-provider".to_owned()],
            dependencies: Vec::new(),
            dependents: Vec::new(),
            evidence_ids: Vec::new(),
            source_cluster_ids: Vec::new(),
            api_surfaces: Vec::new(),
            lineage: Default::default(),
        });
        let graph = KnowledgeGraph::new(&snapshot);

        // 1. Direct ID resolution
        assert_eq!(graph.resolve_entity("file-session-provider"), vec!["file-session-provider"]);

        // 2. Exact file path resolution (should return file, NOT package)
        assert_eq!(graph.resolve_entity("utils/SessionProvider.tsx"), vec!["file-session-provider"]);
    }

    #[test]
    fn impact_never_fabricates_a_seed() {
        let report = analyze_impact(&empty_snapshot(), "add oauth");
        assert!(report.items.is_empty());
        assert_eq!(report.confidence, Confidence::LOW);
        assert!(report.unknowns[0].contains("Insufficient"));
    }

    #[test]
    fn seeded_impact_uses_verified_entities_without_name_matching() {
        let mut snapshot = empty_snapshot();
        snapshot.components.push(Component {
            id: "component-checkout".to_owned(),
            name: "Checkout".to_owned(),
            responsibility: "Completes purchases".to_owned(),
            symbol_ids: Vec::new(),
            file_ids: Vec::new(),
            dependencies: Vec::new(),
            dependents: Vec::new(),
            evidence_ids: Vec::new(),
            source_cluster_ids: Vec::new(),
            api_surfaces: Vec::new(),
            lineage: Default::default(),
        });
        let report = analyze_impact_from_seeds(
            &snapshot,
            "add subscription billing",
            &["component-checkout".to_owned()],
            2,
        );
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].entity_id, "component-checkout");
        assert!(report.interpretation.contains("Grounded"));
    }

    #[test]
    fn dense_cyclic_graph_traversal_remains_bounded() {
        let mut snapshot = empty_snapshot();
        for index in 0..128 {
            snapshot.components.push(Component {
                id: format!("component-{index}"),
                name: format!("Component {index}"),
                responsibility: String::new(),
                symbol_ids: Vec::new(),
                file_ids: Vec::new(),
                dependencies: vec![
                    format!("component-{}", (index + 1) % 128),
                    format!("component-{}", (index + 17) % 128),
                    format!("component-{}", (index + 63) % 128),
                ],
                dependents: Vec::new(),
                evidence_ids: Vec::new(),
                source_cluster_ids: Vec::new(),
                api_surfaces: Vec::new(),
                lineage: Default::default(),
            });
        }
        let report = analyze_blast_radius(&snapshot, "Component 0").expect("resolved component");
        assert!(report.transitive_paths.len() <= 200);
        assert!(!report.cycles.is_empty());
    }
}

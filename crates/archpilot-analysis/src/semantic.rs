use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use archpilot_core::{
    AnalysisDiagnostic, EvidenceRef, Language, Provenance, Relation, RelationKind, Severity,
    SourceLocation, SourceSpan, Symbol, SymbolKind, stable_id,
};
use async_trait::async_trait;
use serde_json::Value;
use url::Url;

use crate::adapters::{EdgeStrategy, LanguageAdapter, Readiness};
use crate::lsp::{LspClient, LspDiagnostic, LspError};
use crate::parser::ParsedFile;
use crate::symbol_table::{SemanticSymbolCandidate, SymbolTable};

#[async_trait]
pub trait SemanticLsp: Send + Sync {
    async fn did_open(&self, path: &Path, language_id: &str, text: &str) -> Result<(), LspError>;
    async fn did_close(&self, path: &Path) -> Result<(), LspError>;
    async fn document_symbols(&self, path: &Path) -> Result<Vec<Value>, LspError>;
    async fn definition(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError>;
    async fn references(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError>;
    async fn implementations(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError>;
    async fn prepare_call_hierarchy(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError>;
    async fn outgoing_calls(&self, item: Value) -> Result<Vec<Value>, LspError>;
    async fn prepare_type_hierarchy(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError>;
    async fn type_hierarchy_supertypes(&self, item: Value) -> Result<Vec<Value>, LspError>;
    fn supports_pull_diagnostics(&self) -> bool {
        false
    }
    async fn pull_diagnostics(&self, _path: &Path) -> Result<Vec<LspDiagnostic>, LspError> {
        Ok(Vec::new())
    }
    async fn wait_for_diagnostics_quiescence(&self, idle: Duration, maximum: Duration);
    async fn diagnostics(&self) -> HashMap<String, Vec<LspDiagnostic>>;
}

#[async_trait]
impl SemanticLsp for LspClient {
    async fn did_open(&self, path: &Path, language_id: &str, text: &str) -> Result<(), LspError> {
        Self::did_open(self, path, language_id, text).await
    }

    async fn did_close(&self, path: &Path) -> Result<(), LspError> {
        Self::did_close(self, path).await
    }

    async fn document_symbols(&self, path: &Path) -> Result<Vec<Value>, LspError> {
        Self::document_symbols(self, path).await
    }

    async fn definition(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        Self::definition(self, path, line, character).await
    }

    async fn references(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        Self::references(self, path, line, character).await
    }

    async fn implementations(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        Self::implementations(self, path, line, character).await
    }

    async fn prepare_call_hierarchy(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        Self::prepare_call_hierarchy(self, path, line, character).await
    }

    async fn outgoing_calls(&self, item: Value) -> Result<Vec<Value>, LspError> {
        Self::outgoing_calls(self, item).await
    }

    async fn prepare_type_hierarchy(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<Value>, LspError> {
        Self::prepare_type_hierarchy(self, path, line, character).await
    }

    async fn type_hierarchy_supertypes(&self, item: Value) -> Result<Vec<Value>, LspError> {
        Self::type_hierarchy_supertypes(self, item).await
    }

    fn supports_pull_diagnostics(&self) -> bool {
        Self::supports_pull_diagnostics(self)
    }

    async fn pull_diagnostics(&self, path: &Path) -> Result<Vec<LspDiagnostic>, LspError> {
        Self::pull_diagnostics(self, path).await
    }

    async fn wait_for_diagnostics_quiescence(&self, idle: Duration, maximum: Duration) {
        Self::wait_for_diagnostics_quiescence(self, idle, maximum).await;
    }

    async fn diagnostics(&self) -> HashMap<String, Vec<LspDiagnostic>> {
        Self::diagnostics(self).await.into_iter().collect()
    }
}

#[derive(Debug, Default)]
pub struct SemanticEnrichment {
    pub symbols_discovered: usize,
    pub relations_discovered: usize,
    pub diagnostics: Vec<AnalysisDiagnostic>,
}

pub async fn enrich_language(
    client: &dyn SemanticLsp,
    adapter: &dyn LanguageAdapter,
    root: &Path,
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    affected_paths: Option<&HashSet<String>>,
) -> SemanticEnrichment {
    let mut result = SemanticEnrichment::default();
    let language = adapter.language();
    let file_indices = parsed
        .iter()
        .enumerate()
        .filter_map(|(index, file)| {
            (file.file.language == language
                && affected_paths.is_none_or(|paths| paths.contains(&file.file.path)))
            .then_some(index)
        })
        .collect::<Vec<_>>();
    if file_indices.is_empty() {
        return result;
    }

    if matches!(
        adapter.readiness(),
        Readiness::ProbeBeforeOpen | Readiness::ServerSignalAndProbe
    ) {
        let first = &parsed[file_indices[0]].file.path;
        if let Err(error) = client.document_symbols(&root.join(first)).await {
            result.diagnostics.push(lsp_failure(
                language,
                Some(first.clone()),
                "readiness documentSymbol probe",
                &error,
            ));
        }
    }

    let mut source_cache = HashMap::<String, String>::new();
    for file in parsed.iter() {
        let relative = file.file.path.clone();
        let absolute = root.join(&relative);
        match std::fs::read_to_string(&absolute) {
            Ok(text) => {
                source_cache.insert(relative, text);
            }
            Err(error) => result.diagnostics.push(AnalysisDiagnostic {
                language: Some(file.file.language),
                path: Some(relative),
                severity: Severity::Info,
                message: format!("source unavailable to LSP location conversion: {error}"),
                source: "lsp".to_owned(),
            }),
        }
    }
    for &index in &file_indices {
        let relative = parsed[index].file.path.clone();
        let absolute = root.join(&relative);
        let Some(text) = source_cache.get(&relative) else {
            continue;
        };
        if let Err(error) = client
            .did_open(&absolute, adapter.language_id(&absolute), text)
            .await
        {
            result
                .diagnostics
                .push(lsp_failure(language, Some(relative), "didOpen", &error));
        }
    }

    let mut table = SymbolTable::from_parsed(parsed);
    for &index in &file_indices {
        let relative = parsed[index].file.path.clone();
        let absolute = root.join(&relative);
        match client.document_symbols(&absolute).await {
            Ok(symbols) => {
                let mut candidates = Vec::new();
                flatten_document_symbols(
                    adapter,
                    &relative,
                    source_cache.get(&relative).map_or("", String::as_str),
                    &symbols,
                    &mut Vec::new(),
                    &mut candidates,
                );
                for candidate in candidates {
                    table.register_lsp(parsed, candidate);
                    result.symbols_discovered += 1;
                }
            }
            Err(error) => result.diagnostics.push(lsp_failure(
                language,
                Some(relative),
                "documentSymbol",
                &error,
            )),
        }
    }
    table.reconcile_lsp_parents(parsed, language);

    add_containment_relations(parsed, language, snapshot_id, &mut result);

    match adapter.edge_strategy() {
        EdgeStrategy::References => {
            build_reference_edges(
                client,
                adapter,
                root,
                parsed,
                snapshot_id,
                &table,
                &source_cache,
                &mut result,
            )
            .await;
        }
        EdgeStrategy::Definitions => {
            build_definition_edges(
                client,
                adapter,
                root,
                parsed,
                snapshot_id,
                &table,
                &source_cache,
                &mut result,
            )
            .await;
        }
    }
    build_call_hierarchy_edges(
        client,
        adapter,
        root,
        parsed,
        snapshot_id,
        &table,
        &source_cache,
        &mut result,
    )
    .await;
    build_implementation_edges(
        client,
        adapter,
        root,
        parsed,
        snapshot_id,
        &table,
        &source_cache,
        &mut result,
    )
    .await;
    if adapter.supports_hierarchy() {
        build_hierarchy_edges(
            client,
            adapter,
            root,
            parsed,
            snapshot_id,
            &table,
            &source_cache,
            &mut result,
        )
        .await;
    }
    if let Some((idle, maximum)) = adapter.diagnostics_quiescence() {
        client.wait_for_diagnostics_quiescence(idle, maximum).await;
    }
    if client.supports_pull_diagnostics() {
        for &index in &file_indices {
            let relative = parsed[index].file.path.clone();
            if let Err(error) = client.pull_diagnostics(&root.join(&relative)).await {
                result.diagnostics.push(lsp_failure(
                    language,
                    Some(relative),
                    "textDocument/diagnostic",
                    &error,
                ));
            }
        }
    }
    collect_lsp_diagnostics(
        client,
        adapter,
        root,
        parsed,
        snapshot_id,
        &source_cache,
        &mut result,
    )
    .await;

    for &index in &file_indices {
        let _ = client.did_close(&root.join(&parsed[index].file.path)).await;
    }
    result
}

fn flatten_document_symbols(
    adapter: &dyn LanguageAdapter,
    path: &str,
    source: &str,
    values: &[Value],
    parents: &mut Vec<String>,
    output: &mut Vec<SemanticSymbolCandidate>,
) {
    for value in values {
        let Some(name) = value.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(kind) = value
            .get("kind")
            .and_then(Value::as_u64)
            .map(|kind| adapter.symbol_kind(kind as u32))
        else {
            continue;
        };
        let range = value
            .get("range")
            .or_else(|| value.pointer("/location/range"));
        let Some(span) = range.and_then(|range| lsp_range(range, source)) else {
            continue;
        };
        let selection_span = value
            .get("selectionRange")
            .and_then(|range| lsp_range(range, source))
            .unwrap_or_else(|| span.clone());
        let detail = value.get("detail").and_then(Value::as_str).unwrap_or("");
        let container = value.get("containerName").and_then(Value::as_str);
        let candidate_parents = if parents.is_empty() {
            container.map_or_else(Vec::new, container_parts)
        } else {
            parents.clone()
        };
        let qualified_name = container.filter(|_| parents.is_empty()).map_or_else(
            || adapter.normalize_qualified_name(Path::new(path), name, parents, detail),
            |container| adapter.normalize_container_qualified_name(container, name),
        );
        output.push(SemanticSymbolCandidate {
            path: path.to_owned(),
            language: adapter.language(),
            raw_name: name.to_owned(),
            qualified_name,
            kind,
            content_hash: content_hash_for_span(source, &span),
            span,
            selection_span,
            parent_chain: candidate_parents,
        });
        parents.push(name.to_owned());
        if let Some(children) = value.get("children").and_then(Value::as_array) {
            flatten_document_symbols(adapter, path, source, children, parents, output);
        }
        parents.pop();
    }
}

fn container_parts(container: &str) -> Vec<String> {
    container
        .replace("::", ".")
        .replace(['\\', '/', '$'], ".")
        .split('.')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn content_hash_for_span(source: &str, span: &SourceSpan) -> String {
    let start = source_byte_offset(source, span.start_line, span.start_column);
    let end = source_byte_offset(source, span.end_line, span.end_column).max(start);
    blake3::hash(source.as_bytes().get(start..end).unwrap_or_default())
        .to_hex()
        .to_string()
}

fn source_byte_offset(source: &str, line: u32, column: u32) -> usize {
    let mut line_start = 0usize;
    for _ in 1..line {
        let Some(newline) = source[line_start..].find('\n') else {
            return source.len();
        };
        line_start += newline + 1;
    }
    let raw_line = source[line_start..]
        .split_once('\n')
        .map_or(&source[line_start..], |(line, _)| line);
    let logical_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    let requested = column.saturating_sub(1) as usize;
    let requested = requested.min(logical_line.len());
    let safe_column = (0..=requested)
        .rev()
        .find(|offset| logical_line.is_char_boundary(*offset))
        .unwrap_or_default();
    line_start + safe_column
}

async fn build_call_hierarchy_edges(
    client: &dyn SemanticLsp,
    adapter: &dyn LanguageAdapter,
    root: &Path,
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    table: &SymbolTable,
    source_cache: &HashMap<String, String>,
    result: &mut SemanticEnrichment,
) {
    let callers = semantic_symbols(parsed, adapter.language())
        .into_iter()
        .filter(|symbol| source_cache.contains_key(&symbol.path))
        .filter(|symbol| {
            matches!(
                symbol.kind,
                SymbolKind::Function | SymbolKind::Method | SymbolKind::Constructor
            )
        })
        .collect::<Vec<_>>();
    for caller in callers {
        let position = caller.selection_span.as_ref().unwrap_or(&caller.span);
        let prepared = match client
            .prepare_call_hierarchy(
                &root.join(&caller.path),
                position.start_line.saturating_sub(1),
                position.start_column.saturating_sub(1),
            )
            .await
        {
            Ok(items) => items,
            Err(error) if method_not_found(&error) => {
                result.diagnostics.push(lsp_unavailable(
                    adapter.language(),
                    Some(caller.path),
                    "call hierarchy",
                ));
                return;
            }
            Err(error) => {
                result.diagnostics.push(lsp_failure(
                    adapter.language(),
                    Some(caller.path),
                    "prepareCallHierarchy",
                    &error,
                ));
                continue;
            }
        };
        for item in prepared {
            let outgoing = match client.outgoing_calls(item).await {
                Ok(calls) => calls,
                Err(error) if method_not_found(&error) => {
                    result.diagnostics.push(lsp_unavailable(
                        adapter.language(),
                        Some(caller.path.clone()),
                        "outgoing call hierarchy",
                    ));
                    return;
                }
                Err(error) => {
                    result.diagnostics.push(lsp_failure(
                        adapter.language(),
                        Some(caller.path.clone()),
                        "callHierarchy/outgoingCalls",
                        &error,
                    ));
                    continue;
                }
            };
            for call in outgoing {
                let Some(target_location) = call
                    .get("to")
                    .and_then(|target| response_location(root, source_cache, target))
                else {
                    continue;
                };
                let Some(target) = table
                    .symbol_at(
                        parsed,
                        &target_location.path,
                        target_location.span.start_line,
                        target_location.span.start_column,
                    )
                    .cloned()
                else {
                    continue;
                };
                if target.id == caller.id {
                    continue;
                }
                let ranges = call
                    .get("fromRanges")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|range| {
                        source_cache
                            .get(&caller.path)
                            .and_then(|source| lsp_range(range, source))
                    })
                    .collect::<Vec<_>>();
                if ranges.is_empty() {
                    add_semantic_relation_without_call_site(
                        parsed,
                        snapshot_id,
                        &caller.id,
                        &target.id,
                        RelationKind::Call,
                        SourceLocation {
                            path: caller.path.clone(),
                            span: position.clone(),
                        },
                        result,
                    );
                } else {
                    for span in ranges {
                        add_semantic_relation(
                            parsed,
                            snapshot_id,
                            &caller.id,
                            &target.id,
                            RelationKind::Call,
                            SourceLocation {
                                path: caller.path.clone(),
                                span,
                            },
                            result,
                        );
                    }
                }
            }
        }
    }
}

async fn build_reference_edges(
    client: &dyn SemanticLsp,
    adapter: &dyn LanguageAdapter,
    root: &Path,
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    table: &SymbolTable,
    source_cache: &HashMap<String, String>,
    result: &mut SemanticEnrichment,
) {
    let targets = semantic_symbols(parsed, adapter.language());
    for target in targets
        .into_iter()
        .filter(|target| source_cache.contains_key(&target.path))
    {
        if !adapter.reference_worthy(target.kind) {
            continue;
        }
        let position = target.selection_span.as_ref().unwrap_or(&target.span);
        let absolute = root.join(&target.path);
        match client
            .references(
                &absolute,
                position.start_line.saturating_sub(1),
                position.start_column.saturating_sub(1),
            )
            .await
        {
            Ok(references) => {
                for reference in references {
                    let Some(location) = response_location(root, source_cache, &reference) else {
                        continue;
                    };
                    table.add_reference(parsed, &target.id, location.clone());
                    if same_declaration(&target, &location) {
                        continue;
                    }
                    let source_id = table
                        .containing_callable(
                            parsed,
                            &location.path,
                            location.span.start_line,
                            location.span.start_column,
                        )
                        .map_or_else(
                            || file_id_for_path(parsed, &location.path),
                            |symbol| Some(symbol.id.clone()),
                        );
                    let Some(source_id) = source_id else {
                        continue;
                    };
                    if source_id == target.id {
                        continue;
                    }
                    let is_call = source_cache
                        .get(&location.path)
                        .is_some_and(|source| invocation_at(source, &location.span));
                    add_semantic_relation(
                        parsed,
                        snapshot_id,
                        &source_id,
                        &target.id,
                        if is_call {
                            RelationKind::Call
                        } else {
                            RelationKind::Reference
                        },
                        location,
                        result,
                    );
                }
            }
            Err(error) => result.diagnostics.push(lsp_failure(
                adapter.language(),
                Some(target.path),
                "references",
                &error,
            )),
        }
    }
}

async fn build_definition_edges(
    client: &dyn SemanticLsp,
    adapter: &dyn LanguageAdapter,
    root: &Path,
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    table: &SymbolTable,
    source_cache: &HashMap<String, String>,
    result: &mut SemanticEnrichment,
) {
    let calls = parsed
        .iter()
        .filter(|file| {
            file.file.language == adapter.language() && source_cache.contains_key(&file.file.path)
        })
        .flat_map(|file| {
            file.calls
                .iter()
                .map(move |call| (file.file.path.clone(), call.clone()))
        })
        .collect::<Vec<_>>();
    for (path, call) in calls {
        let absolute = root.join(&path);
        let line = call.span.start_line.saturating_sub(1);
        let character = call.span.start_column.saturating_sub(1);
        match client.definition(&absolute, line, character).await {
            Ok(definitions) => {
                for definition in definitions {
                    let Some(target_location) = response_location(root, source_cache, &definition)
                    else {
                        continue;
                    };
                    let Some(target) = table
                        .symbol_at(
                            parsed,
                            &target_location.path,
                            target_location.span.start_line,
                            target_location.span.start_column,
                        )
                        .cloned()
                    else {
                        continue;
                    };
                    table.add_definition(parsed, &target.id, target_location);
                    let source_id = call
                        .source_symbol
                        .clone()
                        .or_else(|| file_id_for_path(parsed, &path));
                    let Some(source_id) = source_id else {
                        continue;
                    };
                    let location = SourceLocation {
                        path: path.clone(),
                        span: call.span.clone(),
                    };
                    let kind = if source_cache
                        .get(&path)
                        .is_some_and(|source| invocation_at(source, &call.span))
                    {
                        RelationKind::Call
                    } else {
                        RelationKind::Reference
                    };
                    add_semantic_relation(
                        parsed,
                        snapshot_id,
                        &source_id,
                        &target.id,
                        kind,
                        location,
                        result,
                    );
                }
            }
            Err(error) => result.diagnostics.push(lsp_failure(
                adapter.language(),
                Some(path),
                "definition",
                &error,
            )),
        }
    }
}

async fn build_implementation_edges(
    client: &dyn SemanticLsp,
    adapter: &dyn LanguageAdapter,
    root: &Path,
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    table: &SymbolTable,
    source_cache: &HashMap<String, String>,
    result: &mut SemanticEnrichment,
) {
    let abstractions = semantic_symbols(parsed, adapter.language())
        .into_iter()
        .filter(|symbol| source_cache.contains_key(&symbol.path))
        .filter(|symbol| {
            matches!(
                symbol.kind,
                SymbolKind::Interface | SymbolKind::Trait | SymbolKind::Class
            )
        })
        .collect::<Vec<_>>();
    for abstraction in abstractions {
        let position = abstraction
            .selection_span
            .as_ref()
            .unwrap_or(&abstraction.span);
        match client
            .implementations(
                &root.join(&abstraction.path),
                position.start_line.saturating_sub(1),
                position.start_column.saturating_sub(1),
            )
            .await
        {
            Ok(implementations) => {
                for implementation in implementations {
                    let Some(location) = response_location(root, source_cache, &implementation)
                    else {
                        continue;
                    };
                    let Some(implementer) = table
                        .symbol_at(
                            parsed,
                            &location.path,
                            location.span.start_line,
                            location.span.start_column,
                        )
                        .cloned()
                    else {
                        continue;
                    };
                    if implementer.id != abstraction.id {
                        add_semantic_relation(
                            parsed,
                            snapshot_id,
                            &implementer.id,
                            &abstraction.id,
                            RelationKind::Implements,
                            location,
                            result,
                        );
                    }
                }
            }
            Err(error) if method_not_found(&error) => {
                result.diagnostics.push(lsp_unavailable(
                    adapter.language(),
                    Some(abstraction.path),
                    "implementation hierarchy",
                ));
                return;
            }
            Err(error) => result.diagnostics.push(lsp_failure(
                adapter.language(),
                Some(abstraction.path),
                "implementation",
                &error,
            )),
        }
    }
}

async fn build_hierarchy_edges(
    client: &dyn SemanticLsp,
    adapter: &dyn LanguageAdapter,
    root: &Path,
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    table: &SymbolTable,
    source_cache: &HashMap<String, String>,
    result: &mut SemanticEnrichment,
) {
    let types = semantic_symbols(parsed, adapter.language())
        .into_iter()
        .filter(|symbol| source_cache.contains_key(&symbol.path))
        .filter(|symbol| {
            matches!(
                symbol.kind,
                SymbolKind::Class | SymbolKind::Interface | SymbolKind::Trait | SymbolKind::Struct
            )
        })
        .collect::<Vec<_>>();
    for child in types {
        let position = child.selection_span.as_ref().unwrap_or(&child.span);
        let prepared = match client
            .prepare_type_hierarchy(
                &root.join(&child.path),
                position.start_line.saturating_sub(1),
                position.start_column.saturating_sub(1),
            )
            .await
        {
            Ok(items) => items,
            Err(error) if method_not_found(&error) => {
                result.diagnostics.push(lsp_unavailable(
                    adapter.language(),
                    Some(child.path),
                    "type hierarchy",
                ));
                return;
            }
            Err(error) => {
                result.diagnostics.push(lsp_failure(
                    adapter.language(),
                    Some(child.path),
                    "prepareTypeHierarchy",
                    &error,
                ));
                continue;
            }
        };
        for item in prepared {
            match client.type_hierarchy_supertypes(item).await {
                Ok(parents) => {
                    for parent_item in parents {
                        let Some(location) = response_location(root, source_cache, &parent_item)
                        else {
                            continue;
                        };
                        let Some(parent) = table
                            .symbol_at(
                                parsed,
                                &location.path,
                                location.span.start_line,
                                location.span.start_column,
                            )
                            .cloned()
                        else {
                            continue;
                        };
                        if parent.id != child.id {
                            add_semantic_relation(
                                parsed,
                                snapshot_id,
                                &child.id,
                                &parent.id,
                                RelationKind::Inherits,
                                location,
                                result,
                            );
                        }
                    }
                }
                Err(error) if method_not_found(&error) => {
                    result.diagnostics.push(lsp_unavailable(
                        adapter.language(),
                        Some(child.path.clone()),
                        "type hierarchy supertypes",
                    ));
                    return;
                }
                Err(error) => result.diagnostics.push(lsp_failure(
                    adapter.language(),
                    Some(child.path.clone()),
                    "typeHierarchy/supertypes",
                    &error,
                )),
            }
        }
    }
}

async fn collect_lsp_diagnostics(
    client: &dyn SemanticLsp,
    adapter: &dyn LanguageAdapter,
    root: &Path,
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    source_cache: &HashMap<String, String>,
    result: &mut SemanticEnrichment,
) {
    for (uri, diagnostics) in client.diagnostics().await {
        let Some(path) = uri_to_relative(root, &uri) else {
            continue;
        };
        for diagnostic in diagnostics {
            let span = source_cache
                .get(&path)
                .and_then(|source| lsp_range(&diagnostic.range, source));
            let summary = diagnostic_evidence_summary(&diagnostic);
            let id = stable_id(
                "diagnostic",
                &[
                    adapter.language().as_str(),
                    &path,
                    &diagnostic.message,
                    &span.as_ref().map_or(0, |span| span.start_line).to_string(),
                ],
            );
            let symbol_id = span.as_ref().and_then(|span| {
                SymbolTable::from_parsed(parsed)
                    .symbol_at(parsed, &path, span.start_line, span.start_column)
                    .map(|symbol| symbol.id.clone())
            });
            if let Some(symbol_id) = &symbol_id
                && let Some(symbol) = find_symbol_mut(parsed, symbol_id)
            {
                push_unique(&mut symbol.diagnostic_ids, id.clone());
            }
            if let Some(file) = parsed.iter_mut().find(|file| file.file.path == path) {
                let entity_id = symbol_id.unwrap_or_else(|| file.file.id.clone());
                file.evidence.push(EvidenceRef {
                    id: id.clone(),
                    entity_id,
                    path: path.clone(),
                    span: span.clone(),
                    relation_path: Vec::new(),
                    provenance: Provenance::LanguageServer,
                    snapshot_id: snapshot_id.to_owned(),
                    summary,
                });
            }
            result.diagnostics.push(AnalysisDiagnostic {
                language: Some(adapter.language()),
                path: Some(path.clone()),
                severity: adapter.diagnostic_severity(diagnostic.severity),
                message: diagnostic.message,
                source: format!(
                    "lsp-diagnostic:{}",
                    diagnostic.source.unwrap_or_else(|| "server".to_owned())
                ),
            });
        }
    }
}

fn diagnostic_evidence_summary(diagnostic: &LspDiagnostic) -> String {
    let code = diagnostic
        .code
        .as_ref()
        .map(Value::to_string)
        .unwrap_or_default();
    let signal = format!(
        "{} {} {}",
        diagnostic.message,
        diagnostic.source.as_deref().unwrap_or_default(),
        code
    )
    .to_ascii_lowercase();
    let unused = diagnostic.tags.contains(&1)
        || [
            "unused",
            "dead_code",
            "dead code",
            "unreachable",
            "never used",
        ]
        .iter()
        .any(|needle| signal.contains(needle));
    if unused {
        if code.is_empty() {
            format!("unused-code LSP diagnostic: {}", diagnostic.message)
        } else {
            format!(
                "unused-code LSP diagnostic [{}]: {}",
                code, diagnostic.message
            )
        }
    } else {
        diagnostic.message.clone()
    }
}

fn add_containment_relations(
    parsed: &mut [ParsedFile],
    language: Language,
    snapshot_id: &str,
    result: &mut SemanticEnrichment,
) {
    let children = semantic_symbols(parsed, language)
        .into_iter()
        .filter_map(|symbol| {
            symbol
                .parent_id
                .clone()
                .map(|parent| (parent, symbol.clone()))
        })
        .collect::<Vec<_>>();
    for (parent, child) in children {
        add_semantic_relation(
            parsed,
            snapshot_id,
            &parent,
            &child.id,
            RelationKind::Contains,
            SourceLocation {
                path: child.path,
                span: child.span,
            },
            result,
        );
    }
}

fn add_semantic_relation(
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    source_id: &str,
    target_id: &str,
    kind: RelationKind,
    location: SourceLocation,
    result: &mut SemanticEnrichment,
) {
    add_semantic_relation_with_call_site(
        parsed,
        snapshot_id,
        source_id,
        target_id,
        kind,
        location,
        kind == RelationKind::Call,
        result,
    );
}

fn add_semantic_relation_without_call_site(
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    source_id: &str,
    target_id: &str,
    kind: RelationKind,
    location: SourceLocation,
    result: &mut SemanticEnrichment,
) {
    add_semantic_relation_with_call_site(
        parsed,
        snapshot_id,
        source_id,
        target_id,
        kind,
        location,
        false,
        result,
    );
}

#[allow(clippy::too_many_arguments)]
fn add_semantic_relation_with_call_site(
    parsed: &mut [ParsedFile],
    snapshot_id: &str,
    source_id: &str,
    target_id: &str,
    kind: RelationKind,
    location: SourceLocation,
    location_is_call_site: bool,
    result: &mut SemanticEnrichment,
) {
    let kind_name = format!("{kind:?}").to_ascii_lowercase();
    let relation_id = stable_id("relation", &[source_id, target_id, &kind_name]);
    let evidence_id = stable_id(
        "evidence",
        &[
            &relation_id,
            &location.path,
            &location.span.start_line.to_string(),
            &location.span.start_column.to_string(),
        ],
    );
    let relation = Relation {
        id: relation_id,
        source_id: source_id.to_owned(),
        target_id: target_id.to_owned(),
        kind,
        description: None,
        weight: semantic_weight(kind),
        evidence_ids: vec![evidence_id.clone()],
        source_edge_ids: Vec::new(),
        provenance: Provenance::LanguageServer,
        locations: vec![location.clone()],
        call_sites: if kind == RelationKind::Call && location_is_call_site {
            vec![location.clone()]
        } else {
            Vec::new()
        },
        provenances: vec![Provenance::LanguageServer],
        confidence: 1.0,
        degraded: false,
        degradation_reason: None,
    };
    let source_path = find_symbol(parsed, source_id)
        .map(|symbol| symbol.path.clone())
        .or_else(|| {
            parsed
                .iter()
                .find(|file| file.file.id == source_id)
                .map(|file| file.file.path.clone())
        })
        .unwrap_or_else(|| location.path.clone());
    let Some(file) = parsed.iter_mut().find(|file| file.file.path == source_path) else {
        return;
    };
    if let Some(existing) = file
        .relations
        .iter_mut()
        .find(|item| item.id == relation.id)
    {
        merge_relation(existing, relation);
    } else {
        file.relations.push(relation);
        result.relations_discovered += 1;
    }
    file.evidence.push(EvidenceRef {
        id: evidence_id,
        entity_id: source_id.to_owned(),
        path: location.path,
        span: Some(location.span),
        relation_path: vec![source_id.to_owned(), target_id.to_owned()],
        provenance: Provenance::LanguageServer,
        snapshot_id: snapshot_id.to_owned(),
        summary: format!("{kind_name} semantic edge"),
    });
}

fn merge_relation(existing: &mut Relation, relation: Relation) {
    for evidence in relation.evidence_ids {
        push_unique(&mut existing.evidence_ids, evidence);
    }
    for edge in relation.source_edge_ids {
        push_unique(&mut existing.source_edge_ids, edge);
    }
    for location in relation.locations {
        push_unique(&mut existing.locations, location);
    }
    for call_site in relation.call_sites {
        push_unique(&mut existing.call_sites, call_site);
    }
    push_unique(&mut existing.provenances, Provenance::LanguageServer);
    existing.provenance = Provenance::LanguageServer;
    existing.confidence = existing.confidence.max(1.0);
    existing.degraded = false;
    existing.degradation_reason = None;
}

fn semantic_symbols(parsed: &[ParsedFile], language: Language) -> Vec<Symbol> {
    parsed
        .iter()
        .filter(|file| file.file.language == language)
        .flat_map(|file| &file.symbols)
        .filter(|symbol| symbol.provenances.contains(&Provenance::LanguageServer))
        .cloned()
        .collect()
}

fn response_location(
    root: &Path,
    source_cache: &HashMap<String, String>,
    value: &Value,
) -> Option<SourceLocation> {
    let uri = value
        .get("uri")
        .or_else(|| value.get("targetUri"))
        .and_then(Value::as_str)?;
    let path = uri_to_relative(root, uri)?;
    let source = source_cache.get(&path)?;
    let range = value
        .get("range")
        .or_else(|| value.get("targetSelectionRange"))
        .or_else(|| value.get("targetRange"))
        .and_then(|range| lsp_range(range, source))?;
    Some(SourceLocation { path, span: range })
}

fn uri_to_relative(root: &Path, uri: &str) -> Option<String> {
    let absolute = Url::parse(uri)
        .ok()?
        .to_file_path()
        .ok()?
        .canonicalize()
        .ok()?;
    let root = root.canonicalize().ok()?;
    absolute
        .strip_prefix(root)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
}

fn lsp_range(value: &Value, source: &str) -> Option<SourceSpan> {
    let start_line = value.pointer("/start/line")?.as_u64()? as usize;
    let end_line = value.pointer("/end/line")?.as_u64()? as usize;
    let start_utf16 = value.pointer("/start/character")?.as_u64()? as usize;
    let end_utf16 = value.pointer("/end/character")?.as_u64()? as usize;
    Some(SourceSpan {
        start_line: start_line as u32 + 1,
        start_column: utf16_column_to_byte(source, start_line, start_utf16) as u32 + 1,
        end_line: end_line as u32 + 1,
        end_column: utf16_column_to_byte(source, end_line, end_utf16) as u32 + 1,
    })
}

fn utf16_column_to_byte(source: &str, line_index: usize, utf16_column: usize) -> usize {
    let line = source.lines().nth(line_index).unwrap_or_default();
    let mut units = 0usize;
    for (byte, character) in line.char_indices() {
        if units >= utf16_column {
            return byte;
        }
        let next = units + character.len_utf16();
        if next > utf16_column {
            return byte;
        }
        units = next;
    }
    line.len()
}

fn same_declaration(symbol: &Symbol, location: &SourceLocation) -> bool {
    symbol.path == location.path
        && (symbol.span == location.span
            || symbol
                .selection_span
                .as_ref()
                .is_some_and(|span| span == &location.span))
}

fn invocation_at(source: &str, span: &SourceSpan) -> bool {
    let Some(line) = source
        .lines()
        .nth(span.start_line.saturating_sub(1) as usize)
    else {
        return false;
    };
    let start = span.start_column.saturating_sub(1) as usize;
    let Some(tail) = line.get(start..) else {
        return false;
    };
    let after_identifier = tail
        .trim_start_matches(|character: char| {
            character == '_' || character.is_alphanumeric() || character == '$'
        })
        .trim_start();
    after_identifier.starts_with('(')
}

fn file_id_for_path(parsed: &[ParsedFile], path: &str) -> Option<String> {
    parsed
        .iter()
        .find(|file| file.file.path == path)
        .map(|file| file.file.id.clone())
}

fn find_symbol<'a>(parsed: &'a [ParsedFile], id: &str) -> Option<&'a Symbol> {
    parsed
        .iter()
        .flat_map(|file| &file.symbols)
        .find(|symbol| symbol.id == id)
}

fn find_symbol_mut<'a>(parsed: &'a mut [ParsedFile], id: &str) -> Option<&'a mut Symbol> {
    parsed
        .iter_mut()
        .flat_map(|file| &mut file.symbols)
        .find(|symbol| symbol.id == id)
}

fn semantic_weight(kind: RelationKind) -> f64 {
    match kind {
        RelationKind::Call => 3.0,
        RelationKind::Inherits | RelationKind::Implements => 2.5,
        RelationKind::Reference | RelationKind::Import | RelationKind::PackageDependency => 2.0,
        RelationKind::Contains => 1.0,
    }
}

fn method_not_found(error: &LspError) -> bool {
    matches!(
        error,
        LspError::Response { error, .. }
            if error.get("code").and_then(Value::as_i64) == Some(-32601)
    )
}

fn lsp_failure(
    language: Language,
    path: Option<String>,
    operation: &str,
    error: &LspError,
) -> AnalysisDiagnostic {
    AnalysisDiagnostic {
        language: Some(language),
        path,
        severity: Severity::Warning,
        message: format!("{operation} failed: {error}"),
        source: "lsp".to_owned(),
    }
}

fn lsp_unavailable(
    language: Language,
    path: Option<String>,
    capability: &str,
) -> AnalysisDiagnostic {
    AnalysisDiagnostic {
        language: Some(language),
        path,
        severity: Severity::Warning,
        message: format!(
            "{capability} is unavailable from this language server; related semantic edges are degraded"
        ),
        source: "lsp-capability".to_owned(),
    }
}

fn push_unique<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    use archpilot_core::Language;
    use serde_json::json;

    #[derive(Default)]
    struct FakeLsp {
        opened: Mutex<HashSet<String>>,
        events: Mutex<Vec<&'static str>>,
        pulled_diagnostics: Mutex<HashMap<String, Vec<LspDiagnostic>>>,
        pull_diagnostics: bool,
        omit_call_ranges: bool,
    }

    #[async_trait]
    impl SemanticLsp for FakeLsp {
        async fn did_open(
            &self,
            path: &Path,
            _language_id: &str,
            _text: &str,
        ) -> Result<(), LspError> {
            self.events.lock().unwrap().push("open");
            self.opened
                .lock()
                .unwrap()
                .insert(path.to_string_lossy().into_owned());
            Ok(())
        }

        async fn did_close(&self, _path: &Path) -> Result<(), LspError> {
            Ok(())
        }

        async fn document_symbols(&self, path: &Path) -> Result<Vec<Value>, LspError> {
            self.events.lock().unwrap().push("symbols");
            let name = path.file_name().unwrap().to_string_lossy();
            Ok(if name == "a.py" {
                vec![json!({
                    "name": "A", "kind": 5,
                    "range": range(0, 0, 2, 0), "selectionRange": range(0, 6, 0, 7),
                    "children": [{
                        "name": "run", "kind": 6,
                        "range": range(1, 4, 2, 0), "selectionRange": range(1, 8, 1, 11)
                    }]
                })]
            } else {
                vec![json!({
                    "name": "B", "kind": 5,
                    "range": range(0, 0, 2, 0), "selectionRange": range(0, 6, 0, 7),
                    "children": [{
                        "name": "run", "kind": 6,
                        "range": range(1, 4, 2, 0), "selectionRange": range(1, 8, 1, 11)
                    }]
                })]
            })
        }

        async fn definition(
            &self,
            _path: &Path,
            _line: u32,
            _character: u32,
        ) -> Result<Vec<Value>, LspError> {
            Ok(Vec::new())
        }

        async fn references(
            &self,
            path: &Path,
            line: u32,
            _character: u32,
        ) -> Result<Vec<Value>, LspError> {
            if !self.omit_call_ranges && path.file_name().unwrap() == "b.py" && line == 1 {
                let uri = Url::from_file_path(path.parent().unwrap().join("a.py"))
                    .unwrap()
                    .to_string();
                Ok(vec![json!({"uri": uri, "range": range(1, 15, 1, 18)})])
            } else {
                Ok(Vec::new())
            }
        }

        async fn implementations(
            &self,
            _path: &Path,
            _line: u32,
            _character: u32,
        ) -> Result<Vec<Value>, LspError> {
            Ok(Vec::new())
        }

        async fn prepare_call_hierarchy(
            &self,
            path: &Path,
            line: u32,
            _character: u32,
        ) -> Result<Vec<Value>, LspError> {
            if path.file_name().unwrap() == "a.py" && line == 1 {
                Ok(vec![json!({
                    "name": "run",
                    "kind": 6,
                    "uri": Url::from_file_path(path).unwrap().to_string(),
                    "range": range(1, 4, 2, 0),
                    "selectionRange": range(1, 8, 1, 11)
                })])
            } else {
                Ok(Vec::new())
            }
        }

        async fn outgoing_calls(&self, item: Value) -> Result<Vec<Value>, LspError> {
            let path = Url::parse(item["uri"].as_str().unwrap())
                .unwrap()
                .to_file_path()
                .unwrap();
            let target = path.parent().unwrap().join("b.py");
            let mut call = json!({
                "to": {
                    "name": "run",
                    "kind": 6,
                    "uri": Url::from_file_path(target).unwrap().to_string(),
                    "range": range(1, 4, 2, 0),
                    "selectionRange": range(1, 8, 1, 11)
                }
            });
            if !self.omit_call_ranges {
                call["fromRanges"] = json!([range(1, 21, 1, 24)]);
            }
            Ok(vec![call])
        }

        async fn prepare_type_hierarchy(
            &self,
            _path: &Path,
            _line: u32,
            _character: u32,
        ) -> Result<Vec<Value>, LspError> {
            Ok(Vec::new())
        }

        async fn type_hierarchy_supertypes(&self, _item: Value) -> Result<Vec<Value>, LspError> {
            Ok(Vec::new())
        }

        fn supports_pull_diagnostics(&self) -> bool {
            self.pull_diagnostics
        }

        async fn pull_diagnostics(&self, path: &Path) -> Result<Vec<LspDiagnostic>, LspError> {
            let uri = Url::from_file_path(path).unwrap().to_string();
            let diagnostics = vec![LspDiagnostic {
                uri: uri.clone(),
                range: range(0, 6, 0, 7),
                severity: Some(2),
                code: Some(json!("unused-pull")),
                source: Some("fake-pull".to_owned()),
                message: "unused type".to_owned(),
                tags: vec![1],
            }];
            self.pulled_diagnostics
                .lock()
                .unwrap()
                .insert(uri, diagnostics.clone());
            Ok(diagnostics)
        }

        async fn wait_for_diagnostics_quiescence(&self, _idle: Duration, _maximum: Duration) {}

        async fn diagnostics(&self) -> HashMap<String, Vec<LspDiagnostic>> {
            self.pulled_diagnostics.lock().unwrap().clone()
        }
    }

    fn range(sl: u32, sc: u32, el: u32, ec: u32) -> Value {
        json!({"start": {"line": sl, "character": sc}, "end": {"line": el, "character": ec}})
    }

    #[test]
    fn utf16_ranges_normalize_to_utf8_physical_columns() {
        let source = "😀écall()\n";
        let span = lsp_range(&range(0, 3, 0, 7), source).unwrap();
        assert_eq!(span.start_column, 7);
        assert_eq!(span.end_column, 11);
        assert_eq!(
            &source[span.start_column as usize - 1..span.end_column as usize - 1],
            "call"
        );
    }

    #[test]
    fn lsp_symbol_content_hash_preserves_analyzed_bytes_and_line_endings() {
        let source = "fn run() {\r\n    call();\r\n}\r\n";
        let span = SourceSpan {
            start_line: 1,
            start_column: 1,
            end_line: 3,
            end_column: 2,
        };
        assert_eq!(
            content_hash_for_span(source, &span),
            blake3::hash(b"fn run() {\r\n    call();\r\n}")
                .to_hex()
                .to_string()
        );
    }

    #[test]
    fn unnecessary_diagnostic_tag_is_preserved_as_unused_code_evidence() {
        let diagnostic = LspDiagnostic {
            uri: "file:///fixture.rs".to_owned(),
            range: range(0, 0, 0, 3),
            severity: Some(2),
            code: Some(json!("lint-42")),
            source: Some("fixture".to_owned()),
            message: "symbol can be removed".to_owned(),
            tags: vec![1],
        };
        let summary = diagnostic_evidence_summary(&diagnostic);
        assert!(summary.contains("unused-code"));
        assert!(summary.contains("lint-42"));
        assert!(summary.contains(&diagnostic.message));
    }

    #[tokio::test]
    async fn pull_diagnostics_are_requested_and_grounded_in_semantic_evidence() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("a.py"),
            "class A:\n    def run(self): pass\n",
        )
        .unwrap();
        let mut parsed = vec![crate::parser::parse_file(
            "a.py",
            Language::Python,
            &std::fs::read(temp.path().join("a.py")).unwrap(),
            &"snapshot".to_owned(),
        )];
        let result = enrich_language(
            &FakeLsp {
                pull_diagnostics: true,
                ..FakeLsp::default()
            },
            crate::adapters::adapter(Language::Python),
            temp.path(),
            &mut parsed,
            "snapshot",
            None,
        )
        .await;
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.source == "lsp-diagnostic:fake-pull")
        );
        let evidence = parsed[0]
            .evidence
            .iter()
            .find(|evidence| evidence.summary.contains("unused-code"))
            .expect("pull diagnostic evidence");
        assert!(
            parsed[0]
                .symbols
                .iter()
                .any(|symbol| symbol.diagnostic_ids.contains(&evidence.id))
        );
    }

    #[test]
    fn flat_symbol_information_preserves_containers_and_reconciles_parents_out_of_order() {
        let source = "class A { void run() {} }\nclass B { void run() {} }\n";
        let values = vec![
            json!({
                "name": "run", "kind": 6, "containerName": "com.example.A",
                "location": {"uri": "file:///fixture/App.java", "range": range(0, 10, 0, 23)}
            }),
            json!({
                "name": "A", "kind": 5, "containerName": "com.example",
                "location": {"uri": "file:///fixture/App.java", "range": range(0, 0, 0, 27)}
            }),
            json!({
                "name": "run", "kind": 6, "containerName": "com.example.B",
                "location": {"uri": "file:///fixture/App.java", "range": range(1, 10, 1, 23)}
            }),
            json!({
                "name": "B", "kind": 5, "containerName": "com.example",
                "location": {"uri": "file:///fixture/App.java", "range": range(1, 0, 1, 27)}
            }),
        ];
        let mut candidates = Vec::new();
        flatten_document_symbols(
            crate::adapters::adapter(Language::Java),
            "src/main/java/com/example/App.java",
            source,
            &values,
            &mut Vec::new(),
            &mut candidates,
        );
        assert_eq!(candidates[0].qualified_name, "com.example.A.run");
        assert_eq!(candidates[2].qualified_name, "com.example.B.run");

        let mut parsed = vec![crate::parser::parse_file(
            "src/main/java/com/example/App.java",
            Language::Java,
            source.as_bytes(),
            &"snapshot".to_owned(),
        )];
        let mut table = SymbolTable::from_parsed(&parsed);
        for candidate in candidates {
            table.register_lsp(&mut parsed, candidate);
        }
        table.reconcile_lsp_parents(&mut parsed, Language::Java);

        let symbols = parsed.iter().flat_map(|file| &file.symbols);
        let by_qualified = symbols
            .map(|symbol| (symbol.qualified_name.as_str(), symbol))
            .collect::<HashMap<_, _>>();
        let a = by_qualified["com.example.A"];
        let b = by_qualified["com.example.B"];
        assert_eq!(
            by_qualified["com.example.A.run"].parent_id.as_deref(),
            Some(a.id.as_str())
        );
        assert_eq!(
            by_qualified["com.example.B.run"].parent_id.as_deref(),
            Some(b.id.as_str())
        );
    }

    #[tokio::test]
    async fn duplicate_short_names_resolve_to_lsp_target_identity() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("a.py"),
            "class A:\n    def run(self): B.run()\n",
        )
        .unwrap();
        std::fs::write(
            temp.path().join("b.py"),
            "class B:\n    def run(self): pass\n",
        )
        .unwrap();
        let mut parsed = vec![
            crate::parser::parse_file(
                "a.py",
                Language::Python,
                &std::fs::read(temp.path().join("a.py")).unwrap(),
                &"snapshot".to_owned(),
            ),
            crate::parser::parse_file(
                "b.py",
                Language::Python,
                &std::fs::read(temp.path().join("b.py")).unwrap(),
                &"snapshot".to_owned(),
            ),
        ];
        let result = enrich_language(
            &FakeLsp::default(),
            crate::adapters::adapter(Language::Python),
            temp.path(),
            &mut parsed,
            "snapshot",
            None,
        )
        .await;
        assert!(result.symbols_discovered >= 4);
        let a_run = parsed
            .iter()
            .flat_map(|file| &file.symbols)
            .find(|symbol| symbol.qualified_name.ends_with("a.A.run"))
            .unwrap();
        let b_run = parsed
            .iter()
            .flat_map(|file| &file.symbols)
            .find(|symbol| symbol.qualified_name.ends_with("b.B.run"))
            .unwrap();
        assert_ne!(a_run.id, b_run.id);
        assert!(parsed.iter().flat_map(|file| &file.relations).any(|edge| {
            edge.source_id == a_run.id
                && edge.target_id == b_run.id
                && edge.provenance == Provenance::LanguageServer
        }));
        assert!(parsed.iter().flat_map(|file| &file.relations).any(|edge| {
            edge.source_id == a_run.id
                && edge.target_id == b_run.id
                && edge.kind == RelationKind::Call
                && edge
                    .call_sites
                    .iter()
                    .any(|site| site.span.start_column == 22)
        }));
    }

    #[tokio::test]
    async fn call_hierarchy_without_from_ranges_does_not_fabricate_a_call_site() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("a.py"),
            "class A:\n    def run(self): B.run()\n",
        )
        .unwrap();
        std::fs::write(
            temp.path().join("b.py"),
            "class B:\n    def run(self): pass\n",
        )
        .unwrap();
        let mut parsed = ["a.py", "b.py"]
            .into_iter()
            .map(|path| {
                crate::parser::parse_file(
                    path,
                    Language::Python,
                    &std::fs::read(temp.path().join(path)).unwrap(),
                    &"snapshot".to_owned(),
                )
            })
            .collect::<Vec<_>>();

        enrich_language(
            &FakeLsp {
                omit_call_ranges: true,
                ..FakeLsp::default()
            },
            crate::adapters::adapter(Language::Python),
            temp.path(),
            &mut parsed,
            "snapshot",
            None,
        )
        .await;

        let edge = parsed
            .iter()
            .flat_map(|file| &file.relations)
            .find(|edge| {
                edge.kind == RelationKind::Call && edge.provenance == Provenance::LanguageServer
            })
            .expect("outgoing hierarchy edge");
        assert!(edge.call_sites.is_empty());
        assert_eq!(edge.locations.len(), 1);
        assert_eq!(edge.evidence_ids.len(), 1);
    }

    #[tokio::test]
    async fn incremental_semantics_open_only_the_affected_frontier() {
        let temp = tempfile::tempdir().unwrap();
        for (path, source) in [
            ("a.py", "def stable(): return 1\n"),
            ("b.py", "def changed(): return 2\n"),
        ] {
            std::fs::write(temp.path().join(path), source).unwrap();
        }
        let mut parsed = ["a.py", "b.py"]
            .into_iter()
            .map(|path| {
                crate::parser::parse_file(
                    path,
                    Language::Python,
                    &std::fs::read(temp.path().join(path)).unwrap(),
                    &"snapshot".to_owned(),
                )
            })
            .collect::<Vec<_>>();
        let client = FakeLsp::default();
        let affected = HashSet::from(["b.py".to_owned()]);
        enrich_language(
            &client,
            crate::adapters::adapter(Language::Python),
            temp.path(),
            &mut parsed,
            "snapshot",
            Some(&affected),
        )
        .await;
        let opened = client.opened.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert!(opened.iter().any(|path| path.ends_with("b.py")));
    }

    #[tokio::test]
    async fn probe_before_open_adapter_queries_before_sending_overlay() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("a.php"), "<?php function run() {}").unwrap();
        let mut parsed = vec![crate::parser::parse_file(
            "a.php",
            Language::Php,
            &std::fs::read(temp.path().join("a.php")).unwrap(),
            &"snapshot".to_owned(),
        )];
        let client = FakeLsp::default();
        enrich_language(
            &client,
            crate::adapters::adapter(Language::Php),
            temp.path(),
            &mut parsed,
            "snapshot",
            None,
        )
        .await;
        let events = client.events.lock().unwrap();
        assert_eq!(events.first(), Some(&"symbols"));
        assert!(
            events.iter().position(|event| *event == "symbols").unwrap()
                < events.iter().position(|event| *event == "open").unwrap()
        );
    }
}

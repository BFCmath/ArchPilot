use std::collections::HashMap;

use archpilot_core::{
    AnalysisDiagnostic, EvidenceRef, FileRecord, Language, Provenance, Relation, RelationKind,
    Severity, SnapshotId, SourceLocation, SourceSpan, Symbol, SymbolKind, stable_id,
};
use tree_sitter::{Language as TsLanguage, Node, Parser, Point};

#[derive(Clone)]
pub struct ParsedFile {
    pub file: FileRecord,
    pub symbols: Vec<Symbol>,
    pub relations: Vec<Relation>,
    pub evidence: Vec<EvidenceRef>,
    pub diagnostics: Vec<AnalysisDiagnostic>,
    pub imports: Vec<ImportRef>,
    pub calls: Vec<CallRef>,
}

#[derive(Clone)]
pub struct ImportRef {
    pub text: String,
    pub span: SourceSpan,
}

#[derive(Clone)]
pub struct CallRef {
    pub name: String,
    pub source_symbol: Option<String>,
    pub span: SourceSpan,
}

pub fn parse_file(
    path: &str,
    language: Language,
    bytes: &[u8],
    snapshot_id: &SnapshotId,
) -> ParsedFile {
    let file_id = stable_id("file", &[path]);
    let line_count = bytes.iter().filter(|byte| **byte == b'\n').count() as u32 + 1;
    let mut parsed = ParsedFile {
        file: FileRecord {
            id: file_id.clone(),
            path: path.to_owned(),
            language,
            content_hash: blake3::hash(bytes).to_hex().to_string(),
            size_bytes: bytes.len() as u64,
            lines: line_count,
            parse_errors: 0,
        },
        symbols: Vec::new(),
        relations: Vec::new(),
        evidence: Vec::new(),
        diagnostics: Vec::new(),
        imports: Vec::new(),
        calls: Vec::new(),
    };

    let Some(ts_language) = grammar(language, path) else {
        parsed.diagnostics.push(AnalysisDiagnostic {
            language: Some(language),
            path: Some(path.to_owned()),
            severity: Severity::Warning,
            message: "tree-sitter grammar is unavailable".to_owned(),
            source: "tree-sitter".to_owned(),
        });
        return parsed;
    };

    let mut parser = Parser::new();
    if parser.set_language(&ts_language).is_err() {
        parsed.diagnostics.push(AnalysisDiagnostic {
            language: Some(language),
            path: Some(path.to_owned()),
            severity: Severity::Warning,
            message: "tree-sitter grammar could not be loaded".to_owned(),
            source: "tree-sitter".to_owned(),
        });
        return parsed;
    }
    let Some(tree) = parser.parse(bytes, None) else {
        parsed.diagnostics.push(AnalysisDiagnostic {
            language: Some(language),
            path: Some(path.to_owned()),
            severity: Severity::Warning,
            message: "tree-sitter produced no syntax tree".to_owned(),
            source: "tree-sitter".to_owned(),
        });
        return parsed;
    };

    let mut parents = Vec::new();
    visit(
        tree.root_node(),
        bytes,
        path,
        language,
        snapshot_id,
        &file_id,
        &mut parents,
        &mut parsed,
    );
    parsed.file.parse_errors = tree.root_node().has_error().into();
    if tree.root_node().has_error() {
        parsed.diagnostics.push(AnalysisDiagnostic {
            language: Some(language),
            path: Some(path.to_owned()),
            severity: Severity::Info,
            message: "syntax tree contains parse errors; partial evidence was retained".to_owned(),
            source: "tree-sitter".to_owned(),
        });
    }
    parsed
}

fn visit(
    node: Node<'_>,
    bytes: &[u8],
    path: &str,
    language: Language,
    snapshot_id: &SnapshotId,
    file_id: &str,
    parents: &mut Vec<(String, String)>,
    parsed: &mut ParsedFile,
) {
    let symbol_kind = classify_symbol(language, node.kind());
    let mut pushed = false;
    if let Some(kind) = symbol_kind {
        if let Some(name_node) = symbol_name_node(node) {
            if let Ok(name) = name_node.utf8_text(bytes) {
                let clean_name = name.trim().trim_matches(['"', '\'']);
                if !clean_name.is_empty() {
                    let qualified_name = parents
                        .iter()
                        .map(|(_, part)| part.as_str())
                        .chain(std::iter::once(clean_name))
                        .collect::<Vec<_>>()
                        .join(".");
                    let span = span(node.start_position(), node.end_position());
                    let id = stable_id(
                        "symbol",
                        &[
                            path,
                            &span.start_line.to_string(),
                            &span.start_column.to_string(),
                            &span.end_line.to_string(),
                            &span.end_column.to_string(),
                        ],
                    );
                    let evidence_id = stable_id("evidence", &[&id, "declaration"]);
                    parsed.symbols.push(Symbol {
                        id: id.clone(),
                        name: clean_name.to_owned(),
                        qualified_name,
                        kind,
                        file_id: file_id.to_owned(),
                        path: path.to_owned(),
                        span: span.clone(),
                        content_hash: blake3::hash(
                            bytes.get(node.byte_range()).unwrap_or_default(),
                        )
                        .to_hex()
                        .to_string(),
                        parent_id: parents.last().map(|(parent, _)| parent.clone()),
                        provenance: Provenance::TreeSitter,
                        raw_lsp_name: None,
                        selection_span: None,
                        parent_chain: parents.iter().map(|(_, name)| name.clone()).collect(),
                        aliases: Vec::new(),
                        declarations: vec![SourceLocation {
                            path: path.to_owned(),
                            span: span.clone(),
                        }],
                        definitions: Vec::new(),
                        references: Vec::new(),
                        provenances: vec![Provenance::TreeSitter],
                        diagnostic_ids: Vec::new(),
                    });
                    parsed.evidence.push(EvidenceRef {
                        id: evidence_id,
                        entity_id: id.clone(),
                        path: path.to_owned(),
                        span: Some(span),
                        relation_path: Vec::new(),
                        provenance: Provenance::TreeSitter,
                        snapshot_id: snapshot_id.clone(),
                        summary: format!("{} declaration `{clean_name}`", language.as_str()),
                    });
                    parents.push((id, clean_name.to_owned()));
                    pushed = true;
                }
            }
        }
    }

    if is_import(language, node.kind()) {
        let explicit_import_node = node
            .child_by_field_name("source")
            .or_else(|| node.child_by_field_name("path"));
        let import_node = if matches!(language, Language::TypeScript | Language::JavaScript)
            && node.kind() == "export_statement"
            && explicit_import_node.is_none()
        {
            None
        } else {
            Some(explicit_import_node.unwrap_or(node))
        };
        if let Some(import_node) = import_node
            && let Ok(text) = import_node.utf8_text(bytes)
        {
            let normalized = normalize_import_text(text);
            if !normalized.is_empty() {
                parsed.imports.push(ImportRef {
                    text: normalized,
                    span: span(node.start_position(), node.end_position()),
                });
            }
        }
    }

    if matches!(language, Language::TypeScript | Language::JavaScript)
        && node.kind() == "call_expression"
        && let Some(function) = node.child_by_field_name("function")
        && let Ok(function_name) = function.utf8_text(bytes)
        && matches!(function_name.trim(), "require" | "import")
        && let Ok(text) = node.utf8_text(bytes)
    {
        let normalized = normalize_import_text(text);
        if !normalized.is_empty() {
            parsed.imports.push(ImportRef {
                text: normalized,
                span: span(node.start_position(), node.end_position()),
            });
        }
    }

    if is_call(language, node.kind()) {
        if let Some(function) = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"))
        {
            if let Ok(text) = function.utf8_text(bytes) {
                let name = text
                    .split(['.', ':'])
                    .next_back()
                    .unwrap_or(text)
                    .trim()
                    .to_owned();
                if is_identifier(&name) {
                    parsed.calls.push(CallRef {
                        name,
                        source_symbol: parents.last().map(|(id, _)| id.clone()),
                        span: span(node.start_position(), node.end_position()),
                    });
                }
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit(
            child,
            bytes,
            path,
            language,
            snapshot_id,
            file_id,
            parents,
            parsed,
        );
    }
    if pushed {
        parents.pop();
    }
}

pub fn resolve_relations(files: &mut [ParsedFile], snapshot_id: &SnapshotId) {
    let path_index = files
        .iter()
        .map(|parsed| (parsed.file.path.clone(), parsed.file.id.clone()))
        .collect::<HashMap<_, _>>();
    let unique_symbols = unique_symbol_names(files);

    for parsed in files {
        for import in &parsed.imports {
            if let Some((target_path, target_id)) =
                resolve_import(&import.text, &parsed.file.path, &path_index)
            {
                let relation_id = stable_id("relation", &[&parsed.file.id, target_id, "import"]);
                let evidence_id = relation_evidence_id(&relation_id, "import", &import.span);
                merge_relation(
                    &mut parsed.relations,
                    Relation {
                        id: relation_id,
                        source_id: parsed.file.id.clone(),
                        target_id: target_id.clone(),
                        kind: RelationKind::Import,
                        description: None,
                        weight: 2.0,
                        evidence_ids: vec![evidence_id.clone()],
                        source_edge_ids: Vec::new(),
                        provenance: Provenance::TreeSitter,
                        locations: vec![SourceLocation {
                            path: parsed.file.path.clone(),
                            span: import.span.clone(),
                        }],
                        call_sites: Vec::new(),
                        provenances: vec![Provenance::TreeSitter],
                        confidence: 0.8,
                        degraded: false,
                        degradation_reason: None,
                    },
                );
                parsed.evidence.push(EvidenceRef {
                    id: evidence_id,
                    entity_id: parsed.file.id.clone(),
                    path: parsed.file.path.clone(),
                    span: Some(import.span.clone()),
                    relation_path: vec![parsed.file.id.clone(), target_id.clone()],
                    provenance: Provenance::TreeSitter,
                    snapshot_id: snapshot_id.clone(),
                    summary: format!("imports `{target_path}`"),
                });
            }
        }
        for call in &parsed.calls {
            let Some(target) = unique_symbols.get(&call.name) else {
                continue;
            };
            let source = call.source_symbol.as_ref().unwrap_or(&parsed.file.id);
            if source == &target.id {
                continue;
            }
            let relation_id =
                stable_id("relation", &[source, &target.id, "call", &parsed.file.path]);
            let evidence_id = relation_evidence_id(&relation_id, "call", &call.span);
            merge_relation(
                &mut parsed.relations,
                Relation {
                    id: relation_id,
                    source_id: source.clone(),
                    target_id: target.id.clone(),
                    kind: RelationKind::Call,
                    description: None,
                    weight: 3.0,
                    evidence_ids: vec![evidence_id.clone()],
                    source_edge_ids: Vec::new(),
                    provenance: Provenance::TreeSitter,
                    locations: vec![SourceLocation {
                        path: parsed.file.path.clone(),
                        span: call.span.clone(),
                    }],
                    call_sites: vec![SourceLocation {
                        path: parsed.file.path.clone(),
                        span: call.span.clone(),
                    }],
                    provenances: vec![Provenance::TreeSitter],
                    confidence: 0.55,
                    degraded: true,
                    degradation_reason: Some(
                        "tree-sitter fallback resolved a unique unqualified name".to_owned(),
                    ),
                },
            );
            parsed.evidence.push(EvidenceRef {
                id: evidence_id,
                entity_id: source.clone(),
                path: parsed.file.path.clone(),
                span: Some(call.span.clone()),
                relation_path: vec![source.clone(), target.id.clone()],
                provenance: Provenance::TreeSitter,
                snapshot_id: snapshot_id.clone(),
                summary: format!("calls `{}`", target.qualified_name),
            });
        }
    }
}

fn relation_evidence_id(relation_id: &str, kind: &str, span: &SourceSpan) -> String {
    stable_id(
        "evidence",
        &[
            relation_id,
            kind,
            &span.start_line.to_string(),
            &span.start_column.to_string(),
            &span.end_line.to_string(),
            &span.end_column.to_string(),
        ],
    )
}

fn merge_relation(relations: &mut Vec<Relation>, relation: Relation) {
    if let Some(existing) = relations
        .iter_mut()
        .find(|existing| existing.id == relation.id)
    {
        existing.evidence_ids.extend(relation.evidence_ids);
        existing.evidence_ids.sort();
        existing.evidence_ids.dedup();
        existing.source_edge_ids.extend(relation.source_edge_ids);
        existing.source_edge_ids.sort();
        existing.source_edge_ids.dedup();
        existing.locations.extend(relation.locations);
        existing.locations.sort();
        existing.locations.dedup();
        existing.call_sites.extend(relation.call_sites);
        existing.call_sites.sort();
        existing.call_sites.dedup();
        for provenance in relation.provenances {
            if !existing.provenances.contains(&provenance) {
                existing.provenances.push(provenance);
            }
        }
        existing.weight = existing.weight.max(relation.weight);
        existing.confidence = existing.confidence.max(relation.confidence);
        existing.degraded &= relation.degraded;
        if !existing.degraded {
            existing.degradation_reason = None;
        }
        if existing.description.is_none() {
            existing.description = relation.description;
        }
    } else {
        relations.push(relation);
    }
}

fn unique_symbol_names(files: &[ParsedFile]) -> HashMap<String, Symbol> {
    let mut counts = HashMap::<String, usize>::new();
    let mut values = HashMap::<String, Symbol>::new();
    for symbol in files.iter().flat_map(|parsed| &parsed.symbols) {
        *counts.entry(symbol.name.clone()).or_default() += 1;
        values.insert(symbol.name.clone(), symbol.clone());
    }
    values.retain(|name, _| counts.get(name) == Some(&1));
    values
}

fn resolve_import<'a>(
    import: &str,
    source_path: &str,
    paths: &'a HashMap<String, String>,
) -> Option<(&'a String, &'a String)> {
    let source_parent = std::path::Path::new(source_path)
        .parent()
        .unwrap_or_else(|| std::path::Path::new(""));
    let import_path = import.replace('.', "/");
    let trimmed = import_path.trim_start_matches('/');
    let mut candidates = Vec::new();
    if import.starts_with('.') {
        candidates.push(source_parent.join(trimmed));
    }
    candidates.push(std::path::PathBuf::from(trimmed));
    for candidate in candidates {
        let base = candidate
            .to_string_lossy()
            .trim_start_matches("./")
            .to_owned();
        for suffix in [
            "", ".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".java", ".php", ".rs", ".cs",
        ] {
            let value = format!("{base}{suffix}");
            if let Some(found) = paths.get_key_value(&value) {
                return Some(found);
            }
        }
        for index in ["index.ts", "index.tsx", "index.js", "mod.rs", "__init__.py"] {
            let value = format!("{base}/{index}");
            if let Some(found) = paths.get_key_value(&value) {
                return Some(found);
            }
        }
    }
    let leaf = trimmed.split('/').next_back()?;
    let matches = paths
        .iter()
        .filter(|(path, _)| {
            std::path::Path::new(path.as_str())
                .file_stem()
                .and_then(|stem| stem.to_str())
                == Some(leaf)
        })
        .collect::<Vec<_>>();
    (matches.len() == 1).then(|| (matches[0].0, matches[0].1))
}

fn grammar(language: Language, path: &str) -> Option<TsLanguage> {
    Some(match language {
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::TypeScript if path.ends_with(".tsx") => {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        }
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::Go => tree_sitter_go::LANGUAGE.into(),
        Language::Java => tree_sitter_java::LANGUAGE.into(),
        Language::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
        Language::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
    })
}

fn classify_symbol(language: Language, kind: &str) -> Option<SymbolKind> {
    let value = match kind {
        "class_definition" | "class_declaration" => SymbolKind::Class,
        "interface_declaration" => SymbolKind::Interface,
        "struct_item" | "struct_declaration" | "type_declaration" => SymbolKind::Struct,
        "enum_item" | "enum_declaration" => SymbolKind::Enum,
        "trait_item" => SymbolKind::Trait,
        "function_definition" | "function_declaration" | "function_item" => SymbolKind::Function,
        "method_definition" | "method_declaration" => SymbolKind::Method,
        "constructor_declaration" => SymbolKind::Constructor,
        "namespace_definition" | "namespace_declaration" => SymbolKind::Namespace,
        "module" if language == Language::Php => SymbolKind::Module,
        _ => return None,
    };
    Some(value)
}

fn symbol_name_node(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("name").or_else(|| {
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .find(|child| matches!(child.kind(), "identifier" | "type_identifier" | "name"))
    })
}

fn is_import(language: Language, kind: &str) -> bool {
    match language {
        Language::Python => matches!(kind, "import_statement" | "import_from_statement"),
        Language::TypeScript | Language::JavaScript => {
            matches!(kind, "import_statement" | "export_statement")
        }
        Language::Go => kind == "import_spec",
        Language::Java => kind == "import_declaration",
        Language::Php => matches!(
            kind,
            "namespace_use_declaration" | "include_expression" | "require_expression"
        ),
        Language::Rust => kind == "use_declaration",
        Language::CSharp => kind == "using_directive",
    }
}

fn is_call(_language: Language, kind: &str) -> bool {
    matches!(kind, "call" | "call_expression" | "invocation_expression")
}

fn normalize_import_text(text: &str) -> String {
    if let Some((_, target)) = text.split_once('=') {
        return target
            .trim()
            .trim_matches(['\'', '"', ';', '{', '}'])
            .to_owned();
    }
    let quoted = text
        .split(['\'', '"'])
        .enumerate()
        .find_map(|(index, part)| (index % 2 == 1 && !part.is_empty()).then_some(part));
    if let Some(value) = quoted {
        return value.to_owned();
    }
    text.split_whitespace()
        .find(|part| !matches!(*part, "import" | "from" | "use" | "using" | "static"))
        .unwrap_or_default()
        .trim_matches([';', '{', '}'])
        .to_owned()
}

fn is_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|character| character == '_' || character.is_alphanumeric())
}

fn span(start: Point, end: Point) -> SourceSpan {
    SourceSpan {
        start_line: start.row as u32 + 1,
        start_column: start.column as u32 + 1,
        end_line: end.row as u32 + 1,
        end_column: end.column as u32 + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitrary_bytes_do_not_panic_any_v1_parser() {
        let languages = [
            (Language::Python, "py"),
            (Language::TypeScript, "ts"),
            (Language::JavaScript, "js"),
            (Language::Go, "go"),
            (Language::Java, "java"),
            (Language::Php, "php"),
            (Language::Rust, "rs"),
            (Language::CSharp, "cs"),
        ];
        let mut state = 0x42_u64;
        for case in 0..128 {
            let length = (state as usize % 1024) + case;
            let mut bytes = Vec::with_capacity(length);
            for _ in 0..length {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                bytes.push((state >> 32) as u8);
            }
            for (language, extension) in languages {
                let parsed = parse_file(
                    &format!("fuzz/{case}.{extension}"),
                    language,
                    &bytes,
                    &"fuzz-snapshot".to_owned(),
                );
                assert_eq!(parsed.file.size_bytes, bytes.len() as u64);
            }
        }
    }

    #[test]
    fn import_normalization_uses_alias_target_and_ignores_local_export_declarations() {
        assert_eq!(
            normalize_import_text("using JobWorker = Fixture.Service.Worker;"),
            "Fixture.Service.Worker"
        );
        let parsed = parse_file(
            "service.ts",
            Language::TypeScript,
            b"export class Worker {}\nexport function run() {}\n",
            &"snapshot".to_owned(),
        );
        assert!(parsed.imports.is_empty());
    }

    #[test]
    fn commonjs_require_calls_are_module_imports() {
        let parsed = parse_file(
            "server/routes/products.js",
            Language::JavaScript,
            b"const products = require('../controllers/products');\nproducts.list();\n",
            &"snapshot".to_owned(),
        );
        assert!(
            parsed
                .imports
                .iter()
                .any(|import| import.text == "../controllers/products")
        );
    }
}

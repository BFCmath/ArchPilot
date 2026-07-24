use std::collections::BTreeMap;

use archpilot_core::{
    Language, Provenance, SourceLocation, SourceSpan, Symbol, SymbolKind, stable_id,
};

use crate::parser::ParsedFile;

#[derive(Debug, Clone)]
pub struct SemanticSymbolCandidate {
    pub path: String,
    pub language: Language,
    pub raw_name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub span: SourceSpan,
    pub selection_span: SourceSpan,
    pub content_hash: String,
    pub parent_chain: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PhysicalKey {
    path: String,
    start_line: u32,
    start_column: u32,
    end_line: u32,
    end_column: u32,
}

impl PhysicalKey {
    fn new(path: &str, span: &SourceSpan) -> Self {
        Self {
            path: path.to_owned(),
            start_line: span.start_line,
            start_column: span.start_column,
            end_line: span.end_line,
            end_column: span.end_column,
        }
    }
}

/// Canonical repository symbol table. Physical source ranges own identity;
/// names are aliases and may change or collide without conflating symbols.
#[derive(Debug, Default)]
pub struct SymbolTable {
    by_physical_span: BTreeMap<PhysicalKey, String>,
    by_qualified_name: BTreeMap<String, Vec<String>>,
    by_path: BTreeMap<String, Vec<String>>,
}

impl SymbolTable {
    #[must_use]
    pub fn from_parsed(parsed: &[ParsedFile]) -> Self {
        let mut table = Self::default();
        for symbol in parsed.iter().flat_map(|file| &file.symbols) {
            table.index(symbol);
        }
        table
    }

    pub fn register_lsp(
        &mut self,
        parsed: &mut [ParsedFile],
        candidate: SemanticSymbolCandidate,
    ) -> String {
        let key = PhysicalKey::new(&candidate.path, &candidate.span);
        let existing_id = self
            .by_physical_span
            .get(&key)
            .cloned()
            .or_else(|| find_equivalent_tree_symbol(parsed, &candidate));
        if let Some(id) = existing_id {
            if let Some(symbol) = find_symbol_mut(parsed, &id) {
                merge_lsp_symbol(symbol, &candidate);
                self.index(symbol);
            }
            return id;
        }

        let id = physical_symbol_id(&candidate.path, &candidate.span);
        let file = parsed
            .iter_mut()
            .find(|file| file.file.path == candidate.path)
            .expect("LSP symbol path must identify an analyzed file");
        let parent_id = candidate.parent_chain.last().and_then(|parent_name| {
            file.symbols
                .iter()
                .filter(|symbol| contains(&symbol.span, &candidate.span))
                .find(|symbol| symbol.name == *parent_name)
                .map(|symbol| symbol.id.clone())
        });
        let symbol = Symbol {
            id: id.clone(),
            name: candidate.raw_name.clone(),
            qualified_name: candidate.qualified_name.clone(),
            kind: candidate.kind,
            file_id: file.file.id.clone(),
            path: candidate.path.clone(),
            span: candidate.span.clone(),
            content_hash: candidate.content_hash.clone(),
            parent_id,
            provenance: Provenance::LanguageServer,
            raw_lsp_name: Some(candidate.raw_name.clone()),
            selection_span: Some(candidate.selection_span.clone()),
            parent_chain: candidate.parent_chain,
            aliases: Vec::new(),
            declarations: vec![SourceLocation {
                path: candidate.path,
                span: candidate.span,
            }],
            definitions: Vec::new(),
            references: Vec::new(),
            provenances: vec![Provenance::LanguageServer],
            diagnostic_ids: Vec::new(),
        };
        self.index(&symbol);
        file.symbols.push(symbol);
        id
    }

    #[must_use]
    pub fn by_qualified_name(&self, qualified_name: &str) -> &[String] {
        self.by_qualified_name
            .get(qualified_name)
            .map_or(&[], Vec::as_slice)
    }

    #[must_use]
    pub fn symbol_at<'a>(
        &self,
        parsed: &'a [ParsedFile],
        path: &str,
        line: u32,
        column: u32,
    ) -> Option<&'a Symbol> {
        let ids = self.by_path.get(path)?;
        ids.iter()
            .filter_map(|id| find_symbol(parsed, id))
            .filter(|symbol| contains_position(&symbol.span, line, column))
            .min_by_key(|symbol| {
                (
                    symbol.span.end_line.saturating_sub(symbol.span.start_line),
                    symbol
                        .span
                        .end_column
                        .saturating_sub(symbol.span.start_column),
                )
            })
    }

    #[must_use]
    pub fn containing_callable<'a>(
        &self,
        parsed: &'a [ParsedFile],
        path: &str,
        line: u32,
        column: u32,
    ) -> Option<&'a Symbol> {
        let mut symbol = self.symbol_at(parsed, path, line, column)?;
        loop {
            if is_callable(symbol.kind) {
                return Some(symbol);
            }
            symbol = find_symbol(parsed, symbol.parent_id.as_deref()?)?;
        }
    }

    pub fn add_reference(
        &self,
        parsed: &mut [ParsedFile],
        symbol_id: &str,
        location: SourceLocation,
    ) {
        if let Some(symbol) = find_symbol_mut(parsed, symbol_id) {
            push_location(&mut symbol.references, location);
        }
    }

    pub fn add_definition(
        &self,
        parsed: &mut [ParsedFile],
        symbol_id: &str,
        location: SourceLocation,
    ) {
        if let Some(symbol) = find_symbol_mut(parsed, symbol_id) {
            push_location(&mut symbol.definitions, location);
        }
    }

    pub fn reconcile_lsp_parents(&self, parsed: &mut [ParsedFile], language: Language) {
        let candidates = parsed
            .iter()
            .flat_map(|file| &file.symbols)
            .filter(|symbol| {
                symbol.provenances.contains(&Provenance::LanguageServer)
                    && file_language(parsed, &symbol.file_id) == Some(language)
            })
            .filter_map(|symbol| {
                symbol.parent_chain.last().map(|parent_name| {
                    (
                        symbol.id.clone(),
                        symbol.path.clone(),
                        symbol.span.clone(),
                        symbol.qualified_name.clone(),
                        parent_name.clone(),
                    )
                })
            })
            .collect::<Vec<_>>();
        let parents = candidates
            .into_iter()
            .filter_map(
                |(child_id, path, child_span, child_qualified_name, parent_name)| {
                    let expected_qualified_name = child_qualified_name
                        .rsplit_once('.')
                        .map(|(parent, _)| parent);
                    let parent_id = parsed
                        .iter()
                        .flat_map(|file| &file.symbols)
                        .filter(|symbol| symbol.id != child_id && symbol.path == path)
                        .filter(|symbol| {
                            symbol.name == parent_name
                                || expected_qualified_name
                                    .is_some_and(|qualified| symbol.qualified_name == qualified)
                        })
                        .filter(|symbol| contains(&symbol.span, &child_span))
                        .min_by_key(|symbol| {
                            (
                                symbol.span.end_line.saturating_sub(symbol.span.start_line),
                                symbol
                                    .span
                                    .end_column
                                    .saturating_sub(symbol.span.start_column),
                            )
                        })
                        .map(|symbol| symbol.id.clone())?;
                    Some((child_id, parent_id))
                },
            )
            .collect::<Vec<_>>();
        for (child_id, parent_id) in parents {
            if let Some(child) = find_symbol_mut(parsed, &child_id) {
                child.parent_id = Some(parent_id);
            }
        }
    }

    fn index(&mut self, symbol: &Symbol) {
        self.by_physical_span.insert(
            PhysicalKey::new(&symbol.path, &symbol.span),
            symbol.id.clone(),
        );
        push_unique(
            self.by_qualified_name
                .entry(symbol.qualified_name.clone())
                .or_default(),
            symbol.id.clone(),
        );
        push_unique(
            self.by_path.entry(symbol.path.clone()).or_default(),
            symbol.id.clone(),
        );
        for alias in &symbol.aliases {
            push_unique(
                self.by_qualified_name.entry(alias.clone()).or_default(),
                symbol.id.clone(),
            );
        }
    }
}

fn physical_symbol_id(path: &str, span: &SourceSpan) -> String {
    stable_id(
        "symbol",
        &[
            path,
            &span.start_line.to_string(),
            &span.start_column.to_string(),
            &span.end_line.to_string(),
            &span.end_column.to_string(),
        ],
    )
}

fn find_equivalent_tree_symbol(
    parsed: &[ParsedFile],
    candidate: &SemanticSymbolCandidate,
) -> Option<String> {
    parsed
        .iter()
        .find(|file| file.file.path == candidate.path)?
        .symbols
        .iter()
        .filter(|symbol| symbol.name == candidate.raw_name)
        .filter(|symbol| {
            contains(&symbol.span, &candidate.selection_span)
                || contains(&candidate.span, &symbol.span)
        })
        .min_by_key(|symbol| {
            (
                symbol.span.start_line.abs_diff(candidate.span.start_line),
                symbol
                    .span
                    .start_column
                    .abs_diff(candidate.span.start_column),
            )
        })
        .map(|symbol| symbol.id.clone())
}

fn merge_lsp_symbol(symbol: &mut Symbol, candidate: &SemanticSymbolCandidate) {
    if symbol.qualified_name != candidate.qualified_name {
        push_unique(&mut symbol.aliases, symbol.qualified_name.clone());
    }
    if symbol.name != candidate.raw_name {
        push_unique(&mut symbol.aliases, symbol.name.clone());
    }
    symbol.name.clone_from(&candidate.raw_name);
    symbol.qualified_name.clone_from(&candidate.qualified_name);
    symbol.kind = candidate.kind;
    symbol.content_hash.clone_from(&candidate.content_hash);
    symbol.raw_lsp_name = Some(candidate.raw_name.clone());
    symbol.selection_span = Some(candidate.selection_span.clone());
    symbol.parent_chain.clone_from(&candidate.parent_chain);
    symbol.provenance = Provenance::LanguageServer;
    push_unique(&mut symbol.provenances, Provenance::LanguageServer);
    push_location(
        &mut symbol.declarations,
        SourceLocation {
            path: candidate.path.clone(),
            span: candidate.span.clone(),
        },
    );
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

fn file_language(parsed: &[ParsedFile], file_id: &str) -> Option<Language> {
    parsed
        .iter()
        .find(|file| file.file.id == file_id)
        .map(|file| file.file.language)
}

fn contains(outer: &SourceSpan, inner: &SourceSpan) -> bool {
    position_le(
        outer.start_line,
        outer.start_column,
        inner.start_line,
        inner.start_column,
    ) && position_le(
        inner.end_line,
        inner.end_column,
        outer.end_line,
        outer.end_column,
    )
}

fn contains_position(span: &SourceSpan, line: u32, column: u32) -> bool {
    position_le(span.start_line, span.start_column, line, column)
        && position_le(line, column, span.end_line, span.end_column)
}

fn position_le(left_line: u32, left_column: u32, right_line: u32, right_column: u32) -> bool {
    (left_line, left_column) <= (right_line, right_column)
}

fn is_callable(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Method | SymbolKind::Function | SymbolKind::Constructor
    )
}

fn push_unique<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item);
    }
}

fn push_location(items: &mut Vec<SourceLocation>, item: SourceLocation) {
    if !items.contains(&item) {
        items.push(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_file;

    #[test]
    fn lsp_identity_replaces_tree_name_without_duplicate_physical_symbol() {
        let mut parsed = vec![parse_file(
            "src/a.rs",
            Language::Rust,
            b"pub fn run() {}\n",
            &"snapshot".to_owned(),
        )];
        let original_id = parsed[0].symbols[0].id.clone();
        let mut table = SymbolTable::from_parsed(&parsed);
        let id = table.register_lsp(
            &mut parsed,
            SemanticSymbolCandidate {
                path: "src/a.rs".to_owned(),
                language: Language::Rust,
                raw_name: "run".to_owned(),
                qualified_name: "crate::run".to_owned(),
                kind: SymbolKind::Function,
                span: SourceSpan {
                    start_line: 1,
                    start_column: 1,
                    end_line: 1,
                    end_column: 16,
                },
                selection_span: SourceSpan {
                    start_line: 1,
                    start_column: 8,
                    end_line: 1,
                    end_column: 11,
                },
                content_hash: "lsp-content".to_owned(),
                parent_chain: Vec::new(),
            },
        );
        assert_eq!(id, original_id);
        assert_eq!(parsed[0].symbols.len(), 1);
        assert_eq!(parsed[0].symbols[0].qualified_name, "crate::run");
        assert_eq!(parsed[0].symbols[0].provenance, Provenance::LanguageServer);
    }

    #[test]
    fn duplicate_short_names_remain_distinct_by_physical_span() {
        let parsed = vec![parse_file(
            "duplicate.py",
            Language::Python,
            b"class A:\n    def run(self): pass\nclass B:\n    def run(self): pass\n",
            &"snapshot".to_owned(),
        )];
        let table = SymbolTable::from_parsed(&parsed);
        let runs = parsed[0]
            .symbols
            .iter()
            .filter(|symbol| symbol.name == "run")
            .collect::<Vec<_>>();
        assert_eq!(runs.len(), 2);
        assert_ne!(runs[0].id, runs[1].id);
        assert_eq!(
            table
                .symbol_at(
                    &parsed,
                    "duplicate.py",
                    runs[0].span.start_line,
                    runs[0].span.start_column
                )
                .unwrap()
                .id,
            runs[0].id
        );
    }

    #[test]
    fn aliases_index_to_the_same_physical_symbol() {
        let mut parsed = vec![parse_file(
            "a.py",
            Language::Python,
            b"def run(): pass\n",
            &"snapshot".to_owned(),
        )];
        let mut table = SymbolTable::from_parsed(&parsed);
        let span = parsed[0].symbols[0].span.clone();
        let id = table.register_lsp(
            &mut parsed,
            SemanticSymbolCandidate {
                path: "a.py".to_owned(),
                language: Language::Python,
                raw_name: "run".to_owned(),
                qualified_name: "package.a.run".to_owned(),
                kind: SymbolKind::Function,
                span: span.clone(),
                selection_span: span,
                content_hash: "lsp-content".to_owned(),
                parent_chain: Vec::new(),
            },
        );
        assert_eq!(table.by_qualified_name("package.a.run"), &[id]);
    }
}

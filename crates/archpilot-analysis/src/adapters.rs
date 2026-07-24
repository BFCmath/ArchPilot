use std::path::{Path, PathBuf};
use std::time::Duration;

use archpilot_core::{Language, Severity, SymbolKind};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeStrategy {
    References,
    Definitions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Initialize,
    ServerSignal,
    ProbeBeforeOpen,
    ServerSignalAndProbe,
}

/// Language-specific policy for semantic analysis. The executable is selected
/// from the owned tool manifest; adapters cannot accept model-provided paths.
pub trait LanguageAdapter: Send + Sync {
    fn language(&self) -> Language;
    fn language_id(&self, path: &Path) -> &'static str;
    fn extensions(&self) -> &'static [&'static str];
    fn executable(&self) -> &'static str;
    fn arguments(&self, workspace: &Path) -> Vec<String>;
    fn initialization_options(&self, _workspace: &Path) -> Value {
        json!({})
    }
    fn workspace_settings(&self) -> Option<Value> {
        None
    }
    fn project_root(&self, repository: &Path, _source: &Path) -> PathBuf {
        repository.to_path_buf()
    }
    fn normalize_qualified_name(
        &self,
        relative_path: &Path,
        name: &str,
        parents: &[String],
        _detail: &str,
    ) -> String {
        let module = relative_path
            .with_extension("")
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join(".");
        std::iter::once(module)
            .chain(parents.iter().cloned())
            .chain(std::iter::once(name.to_owned()))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(".")
    }
    fn normalize_container_qualified_name(&self, container: &str, name: &str) -> String {
        let normalized = container.replace("::", ".").replace(['\\', '/', '$'], ".");
        normalized
            .split('.')
            .chain(std::iter::once(name))
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(".")
    }
    fn symbol_kind(&self, lsp_kind: u32) -> SymbolKind {
        match lsp_kind {
            2 => SymbolKind::Module,
            3 => SymbolKind::Namespace,
            4 => SymbolKind::Package,
            5 => SymbolKind::Class,
            6 => SymbolKind::Method,
            7 => SymbolKind::Property,
            8 => SymbolKind::Field,
            9 => SymbolKind::Constructor,
            10 => SymbolKind::Enum,
            12 => SymbolKind::Function,
            13 => SymbolKind::Variable,
            14 => SymbolKind::Constant,
            11 => SymbolKind::Interface,
            23 => SymbolKind::Struct,
            _ => SymbolKind::Unknown,
        }
    }
    fn reference_worthy(&self, kind: SymbolKind) -> bool {
        matches!(
            kind,
            SymbolKind::Class
                | SymbolKind::Method
                | SymbolKind::Function
                | SymbolKind::Constructor
                | SymbolKind::Interface
                | SymbolKind::Struct
                | SymbolKind::Trait
        )
    }
    fn edge_strategy(&self) -> EdgeStrategy {
        EdgeStrategy::References
    }
    fn supports_hierarchy(&self) -> bool {
        true
    }
    fn package_for_file(&self, relative_path: &Path) -> String {
        relative_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .map_or_else(
                || {
                    relative_path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                },
                |path| {
                    path.components()
                        .map(|part| part.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(".")
                },
            )
    }
    fn package_for_import(&self, import: &str) -> Option<String> {
        let import = import.trim().trim_matches(['\'', '"', ';']);
        if import.is_empty() {
            return None;
        }
        let package = match self.language() {
            Language::Python => {
                if import.starts_with('.') {
                    return None;
                }
                import.split('.').next()?.to_owned()
            }
            Language::TypeScript | Language::JavaScript => {
                if import.starts_with('.') || import.starts_with('/') {
                    return None;
                }
                if import.starts_with('@') {
                    import.split('/').take(2).collect::<Vec<_>>().join("/")
                } else {
                    import.split('/').next()?.to_owned()
                }
            }
            Language::Go => import.to_owned(),
            Language::Java => import.strip_suffix(".*").map_or_else(
                || {
                    import
                        .rsplit_once('.')
                        .map_or(import, |(package, _)| package)
                        .to_owned()
                },
                str::to_owned,
            ),
            Language::Php | Language::CSharp => import
                .trim_start_matches('\\')
                .rsplit_once(['\\', '.'])
                .map_or(import, |(package, _)| package)
                .replace('\\', "."),
            Language::Rust => {
                let root = import.split("::").next()?;
                if matches!(root, "crate" | "self" | "super") {
                    return None;
                }
                root.to_owned()
            }
        };
        (!package.is_empty()).then_some(package)
    }
    fn diagnostic_severity(&self, severity: Option<u32>) -> Severity {
        match severity {
            Some(1) => Severity::Critical,
            Some(2) => Severity::Warning,
            _ => Severity::Info,
        }
    }
    fn readiness(&self) -> Readiness {
        Readiness::Initialize
    }
    fn startup_timeout(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn request_timeout(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn analysis_timeout(&self, document_count: usize) -> Duration {
        Duration::from_secs(
            120u64
                .saturating_add((document_count as u64).saturating_mul(15))
                .min(900),
        )
    }
    fn diagnostics_quiescence(&self) -> Option<(Duration, Duration)> {
        None
    }
    fn shutdown_timeout(&self) -> Duration {
        Duration::from_secs(5)
    }
}

#[derive(Debug)]
struct Adapter {
    language: Language,
}

impl LanguageAdapter for Adapter {
    fn language(&self) -> Language {
        self.language
    }

    fn language_id(&self, path: &Path) -> &'static str {
        let react = matches!(
            path.extension().and_then(|value| value.to_str()),
            Some("tsx" | "jsx")
        );
        match (self.language, react) {
            (Language::TypeScript, true) => "typescriptreact",
            (Language::JavaScript, true) => "javascriptreact",
            (Language::Python, _) => "python",
            (Language::TypeScript, _) => "typescript",
            (Language::JavaScript, _) => "javascript",
            (Language::Go, _) => "go",
            (Language::Java, _) => "java",
            (Language::Php, _) => "php",
            (Language::Rust, _) => "rust",
            (Language::CSharp, _) => "csharp",
        }
    }

    fn normalize_qualified_name(
        &self,
        relative_path: &Path,
        name: &str,
        parents: &[String],
        _detail: &str,
    ) -> String {
        let mut path_parts = relative_path
            .with_extension("")
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        match self.language {
            Language::Rust => {
                if let Some(index) = path_parts.iter().position(|part| part == "src") {
                    path_parts = path_parts[index + 1..].to_vec();
                }
                if path_parts
                    .last()
                    .is_some_and(|part| matches!(part.as_str(), "lib" | "main" | "mod"))
                {
                    path_parts.pop();
                }
            }
            Language::Python => {
                if let Some(index) = path_parts.iter().position(|part| part == "src") {
                    path_parts = path_parts[index + 1..].to_vec();
                }
                if path_parts.last().is_some_and(|part| part == "__init__") {
                    path_parts.pop();
                }
            }
            Language::Java => {
                if let Some(index) = path_parts.iter().position(|part| part == "java") {
                    path_parts = path_parts[index + 1..].to_vec();
                }
                path_parts.pop();
            }
            _ => {}
        }
        let normalized_parents = parents.iter().map(|parent| {
            if self.language == Language::Rust {
                normalize_rust_parent(parent)
            } else {
                parent.trim().to_owned()
            }
        });
        let mut parts = path_parts
            .into_iter()
            .chain(normalized_parents)
            .chain(std::iter::once(name.trim().to_owned()))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        parts.dedup();
        parts.join(".")
    }

    fn startup_timeout(&self) -> Duration {
        match self.language {
            Language::CSharp => Duration::from_secs(600),
            Language::Go | Language::Java | Language::Rust => Duration::from_secs(300),
            _ => Duration::from_secs(60),
        }
    }

    fn request_timeout(&self) -> Duration {
        if self.language == Language::CSharp {
            Duration::from_secs(120)
        } else {
            Duration::from_secs(60)
        }
    }

    fn diagnostics_quiescence(&self) -> Option<(Duration, Duration)> {
        match self.language {
            Language::Rust => Some((Duration::from_secs(3), Duration::from_secs(60))),
            Language::CSharp => Some((Duration::from_secs(2), Duration::from_secs(30))),
            _ => None,
        }
    }

    fn extensions(&self) -> &'static [&'static str] {
        match self.language {
            Language::Python => &["py"],
            Language::TypeScript => &["ts", "tsx", "mts", "cts"],
            Language::JavaScript => &["js", "jsx", "mjs", "cjs"],
            Language::Go => &["go"],
            Language::Java => &["java"],
            Language::Php => &["php"],
            Language::Rust => &["rs"],
            Language::CSharp => &["cs"],
        }
    }

    fn executable(&self) -> &'static str {
        match self.language {
            Language::Python => "pyright-langserver",
            Language::TypeScript | Language::JavaScript => "typescript-language-server",
            Language::Go => "gopls",
            Language::Java => "jdtls",
            Language::Php => "intelephense",
            Language::Rust => "rust-analyzer",
            Language::CSharp => "csharp-ls",
        }
    }

    fn arguments(&self, _workspace: &Path) -> Vec<String> {
        match self.language {
            Language::Python | Language::TypeScript | Language::JavaScript => {
                vec!["--stdio".to_owned()]
            }
            Language::Java => Vec::new(),
            Language::Php => vec!["--stdio".to_owned()],
            Language::Go => vec!["serve".to_owned()],
            Language::Rust | Language::CSharp => Vec::new(),
        }
    }

    fn initialization_options(&self, _workspace: &Path) -> Value {
        match self.language {
            Language::Python => {
                json!({"analysis": {"autoSearchPaths": true, "useLibraryCodeForTypes": true}})
            }
            Language::Go => json!({"usePlaceholders": true}),
            Language::Rust => json!({"diagnostics": {"enable": true}, "checkOnSave": true}),
            Language::Php => json!({"storagePath": null}),
            _ => json!({}),
        }
    }

    fn workspace_settings(&self) -> Option<Value> {
        match self.language {
            Language::Python => {
                Some(json!({"python": {"analysis": {"diagnosticMode": "workspace"}}}))
            }
            Language::Go => Some(json!({"gopls": {"analyses": {"unusedparams": true}}})),
            Language::Rust => Some(json!({"rust-analyzer": {"diagnostics": {"enable": true}}})),
            _ => None,
        }
    }

    fn project_root(&self, repository: &Path, source: &Path) -> PathBuf {
        let fixed_markers: &[&str] = match self.language {
            Language::Python => &["pyproject.toml", "setup.py", "setup.cfg"],
            Language::TypeScript | Language::JavaScript => {
                &["tsconfig.json", "jsconfig.json", "package.json"]
            }
            Language::Go => &["go.work", "go.mod"],
            Language::Java => &[
                "pom.xml",
                "build.gradle",
                "build.gradle.kts",
                "settings.gradle",
                "settings.gradle.kts",
            ],
            Language::Php => &["composer.json"],
            Language::Rust => &["Cargo.toml"],
            Language::CSharp => &["global.json"],
        };
        let mut current = source.parent();
        while let Some(directory) = current {
            if !directory.starts_with(repository) {
                break;
            }
            let fixed = fixed_markers
                .iter()
                .any(|marker| directory.join(marker).is_file());
            let dynamic = self.language == Language::CSharp
                && std::fs::read_dir(directory).is_ok_and(|entries| {
                    entries.filter_map(Result::ok).any(|entry| {
                        matches!(
                            entry.path().extension().and_then(|value| value.to_str()),
                            Some("sln" | "slnx" | "csproj" | "fsproj")
                        )
                    })
                });
            if fixed || dynamic {
                return directory.to_path_buf();
            }
            if directory == repository {
                break;
            }
            current = directory.parent();
        }
        repository.to_path_buf()
    }

    fn edge_strategy(&self) -> EdgeStrategy {
        if self.language == Language::Java {
            EdgeStrategy::Definitions
        } else {
            EdgeStrategy::References
        }
    }

    fn readiness(&self) -> Readiness {
        match self.language {
            Language::Go => Readiness::ServerSignalAndProbe,
            Language::Java | Language::Rust => Readiness::ServerSignal,
            Language::Php | Language::CSharp => Readiness::ProbeBeforeOpen,
            _ => Readiness::Initialize,
        }
    }

    fn package_for_file(&self, relative_path: &Path) -> String {
        let parent_parts = relative_path
            .parent()
            .into_iter()
            .flat_map(Path::components)
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let stem = relative_path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        match self.language {
            Language::Java => parent_parts
                .iter()
                .position(|part| part == "java")
                .map_or_else(
                    || parent_parts.join("."),
                    |index| parent_parts[index + 1..].join("."),
                ),
            Language::Rust => {
                let mut module = parent_parts
                    .iter()
                    .position(|part| part == "src")
                    .map_or_else(
                        || parent_parts.clone(),
                        |index| parent_parts[index + 1..].to_vec(),
                    );
                if !matches!(stem.as_str(), "lib" | "main" | "mod") {
                    module.push(stem);
                }
                if module.is_empty() {
                    "crate".to_owned()
                } else {
                    module.join("::")
                }
            }
            Language::Python => {
                let mut module = parent_parts
                    .iter()
                    .position(|part| part == "src")
                    .map_or_else(
                        || parent_parts.clone(),
                        |index| parent_parts[index + 1..].to_vec(),
                    );
                if module.is_empty() && stem != "__init__" {
                    module.push(stem);
                }
                if module.is_empty() {
                    "__root__".to_owned()
                } else {
                    module.join(".")
                }
            }
            Language::Go => parent_parts.last().cloned().unwrap_or_else(|| stem.clone()),
            Language::TypeScript | Language::JavaScript | Language::Php | Language::CSharp => {
                if parent_parts.is_empty() {
                    stem
                } else {
                    parent_parts.join(".")
                }
            }
        }
    }
}

fn normalize_rust_parent(parent: &str) -> String {
    let parent = parent.trim();
    let Some(mut body) = parent.strip_prefix("impl") else {
        return parent.to_owned();
    };
    if !body.chars().next().is_some_and(char::is_whitespace) && !body.starts_with('<') {
        return parent.to_owned();
    }
    body = body.trim_start();
    if body.starts_with('<') {
        let mut depth = 0usize;
        let mut end = None;
        for (index, character) in body.char_indices() {
            match character {
                '<' => depth += 1,
                '>' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = Some(index + character.len_utf8());
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(end) = end {
            body = body[end..].trim_start();
        }
    }
    if let Some((_, implementation)) = body.split_once(" for ") {
        body = implementation.trim();
    }
    let end = body
        .find('<')
        .into_iter()
        .chain(body.find(" where "))
        .min()
        .unwrap_or(body.len());
    body[..end].trim().to_owned()
}

static PYTHON: Adapter = Adapter {
    language: Language::Python,
};
static TYPESCRIPT: Adapter = Adapter {
    language: Language::TypeScript,
};
static JAVASCRIPT: Adapter = Adapter {
    language: Language::JavaScript,
};
static GO: Adapter = Adapter {
    language: Language::Go,
};
static JAVA: Adapter = Adapter {
    language: Language::Java,
};
static PHP: Adapter = Adapter {
    language: Language::Php,
};
static RUST: Adapter = Adapter {
    language: Language::Rust,
};
static CSHARP: Adapter = Adapter {
    language: Language::CSharp,
};

#[must_use]
pub fn adapter(language: Language) -> &'static dyn LanguageAdapter {
    match language {
        Language::Python => &PYTHON,
        Language::TypeScript => &TYPESCRIPT,
        Language::JavaScript => &JAVASCRIPT,
        Language::Go => &GO,
        Language::Java => &JAVA,
        Language::Php => &PHP,
        Language::Rust => &RUST,
        Language::CSharp => &CSHARP,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_has_distinct_adapter_policy() {
        for language in [
            Language::Python,
            Language::TypeScript,
            Language::JavaScript,
            Language::Go,
            Language::Java,
            Language::Php,
            Language::Rust,
            Language::CSharp,
        ] {
            let adapter = adapter(language);
            assert_eq!(adapter.language(), language);
            assert!(!adapter.extensions().is_empty());
            assert!(!adapter.executable().is_empty());
            assert_eq!(adapter.analysis_timeout(1), Duration::from_secs(135));
            assert_eq!(
                adapter.analysis_timeout(usize::MAX),
                Duration::from_secs(900)
            );
        }
        assert_eq!(
            adapter(Language::Java).edge_strategy(),
            EdgeStrategy::Definitions
        );
        assert_eq!(adapter(Language::Rust).readiness(), Readiness::ServerSignal);
        assert_eq!(
            adapter(Language::Go).readiness(),
            Readiness::ServerSignalAndProbe
        );
        assert_eq!(
            adapter(Language::CSharp).readiness(),
            Readiness::ProbeBeforeOpen
        );
    }

    #[test]
    fn language_ids_distinguish_react_documents() {
        assert_eq!(
            adapter(Language::TypeScript).language_id(Path::new("view.tsx")),
            "typescriptreact"
        );
        assert_eq!(
            adapter(Language::TypeScript).language_id(Path::new("view.ts")),
            "typescript"
        );
    }

    #[test]
    fn project_roots_choose_the_nearest_language_marker_without_escaping_repository() {
        let repository = tempfile::tempdir().unwrap();
        let package = repository.path().join("packages/service");
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::write(package.join("Cargo.toml"), "[package]\nname='service'\n").unwrap();
        let source = package.join("src/lib.rs");
        std::fs::write(&source, "pub fn run() {}\n").unwrap();
        assert_eq!(
            adapter(Language::Rust).project_root(repository.path(), &source),
            package
        );
        let outside = repository.path().parent().unwrap().join("outside.rs");
        assert_eq!(
            adapter(Language::Rust).project_root(repository.path(), &outside),
            repository.path()
        );
    }

    #[test]
    fn package_normalization_is_language_specific() {
        assert_eq!(
            adapter(Language::Rust).package_for_file(Path::new("crates/core/src/db/mod.rs")),
            "db"
        );
        assert_eq!(
            adapter(Language::Rust).package_for_file(Path::new("crates/core/src/lib.rs")),
            "crate"
        );
        assert_eq!(
            adapter(Language::Python).package_for_file(Path::new("src/acme/api.py")),
            "acme"
        );
        assert_eq!(
            adapter(Language::Java).package_for_file(Path::new("src/main/java/com/acme/App.java")),
            "com.acme"
        );
        assert_eq!(
            adapter(Language::Go).package_for_file(Path::new("internal/store/query.go")),
            "store"
        );
        assert_eq!(
            adapter(Language::CSharp).package_for_file(Path::new("src/Domain/Order.cs")),
            "src.Domain"
        );
        assert_eq!(
            adapter(Language::Python).package_for_import("requests.sessions"),
            Some("requests".to_owned())
        );
        assert_eq!(
            adapter(Language::TypeScript).package_for_import("@scope/library/subpath"),
            Some("@scope/library".to_owned())
        );
        assert_eq!(
            adapter(Language::Rust).package_for_import("serde::Serialize"),
            Some("serde".to_owned())
        );
        assert_eq!(
            adapter(Language::Java).package_for_import("org.example.Widget"),
            Some("org.example".to_owned())
        );
        assert_eq!(
            adapter(Language::Java).package_for_import("org.example.*"),
            Some("org.example".to_owned())
        );
        assert_eq!(
            adapter(Language::TypeScript).package_for_import("./local"),
            None
        );
        assert_eq!(
            adapter(Language::Rust).package_for_import("crate::local::Thing"),
            None
        );
    }

    #[test]
    fn qualified_names_normalize_implicit_modules_and_rust_impl_headers() {
        assert_eq!(
            adapter(Language::Rust).normalize_qualified_name(
                Path::new("crates/core/src/db/mod.rs"),
                "query",
                &["impl<T> Repository for SqlStore<T>".to_owned()],
                ""
            ),
            "db.SqlStore.query"
        );
        assert_eq!(
            adapter(Language::Python).normalize_qualified_name(
                Path::new("src/acme/__init__.py"),
                "Client",
                &[],
                ""
            ),
            "acme.Client"
        );
        assert_eq!(
            adapter(Language::Java).normalize_qualified_name(
                Path::new("src/main/java/com/acme/App.java"),
                "run",
                &["App".to_owned()],
                ""
            ),
            "com.acme.App.run"
        );
    }
}

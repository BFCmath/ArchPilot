#![forbid(unsafe_code)]

use std::path::PathBuf;

use anyhow::{Context, Result};
use archpilot_analysis::{
    AnalysisOptions, Analyzer, ArtifactStore, LspAvailability, SandboxAvailability,
    compare_analysis_artifacts, compare_incremental_identity, install_lsp_tool, lsp_tools,
    sandbox_availability, validate_reference_capture, validate_semantic_snapshot,
};
use archpilot_core::{AppConfig, Freshness, Language, RepositorySnapshot};
use archpilot_provider::{HttpProvider, ProviderAdapter, available_providers};
use archpilot_session::SessionStore;
use archpilot_tui::{ChatOptions, run};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "archpilot",
    version,
    about = "Native read-only architecture intelligence"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Open a durable architecture conversation for a local repository.
    Chat {
        #[arg(default_value = ".")]
        repo: PathBuf,
        #[arg(long, conflicts_with = "session")]
        r#continue: bool,
        #[arg(long)]
        session: Option<String>,
        #[arg(long, env = "ARCHPILOT_MODEL")]
        model: Option<String>,
        #[arg(long)]
        offline: bool,
    },
    /// Generate deterministic repository knowledge without opening the TUI.
    Analyze {
        #[arg(default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        full: bool,
    },
    /// Inspect state directories, provider credentials, and optional language servers.
    Doctor {
        /// Validate provider/model syntax and local credentials without making a request.
        #[arg(long)]
        model: Option<String>,
    },
    /// Compare a captured reference analysis.json with an ArchPilot analysis.json.
    Differential {
        reference: PathBuf,
        candidate: PathBuf,
        /// Metadata binding the reference to an upstream commit and fixture digest.
        #[arg(long)]
        reference_metadata: Option<PathBuf>,
        /// Source fixture used to produce the reference.
        #[arg(long)]
        fixture: Option<PathBuf>,
        /// Expected v1 language name recorded by the reference metadata.
        #[arg(long)]
        expected_language: Option<String>,
    },
    /// Verify stable component identity and a source rename across two native snapshots.
    LineageDifferential {
        before: PathBuf,
        after: PathBuf,
        #[arg(long)]
        old_path: String,
        #[arg(long)]
        new_path: String,
    },
    /// Require pinned LSP-derived symbols and relations in a native snapshot.
    ValidateSemanticSnapshot {
        snapshot: PathBuf,
        #[arg(long)]
        language: String,
    },
    /// Install one owned, checksum-pinned semantic analyzer.
    InstallLsp {
        /// Manifest tool ID, currently `rust-analyzer`.
        tool: String,
        /// Confirm the network download and XDG data-directory write.
        #[arg(long)]
        yes: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Commands::Chat {
            repo,
            r#continue,
            session,
            model,
            offline,
        } => {
            if !repo.is_dir() {
                anyhow::bail!(
                    "repository does not exist or is not a directory: {}",
                    repo.display()
                );
            }
            let config = AppConfig::load(&repo)?;
            run(ChatOptions {
                repository: repo,
                continue_latest: r#continue,
                session_id: session,
                model: model.or(config.model),
                offline,
                max_file_bytes: config.max_file_bytes,
                allow_unsandboxed_lsp: config.allow_unsandboxed_lsp,
                enrichment: config.enrichment,
            })
            .await
        }
        Commands::Doctor { model } => doctor(model.as_deref()),
        Commands::Analyze { repo, full } => {
            let config = AppConfig::load(&repo)?;
            let analyzer = Analyzer::new(&repo)?;
            let store = ArtifactStore::new(analyzer.root());
            let analysis_options = AnalysisOptions {
                full,
                max_file_bytes: config.max_file_bytes,
                allow_unsandboxed_lsp: config.allow_unsandboxed_lsp,
            };
            let previous = if full {
                None
            } else {
                store.load()?.and_then(|knowledge| {
                    (knowledge.freshness != Freshness::Incompatible
                        && knowledge.manifest.config_hash == analysis_options.configuration_hash())
                    .then_some(knowledge.snapshot)
                })
            };
            let (snapshot, manifest) =
                analyzer.analyze_with_previous(&analysis_options, previous.as_ref(), |_| {})?;
            store.persist(&snapshot, &manifest)?;
            println!(
                "snapshot={} files={} symbols={} relations={} components={} artifacts={}",
                snapshot.id,
                snapshot.files.len(),
                snapshot.symbols.len(),
                snapshot.relations.len(),
                snapshot.components.len(),
                store.directory().display()
            );
            Ok(())
        }
        Commands::Differential {
            reference,
            candidate,
            reference_metadata,
            fixture,
            expected_language,
        } => {
            let reference_bytes = std::fs::read(&reference)
                .with_context(|| format!("read reference analysis {}", reference.display()))?;
            match (reference_metadata, fixture, expected_language) {
                (Some(metadata), Some(fixture), Some(language)) => {
                    let metadata_bytes = std::fs::read(&metadata).with_context(|| {
                        format!("read reference metadata {}", metadata.display())
                    })?;
                    validate_reference_capture(
                        &reference_bytes,
                        &metadata_bytes,
                        &fixture,
                        &language,
                    )?;
                }
                (None, None, None) => {}
                _ => anyhow::bail!(
                    "--reference-metadata, --fixture, and --expected-language must be supplied together"
                ),
            }
            let reference = serde_json::from_slice(&reference_bytes)?;
            let candidate =
                serde_json::from_slice(&std::fs::read(&candidate).with_context(|| {
                    format!("read candidate analysis {}", candidate.display())
                })?)?;
            let report = compare_analysis_artifacts(&reference, &candidate);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.passes_acceptance {
                anyhow::bail!(
                    "differential semantic acceptance failed: {}",
                    report.acceptance_failures.join("; ")
                );
            }
            Ok(())
        }
        Commands::LineageDifferential {
            before,
            after,
            old_path,
            new_path,
        } => {
            let before: RepositorySnapshot = serde_json::from_slice(&std::fs::read(before)?)?;
            let after: RepositorySnapshot = serde_json::from_slice(&std::fs::read(after)?)?;
            let report = compare_incremental_identity(&before, &after, &old_path, &new_path);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.passes_acceptance {
                anyhow::bail!(
                    "incremental identity acceptance failed: {}",
                    report.acceptance_failures.join("; ")
                );
            }
            Ok(())
        }
        Commands::ValidateSemanticSnapshot { snapshot, language } => {
            let snapshot: RepositorySnapshot = serde_json::from_slice(&std::fs::read(snapshot)?)?;
            let language = parse_language(&language)?;
            let report = validate_semantic_snapshot(&snapshot, language);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if !report.passes_acceptance {
                anyhow::bail!(
                    "semantic snapshot acceptance failed: {}",
                    report.acceptance_failures.join("; ")
                );
            }
            Ok(())
        }
        Commands::InstallLsp { tool, yes } => {
            let tool = lsp_tools()
                .iter()
                .find(|candidate| candidate.id == tool)
                .ok_or_else(|| anyhow::anyhow!("unknown owned LSP tool `{tool}`"))?;
            let install_root = dirs::data_dir()
                .ok_or_else(|| anyhow::anyhow!("XDG data directory is unavailable"))?
                .join("archpilot/lsp");
            let executable = install_lsp_tool(tool, &install_root, yes).await?;
            println!(
                "installed {} {} at {}; install bubblewrap before semantic launch",
                tool.id,
                tool.version,
                executable.display()
            );
            Ok(())
        }
    }
}

fn parse_language(value: &str) -> Result<Language> {
    match value.to_ascii_lowercase().as_str() {
        "python" => Ok(Language::Python),
        "typescript" => Ok(Language::TypeScript),
        "javascript" => Ok(Language::JavaScript),
        "go" => Ok(Language::Go),
        "java" => Ok(Language::Java),
        "php" => Ok(Language::Php),
        "rust" => Ok(Language::Rust),
        "csharp" | "c#" => Ok(Language::CSharp),
        _ => anyhow::bail!("unsupported language `{value}`"),
    }
}

fn doctor(model: Option<&str>) -> Result<()> {
    println!("ArchPilot {}", env!("CARGO_PKG_VERSION"));
    let store = SessionStore::open_default().context("session database is not writable")?;
    println!("session database: {} [ok]", store.path().display());
    println!("\nProviders:");
    for (provider, available) in available_providers() {
        println!(
            "  {provider:<14} {}",
            if available {
                "configured"
            } else {
                "not configured"
            }
        );
    }
    println!("\nCredentials are never displayed.");
    if let Some(model) = model {
        match HttpProvider::from_model_reference(model) {
            Ok((provider, wire_model)) => println!(
                "model validation: {model} [ok; provider={}, wire-model={wire_model}]",
                provider.id()
            ),
            Err(error) => println!("model validation: {model} [error: {error}]"),
        }
    }
    let sandbox = match sandbox_availability() {
        SandboxAvailability::Verified(path) => {
            format!("verified bubblewrap boundary ({})", path.display())
        }
        SandboxAvailability::ProbeFailed(path) => {
            format!(
                "blocked: bubblewrap isolation probe failed ({})",
                path.display()
            )
        }
        SandboxAvailability::Missing => "blocked: bubblewrap missing".to_owned(),
    };
    println!("\nLSP sandbox: {sandbox}");
    println!("\nOptional semantic analyzers:");
    for tool in lsp_tools() {
        let status = match tool.availability() {
            LspAvailability::Available { .. } => "available (sandboxed)",
            LspAvailability::BlockedWithoutSandbox { .. } => "blocked: bubblewrap missing",
            LspAvailability::BlockedWithUnverifiedSandbox { .. } => {
                "blocked: bubblewrap isolation probe failed"
            }
            LspAvailability::UnverifiedVersion { .. } => {
                "blocked: installed version does not match pinned manifest"
            }
            LspAvailability::UnverifiedRuntime { .. } => {
                "blocked: required runtime does not match pinned manifest"
            }
            LspAvailability::Missing => "missing (tree-sitter fallback)",
        };
        println!(
            "  {:<28} {status}; pinned={}, license={}, runtime={}",
            tool.executable,
            tool.version,
            tool.license,
            tool.required_runtime.map_or_else(
                || "native".to_owned(),
                |runtime| format!(
                    "{runtime} {}",
                    tool.runtime_version.unwrap_or("version unavailable")
                )
            )
        );
    }
    println!("\nSource-changing tools: disabled by design");
    Ok(())
}

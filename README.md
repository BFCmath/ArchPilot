# ArchPilot

ArchPilot is a native, read-only architecture intelligence TUI for local repositories. It analyzes source in process, stores reproducible architecture knowledge beside the repository, and keeps conversations in XDG application state.

```bash
cargo build --release
./target/release/archpilot chat /path/to/repository
```

The native terminal interface supports a virtualized Markdown transcript, complete keyboard and mouse scrolling, sticky-tail streaming, text selection/copy, multiline Unicode input, command and slash completion, responsive sidebar, dialogs, durable sessions, model selection, prompt queuing, and cancellation. Press `Ctrl+P` for commands or `Ctrl+X` for leader shortcuts. See [the interaction behavior matrix](docs/TUI_BEHAVIOR.md).

No Python, Bun, or external node checkout is needed to build or run it.

## What works natively

- Managed LSP semantic enrichment for Python, TypeScript/JavaScript, Go, Java, PHP, Rust, and C#, with an explicit tree-sitter fallback and visible degradation.
- Definitions, references, calls, imports, implementation and hierarchy relations with qualified symbol identities, call sites, provenance, confidence, and source spans.
- Six graph layers, deterministic seeded Leiden clustering, stable component lineage, validated model abstraction, exact-formula health findings, evidence, feature impact, and blast-radius paths.
- Crash-recoverable schema-v2 knowledge under `.archpilot/`, with an fsynced rollback journal and serialized readers/writers, freshness classification, clean legacy-artifact archival, SQLite knowledge export, Mermaid text, and a self-contained HTML graph.
- Durable SQLite sessions, continuation, transcript restoration, FIFO prompt admission, streaming model responses, cancellation isolation, and offline answers.
- Native provider protocols for OpenAI-compatible APIs, Azure OpenAI, Anthropic, Gemini, Cohere, and Ollama. Bedrock is catalogued but reports a precise unsupported-adapter error in this build.
- A reducer-driven Ratatui interface with a grapheme-safe multiline prompt and guaranteed terminal restoration. `/graph` opens the self-contained local SVG graph in the system browser; the graph keybinding keeps the in-terminal component picker.

Language servers are attempted when a manifest-owned executable and Bubblewrap
sandbox are present and a fixed namespace/read-only-bind probe succeeds. Unsafe
launch remains disabled by default. Managed children receive an empty environment
plus only runtime paths, cache-backed `HOME`, temporary-directory, and locale
allowlists; provider credentials are never inherited. Owned executable receipts
are rehashed before launch, and declared Node/Java/.NET runtimes must report their
pinned versions. The pinned
`rust-analyzer` can be installed only with explicit consent:

```bash
archpilot install-lsp rust-analyzer --yes
```

Incremental refresh fingerprints files, detects renames/deletes, invalidates the
reverse dependency region, opens only affected LSP documents, and preserves
component identity with overlap lineage. A failed or interrupted refresh is
recovered from the durable artifact journal before a reader can observe it.

## Commands

```text
/help
/summary
/components
/risks
/risk
/risk <number|name|id>
/impact <feature-or-change-intent>
/blast <file-or-component>
/evidence
/evidence all
/methods [query]
/definitions <symbol>
/references <symbol>
/callpath <source> <target>
/hierarchy [symbol]
/packages
/provenance [relation]
/diagnostics
/abstraction
/enrich
/json
/json raw
/graph                 open the local architecture graph in a browser
/refresh [full]
/refresh_status
/model [provider/model]
/sessions
/cancel
/exit
```

Risk workflow: run `/risks` to see a ranked, numbered overview. Then use `/risk 1`
or `/risk <component-or-finding>` for a decision-ready explanation with likely
consequences, validation areas, source evidence, and unknowns. Follow it with
`/evidence` or `/blast <entity>` when you need to inspect the dependency details.

Impact analysis is hybrid: when a model is configured, it interprets the requested
change and proposes repository anchors; ArchPilot validates those anchors against the
snapshot and computes all graph paths and evidence deterministically. Offline mode
uses artifact matching only and clearly reports unknowns instead of inventing impact.
With the default `enrichment = "ask"` policy, `/enrich` explicitly authorizes one
cancellable architecture-abstraction request. Unknown IDs or evidence fail strict
validation, malformed output is retried once, and failure records a deterministic
degraded fallback without fabricating repository structure.

Session continuation:

```bash
archpilot chat <repo> --continue
archpilot chat <repo> --session <id>
archpilot chat <repo> --model <provider/model>
archpilot chat <repo> --offline
archpilot doctor
archpilot doctor --model openrouter/deepseek/deepseek-v4-flash
```

## Configuration and credentials

Global configuration is `~/.config/archpilot/config.toml`. A repository may provide `.archpilot.toml` for non-secret analysis/model choices. Environment variables override the configured model.

```toml
model = "openrouter/anthropic/claude-sonnet-4"
enrichment = "ask"
max_file_bytes = 4194304
allow_unsandboxed_lsp = false
```

Provider credentials are read from environment variables (e.g., `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`, `GOOGLE_API_KEY`) and automatically loaded from standard `.env` files. Repository-local secret-like keys in `.archpilot.toml` are rejected.

## Storage and read-only boundary

- `.archpilot/` contains only versioned architecture knowledge and generated graph/report artifacts.
- `~/.local/state/archpilot/archpilot.db` contains sessions, messages, selections, and report snapshots.
- Source reads canonicalize paths and reject absolute paths, traversal, and symlink escapes.
- There are no shell, editing, patching, deletion, web, plugin, or subagent tools in the architecture-agent runtime.

The authoritative behavioral contract is [ARCHPILOT_PRODUCT_REQUIREMENTS.md](ARCHPILOT_PRODUCT_REQUIREMENTS.md). Implementation boundaries are described in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Development gates

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo check --manifest-path fuzz/Cargo.toml --bins
scripts/performance-baseline.sh
scripts/tui-pty-smoke.sh
# Requires all pinned analyzers, verified Bubblewrap, and authentic captures:
scripts/semantic-release-gates.sh
```

The workspace is MIT licensed. Upstream research attribution is retained in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md); neither upstream project is linked or required at runtime.

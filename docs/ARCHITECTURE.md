# Native architecture

ArchPilot is a seven-crate Rust workspace with one-way ownership boundaries:

```text
archpilot-cli → archpilot-tui → archpilot-agent → archpilot-analysis
                            ↘ archpilot-provider  ↘ archpilot-core
                             archpilot-session    ↗
```

`archpilot-core` owns versioned domain/report contracts and safe repository-path resolution. `archpilot-analysis` owns discovery, parsers, graph construction, Leiden clustering, findings, deterministic impact/blast logic, freshness, and artifact transactions. `archpilot-provider` normalizes protocol streams. `archpilot-agent` admits only grounded read-only queries. `archpilot-session` owns XDG SQLite state. `archpilot-tui` is the single view-state reducer. `archpilot-cli` performs startup wiring and diagnostics.

## Trust boundary

Deterministic analysis is authoritative. Model output can explain the bounded snapshot but cannot mutate it. Impact and blast reports are constructed before prose generation and validate every evidence ID against the active snapshot. A query with no supported seed returns insufficient evidence instead of manufacturing a target.

Repository reads canonicalize both root and target. Absolute paths, `..` escapes, and symlink escapes fail closed. The only repository writes are explicit architecture artifacts under `.archpilot/`. Sessions are outside the repository.

## Knowledge transaction

A scan produces a `RepositorySnapshot` and `KnowledgeManifest`. Artifact readers
and writers share an exclusive advisory lock. A writer fully materializes and
fsyncs a staging directory, persists and fsyncs a rollback journal, and only then
renames the complete generation into `.archpilot/`. Loading first recovers any
interrupted journal and removes crash-orphaned staging directories, so a mixed
generation is never exposed after restart. Schema-v1 prototype artifacts are
archived once beneath `.archpilot/legacy/<timestamp>/`.

Freshness compares the complete discovered source inventory, including explicitly
excluded generated, binary, oversized, and symbolic-link entries. Incremental
refresh fingerprints source content, reuses unchanged parse results, detects
renames/deletes, expands invalidation through reverse dependencies, opens only the
affected LSP document frontier, and reclusters the touched prior-component region.
Untouched components are reused. Changed communities are matched by maximum member
overlap and record split/merge/rename lineage. Leiden uses seed 42 and deterministic
entity ordering over accumulated, weighted semantic symbol/method edges. It evaluates
raw-symbol, enclosing-class, and file-aggregated graph levels, filters singleton
communities when scoring, and selects by non-singleton coverage with a 75% early-stop
threshold. File ownership is mapped back after clustering and never becomes a Leiden
edge; uncovered symbols and files remain explicit fallback components. Analyzer-version
provenance is carried through refreshes that do not reopen unchanged documents, keeping
cache keys stable without pretending a new server run occurred. Published LSP
diagnostics for unchanged documents are retained while diagnostics for reopened
documents are replaced. Failed persistence leaves the last complete artifact set
loadable.

## Semantic analysis policy

Tree-sitter is the in-process fallback and physical-span source inspector. Managed
language servers provide qualified symbol identity, definitions, references,
implementations, type/call hierarchy, diagnostics, and UTF-16-correct locations.
Adapters own per-language launch, project-root, readiness, naming, edge, package,
diagnostic, and shutdown policies. System executables must report the manifest-pinned
version; owned installs require explicit consent and checksum verification.
`archpilot doctor` reports compatibility and separately verifies Bubblewrap with a
fixed namespace, process/device mount, and read-only system-bind probe. Repository
source is mounted read-only, writable caches are narrowly scoped, and unsandboxed
launches are disabled by default. Missing or unsupported capabilities produce visible
degraded diagnostics rather than invented semantic records.

LSP processes start with an empty environment. ArchPilot adds only a deterministic
runtime path, cache-backed home/build directories, `/tmp`, and locale variables, so
provider credentials and unrelated host configuration are not inherited. Owned
install receipts bind the source archive checksum to the installed executable hash
and are revalidated on every launch. Declared Node, Java, and .NET runtimes must also
report their manifest-pinned versions. Consent-gated downloads are streamed through
a hard 128 MiB cap even when the server omits `Content-Length`; decompression has a
separate 256 MiB ceiling.

Initialization, individual requests, shutdown, and whole-project enrichment each
have independent bounded timeouts. The project budget scales from 135 seconds for
one document to a hard 900-second ceiling; timeout still attempts graceful shutdown
and leaves the explicit tree-sitter degradation in place. Project enrichment runs
against a staged parse graph and commits only after enrichment and server shutdown
both complete, so timeout or process failure cannot leak a half-applied semantic
graph.

## Semantic artifacts and abstraction

The canonical snapshot contains physical symbols, aliases, evidence-backed edges,
six graph layers, cluster lineage, exact-formula health findings, and truthful file
coverage. `analysis.json`, SQLite, Markdown/Mermaid, and the self-contained HTML
renderer are generated from that same snapshot; there is no independent reduced
visual graph.

Model abstraction is downstream of static clustering. Structured output may name
and group only known clusters and cite only known files, methods, relations, and
evidence. Validation retries malformed output once and then records a deterministic
degraded fallback. The default `ask` policy requires the explicit `/enrich` command;
the request is cancellable and its result is discarded if the base snapshot changes.

## Provider boundary

The provider crate owns HTTP wire formats and yields normalized text, reasoning, tool-call, usage, finish, and error events. The TUI attaches a monotonically increasing operation identity to every stream, so late events from cancelled requests cannot corrupt a later response. Credentials are resolved from environment variables and redacted from provider error text.

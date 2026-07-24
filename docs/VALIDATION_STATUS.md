# Semantic validation status

Last run: 2026-07-24.

This is an evidence log, not a completion claim. The real-server and
differential semantic gates remain release blockers.

## Passing gates

- 124 tests pass across the workspace; the only ignored test is the external
  pinned/sandboxed real-`rust-analyzer` gate forced by the semantic release runner.
- `cargo fmt --all --check`
- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo test --workspace --all-targets --locked`
- `cargo doc --workspace --no-deps --locked`
- Managed fake-server framing, malformed response, timeout, cancellation,
  diagnostics, process-exit, duplicate symbol, definition, reference,
  implementation, call-hierarchy, and type-hierarchy coverage.
- LSP diagnostic tag/code/source signals are retained in evidence; an
  `Unnecessary` diagnostic is grounded to its containing symbol and becomes an
  unused-code health finding with source span and evidence ID.
- LSP 3.17 pull diagnostics are advertised, negotiated from
  `diagnosticProvider`, requested per affected open document, merged with
  published diagnostics, and grounded through the same evidence pipeline.
- Health denominators now count the exact eligible entity population for each
  check (for example, callable entities only for function size), and health
  exclusions remove ignored files, symbols, and wholly ignored components from
  both findings and denominators.
- Default test, fixture, mock, generated, example, bundle, and
  build-config health exclusions are applied before repository-specific
  `.healthignore` rules.
- Circular dependencies are detected on text-derived package dependency edges,
  and package-instability denominators include only coupled packages, matching
  the current upstream check populations.
- God-class and god-module findings use independently configurable callable,
  source-line, and unique external-call thresholds. Each finding records the
  exact metric and threshold that triggered it; the former arbitrary file-size
  and component-size penalties are not part of the score.
- Per-check severities are configurable through `check_severities` and are
  deserialized as the strict `info`, `warning`, or `critical` domain enum.
- Component cohesion excludes containment edges and its denominator includes
  only components with at least one measurable internal or boundary dependency.
- Per-request and startup timeouts are complemented by a bounded whole-project
  semantic budget (135 to 900 seconds) followed by graceful shutdown/fallback.
- A semantic transaction test proves staged LSP mutations are discarded unless the
  bounded project pass and shutdown explicitly commit.
- Language-specific workspace readiness/status handling, pre-overlay probes,
  asynchronous diagnostic quiescence, pinned-version rejection, and nearest
  project-root selection for monorepositories.
- Sandbox availability is reported independently and requires a successful fixed
  Bubblewrap namespace/read-only-bind probe before any default LSP launch.
- Default-policy server and runtime `--version` probes also execute only after,
  and inside, that verified Bubblewrap boundary. The explicit unsafe-launch
  opt-in is the only path that permits an unsandboxed probe.
- Go and Rust runtime search paths are derived from executable/toolchain
  filesystem layout and pinned toolchain files. Launch preparation no longer
  executes host `go env GOROOT` or `rustc --print sysroot` probes.
- Server version-probe arguments are manifest-owned per tool; notably, pinned
  `gopls` validation uses its `version` subcommand rather than the invalid
  generic `--version` assumption.
- Managed LSP children inherit no host environment or provider credentials; fake
  process tests verify the runtime/cache/locale allowlist. Owned-install receipts
  detect post-install executable tampering, and declared runtime versions are
  enforced alongside server versions.
- LSP server-initiated `workspace/applyEdit` requests are answered with
  `applied: false` and a read-only failure reason; no edit is delegated to the
  filesystem.
- Installer tests cover checksum failure, atomic overwrite refusal, executable
  permissions, receipt validation, post-install tampering, and chunked-transfer
  overflow before buffering.
- Eight-language syntax/degradation fixture under the 10-second test ceiling,
  plus per-language Unicode-path, malformed-syntax, generated-source,
  NUL-binary, symlink exclusion, and physically distinct duplicate-short-name
  coverage.
- The checked-in 100-file Linux performance baseline completed a full scan in
  495 ms and a one-file incremental scan in 550 ms on this host, verified 99
  unchanged-file parse reuses, and enforces 60/30-second CI ceilings.
- Cluster-cache source-tree digests bind normalized paths as well as content
  fingerprints, so a content-preserving rename invalidates the cache key.
- Loaded cluster caches must exactly match the snapshot/manifest-derived cache
  document. CLI and TUI incremental reuse also require the current
  reuse-affecting analysis-policy hash; tampered or policy-mismatched caches are
  treated as incompatible.
- Freshness checks rehash analyzed source content in addition to comparing
  metadata, so a same-size rewrite with colliding/preserved timestamps is stale.
- Local imports and unresolved external imports retain distinct import and
  package-dependency edges. External package identities use language-specific
  normalization and retain import spans, evidence IDs, and tree-sitter/graph
  provenance; unresolved syntax-only identities carry explicit degraded
  confidence rather than pretending LSP resolution.
- Incremental changed/dependent frontier, affected LSP documents, rename/delete
  reconciliation, touched-component-only reclustering, read-only source snapshot,
  and failed-refresh atomic rollback tests. Artifact persistence additionally
  passes concurrent-writer, interrupted-generation, malformed-journal, and
  crash-orphan cleanup tests under an exclusive reader/writer lock.
- Stable component identity uses deterministic maximum-weight bipartite member
  overlap, preserving the greatest total continuity across simultaneous
  split/merge events rather than a greedy approximation. Unique semantic
  name/kind and content-hash translation preserves continuity when unchanged
  members move to different physical lines; ambiguous overloads are not guessed.
- Unchanged incremental refreshes retain prior semantic analyzer-version provenance
  in both snapshot and manifest, avoid false cluster-cache invalidation, and retain
  LSP diagnostics for documents outside the changed frontier.
- UTF-16 LSP positions are converted to physical UTF-8 byte columns, and
  generated, binary, oversized, and symbolic-link source exclusions are explicit
  in file coverage and manifest freshness.
- Unified semantic artifacts with component/file/method expansion, method
  content hashes, nested relations, source edges, call sites, lineage, and
  static/LLM provenance.
- The unified JSON and HTML graph documents are asserted to expose identical
  component edge sets; HTML call sites remain structured rather than colon-split
  strings, including paths containing reserved characters.
- Canonical method keys include physical spans and symbol kind; an overloaded Java
  fixture proves both same-qualified-name methods remain indexed and referenced.
- Seeded Leiden consumes accumulated weighted semantic symbol/method edges and
  evaluates raw, enclosing-class, and file-aggregated levels with minimum
  community size 2, scored non-singleton coverage, and the 75% early-stop
  threshold. File ownership is mapped only after clustering. Fixtures prove two
  methods in one physical file can belong to different deterministic semantic
  communities, and uncovered singletons/files remain explicit.
- Method content hashes are captured from the exact analyzed source bytes,
  including original line endings; artifact generation cannot silently re-read
  changed source and mix generations.
- LSP range conversion uses a single per-pass source snapshot, and final snapshot
  construction re-hashes every analyzed file and fails if an external writer
  changed source during analysis.
- Flat LSP `SymbolInformation` containers preserve qualified identity and parent
  linkage even when children arrive before parents. Outgoing call-hierarchy
  results without `fromRanges` retain the edge without fabricating a call site.
- Consent-gated, checksum-verified, atomic installation path for the pinned
  `rust-analyzer` release. It has not been executed because consent and a
  verified sandbox are still required.
- Default-policy model abstraction can be authorized once with `/enrich`; it is
  cancellable, validates names/descriptions/membership/evidence, rejects snapshot
  races, and regenerates artifacts without a source reparse.
- Parser arbitrary-byte and dense cyclic graph boundedness tests. The libFuzzer
  parser and graph targets also completed 30-second runs in sanitizer-free mode
  (nightly Rust is not installed on this host) without a crash; the graph target
  executed 5,946,947 inputs.
- TUI startup and `/exit` complete successfully through a real pseudo-terminal
  while analyzing a temporary read-only fixture.
- RustSec audit using advisory database commit
  `1abf7a8c1822223a38e99f652bc232071c44a86d`: 412 locked dependencies,
  zero vulnerabilities. Informational unmaintained warnings remain for
  transitive `bincode 1.3.3` and `yaml-rust 0.4.5`.
- The separate fuzz lockfile has 256 dependencies and zero known
  vulnerabilities.
- `cargo-deny 0.20.2` passes advisories, licenses, bans, and sources against the
  checked-in Linux release policy in `deny.toml`.
- A freshly generated self-contained `graph.html` passes `node --check`, and
  its sibling `analysis.json` is non-empty.

## Current release-runner stop

`scripts/semantic-release-gates.sh` stops at its first mandatory gate because
Bubblewrap is missing. Default policy now refuses to execute even the installed
rustup `rust-analyzer` shim's version probe until a verified sandbox exists.
The runner therefore has not reached the pinned-version check or the eight
per-language differential captures. Installing the checksum-pinned analyzer and
sandbox package requires explicit user consent; neither has been installed by
this validation run.

## External differential run

Reference:

- repository commit `cf20e33af49f50a3dad0557c0b9780ba63bcabed`;
- captured `.archpilot/analysis.json` generated by baseline static engine;
- upstream implementation inspected at
  `96c60153f5169102d49dc3cf4150293df0db1eb0`.

Candidate was generated in a temporary copy with source and existing knowledge
artifacts excluded. No source checkout was modified.

```json
{
  "reference_files": 75,
  "candidate_files": 182,
  "file_coverage": 1.0,
  "reference_methods": 445,
  "candidate_methods": 221,
  "physical_method_coverage": 0.16404494382022472,
  "qualified_method_coverage": 0.0,
  "reference_component_relations": 8,
  "candidate_component_relations": 13,
  "reference_source_edges": 0,
  "candidate_source_edges": 76,
  "source_edge_coverage": null
}
```

The captured reference contains LLM component relations but no `all_edges`, so
source-edge coverage is deliberately reported as `null`, not a passing 100%.
The method results fail the semantic acceptance threshold because no real
TypeScript LSP was available on the host. This run proves the comparator and
file coverage only; it does not satisfy differential semantic validation.
The comparator now also rejects absent reference evidence and measures call sites,
edge provenance, hierarchy, package dependencies, maximum-overlap component
membership, health findings, and candidate lineage. The historical JSON above
predates those fields and remains a failing evidence record rather than being
silently reclassified.
The semantic release runner additionally renames one real source in each
per-language temporary candidate, performs an incremental analysis, and requires
the old path to disappear, the new path to appear, a prior-lineage match, and at
least one maximum-overlap component ID to remain stable.
Before comparison, every candidate must also pass
`validate-semantic-snapshot`: it must record the exact pinned server version,
contain LSP-derived symbols and relations for that language, and contain no
language-server launch-policy failure. A fallback-only candidate is therefore a
hard release failure even if its syntax coverage happens to score highly.
Reference metadata validation also binds every future capture to its SHA-256,
fixture-tree digest, expected language, reference repository/full commit,
timestamp, and nonempty generation command.

## Exact commands

```text
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
cargo doc --workspace --no-deps --locked
/tmp/archpilot-audit/bin/cargo-audit audit --file Cargo.lock --json
cargo metadata --format-version 1 --locked
/tmp/archpilot-deny/bin/cargo-deny check advisories licenses bans sources
scripts/tui-pty-smoke.sh
scripts/performance-baseline.sh
cargo run -p archpilot -- analyze <temporary-repository-copy> --full
cargo run -p archpilot -- differential <reference-analysis.json> <candidate-analysis.json>
cargo run -p archpilot -- validate-semantic-snapshot <snapshot.json> --language <language>
cargo run -p archpilot -- lineage-differential <before-snapshot.json> <after-snapshot.json> --old-path <old> --new-path <new>
cargo check --manifest-path fuzz/Cargo.toml --bins
scripts/semantic-release-gates.sh
```

## Open blockers

- Install and checksum-verify at least one manifest-pinned real language server
  with explicit user consent.
- Run it inside a verified Linux sandbox; this host currently has no
  `bubblewrap`.
- Capture per-language reference fixtures with source edges and call sites,
  then meet documented semantic coverage thresholds.
- Execute the checked-in libFuzzer targets under nightly locally; CI has
  30-second parser and graph mutation-fuzz jobs configured.

The fail-closed semantic release runner currently stops at the first external
gate with `SandboxRequired`. Once Bubblewrap is present and verified, the
installed rustup shim is expected to fail the subsequent pinned
`rust-analyzer 2026-07-20` check unless the consent-gated owned release is also
installed. After the real-server gate passes, the runner requires authentic,
metadata-bearing reference captures for all eight languages and regenerates
every ArchPilot candidate in a temporary repository before invoking the
threshold comparator.

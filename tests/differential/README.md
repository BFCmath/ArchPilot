# Differential reference captures

This directory intentionally contains no fabricated golden results.

Release validation requires one subdirectory for each v1 language:

```text
python/
typescript/
javascript/
go/
java/
php/
rust/
csharp/
```

Each subdirectory must contain:

- `analysis.json`: the reference analysis capture produced from the matching
  checked-in language fixture;
- `reference-metadata.json`: upstream commit, fixture source-tree digest,
  reference command/version, generation timestamp, and capture SHA-256.

Metadata schema:

```json
{
  "schema_version": 1,
  "language": "rust",
  "upstream_repository": "https://github.com/ArchPilot/ArchPilot",
  "upstream_commit": "40-lowercase-or-uppercase-hex-characters",
  "fixture_source_digest": "sha256-produced-by-ArchPilot",
  "generation_command": ["archpilot", "..."],
  "generated_at": "2026-07-24T00:00:00Z",
  "capture_sha256": "sha256-of-analysis.json"
}
```

Captures must include method identities, source edges, call sites, hierarchy,
package relationships, components, and health findings. A capture lacking any
semantic category is unverifiable and fails the comparator. Do not hand-author or
backfill missing semantic records.

Run `scripts/semantic-release-gates.sh` only in an environment with every
manifest-pinned language server and a verified Bubblewrap boundary. The script
generates ArchPilot candidates in a temporary directory and never writes into
these source fixtures.

#!/bin/sh
set -eu

PROJECT_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ARCHPILOT_BIN=${ARCHPILOT_BIN:-"$PROJECT_ROOT/target/debug/archpilot"}
FIXTURE_ROOT="$PROJECT_ROOT/crates/archpilot-analysis/tests/fixtures/languages"
REFERENCE_ROOT=${ARCHPILOT_DIFFERENTIAL_REFERENCES:-"$PROJECT_ROOT/tests/differential"}
WORK_ROOT=$(mktemp -d /tmp/archpilot-semantic-release.XXXXXX)

cleanup() {
  case "$WORK_ROOT" in
    /tmp/archpilot-semantic-release.*) rm -rf -- "$WORK_ROOT" ;;
  esac
}
trap cleanup EXIT INT TERM

cd "$PROJECT_ROOT"
cargo build --workspace --all-targets --locked
cargo test -p archpilot-analysis \
  lsp::tests::real_rust_analyzer_completes_sandboxed_semantic_handshake_when_installed \
  -- --ignored --exact

missing=0
for language in python typescript javascript go java php rust csharp; do
  reference="$REFERENCE_ROOT/$language/analysis.json"
  metadata="$REFERENCE_ROOT/$language/reference-metadata.json"
  if [ ! -s "$reference" ] || [ ! -s "$metadata" ]; then
    echo "missing authenticated differential capture for $language" >&2
    missing=1
  fi
done
[ "$missing" -eq 0 ] || exit 2

for language in python typescript javascript go java php rust csharp; do
  repository="$WORK_ROOT/$language/repository"
  mkdir -p "$repository"
  cp -R "$FIXTURE_ROOT/$language/." "$repository/"
  "$ARCHPILOT_BIN" analyze "$repository" --full
  "$ARCHPILOT_BIN" validate-semantic-snapshot \
    "$repository/.archpilot/snapshot.json" \
    --language "$language"
  "$ARCHPILOT_BIN" differential \
    "$REFERENCE_ROOT/$language/analysis.json" \
    "$repository/.archpilot/analysis.json" \
    --reference-metadata "$REFERENCE_ROOT/$language/reference-metadata.json" \
    --fixture "$FIXTURE_ROOT/$language" \
    --expected-language "$language"
  before_snapshot="$WORK_ROOT/$language/before-snapshot.json"
  cp "$repository/.archpilot/snapshot.json" "$before_snapshot"
  case "$language" in
    python) old_path="service.py"; new_path="renamed/service.py" ;;
    typescript) old_path="service.ts"; new_path="renamed/service.ts" ;;
    javascript) old_path="service.js"; new_path="renamed/service.js" ;;
    go) old_path="service/service.go"; new_path="renamed/service.go" ;;
    java) old_path="service/Worker.java"; new_path="renamed/Worker.java" ;;
    php) old_path="Service.php"; new_path="renamed/Service.php" ;;
    rust) old_path="service.rs"; new_path="renamed/service.rs" ;;
    csharp) old_path="Service.cs"; new_path="renamed/Service.cs" ;;
  esac
  mkdir -p "$repository/renamed"
  mv "$repository/$old_path" "$repository/$new_path"
  "$ARCHPILOT_BIN" analyze "$repository"
  "$ARCHPILOT_BIN" lineage-differential \
    "$before_snapshot" \
    "$repository/.archpilot/snapshot.json" \
    --old-path "$old_path" \
    --new-path "$new_path"
done

echo "all real-LSP, per-language semantic, and incremental-lineage release gates passed"

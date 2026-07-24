#!/bin/sh
set -eu

PROJECT_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ARCHPILOT_BIN=${ARCHPILOT_BIN:-"$PROJECT_ROOT/target/debug/archpilot"}
PERF_ROOT=$(mktemp -d /tmp/archpilot-performance.XXXXXX)

cleanup() {
  case "$PERF_ROOT" in
    /tmp/archpilot-performance.*) rm -rf -- "$PERF_ROOT" ;;
  esac
}
trap cleanup EXIT INT TERM

if [ ! -x "$ARCHPILOT_BIN" ]; then
  cargo build --manifest-path "$PROJECT_ROOT/Cargo.toml" --locked
fi

index=1
while [ "$index" -le 100 ]; do
  printf 'pub fn item_%s() -> usize { %s }\n' "$index" "$index" \
    > "$PERF_ROOT/file_$index.rs"
  index=$((index + 1))
done

full_started=$(date +%s%N)
"$ARCHPILOT_BIN" analyze "$PERF_ROOT" --full >/dev/null
full_milliseconds=$((($(date +%s%N) - full_started) / 1000000))

printf 'pub fn item_100() -> usize { 101 }\n' > "$PERF_ROOT/file_100.rs"
incremental_started=$(date +%s%N)
"$ARCHPILOT_BIN" analyze "$PERF_ROOT" >/dev/null
incremental_milliseconds=$((($(date +%s%N) - incremental_started) / 1000000))

grep -q 'incremental refresh reused 99 unchanged files' \
  "$PERF_ROOT/.archpilot/snapshot.json"

if [ "$full_milliseconds" -gt 60000 ]; then
  echo "full 100-file analysis exceeded 60-second baseline: ${full_milliseconds}ms" >&2
  exit 1
fi
if [ "$incremental_milliseconds" -gt 30000 ]; then
  echo "one-file incremental analysis exceeded 30-second baseline: ${incremental_milliseconds}ms" >&2
  exit 1
fi

printf 'full_100_files_milliseconds=%s\nincremental_1_of_100_milliseconds=%s\nreused_files=99\n' \
  "$full_milliseconds" "$incremental_milliseconds"

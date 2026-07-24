#!/bin/sh
set -eu

ARCHPILOT_BIN=${1:-target/debug/archpilot}
PTY_REPO=$(mktemp -d /tmp/archpilot-pty.XXXXXX)
cleanup() {
  case "$PTY_REPO" in
    /tmp/archpilot-pty.*) rm -rf -- "$PTY_REPO" ;;
  esac
}
trap cleanup EXIT INT TERM

printf 'fn main() {}\n' >"$PTY_REPO/main.rs"
(sleep 4; printf '/exit\r') |
  timeout 25 script -qfec "$ARCHPILOT_BIN chat \"$PTY_REPO\" --offline" /dev/null \
    >/dev/null 2>&1

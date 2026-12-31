#!/bin/bash
# Everything that has to pass before a commit: format, lints and tests, at the same time.
# usage: check.sh [words that select tests]. Clippy builds in a folder of its own, so as not to wait.
cd "$(dirname "$0")/.." || exit 1
logs=$(mktemp -d); trap 'rm -rf "$logs"' EXIT
cargo fmt --check >"$logs/format" 2>&1 & format=$!
CARGO_TARGET_DIR=target/clippy cargo clippy --all-targets -- -D warnings >"$logs/lints" 2>&1 & lints=$!
cargo test -- "$@" >"$logs/tests" 2>&1 & tests=$!
failed=0
for part in format lints tests; do
  if wait "${!part}"; then echo "$part: ok"; else failed=1; echo "$part: FAILED"; tail -60 "$logs/$part"; fi
done
grep "^test result" "$logs/tests"
exit $failed

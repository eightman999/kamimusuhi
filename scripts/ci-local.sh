#!/usr/bin/env bash
# Local CI gate. This script is the source of truth for "green"; hosted CI is
# optional and must run exactly these steps.
set -euo pipefail

cd "$(dirname "$0")/.."

# Bound every stage: a stall (dependency fetch, rustc, a hanging test) must
# become a loud failure at the stage that stalled — the "==>" markers in the
# uploaded ci.log then name it — not a silent job kill. Bounds are generous
# against the healthy gate, which finishes in well under ten minutes.
# `timeout` is GNU coreutils — absent on macOS dev machines, which run
# unbounded there.
bound() {
  if command -v timeout >/dev/null 2>&1; then
    timeout -k 30 "$@"
  else
    local _seconds="$1"
    shift
    "$@"
  fi
}

echo "==> README, Wiki and resident interface"
bound 60 python3 scripts/check-docs.py
bound 30 python3 -B scripts/test_check_docs.py

echo "==> cargo fmt --check"
bound 120 cargo fmt --all -- --check

echo "==> cargo clippy"
bound 600 cargo clippy --locked --workspace --all-targets --all-features -- -D warnings

echo "==> build resident and runtime executables"
# Unit tests also launch the real subprocess boundary. `cargo test --lib`
# does not build this executable, and a developer's old target/ can hide it.
bound 600 cargo build --locked -p kamimusuhi-runtime -p kamimusuhi-resident \
  --bin kamimusuhi-runtime --bin kamimusuhi
echo "==> local continuity, HTTP dialogue and stopped-node restore"
target_dir="$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
bound 120 python3 scripts/demo-local.py --bin-dir "$target_dir/debug"

echo "==> cargo test"
bound 900 env -u HAI_API_KEY -u TYPESAFE_API_KEY cargo test --locked --workspace

echo "==> core dependency boundary"
# kamimusuhi-core must not pull in storage clients, HTTP clients, provider SDKs,
# accelerator backends, vector databases or speech libraries (plan §3.1).
forbidden='^(rusqlite|libsqlite3-sys|sqlx|reqwest|hyper|ureq|tokio|async-openai|openai|anthropic|cudarc|metal|qdrant-client|lancedb|whisper-rs|tts)( |$)'
core_tree="$(cargo tree --locked -p kamimusuhi-core -e normal --prefix none | awk '{print $1}' | sort -u)"
if hits="$(printf '%s\n' "$core_tree" | grep -E "$forbidden")"; then
  echo "kamimusuhi-core depends on forbidden crates:" >&2
  echo "$hits" >&2
  exit 1
fi
echo "kamimusuhi-core dependency tree is clean"

echo "==> local CI passed"

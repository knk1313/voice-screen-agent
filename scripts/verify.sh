#!/usr/bin/env bash
# Everything a change must pass before it is merged.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
if [[ "$(uname)" == "Darwin" ]]; then
  cargo build --workspace
else
  scripts/check-macos.sh --workspace --all-targets
  VSA_CARGO_CMD=clippy scripts/check-macos.sh --workspace -- -D warnings
fi

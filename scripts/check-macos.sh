#!/usr/bin/env bash
# Type-check the workspace for macOS from a non-macOS host (no linking).
# Needs the std sources in the toolchain's sysroot (lib/rustlib/src/rust/library).
# On a Mac, plain `cargo build` is the real check.
set -euo pipefail
cd "$(dirname "$0")/.."
export RUSTC_BOOTSTRAP=1
exec cargo "${VSA_CARGO_CMD:-check}" -Zbuild-std=std,panic_abort --target aarch64-apple-darwin "$@"

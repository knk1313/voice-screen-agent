#!/usr/bin/env bash
# macOS 以外のホストから、ワークスペースを macOS 向けに型検査する(リンクはしない)。
# toolchain の sysroot に std のソースが必要(lib/rustlib/src/rust/library)。
# Mac では、素の `cargo build` が本来の検査になる。
set -euo pipefail
cd "$(dirname "$0")/.."
export RUSTC_BOOTSTRAP=1
# 一部のビルドスクリプトは、ターゲット向けに C ファイルをコンパイルする(objc2 の例外ヘルパー)。
if command -v clang >/dev/null 2>&1; then export CC_aarch64_apple_darwin="${CC_aarch64_apple_darwin:-clang}"; fi
exec cargo "${VSA_CARGO_CMD:-check}" -Zbuild-std=std,panic_abort --target aarch64-apple-darwin "$@"

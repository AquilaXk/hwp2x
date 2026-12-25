#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "[1/5] Running Rust clippy & tests..."
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --doc

echo "[2/5] Building native release CLI (hwp2x)..."
cargo build --release --bin hwp2x

echo "[3/5] Building wasm32-unknown-unknown release & JS bindings..."
cargo build --lib --target wasm32-unknown-unknown --release --features wasm
WASM_BINDGEN="${WASM_BINDGEN:-$(command -v wasm-bindgen || echo "$HOME/.local/bin/wasm-bindgen")}"
rm -rf pkg npm/core/pkg
mkdir -p pkg npm/core/pkg
"$WASM_BINDGEN" --target web --out-dir pkg target/wasm32-unknown-unknown/release/hwp2x.wasm
test -f pkg/hwp2x.js
test -f pkg/hwp2x_bg.wasm
cp -r pkg/* npm/core/pkg/

echo "[4/5] Running Node.js WASM end-to-end test..."
node scripts/test_wasm_node.mjs

echo "[5/5] Building hwp2x-studio & @hwp2x/core / @hwp2x/editor packages..."
(cd hwp2x-studio && npm run build)
(cd npm/core && npm run build)
(cd npm/editor && npm run build)

echo "ALL_BUILDS_AND_TESTS_PASSED"

#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CRATE_DIR="$ROOT_DIR/crates/nafaq-wasm"
OUT_DIR="$ROOT_DIR/public/wasm"

# macOS Apple Clang lacks the wasm32 target required by `ring`.
# Prefer Homebrew LLVM when present; Linux clang supports wasm32 natively.
if [[ -z "${CC_wasm32_unknown_unknown:-}" ]]; then
  if [[ -x "/opt/homebrew/opt/llvm/bin/clang" ]]; then
    export CC_wasm32_unknown_unknown="/opt/homebrew/opt/llvm/bin/clang"
    export AR_wasm32_unknown_unknown="/opt/homebrew/opt/llvm/bin/llvm-ar"
  elif [[ -x "/usr/local/opt/llvm/bin/clang" ]]; then
    export CC_wasm32_unknown_unknown="/usr/local/opt/llvm/bin/clang"
    export AR_wasm32_unknown_unknown="/usr/local/opt/llvm/bin/llvm-ar"
  fi
fi

mkdir -p "$OUT_DIR"

echo "Building nafaq-wasm for wasm32-unknown-unknown (release)..."
(cd "$CRATE_DIR" && cargo build --target wasm32-unknown-unknown --release)

echo "Generating wasm-bindgen web bindings into $OUT_DIR..."
wasm-bindgen \
  --target web \
  --out-dir "$OUT_DIR" \
  "$CRATE_DIR/target/wasm32-unknown-unknown/release/nafaq_wasm.wasm"

ls -lh "$OUT_DIR"

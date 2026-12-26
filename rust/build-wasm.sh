#!/bin/sh
set -eu
cd "$(dirname "$0")"
CARGO="${CARGO:-cargo}"
if [ ! -x "$CARGO" ] && [ -x "$HOME/.cargo/bin/cargo" ]; then
  CARGO="$HOME/.cargo/bin/cargo"
fi
"$CARGO" build --release --locked --target wasm32-unknown-unknown -p xls2llm-wasm
mkdir -p crates/wasm/pkg
cp target/wasm32-unknown-unknown/release/xls2llm_wasm.wasm crates/wasm/pkg/xls2llm_wasm.wasm

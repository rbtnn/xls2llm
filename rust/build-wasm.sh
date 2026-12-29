#!/bin/sh
set -eu
cd "$(dirname "$0")"
CARGO="${CARGO:-cargo}"
if [ ! -x "$CARGO" ] && [ -x "$HOME/.cargo/bin/cargo" ]; then
  CARGO="$HOME/.cargo/bin/cargo"
fi
# wasm は配布物なので、このビルドだけサイズ優先の設定にする
# （ネイティブの release ビルドには影響させない）。
"$CARGO" build --release --locked --target wasm32-unknown-unknown -p xls2llm-wasm \
  --config 'profile.release.lto="fat"' \
  --config 'profile.release.opt-level="z"' \
  --config 'profile.release.codegen-units=1' \
  --config 'profile.release.panic="abort"'
mkdir -p crates/wasm/pkg
cp target/wasm32-unknown-unknown/release/xls2llm_wasm.wasm crates/wasm/pkg/xls2llm_wasm.wasm

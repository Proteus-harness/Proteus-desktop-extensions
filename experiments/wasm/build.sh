#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="$PWD/target"
for plugin in tps markdown-render; do
    args=()
    if [[ "$plugin" == markdown-render ]]; then
        args+=(--features markdown-render)
    fi
    cargo +stable build --release --locked "${args[@]}"
    cp target/release/libproteus_benchmark.so "target/$plugin.so"
    cargo +stable build --release --locked "${args[@]}" --target wasm32-unknown-unknown
    cp target/wasm32-unknown-unknown/release/proteus_benchmark.wasm "target/$plugin.wasm"
done

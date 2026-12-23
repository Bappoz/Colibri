#!/bin/sh
# Monta a página em web/dist. Só precisa do alvo wasm32-unknown-unknown.
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release -p colibri-web --target wasm32-unknown-unknown
rm -rf web/dist
cp -r web/site web/dist
cp assets/teapot.obj assets/mountains.obj web/dist/models/
cp target/wasm32-unknown-unknown/release/colibri_web.wasm web/dist/colibri.wasm

#!/bin/sh
# Rebuild crates/baseline-ui/assets/editor.js from editor/src (one small ES module, minified).
# The Rust build never needs Node: commit the result. The server serves it under a
# content-hashed name (baseline_ui::assets), so caches bust when the bytes change.
#   cd editor && npm ci && sh build.sh
set -eu
cd "$(dirname "$0")"
npx tsc --noEmit -p .
npx esbuild src/main.ts --bundle --format=esm --target=es2022 --minify --legal-comments=none \
  --outfile=../crates/baseline-ui/assets/editor.js
raw=$(wc -c < ../crates/baseline-ui/assets/editor.js | tr -d ' ')
gz=$(gzip -9c ../crates/baseline-ui/assets/editor.js | wc -c | tr -d ' ')
printf 'editor.js: %s bytes, %s gzipped (budget 40960)\n' "$raw" "$gz"
[ "$gz" -le 40960 ] || { echo "over the 40KB budget" >&2; exit 1; }

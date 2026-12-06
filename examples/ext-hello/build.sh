#!/bin/sh
# Builds hello.bext, the sample extension's package: a tar of component.wasm, extension.toml,
# sample.json and CHANGELOG.md.
#
# Needs Rust's WebAssembly target once: rustup target add wasm32-unknown-unknown
# Usage: examples/ext-hello/build.sh [out-dir]   (default: this folder)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=$(mkdir -p "${1:-$here}" && cd "${1:-$here}" && pwd)
target_dir="$here/../../target/ext"
if command -v corgi >/dev/null 2>&1; then
  corgi build -C "$here/../.." -p ext-hello --release --target wasm32-unknown-unknown --target-dir "$target_dir"
else
  cargo build --manifest-path "$here/Cargo.toml" -p ext-hello --release --target wasm32-unknown-unknown --target-dir "$target_dir"
fi
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp "$target_dir/wasm32-unknown-unknown/release/ext_hello.wasm" "$stage/component.wasm"
python3 -I "$here/../../scripts/wasm-strip-debug.py" "$stage/component.wasm"
cp "$here/extension.toml" "$here/sample.json" "$here/CHANGELOG.md" "$stage/"
(cd "$stage" && COPYFILE_DISABLE=1 tar --format ustar -cf "$out/hello.bext" \
  extension.toml component.wasm sample.json CHANGELOG.md)
printf '%s (%s bytes)\n' "$out/hello.bext" "$(wc -c < "$out/hello.bext" | tr -d ' ')"

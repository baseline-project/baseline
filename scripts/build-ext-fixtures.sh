#!/bin/sh
# Rebuilds the extension packages the tests use, in crates/baseline-ext/tests/fixtures/:
#   hello.bext  the sample extension (examples/ext-hello)
#   lab.bext    an extension that misbehaves on purpose (examples/ext-lab)
# CI does not need the WebAssembly target: the packages are checked in. Run this after changing
# either example or the WIT (crates/baseline-ext-sdk/wit), then commit the .bext files.
# Needs: rustup target add wasm32-unknown-unknown
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/crates/baseline-ext/tests/fixtures"
mkdir -p "$out"
"$root/examples/ext-hello/build.sh" "$out"
target_dir="$root/target/ext"
if command -v corgi >/dev/null 2>&1; then
  corgi build -C "$root" -p ext-lab --release --target wasm32-unknown-unknown --target-dir "$target_dir"
else
  cargo build --manifest-path "$root/Cargo.toml" -p ext-lab --release --target wasm32-unknown-unknown --target-dir "$target_dir"
fi
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp "$target_dir/wasm32-unknown-unknown/release/ext_lab.wasm" "$stage/component.wasm"
python3 -I "$root/scripts/wasm-strip-debug.py" "$stage/component.wasm"
cp "$root/examples/ext-lab/extension.toml" "$stage/"
(cd "$stage" && COPYFILE_DISABLE=1 tar --format ustar -cf "$out/lab.bext" extension.toml component.wasm)
printf '%s (%s bytes)\n' "$out/lab.bext" "$(wc -c < "$out/lab.bext" | tr -d ' ')"

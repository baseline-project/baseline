#!/bin/sh
# Proof that `baseline-public`, built on its own (`cargo build -p baseline-public`), links none
# of the management side's crates and has the `manage` feature off (docs/public-edition.md).
# A build that also selects other workspace packages unifies features and turns `manage` back
# on: that binary refuses to run, and this check is what keeps CI's build the clean one.
set -eu

tree=$(cargo tree -p baseline-public --locked -e normal,build --prefix none -f '{p} {f}')
fail=0
for crate in wasmtime cranelift-codegen wit-component baseline-ui webauthn-rs openidconnect \
  argon2 totp-rs lettre qrcode lopdf aes-gcm; do
  if echo "$tree" | grep -q "^$crate v"; then
    echo "baseline-public links $crate, which only the management side needs" >&2
    fail=1
  fi
done
if echo "$tree" | grep -E '^baseline v[^ ]+ \(' | grep -qw manage; then
  echo "baseline-public builds the baseline library with the manage feature" >&2
  fail=1
fi
if [ "$fail" -ne 0 ]; then
  echo "public edition dependency check: FAILED" >&2
  exit 1
fi
echo "public edition dependency check: ok"

#!/bin/sh
# Proof that the public edition's binary holds none of the management side: no admin pages,
# no sign-in, no SCIM, no MCP write tools. (It does hold SQL that writes: `snapshot import`,
# which runs with its own writer role. The server's read-only connections are proved by the
# tests, crates/baseline-public/tests/live.rs.) A grep over the built binary, so
# it shows the code is not compiled in (docs/public-edition.md).
#
#   scripts/public-edition-binary.sh target/release/baseline-public [target/release/baseline]
#
# With the manage binary as well, every string looked for must be in it (so a check that can
# never fail is caught too). Exits 1 on any finding.
#
# The strings come from code, never from crates/baseline/migrations: the public binary embeds the
# migrations (`snapshot import` sets up its standby database), whose comments name everything.
set -eu

public=${1:?usage: $0 PUBLIC_BINARY [MANAGE_BINARY]}
manage=${2:-}

# Fixed strings that only the management side has.
forbidden='
/sign-in
/sign-in/set-up/app
/api/v1/auth
passkeys/login/start
Add a passkey
baseline_session
/invite/
ServiceProviderConfig
oauth-protected-resource
content.create
content.save
content.restore
content.untrash
media.replace
agents.connect
We cannot find that page
Something broke on our side
/admin/content/new
/admin/people/
admin.css
/x/{ext}
wasmtime
cranelift
lettre
openidconnect
argon2
totp_rs
baseline_ui
'

# What the public binary must have, so an empty or wrong file does not pass.
required='
/healthz
/api/public/v1
list_sections
default_transaction_read_only = on
'

has() { LC_ALL=C grep -q -a -F -- "$1" "$2"; }

test -s "$public" || { echo "no binary at $public" >&2; exit 1; }
fail=0
old_ifs=$IFS
IFS='
'
for s in $required; do
  if ! has "$s" "$public"; then
    echo "MISSING from $public: $s" >&2
    fail=1
  fi
done
for s in $forbidden; do
  if has "$s" "$public"; then
    echo "FOUND in $public: $s" >&2
    fail=1
  fi
  if grep -rqF -- "$s" "$(dirname "$0")/../crates/baseline/migrations"; then
    echo "in the migrations, which the public binary holds; pick another: $s" >&2
    fail=1
  fi
  if [ -n "$manage" ] && ! has "$s" "$manage"; then
    echo "not in $manage either, so it proves nothing: $s" >&2
    fail=1
  fi
done
IFS=$old_ifs
if [ "$fail" -ne 0 ]; then
  echo "public edition binary check: FAILED" >&2
  exit 1
fi
echo "public edition binary check: ok ($(echo "$forbidden" | grep -c .) strings absent, $(echo "$required" | grep -c .) present)"

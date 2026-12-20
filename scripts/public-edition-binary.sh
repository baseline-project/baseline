#!/bin/sh
# Proof that the public edition's binary holds none of the management side: no admin pages,
# no sign-in, no SCIM, no MCP write tools, no SQL that writes. A grep over the built binary, so
# it shows the code is not compiled in (docs/public-edition.md).
#
#   scripts/public-edition-binary.sh target/release/baseline-public [target/release/baseline]
#
# With the manage binary as well, every string looked for must be in it (so a check that can
# never fail is caught too). Exits 1 on any finding.
set -eu

public=${1:?usage: $0 PUBLIC_BINARY [MANAGE_BINARY]}
manage=${2:-}

# Fixed strings that only the management side has.
forbidden='
INSERT INTO
DELETE FROM
/sign-in
/api/v1/auth
baseline_session
webauthn
TOTP
/invite/
/scim/v2
/oauth/
oauth-protected-resource
content.create
content.save
content.transition
media.upload
media.delete
agents.connect
We cannot find that page
Something broke on our side
/admin/content/
/admin/people
admin.css
/x/{ext}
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
  if [ -n "$manage" ] && ! has "$s" "$manage"; then
    echo "not in $manage either, so it proves nothing: $s" >&2
    fail=1
  fi
done
# Any SQL that changes a row: UPDATE <table> SET.
if LC_ALL=C grep -a -o -E 'UPDATE [a-z_]+ SET' "$public" | head -1 | grep -q .; then
  echo "FOUND in $public: $(LC_ALL=C grep -a -o -E 'UPDATE [a-z_]+ SET' "$public" | head -1)" >&2
  fail=1
fi
IFS=$old_ifs
if [ "$fail" -ne 0 ]; then
  echo "public edition binary check: FAILED" >&2
  exit 1
fi
echo "public edition binary check: ok ($(echo "$forbidden" | grep -c .) strings absent, $(echo "$required" | grep -c .) present)"

#!/usr/bin/env bash
# Put a backup back. DESTRUCTIVE: the database (and, with a files archive, the uploaded
# files) are replaced. Run on the server as the deploy user:
#   /opt/baseline/current/restore.sh backups/db-<time>.dump [backups/files-<time>.tar.gz]
# The site is offline while it runs. docs/backup-restore.md has the full steps.
set -euo pipefail
umask 077 # dumps hold password hashes: the deploy user only
export BASELINE_ROOT="${BASELINE_ROOT:-/opt/baseline}"
root=$BASELINE_ROOT
dump="${1:?usage: restore.sh <db dump> [files archive]}"
files="${2:-}"
[[ -f "$dump" ]] || { echo "no such file: $dump" >&2; exit 2; }
[[ -z "$files" || -f "$files" ]] || { echo "no such file: $files" >&2; exit 2; }
dump=$(readlink -f "$dump")
[[ -z "$files" ]] || files=$(readlink -f "$files")
if [[ "${BASELINE_RESTORE_YES:-}" != 1 ]]; then
  read -r -p "Replace the live database with $(basename "$dump")? Type yes: " answer
  [[ "$answer" == yes ]] || { echo "nothing changed"; exit 1; }
fi
cd "$root" # the compose project: compose.yaml and .env

# A dump of what is there now, in case this restore was the mistake.
safety="backups/before-restore-$(date -u +%Y%m%dT%H%M%SZ).dump"
mkdir -p backups
docker compose exec -T db pg_dump -U baseline -d baseline --format=custom > "$safety"
echo "saved the current database as $root/$safety"

app=$(docker compose ps -aq baseline)
docker compose stop baseline
# A new, empty database, then the dump into it. --exit-on-error: all of it or a clear failure.
docker compose exec -T db dropdb -U baseline --force --if-exists baseline
docker compose exec -T db createdb -U baseline baseline
docker compose exec -T db pg_restore -U baseline -d baseline --no-owner --exit-on-error < "$dump"
if [[ -n "$files" ]]; then
  # As uid 65532, the user Baseline runs as, so it can still write its files.
  docker run --rm -i --network none --volumes-from "$app" --user 65532:65532 --entrypoint sh postgres:17 \
    -c 'cd /var/lib/baseline && rm -rf media config && tar -xzf -' < "$files"
fi
docker compose up -d --wait --wait-timeout 180 baseline
docker compose exec -T baseline /usr/local/bin/baseline healthcheck
echo "restored $(basename "$dump")${files:+ and $(basename "$files")}"

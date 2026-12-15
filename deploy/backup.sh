#!/usr/bin/env bash
# Nightly backup on the server (cron, installed by release-steps). Two files per run in
# /opt/baseline/backups, kept 14 days:
#   db-<time>.dump       the whole database (pg_dump, custom format)
#   files-<time>.tar.gz  uploaded files and exported configuration (the data volume)
# These stay on the server: copy them somewhere else too (docs/backup-restore.md).
set -euo pipefail
umask 077 # dumps hold password hashes: the deploy user only
export BASELINE_ROOT="${BASELINE_ROOT:-/opt/baseline}"
root=$BASELINE_ROOT
days=${BASELINE_BACKUP_KEEP_DAYS:-14}
now=$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p "$root/backups"
cd "$root" # the compose project: compose.yaml and .env

docker compose exec -T db pg_dump -U baseline -d baseline --format=custom > "backups/db-$now.dump.part"
mv "backups/db-$now.dump.part" "backups/db-$now.dump"

# The Baseline image has no shell or tar, so a throwaway postgres container (an image already
# on the server) reads the data volume. In-app backups and the extension cache are left out.
app=$(docker compose ps -q baseline)
[[ -n "$app" ]] || { echo "backup: Baseline is not running, so its files were not copied" >&2; exit 1; }
docker run --rm --network none --volumes-from "$app:ro" --entrypoint tar postgres:17 \
  -C /var/lib/baseline -czf - media config > "backups/files-$now.tar.gz.part"
mv "backups/files-$now.tar.gz.part" "backups/files-$now.tar.gz"

# find counts whole days: +13 is 14 days or older.
find "$root/backups" -maxdepth 1 \( -name 'db-*.dump' -o -name 'files-*.tar.gz' -o -name '*.part' \) \
  -mtime +$((days - 1)) -delete
echo "$(date -u +%FT%TZ) backup ok: db-$now.dump $(du -h "backups/db-$now.dump" | cut -f1), files-$now.tar.gz $(du -h "backups/files-$now.tar.gz" | cut -f1)"

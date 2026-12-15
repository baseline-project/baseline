# Back up and restore

## What is backed up

Every night at 03:17 UTC, cron on the server runs `deploy/backup.sh` as the deploy user. It
writes two files to `/opt/baseline/backups` and removes those older than 14 days:

| File | What |
|---|---|
| `db-<time>.dump` | The whole database (`pg_dump`, custom format) |
| `files-<time>.tar.gz` | Uploaded files and exported configuration |

Every deploy also writes `predeploy-<commit>.dump` before it touches the database (newest 5
kept).

`backups/backup.log` has one line per night. Run one now with
`/opt/baseline/current/backup.sh`.

Each deploy makes sure that one line is in the deploy user's crontab. Every other entry in
that crontab is kept as it is, and when the line is already right the crontab is not
touched.

**These backups are on the same server as the site.** If the server is lost, so are they.
Copy them somewhere else on a schedule. The deploy key can fetch the newest database dump:

```sh
ssh -i deploy-key deploy@host backup > db.dump
```

Not in these backups: `.env` (keep `BASELINE_SECRET_KEY` somewhere safe yourself) and the
TLS certificates (Caddy gets new ones). If uploaded files are in an S3 bucket
(`BASELINE_MEDIA_S3_BUCKET`), they are not in `files-*.tar.gz`; the bucket is their home.

Baseline also has its own backups in Settings (one site's content and files, restored from
the admin screens). Those are for editors undoing a mistake. The nightly backup is the one
that brings a whole server back.

### A site started by hand

The first deploy from Woodpecker installs the nightly backup. Until then there is none. To
have one now, copy the script over and add it to the deploy user's crontab:

```sh
scp deploy/backup.sh deploy@host:/opt/baseline/backup.sh
ssh deploy@host
/opt/baseline/backup.sh                       # one backup now
(crontab -l 2>/dev/null; echo "17 3 * * * /opt/baseline/backup.sh >> /opt/baseline/backups/backup.log 2>&1") | crontab -
```

The first deploy from Woodpecker turns that line into its own (`current/backup.sh`), in the
same place, and keeps the rest of the crontab.

## Restore on the server

This replaces the database, and the uploaded files if you name a files archive. The site is
offline while it runs (well under a minute for a small site).

```sh
cd /opt/baseline
ls -lt backups | head
current/restore.sh backups/db-<time>.dump backups/files-<time>.tar.gz
```

It asks you to type `yes`, saves what is there now as `backups/before-restore-<time>.dump`
(delete it when you no longer need it), stops Baseline, loads the dump into a new empty
database, puts the files back, starts Baseline and checks its health.

Restore a dump with the release that made it, or a newer one: Baseline applies any missing
database updates when it starts.

## Restore onto a new server

1. Set the server up ([`deploy/BOOTSTRAP.md`](../deploy/BOOTSTRAP.md)) with the **same**
   `BASELINE_SECRET_KEY`, and deploy.
2. Copy the two backup files into `/opt/baseline/backups`.
3. Run `current/restore.sh` as above. Do not do the first run: the restored database
   already has its administrators.

## Check a backup without touching the site

Load it into a scratch database and count rows:

```sh
cd /opt/baseline
docker compose exec -T db createdb -U baseline restore_check
docker compose exec -T db pg_restore -U baseline -d restore_check --no-owner --exit-on-error < backups/db-<time>.dump
docker compose exec -T db psql -U baseline -d restore_check -c 'select count(*) from content_item'
docker compose exec -T db dropdb -U baseline restore_check
```

Do this now and then. A backup nobody has restored is a guess.

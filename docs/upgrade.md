# Upgrade Baseline

An upgrade is a deploy of a newer commit. Merge to `main`, then start a release: a pipeline
started by hand on `main` (Woodpecker › the repository › Run pipeline). It runs every gate
(`.woodpecker/ci.yaml`) and deploys only if they all pass (`.woodpecker/deploy.yaml`). A push
to `main` on its own deploys nothing. To deploy the same commit again, start another release.

## What a deploy does

On the server, `deploy/baseline-release` unpacks the release into
`/opt/baseline/releases/<commit>` and runs its `deploy/release-steps`:

1. **Load the image** and check it runs here and reports the commit being deployed.
2. **Dump the database** to `backups/predeploy-<commit>.dump` (the newest 5 are kept).
3. **Apply database updates** from the new image (`baseline migrate`). Each update is one
   transaction. If one fails, the deploy stops here: nothing changed, the live release
   keeps serving.
4. **Start the new build beside the live one** and wait for its health check
   (`/healthz.json`, database included). If it never turns healthy, it is removed and the
   live release keeps serving.
5. **Check Caddy's settings**: the release's `Caddyfile` with the server's `.env`. A
   mistake stops the deploy here.
6. **Switch.** `compose.yaml`, `Caddyfile` and the `BASELINE_IMAGE` line of `.env` in
   `/opt/baseline` become this release's, then `docker compose up -d --wait` runs there.
   Only Baseline's container is replaced; Caddy holds requests for the few seconds that
   takes. A changed `Caddyfile` is reloaded in place.
7. **Check again.** If the switched release is not healthy, or reports the wrong commit, the
   previous release is put back the same way and the deploy fails.
8. **The stylesheet kept on the server**, only if there is one
   ([below](#a-stylesheet-kept-on-the-server)): the site is given it.
9. Tidy up: `current` points at the new release, releases and images older than the newest 5
   are removed, and the nightly backup's line in the deploy user's crontab is added or
   brought up to date (other entries there are kept).

A failed deploy removes its own folder and image, fails the pipeline, and says in the
step's log which step failed.

Then Woodpecker's `smoke` step checks the public address: `/healthz`, `/healthz.json` (the
database, and that the commit is the one just pushed), that `/admin` sends you to sign in,
and the home page.

Because `/opt/baseline` always describes the live release, `docker compose ps` and
`docker compose logs` there show the site, whoever deployed it. A site that was started by
hand is taken over by its first deploy as it is.

## Database updates and going back

Baseline applies database updates forward only. Going back to an earlier release keeps the
newer tables. So:

- **Write updates the previous release can live with:** add tables and columns; do not drop
  or rename what the previous release reads in the same release that stops using it. Between
  steps 3 and 6 the live release already runs against the updated database, and after a
  rollback it keeps doing so.
- An earlier build starts fine against a database that is ahead of it (it ignores updates it
  does not know).
- If an update did damage, restore the pre-deploy dump:
  [backup-restore.md](backup-restore.md).

## Going back by hand

Deploy the earlier commit again from Woodpecker. Or, with a shell on the server, make the
folder describe the earlier release and start it:

```sh
cd /opt/baseline
ls releases                                  # the releases still here
cp releases/<commit>/compose.yaml compose.yaml
cat releases/<commit>/Caddyfile > Caddyfile  # written in place: Caddy holds this file
sed -i 's|^BASELINE_IMAGE=.*|BASELINE_IMAGE=baseline:<commit>|' .env
docker compose up -d --wait
docker compose exec caddy caddy reload --config /etc/caddy/Caddyfile --adapter caddyfile
ln -sfn /opt/baseline/releases/<commit> current
```

## Changing settings

Edit `/opt/baseline/.env`, then `docker compose up -d` there. Baseline restarts (a few
seconds), and Caddy too if one of its settings changed. Leave the `BASELINE_IMAGE` line to
the deploys.

## A stylesheet kept on the server

Optional. For a site whose stylesheet lives on the server, put it in
`/opt/baseline/demo-theme/`: `site.css`, and beside it `fonts/` with the woff2 files it
names ([BOOTSTRAP.md](../deploy/BOOTSTRAP.md#optional-a-stylesheet-kept-on-the-server)).
After each successful switch, the deploy gives the site that stylesheet with
`baseline demo theme`, in a one-off container of the new release with the folder mounted
read-only. To do the same now, without a deploy, in `/opt/baseline`:

```sh
docker compose run --rm --no-deps -T -v /opt/baseline/demo-theme:/demo-theme:ro \
  baseline demo theme /demo-theme
```

- The same stylesheet again changes nothing, and nothing but the stylesheet changes.
- The files must be readable by everyone (`chmod -R a+rX /opt/baseline/demo-theme`):
  Baseline's container runs as its own user. `/opt/baseline` itself stays closed to others.
- Every deploy puts this stylesheet back, so a change made in Settings › Stylesheet lasts
  until the next deploy: change the file instead. Without the folder, deploys leave the
  site's stylesheet alone.
- The release is live by then. If the site cannot be given the stylesheet (Baseline refuses
  it or cannot read it, or the build has no `baseline demo theme`), the deploy log shows a
  warning and the deploy still passes.

The stylesheet stays on the server; it is not part of this repository.

## By hand, without Woodpecker

Build the new commit on the server ([install.md](install.md#by-hand)), then:

```sh
cd /opt/baseline
docker compose exec -T db pg_dump -U baseline -d baseline --format=custom > before-upgrade.dump
sed -i 's|^BASELINE_IMAGE=.*|BASELINE_IMAGE=baseline:<commit>|' .env
docker compose up -d --wait
```

Baseline applies database updates as it starts. If `deploy/compose.yaml` or
`deploy/Caddyfile` changed in that commit, copy them over first (the `Caddyfile` in place, as
above).

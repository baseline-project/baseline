# Install Baseline in production

Baseline runs as three containers with Docker Compose (`deploy/compose.yaml`):

| Container | What it does |
|---|---|
| `caddy` | Answers on ports 80 and 443, gets and renews the TLS certificate, HTTP/3, compression, security headers |
| `baseline` | The server. Not reachable from outside except through Caddy |
| `db` | PostgreSQL 17. Not reachable from outside |

Data lives in Docker volumes: `pgdata` (the database), `data` (uploaded files, in-app backups,
exported configuration) and `caddy_data` (certificates).

On the server, one folder holds everything: `/opt/baseline`, with `compose.yaml`,
`Caddyfile` and `.env`. Plain `docker compose` in that folder shows and manages the site.
There are two ways to get a release into it.

## With Woodpecker (how the project deploys)

1. Prepare the server: [`deploy/BOOTSTRAP.md`](../deploy/BOOTSTRAP.md).
2. Push to `main`. Woodpecker builds the image, sends it to the server over SSH, and the
   server starts it ([upgrade.md](upgrade.md) says exactly what happens).
3. Do the [first run](#first-run).

## By hand

Build the image on the server, then start the stack. The server needs Docker with the
Compose plugin and buildx (on Ubuntu's own `docker.io` package:
`sudo apt-get install -y docker-buildx`).

```sh
# from a checkout, on your own machine: build on the server, nothing is pushed anywhere
sha=$(git rev-parse HEAD)
git archive $sha | ssh deploy@example.org "docker build -t baseline:$sha --build-arg BASELINE_GIT_SHA=$sha -"
scp deploy/compose.yaml deploy/Caddyfile deploy/env.example deploy@example.org:/opt/baseline/

# on the server
cd /opt/baseline
install -m 600 env.example .env     # then fill it in: BASELINE_IMAGE=baseline:<that sha>, and the rest
docker compose up -d --wait
docker compose exec baseline /usr/local/bin/baseline healthcheck
```

All three files must be there before `docker compose up`: Docker turns a missing `Caddyfile`
into an empty folder, and Caddy then cannot start.

The first build compiles everything: about 5 minutes and 3 GB of memory on a 4-CPU server.
Later builds reuse the compiled dependencies from Docker's build cache. That cache is
several GB; `docker builder prune` empties it.

To upgrade by hand: build the new commit the same way, change `BASELINE_IMAGE` in `.env`, and
run `docker compose up -d --wait` again. Baseline applies database updates as it starts.

A site started by hand can move to Woodpecker deploys at any time, as it is
([`deploy/BOOTSTRAP.md`](../deploy/BOOTSTRAP.md), step 6). Until then it has no nightly
backup: see [backup-restore.md](backup-restore.md).

### Open to a few addresses only

Set `SITE_ALLOW_FROM` in `.env` to the addresses (or ranges) that may use the site,
separated by spaces, then `docker compose up -d`. Everyone else gets 403, with the address
Caddy saw them come from. Certificates still work: the certificate authority's checks never
reach this rule. Keep ports 80 and 443 open in the firewall.

While it is set, Baseline cannot load its own public address, so the first run's checks show
a warning that Baseline could not reach itself, or that the address "answers, but not from
this server". That is expected. Remove the line and run `docker compose up -d` to open the
site.

## First run

A new install has no administrator. The first person to finish `/install` becomes one, so
the install screen asks for an **install code**: the value of `BASELINE_INSTALL_TOKEN` in
`.env`. Only someone who can read the server's settings has it.

1. Open `https://your-site/install`.
2. Step 1: the site's name and address, your name and email, and the install code.
3. Step 2: Baseline checks the database, storage, secret key and mail. Fix anything marked
   failed, then continue.
4. Step 3: choose a blank site, the starter pages, or an import from Drupal.
5. You land on your invitation: choose a passkey, or a password with an authenticator app.
   **The install is not finished until you do this.**

Good to know:

- Steps 2 to 5 only work in the browser that did step 1. If that browser is lost before step
  5, nobody can finish: empty the database (`docker compose down`, remove the `pgdata`
  volume, `docker compose up -d`) and start again.
- Once an administrator exists, `/install` is closed for good and says so.
- Leave `BASELINE_INSTALL_TOKEN` set. It costs nothing, and it still guards the server if the
  database is ever emptied.
- Without `BASELINE_INSTALL_TOKEN`, `/install` asks for no code. That is fine on your own
  machine and unsafe on the internet; `deploy/compose.yaml` refuses to start without it.
- The same rule covers the API: `POST /api/v1/auth/bootstrap` needs `install_code` in its
  JSON body when the token is set.

## The site's look

A new site's public pages are plain HTML, in the browser's own look. To give the site its
own, upload a stylesheet and its fonts in **Settings › Stylesheet**: see
[theme.md](theme.md). They are kept in the database, so the `pgdata` volume and every backup
hold them, and there is nothing to mount or copy.

## Settings

Everything is an environment variable. With Compose, put them in `/opt/baseline/.env`;
every line there reaches Baseline. After a change, run `docker compose up -d`: Baseline
restarts (a few seconds), and Caddy too if one of its settings changed.

### Set by you (`.env`)

| Variable | Default | Required | What |
|---|---|---|---|
| `SITE_HOST` | none | Yes | The site's host name, like `example.org`. Caddy gets a certificate for it, and Baseline's address becomes `https://SITE_HOST` |
| `PG_PASSWORD` | none | Yes | The database password. `openssl rand -hex 24` (letters and digits only) |
| `BASELINE_SECRET_KEY` | none | Yes with Compose | 32 bytes, base64: `openssl rand -base64 32`. Encrypts single sign-on and authenticator secrets. Without it those cannot be set up; losing it means setting them up again |
| `BASELINE_INSTALL_TOKEN` | none | Yes with Compose | The install code for the first run. `openssl rand -hex 16` |
| `BASELINE_IMAGE` | none | Yes | The image to run, like `baseline:<commit>`. By hand, you set it. Woodpecker deploys keep it themselves |
| `SITE_ALLOW_FROM` | everyone | No | Addresses or ranges, separated by spaces, that may use the site. Everyone else gets 403 |
| `SITE_ROBOTS` | no header | No | Sent as `X-Robots-Tag` on every answer, like `noindex, nofollow`, to keep the whole site out of search engines. Baseline has no switch for that itself |
| `BASELINE_SMTP_URL` | none | No | Mail server, like `smtps://user:password@smtp.example.org:465`. Without it, invitations and resets are only written to the log |
| `BASELINE_MAIL_FROM` | `Baseline <noreply@localhost>` | With mail | Who mail comes from |
| `BASELINE_SITE_NAME` | `Baseline` | No | The name in passkey prompts, authenticator apps and mail |
| `SITE_ADDRESS` | `SITE_HOST` | No | What Caddy answers for. For more than one site: `example.org, parks.example.org` |
| `HTTP_PORT`, `HTTPS_PORT` | `80`, `443` | No | The ports Caddy takes on the server |
| `BASELINE_ORIGIN` | `https://SITE_HOST` | No | Baseline's public address, if it is not `https://SITE_HOST` |
| `RUST_LOG` | `info` | No | How much Baseline logs: `warn`, `info`, `debug` |

### Set for you by the image and `compose.yaml`

| Variable | Default outside the image | In production | What |
|---|---|---|---|
| `DATABASE_URL` | none (required) | The `db` container | Where PostgreSQL is |
| `BASELINE_BIND` | `127.0.0.1:8090` | `0.0.0.0:8090` | The address Baseline listens on |
| `BASELINE_TRUST_PROXY` | `false` | `true` | Read the visitor's address from `X-Forwarded-For`. Only safe behind a proxy that sets it, as Caddy does |
| `BASELINE_MEDIA_DIR` | `./media` | `/var/lib/baseline/media` | Uploaded files |
| `BASELINE_BACKUP_DIR` | `./backups` | `/var/lib/baseline/backups` | Backups made in Settings |
| `BASELINE_CONFIG_DIR` | `./config` | `/var/lib/baseline/config` | Exported configuration |
| `BASELINE_EXT_CACHE` | the temp folder | `/var/lib/baseline/ext-cache` | Compiled extensions |
| `BASELINE_GIT_SHA` | from the build | The commit deployed | Shown by `/healthz.json` and `baseline version`. Only read when the build did not record a commit |

### Optional

| Variable | Default | What |
|---|---|---|
| `BASELINE_COOKIE_SECURE` | `true` when the address is https | Set `false` only for `http://localhost` |
| `BASELINE_SESSION_IDLE_MINUTES` | `480` | Sign out after this long without a request |
| `BASELINE_SESSION_MAX_HOURS` | `336` | Sign out this long after signing in, whatever happens |
| `BASELINE_MEDIA_MAX_MB` | `25` | The largest file that can be uploaded |
| `BASELINE_MEDIA_PUBLIC_URL` | none | Serve uploaded files from this address (a CDN) instead of `/media` |
| `BASELINE_MEDIA_S3_BUCKET` | none | Keep uploaded files in an S3-compatible bucket instead of on disk |
| `BASELINE_MEDIA_S3_ENDPOINT` | `https://s3.us-east-1.amazonaws.com` | The bucket's service address |
| `BASELINE_MEDIA_S3_REGION` | `us-east-1` | The bucket's region |
| `BASELINE_MEDIA_S3_ACCESS_KEY`, `BASELINE_MEDIA_S3_SECRET_KEY` | none | The bucket's keys |
| `BASELINE_BACKUP_S3_BUCKET` | none | Keep backups made in Settings in a bucket. `BASELINE_BACKUP_S3_ENDPOINT`, `_REGION`, `_ACCESS_KEY` and `_SECRET_KEY` each default to the `BASELINE_MEDIA_S3_` value |
| `BASELINE_FORM_LIMIT` | `20` | Public form posts allowed per address and form in ten minutes. `0` is no limit |
| `BASELINE_EXT_REGISTRY` | none | The extension registry's address. Without it, Extend lists no available extensions |
| `BASELINE_EXT_REGISTRY_KEY` | built in | The public key the registry's index must be signed with |
| `BASELINE_EXT_ALLOW_UNSIGNED` | off | `1` allows installing an extension file no registry has signed |
| `BASELINE_IMPORT_DELAY_MS` | `250` | The pause between requests to a Drupal site during an import |
| `BASELINE_AXE_SCAN` | on | `off` turns off the scheduled whole-site accessibility scan |
| `BASELINE_CHROME_PATH`, `BASELINE_AXE_PATH` | looked for in the usual places | Chrome and `axe.min.js` for that scan. The production image has neither, so the scan reports that it cannot run; the check on every save is built in and still runs |
| `BASELINE_AXE_MAX_PAGES` | `300` | The most pages one scan loads |

## Health

| Address | Answers |
|---|---|
| `/healthz` | `ok` while the server is running. Touches nothing else |
| `/healthz.json` | 200 with the version, the commit and `"db":"ok"`; 503 when the database does not answer |

Inside the container, `baseline healthcheck` asks `/healthz.json` and exits 0 only on 200.
Docker uses it to mark the container healthy.

On `docker stop` (SIGTERM) Baseline stops taking connections and finishes the requests in
flight. Compose gives it 30 seconds.

## Security headers

Baseline sends its own on every page and API answer: a `Content-Security-Policy` (scripts run
only from Baseline's own files), `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`,
`Permissions-Policy`, `Cross-Origin-Opener-Policy` and, when `BASELINE_ORIGIN` is https,
`Strict-Transport-Security`. What each one says is in
[security.md](security.md#what-browsers-are-told).

Caddy sets `Strict-Transport-Security` as well, and fills in `X-Content-Type-Options`,
`X-Frame-Options` and `Referrer-Policy` only on answers that lack them: the ones Caddy gives
itself, such as the 403 for an address outside `SITE_ALLOW_FROM`.

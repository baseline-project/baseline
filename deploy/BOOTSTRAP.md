# Setting up the server

For the person who prepares the server, once. After this, every deploy comes from Woodpecker
(`.woodpecker/deploy.yaml`) and nobody needs a shell on the server for routine work.
`docs/install.md` explains the settings; this page is the checklist.

## What the server needs

- Linux, 64-bit. amd64 is what `.woodpecker/deploy.yaml` builds for (`&platform`). For
  arm64, change it there and build on an arm64 runner.
- 2 GB of memory to run the site. 8 GB if images are also built on the server (rustc has
  peaked at 6.4 GB), and disk for the database, uploaded files and 14 days of backups.
- Docker Engine 25 or later with the Compose plugin 2.24 or later.
- Only if images are built on the server: buildx. Ubuntu's own `docker.io` package comes
  without it, and `docker build` then fails on the Dockerfile's cache mounts:
  `sudo apt-get install -y docker-buildx`.
- `bash`, `tar`, `gzip`, `flock` (util-linux) and `cron`.
- Open to the internet: 22/tcp (or your SSH port), 80/tcp and 443/tcp. Open 443/udp too for
  HTTP/3; without it browsers use HTTP/2 and nothing breaks.
- DNS: the site's host name points at the server **before** the first start, so Caddy can
  get its certificate.

## 1. The deploy user

```sh
sudo useradd --create-home --shell /bin/bash deploy
sudo usermod -aG docker deploy
```

No sudo rights. Being in the `docker` group is as good as root on this server, and a
release's own scripts run as this user. Guard the deploy key like root access.

## 2. The folder

```sh
sudo install -d -o deploy -g deploy -m 0750 /opt/baseline /opt/baseline/bin
```

`/opt/baseline` is a Docker Compose project, and everything about the site is in it:

| Path | What |
|---|---|
| `compose.yaml` | The live release's stack. `docker compose` here shows and manages the site |
| `Caddyfile` | Caddy's settings. Caddy's container holds this very file: edit it in place, never replace it |
| `.env` | Site address and secrets, mode 600. Deploys change one line in it: `BASELINE_IMAGE` |
| `bin/baseline-release` | The one command the deploy key can run |
| `releases/<commit>/` | One folder per release (the newest 5 are kept) |
| `current` | Link to the live release |
| `backups/` | Nightly and pre-deploy backups |
| `demo-theme/` | Optional: a stylesheet kept on the server, which every deploy gives the site |

## 3. Settings and secrets

`/opt/baseline/.env`, from `deploy/env.example`:

```sh
sudo -u deploy install -m 0600 /dev/null /opt/baseline/.env
sudo -u deploy tee /opt/baseline/.env >/dev/null <<ENV
SITE_HOST=example.org
PG_PASSWORD=$(openssl rand -hex 24)
BASELINE_SECRET_KEY=$(openssl rand -base64 32)
BASELINE_INSTALL_TOKEN=$(openssl rand -hex 16)
ENV
```

| Key | Make it with | Notes |
|---|---|---|
| `SITE_HOST` | n/a | The host name, no `https://` |
| `PG_PASSWORD` | `openssl rand -hex 24` | Letters and digits only. Changing it later does not change the database's password |
| `BASELINE_SECRET_KEY` | `openssl rand -base64 32` | Keep a copy somewhere safe. Losing it means setting up single sign-on and authenticator apps again |
| `BASELINE_INSTALL_TOKEN` | `openssl rand -hex 16` | The "Install code" the first run asks for. Give it to whoever does the first run |
| `BASELINE_IMAGE` | n/a | Only when starting by hand. Deploys write it themselves |
| `SITE_ALLOW_FROM` | n/a | Optional: the only addresses that may use the site (`docs/install.md`) |

Mail (`BASELINE_SMTP_URL`, `BASELINE_MAIL_FROM`) is optional for the first run but needed
before inviting people. The file is read when a container starts: after editing it, run
`docker compose up -d` in `/opt/baseline`.

## 4. The deploy key and its one command

On your own machine:

```sh
ssh-keygen -t ed25519 -N '' -C baseline-woodpecker -f deploy-key
```

On the server, put the first copy of the command in place (from this repository) and allow
the key to run only that:

```sh
sudo install -o deploy -g deploy -m 0755 deploy/baseline-release /opt/baseline/bin/baseline-release
sudo -u deploy install -d -m 0700 /home/deploy/.ssh
echo 'command="/opt/baseline/bin/baseline-release",restrict ssh-ed25519 AAAA…the public key… baseline-woodpecker' \
  | sudo -u deploy tee -a /home/deploy/.ssh/authorized_keys >/dev/null
sudo chmod 600 /home/deploy/.ssh/authorized_keys
```

`restrict` turns off terminals and forwarding. Whatever the key asks for, the server runs
`baseline-release`, which accepts `release <commit>`, `status`, `logs` and `backup`.

## 5. Woodpecker

Repository secrets, for the `push` and `manual` events. All six must exist: Woodpecker
refuses a workflow that names a missing secret.

| Secret | Value |
|---|---|
| `deploy_ssh_key` | The private key file from step 4 (then delete your copy) |
| `deploy_known_hosts` | `ssh-keyscan -t ed25519 <host>` (check the fingerprint against the server's) |
| `deploy_host` | The server's host name or address |
| `deploy_user` | `deploy` |
| `deploy_site_url` | `https://example.org`, no trailing slash |
| `ttfb_base_url` | The address the speed gate loads, or `off` until there is one |

No step runs privileged or needs Docker: the image is made from the release binary with
crane (`deploy/image-from-binary.sh`). The runner needs room: compiling two crates at a
time, the release build and the test build each filled a 7 GiB step and spilled into swap.
Ours has 16 GB with each step capped at 14 GiB, and compiles four crates at a time (the
tests two). Every heavy step prints its peak memory at the end of its log.

If `SITE_ALLOW_FROM` is set, add the runner's address to it, or the `smoke` step gets 403.

## 6. First deploy and first run

Start a release: a pipeline started by hand on `main` (Woodpecker › the repository › Run
pipeline). A push to `main` deploys nothing.

- **A new server:** the `deploy` step sets everything up: database, Baseline, Caddy, and
  the nightly backup in `deploy`'s crontab. The `smoke` step prints `NOT INSTALLED YET`.
  Open `https://example.org/install` and do the first run with the install code
  (`docs/install.md`).
- **A site that was started by hand** (`compose.yaml`, `Caddyfile` and `.env` already in
  `/opt/baseline`): nothing to move. The first deploy takes it over as it is, with the same
  settings, volumes and certificate. It records what was running as `releases/by-hand`, and
  goes back to that if the deploy fails.

## Optional: a stylesheet kept on the server

For a site whose stylesheet lives on the server and nowhere else:

```sh
sudo -u deploy install -d -m 0755 /opt/baseline/demo-theme /opt/baseline/demo-theme/fonts
# site.css into demo-theme/, the woff2 fonts it names into demo-theme/fonts/, then
# readable by everyone, since Baseline runs as its own user:
sudo chmod -R a+rX /opt/baseline/demo-theme
```

The next deploy gives it to the site, and so does every deploy after that
([upgrade.md](../docs/upgrade.md#a-stylesheet-kept-on-the-server)).

## Checking on it

```sh
ssh -i deploy-key deploy@host status
ssh -i deploy-key deploy@host logs
ssh -i deploy-key deploy@host backup > db.dump
```

With a shell on the server: `cd /opt/baseline && docker compose ps`.

# Baseline

Baseline is an open-source content management system, inspired by Drupal and written in Rust.

- **Fast:** every page answers in under 50ms in the browser, in the site's own region.
- **Single sign-on built in:** OpenID Connect sits alongside passkeys and passwords.
- **Accessibility checking built in:** every save is checked against WCAG 2.2, in the editor, as you work.
- **Inline editing:** edit the page as visitors see it, in sections.
- **Agents are first-class:** every admin screen has a matching MCP tool, and agents work under roles and approvals, just like people.

Status: in production. It runs the public demo at [demo.baseline.city](https://demo.baseline.city).

## Develop

Requirements: Rust 1.99, PostgreSQL 17.

```sh
export DATABASE_URL=postgres://baseline:baseline@127.0.0.1:5432/baseline
cargo run -p baseline
```

Then open http://localhost:8090.

## Run it in production

- [Install](docs/install.md): Docker Compose with Caddy and PostgreSQL, the first run, every setting.
- [Upgrade](docs/upgrade.md): what a deploy does, and how to go back.
- [Back up and restore](docs/backup-restore.md).
- [Theme](docs/theme.md): what the public pages are made of, and giving a site its own
  stylesheet and fonts.
- [Parts of a page](docs/page-parts.md): tables, search boxes and more, for editors.

## Layout

| Crate | What |
|---|---|
| `crates/baseline` | The server: routes, database, migrations, page templates |
| `crates/baseline-ui` | Admin components (Askama), styles from the design tokens, fonts and icons |
| `crates/baseline-a11y` | The built-in accessibility checker for rendered HTML |
| `deploy/` | The production stack and the scripts the server runs on each deploy |

## Licence

GPL-2.0-or-later. See [LICENSE](LICENSE).

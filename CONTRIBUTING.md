# Contributing to Baseline

Baseline is public software, built in public. Reports, fixes, extensions and
questions are all welcome, from governments, vendors and anyone else.

## Report a problem

Open an issue: <https://github.com/baseline-project/baseline/issues>. Say what
you did, what you expected and what happened, and which version or commit you
were on. A screenshot helps. "This was hard to use" is a real report.

Security problems go through private reporting instead. See
[SECURITY.md](SECURITY.md); do not open a public issue for one.

## Bring what your government needs

A missing content type, an import that fails, a rule the accessibility checker
should have: open an issue and describe the work it would do for you. That is
how the roadmap gets written.

## Write an extension

Most new behaviour belongs in an extension, not in the core: section types,
content types, listings, field types, tools for agents and scheduled jobs.
Start from `examples/ext-hello` and read [docs/extensions.md](docs/extensions.md).
Rust is the easiest route today.

## Change the core

For anything larger than a fix, open an issue first so we can agree on the
shape before you build it.

Set up as in the [README](README.md): Rust 1.99 and PostgreSQL 17, then

```sh
export DATABASE_URL=postgres://baseline:baseline@127.0.0.1:5432/baseline
cargo run -p baseline
```

Before you open a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### What every change has to meet

These are checked on every pull request and every release. A change that
misses one does not merge. The numbers and how to run each check yourself are
in [docs/performance.md](docs/performance.md).

- **Fast.** No admin route over 15ms of server time at the 99th percentile, on
  a site seeded with 10,000 content items. Public pages under 50ms in the
  browser.
- **Accessible.** Zero WCAG 2.2 A and AA violations on every screen: at rest,
  on hover and on focus. Keyboard reachable, visible focus, targets of at
  least 24px (the admin uses 44px).
- **Lighthouse 100** in all four categories, on every route.
- **A tool for every screen.** A new admin screen gets its MCP tool with it,
  and an agent can do with it only what a person with the same role can.

Also:

- New behaviour comes with a test.
- Words on screen are plain: short sentences, no jargon, sentence case.
- Database changes are new migrations. Never edit one that has shipped.
- No new third-party requests from a public page, and no cookies beyond the
  session.

## Licence

Baseline is GPL-2.0-or-later. The extension API and the Rust SDK in
`crates/baseline-ext-sdk` are MIT OR Apache-2.0, so an extension can carry any
licence its author chooses.

By contributing, you agree that your contribution is licensed under the same
terms as the part of the project you are changing. There is no contributor
licence agreement to sign.

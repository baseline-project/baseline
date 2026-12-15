# Extensions

An extension adds section types, content types, listings, field types, tools for AI agents,
hooks, a settings form and scheduled jobs to a Baseline site. It can also call the hosts it names
and keep data of its own. It is a WebAssembly component, written in
any language that targets the component model (Rust is the easiest today), packed with a small
manifest into a `.bext` file and installed on one site.

Extensions run in a sandbox inside the server:

- An extension can reach only what its manifest asks for and the site grants:
  - reading published content;
  - making drafts of the types it names (API 1.1);
  - calling the hosts it names (API 1.2).
- Its code runs when a page is published, never while a visitor waits. Visitors get the HTML it
  drew, from the page store.
- Each call gets a fresh sandbox with limits on time, memory, output and reads. An extension that
  crashes three times in a row is turned off.
- What it draws is sanitised (no scripts, styles or event handlers; theme classes only) and then
  checked for accessibility like any section.
- Extensions can't add JavaScript or CSS to public pages.

This covers phases 1 to 4 of Extend:

- API 1.0: sections.
- API 1.1: content types, listings, field types, tools, hooks and settings.
- API 1.2: the network, a store and scheduled jobs.
- The registry, signed packages and updates, with Remove keeping content for 30 days.

Admin pages for extensions (phase 5) come later.

- Runtime and packages: `crates/baseline-ext`.
- The API (WIT) and the Rust guest SDK: `crates/baseline-ext-sdk`. Both are MIT OR Apache-2.0,
  because they are compiled into every extension.
- Signatures, the registry index and the update diff: `crates/baseline-ext` (`signing`,
  `registry`, `diff`).
- Storage, the page store, the registry fetch, updates, the admin screens (E01 to E04) and the
  JSON API: `crates/baseline/src/extensions`.
- Sample extension: `examples/ext-hello`.

## Write one in Rust

### 1. The crate

```toml
# Cargo.toml
[package]
name = "ext-hello"
version = "1.0.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
baseline-ext-sdk = { path = "../../crates/baseline-ext-sdk" }
serde_json = "1"
```

### 2. Draw your sections

Implement `Section::render`. You get the section type (without your extension's prefix), the
section's id, its values as a JSON object and the page's language. Return an HTML fragment, or
`Err` with a short reason to draw nothing.

```rust
use baseline_ext_sdk::{RenderInput, Section, content, esc};
use serde_json::Value;

struct Hello;

impl Section for Hello {
    fn render(input: RenderInput) -> Result<String, String> {
        let v: Value = serde_json::from_str(&input.values).map_err(|e| e.to_string())?;
        match input.section_type.as_str() {
            "greeting" => Ok(format!(
                "<section aria-labelledby=\"heading\">\n<h2 id=\"heading\">{}</h2>\n</section>\n",
                esc(v["heading"].as_str().unwrap_or(""))
            )),
            "newest" => {
                // Needs read = ["page"] under [access].
                let pages = content::list("page", 3);
                let items: String = pages
                    .iter()
                    .map(|p| format!("<li><a href=\"{}\">{}</a></li>\n", esc(&p.path), esc(&p.title)))
                    .collect();
                Ok(format!("<ul>\n{items}</ul>\n"))
            }
            other => Err(format!("no section called {other}")),
        }
    }
}

baseline_ext_sdk::export!(Hello);
```

Write markup that would pass Baseline's own checks:

- Escape every value with `esc`.
- Start headings at `h2`. The page title is the only `h1`.
- Give images an `alt`.
- Label sections with `aria-labelledby`.

Ids are yours to choose. The host prefixes each one with the section's own id (`heading` becomes
`s-1a2b3c4d5e6f-heading`), and it does the same to `aria-labelledby`, `aria-describedby`, `for`,
`headers` and `href="#…"`.

### 3. The manifest

```toml
# extension.toml
[extension]
name = "hello"            # your namespace: section types become hello.greeting
title = "Hello"
description = "A friendly greeting, and a short list of the newest pages."
version = "1.0.0"
api = "1.0"               # the baseline:ext version you target
publisher = "Baseline project"
licence = "MIT OR Apache-2.0"
icon = "hand-helping"     # a Lucide icon name the admin has; otherwise a puzzle piece

[[section]]
name = "greeting"
label = "Greeting"
description = "A heading and a short welcome."
icon = "message-square-text"

# The edit form, in Baseline's field kinds: text, formatted_text, number, boolean, date, link,
# email, reference, media, list. Same keys as Structure › Sections.
[[section.field]]
name = "heading"
label = "Heading"
kind = "text"
required = true
max_length = 80

[access]
read = ["page"]           # content types it may read; "*" for any
```

Rules:

- `name` uses lower-case letters, digits and `_`, starts with a letter and is at most 32
  characters. It can't be the name of one of Baseline's own modules: `forms`, `search`,
  `redirects`, `link_checker` or `import`.
- Unknown keys are refused, so a manifest that asks for something this Baseline can't do fails
  at install instead of half-working. `write` needs API 1.1; `http` and `[[job]]` need 1.2.
- A component that imports `content-read` without `read = [...]` is refused at install. Its
  imports are checked against what the manifest grants.

### 4. Sample values (optional, recommended)

```json
{ "greeting": { "heading": "Welcome to Port Alder" } }
```

Put it in `sample.json`. At install, Baseline draws each sample, with no content to read, and
runs the accessibility checker on the result. A problem that blocks visitors refuses the
install.

### 5. Build and pack

```sh
rustup target add wasm32-unknown-unknown     # once
examples/ext-hello/build.sh                  # writes examples/ext-hello/hello.bext
```

A `.bext` file is a plain tar file. It holds:

| File | |
|---|---|
| `extension.toml` | Required |
| `component.wasm` | Required. A component, or the core module `cargo build --target wasm32-unknown-unknown` writes, which carries its component type. Baseline turns a core module into a component at install |
| `sample.json` | Optional |
| `CHANGELOG.md` | Optional |

The build script removes the debug sections that Rust's prebuilt standard library leaves in, using
`scripts/wasm-strip-debug.py`. Without that, the sample would be about 1.8 MB instead of 130 KB.

## Install

An extension comes from the **registry**, signed, or from a **file**, unsigned.

### From the registry

Extend › Extensions › Available lists the registry's extensions that this site doesn't have.
Install opens a dialog (E03): what it will add, what it can access, and a box, "I have read what
this extension can access". The box is checked on the server, by the form and by the API, and
the install is refused without it. Baseline then fetches the package and installs it only if:

- the root key signed the index that lists it;
- its sha256 is the one the index gives;
- its publisher's key, listed in that index, signed it;
- its `extension.toml` is exactly the manifest the dialog showed (from the index).

Its page (E02) then shows the publisher the registry vouches for and "from the registry".

### From a file (unsigned)

A package installed from a file is **unsigned**. Unsigned installs are refused unless the server
allows them:

```sh
BASELINE_EXT_ALLOW_UNSIGNED=1 baseline serve
```

An unsigned extension carries "Unsigned" on Extend › Extensions (E01) and on its own page (E02)
for as long as it is installed.

Through the API, or the `extensions.install` MCP tool:

```sh
curl -X POST https://example.org/api/v1/extensions \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d "{\"package\": \"$(base64 < hello.bext | tr -d '\n')\"}"
```

| Route | MCP tool | |
|---|---|---|
| `GET /api/v1/extensions` | `extensions.list` | Installed extensions, then Baseline's own modules |
| `GET /api/v1/extensions/{name}` | `extensions.get` | One extension, with what it adds and what it can access |
| `POST /api/v1/extensions` | `extensions.install` | From a file: `{"package": "<base64 .bext>"}` |
| `GET /api/v1/extensions/available` | `extensions.available` | The registry's extensions not installed here, with what each adds and can access |
| `POST /api/v1/extensions/{name}/install` | `extensions.registry.install` | From the registry: `{"read_access": true, "version": "2.0.1"}`. `read_access` is the tick; `version` is the one shown, so a newer release with other access isn't installed by mistake |
| `GET /api/v1/extensions/updates` | `extensions.updates` | Updates waiting, with what changes and access changes, and the latest update run |
| `POST /api/v1/extensions/{name}/update` | `extensions.update` | Back up, then update one (`{"read_access": true}` when it asks for more access). `core` takes the backup for Baseline's own release |
| `POST /api/v1/extensions/update-all` | `extensions.update_all` | Back up once, then update all that may go now. `{"read_access": ["forms"]}` brings in ones that ask for more access |
| `POST /api/v1/extensions/{name}/enable` | `extensions.enable` | Turn it on |
| `POST /api/v1/extensions/{name}/disable` | `extensions.disable` | Turn it off. Its sections stay in pages and draw nothing |
| `DELETE /api/v1/extensions/{name}` | `extensions.remove` | Remove it, keeping everything for 30 days (below) |
| `GET`, `PUT /api/v1/extensions/{name}/settings` | `extensions.settings.get`, `extensions.settings.set` | Its settings form and values |
| `POST /api/v1/x/{ext}/{tool}` | `extensions.call` (and each tool as `<ext>.<tool>`) | Run one of its tools |
| `POST /api/v1/extensions/{name}/jobs/{job}/run` | `extensions.jobs.run` | Run one of its scheduled jobs now, once |

All of them need the `settings.change` permission. Extensions are installed **per site**. One
installed on `parks.portalder.gov` doesn't exist on `portalder.gov`.

Baseline's own modules (Forms, Search, Redirects, Link checker and the Drupal importer) are
listed too and can be turned off per site, but not removed.

### Remove

Remove (E03-remove) keeps everything for **30 days**:

- the extension is turned off and leaves E01 and the API;
- items of its content types come off the site and are held, out of sight. They aren't in the
  trash, and emptying the trash doesn't touch them;
- its sections stop showing (they stay in the pages), and its listings, tools and jobs stop;
- its settings and store are kept.

Installing it again within 30 days, from the registry or a file, brings it all back, as the
version installed. After that the hourly `extensions.sweep` task deletes the held items, its
content types, listings, store and the extension for good.

## The registry, signing and updates

### Where the registry is

| Variable | |
|---|---|
| `BASELINE_EXT_REGISTRY` | The registry's folder: `https://…/`, or a mirror on disk, `file:///srv/baseline-registry/`. Unset: no registry; Available and Updates say so |
| `BASELINE_EXT_REGISTRY_KEY` | The root public key (base64) the index must be signed with. Default: the key Baseline ships, `ROOT_KEY` in `crates/baseline-ext/src/registry.rs` |

The registry is a file host, not a service, so anyone can mirror it:

```text
<registry>/index.json          the index
<registry>/index.json.sig      the root key's signature over index.json, base64
<registry>/packages/…          the .bext files, where each release's url says
```

`index.json`, format 1 (the full shape is in `crates/baseline-ext/src/registry.rs`):

```json
{
  "format": 1,
  "publishers": [{"id": "baseline", "name": "Baseline project", "key": "<base64 Ed25519 public key>"}],
  "core": {"version": "1.8.3", "security": true, "changes": ["…"], "url": "https://…"},
  "extensions": [{
    "name": "maps", "title": "Maps", "description": "…", "icon": "map", "publisher": "baseline",
    "releases": [{
      "version": "2.0.1", "api": "1.2", "sha256": "…", "size": 131072,
      "url": "packages/maps-2.0.1.bext", "signature": "<publisher's signature over the .bext>",
      "security": false, "changes": ["…"], "manifest": "<the package's extension.toml, exactly>"
    }]
  }]
}
```

- Package `url`s are paths under the index, never other hosts.
- A release whose `api` this Baseline can't run, or whose manifest it can't read, is hidden.

Baseline fetches the index every six hours (the `extensions.registry` task), and at once when it
has none. An `https://` registry is fetched through the same SSRF guard as extensions' own
requests, with the registry's host as the only host allowed. The index is kept with its
signature and checked again when it is read. A failed fetch keeps the last good index, and E01
and E04 say why it failed.

### Keys and signatures

Keys and signatures are plain Ed25519 (RFC 8032), written as base64: 32 bytes for a public key
and 64 for a signature, minisign-style. A key's id is the first 16 hex digits of the sha256 of
its 32 bytes.

- The **root key** signs `index.json`. The index lists each publisher's key.
- Each **publisher key** signs its own `.bext` files.

With OpenSSL 3 or later:

```sh
openssl genpkey -algorithm ed25519 -out publisher.pem                   # keep this secret
openssl pkey -in publisher.pem -pubout -outform DER | tail -c 32 | base64  # the public key
openssl pkeyutl -sign -rawin -inkey publisher.pem -in maps-2.0.1.bext | base64  # its signature
openssl pkeyutl -sign -rawin -inkey root.pem -in index.json | base64 > index.json.sig
```

From Rust, `baseline_ext::signing::SecretKey` signs, and `baseline_ext::registry::build` writes
release entries and signs an index. The tests use them, with keys made in the tests.

### Replace the root key

The `ROOT_KEY` that ships in `crates/baseline-ext/src/registry.rs` is a **placeholder**. Its
private half was thrown away when it was made, so no index verifies against it. Before the
registry goes live:

1. On an offline machine, make the root key:
   `openssl genpkey -algorithm ed25519 -out root.pem`. Keep `root.pem` offline, with a backup.
2. Take its public half:
   `openssl pkey -in root.pem -pubout -outform DER | tail -c 32 | base64`.
3. Put that text in `ROOT_KEY`, run `corgi test -p baseline-ext`, and release.
4. Sign each new `index.json` with `root.pem` and publish `index.json.sig` beside it.

Until then, or for a private registry, a server can name another root with
`BASELINE_EXT_REGISTRY_KEY`. Never commit a private key.

The placeholder is also refused by value (`PLACEHOLDER_ROOT_KEY`): an index is never accepted
with it as the root, whatever it is signed with. So a server that sets `BASELINE_EXT_REGISTRY`
without `BASELINE_EXT_REGISTRY_KEY` gets "This server has no registry key yet" and installs
nothing, and step 3 above must use a new key, not this one.

### Updates (E04)

Extend › Updates lists Baseline, when the registry names a newer core release, then each
extension installed from the registry that has a newer release this Baseline can run. Each row
shows its versions, a security-fix flag and, when opened, what changes:

- **What changes**: the publisher's notes, then what the new manifest adds or drops (sections,
  content types, listings, field types, jobs, tools).
- **Access changes**: content it now reads or makes drafts of, hosts it now sends to, and
  what it no longer reaches.

Updates are never automatic.

- **More access needs a tick.** An update that can reach something new says "Asks for more
  access" and has its own "I have read what this update can access" box, checked on the server.
  "Update all" leaves it out until its box is ticked, and says so under the list.
- **Blocked.** An update that drops a section type still on pages, or a content type that still
  has items, can't be applied. The row says what is in the way.
- **Backup first.** Update and Update all record the run and queue `extensions.update`. That
  job makes a backup of the whole site with `backups` (reason `before_update`) and goes on only
  once it is complete. It then fetches, checks and installs each release by the version that
  was shown. Settings, the store and how jobs last ran are kept. If the backup fails, nothing is
  updated.
- **Baseline itself** is installed by whoever runs the server (a new image or binary). Its
  Update takes the backup for it, and the row links to the release notes.

## API 1.1: content types, listings, field types, tools, hooks, settings

Set `api = "1.1"` in `[extension]`. A 1.0 extension keeps working unchanged: Baseline uses only
the interfaces a component exports. With the Rust SDK, an extension implements `Section`,
`Tools`, `Hooks` and `Fields`; one with sections only writes
`baseline_ext_sdk::only_sections!(Hello);` before `export!`.

The sample `examples/ext-hello` uses every part.

### Content types and listings

```toml
[[content_type]]
name = "event"                 # the site knows it as hello.event
label = "Event"
icon = "calendar"
url_pattern = "/events/{title}"
[[content_type.field]]         # Baseline's field kinds; a title comes first on its own
name = "starts"
label = "Starts"
kind = "date"
required = true

[[listing]]
name = "upcoming"              # hello.upcoming
label = "Upcoming events"
content_type = "event"
sort = "newest"                # newest, oldest, title, title_desc, updated
per_page = 10
```

They are ordinary content types and listings on the site, owned by the extension. Editors make
items of them like any other. Structure can't change or delete them. Removing the extension
holds its items for 30 days (see Remove). Turning it off leaves them, since they are data, not
code.

### Field types

A field type is a group of Baseline's own fields that the extension checks and draws together:

```toml
[[field_type]]
name = "location"
label = "Location"
[[field_type.part]]
name = "address"
label = "Address"
kind = "text"
[[field_type.part]]
name = "lat"
label = "Latitude"
kind = "number"
```

Use it as `kind = "location"` in its own content types and sections. Editors see the parts as
fields ("Place: Address", "Place: Latitude"), stored as `place__address`, `place__lat`. There is
no extension JavaScript in the editor. On save, `fields.validate` gets the parts as one JSON
object. On the item's page, `fields.display` draws them, at publish, kept like a section's
fragment. While the extension is off, the parts show as plain words.

### Tools for AI agents

```toml
[[tool]]
name = "draft_event"
title = "Draft an event"
description = "Makes a draft event with a title and a start date."
effect = "draft"               # read, draft, publish, delete or admin
permission = "content.edit"    # a Baseline permission; leave out for anyone signed in
required = ["title", "starts"]
[tool.input.title]
type = "string"
[tool.input.starts]
type = "string"
```

Each tool is the MCP tool `hello.draft_event` (in `tools/list` on `/mcp` for that site) and
`POST /api/v1/x/hello/draft_event` with the arguments as the JSON body. Both go through
`extensions.call`, one registered operation. The agent gate takes the effect and permission from
the tool. So the agent's roles, actions per hour, policy and call log work exactly as for
Baseline's own tools, and a write a policy doesn't allow alone becomes an approval request. The
arguments are checked against the input schema before the extension runs. `tools.call` gets the
name and the arguments as JSON, and returns JSON. Limits: about two seconds of fuel, 64 MB.

### Writing content

`write = ["event", "page"]` under `[access]` grants `content-write.create-draft(type, title,
values)` in tools and the after-publish hook. It never applies while drawing a section or
checking a save. Each item is a draft, made through the same code as the API, so the save check
runs. It is recorded as made by whoever called the tool, or whoever published, for the hook. If
an item of that type with that title already exists, its id comes back instead, so a retried
call makes nothing twice.

### Hooks

```toml
[hooks]
check = ["event"]              # check saves of these of its types
after_publish = ["event"]      # run after these are published
```

- `hooks.check(type, title, values)` returns problems, each with its field. Problems refuse the
  save (422) at those fields. It gets a few milliseconds and no content access. A check that
  crashes lets the save through, and the crash is logged.
- `hooks.after-publish(item)` runs as a background job after the publish has committed. It is
  retried on failure and can't change or stop the publish. Make it idempotent.

### Settings

```toml
[[setting]]
name = "sign_off"
label = "Sign-off"
kind = "text"                  # text, number, boolean, list or email
max_length = 120
```

A site administrator fills these in on the extension's page (E02), or uses
`extensions.settings.get` / `extensions.settings.set`
(`GET`/`PUT /api/v1/extensions/{name}/settings`). The extension reads them with `settings.get()`,
a JSON object. A page whose section read them depends on `ext-settings:<name>`, so saving them
draws those pages again.

## API 1.2: the network, a store, scheduled jobs

Set `api = "1.2"`. 1.0 and 1.1 extensions keep running unchanged. With the Rust SDK, implement
`Jobs` too, or use `only_sections!`. The sample's Public holidays section uses all three parts.

### The network

```toml
[access]
http = ["date.nager.at"]               # exact host names; no addresses, ports or local names
http_purpose = "Sends the country code in its settings to date.nager.at"
```

E01 and E02 show what is sent and where, from `http_purpose`; without one, they say "Sends data
to date.nager.at". In tools, hooks and jobs, `http::fetch(&Request { method, url, headers, body })`
(or `http::get(url)`) returns the response. Drawing a section or checking a save can't reach the
network: the call fails at once.

For every request, and again for every redirect, Baseline:

- refuses any host the manifest doesn't name. An IP-address URL is always refused;
- resolves the host itself. If any answer is private, loopback, link-local (the cloud metadata
  address 169.254.169.254 included), carrier-grade NAT, multicast, reserved or documentation
  space, it refuses. IPv4-mapped and NAT64 IPv6 addresses are unwrapped and checked too;
- connects to the address it checked, so a changed DNS answer (rebinding) can't be used;
- follows at most 5 redirects, each checked from the top.

Requests must use `https://` and go out without a proxy. Each request has a 10-second deadline
and a 1 MB response cap, each call (a tool, hook or job) 8 MB in all, and cookies are never
handed back. Every request is logged with its host and status.

### The store

`kv::get(key)`, `kv::set(key, value)`, `kv::delete(key)`, `kv::keys(prefix)`: strings, the
extension's own on each site.

- Limits: keys up to 200 characters, values up to 64 KB, and 1 MB and 10,000 keys per extension
  per site. A write over any limit is refused, with the reason.
- Tools, hooks and jobs write. Sections read.
- A page whose section read a key is drawn again when that key changes, the same way pages
  follow what they read from content.
- Removing the extension keeps its store for 30 days, then removes it.

### Scheduled jobs

```toml
[[job]]
name = "holidays"
title = "Fetch public holidays"
schedule = "0 3 * * *"                 # cron on the site's clock, or @hourly, @daily, @weekly
```

- Each job is `jobs.run(name)` on Baseline's job queue, never while a visitor waits. It can't
  run more often than every five minutes, and a slot missed while the server was down runs once.
- Each run has fuel for about thirty seconds, 64 MB, and a thirty-second deadline. It can reach
  the network and the store, and makes drafts as the person who installed the extension.
- A run isn't retried. The next slot is the retry.
- E02 lists each job under "Scheduled jobs":
  - its schedule in words ("Every day at 3:00 am"; unusual ones read "On a custom schedule");
  - when it last ran and its note, or when and why it failed ("Failed Dec 6, 3:00 am:
    date.nager.at did not answer"), and how many times in a row;
  - when it runs next.
- "Run now" on each job queues it once; pressing again while it waits does nothing. The same is
  `POST /api/v1/extensions/{name}/jobs/{job}/run` and the MCP tool `extensions.jobs.run`.
- Network failures are reported in plain words ("did not answer", "did not answer in time"). The
  technical reason goes to the server log.

## How a section gets onto a page

1. An editor adds a `hello.greeting` section. Its edit form comes from the manifest's fields, and
   its values are checked like any section's.
2. When the page is published, Baseline draws the section in a fresh sandbox. It answers the
   section's content reads from the site's published items, sanitises the HTML, wraps it in
   `<div class="section-hello-greeting">` and stores it in `extension_fragment`. The fragment is
   keyed by section, extension version and a hash of the values and language.
3. The page goes into the page store with the dependency `ext:hello`, plus `item:<id>` or
   `listing:<type>` for each content read.
4. A visitor gets the stored page. If the page has to be rebuilt (the menu changed, say), the
   fragment is reused without running any extension code. If a visitor's request finds a section
   with no fragment, the page is shown without it, isn't stored, and a job draws it properly.
5. When something the section read changes, its fragment and page are dropped and drawn again.
   Installing, turning on or off, or removing an extension drops every page that shows it and
   queues those pages to be drawn again at once.

### Limits per call

| | Section, field display | Save check, field check | Tool | After-publish hook, scheduled job |
|---|---|---|---|---|
| Fuel | 200,000,000 (a normal section uses about 25,000) | 5,000,000 | 4,000,000,000 | 60,000,000,000 |
| Memory | 32 MB | 16 MB | 64 MB | 64 MB |
| Output | 256 KB | 64 KB | 1 MB | 1 MB |
| Host calls (content, store, network) | 200 | none | 500 | 2,000 |
| Network | none | none | 8 MB | 8 MB; jobs also stop after 30 s |

Running past a limit stops the call. The section draws nothing and the failure is logged. Three
failures in a row turn the extension off, and E02 shows the reason.

### What the sanitiser keeps

- Text elements and structure: headings `h2` to `h6`, `p`, lists, `table`, `figure`, `img`,
  `a`, `time`, `details` and others like them.
- A short list of attributes for each element.
- Classes from the theme's set only (`callout`, `steps`, `listing-items`, …).

It drops these, and everything inside them: `script`, `style`, `iframe`, `object`, `embed`,
`form` and its controls, `svg` and `math`. It also drops every `on*` attribute, `style`, and any
URL that isn't `http(s)`, `mailto`, `tel`, site-relative or `#`. Images must be `https` or
site-relative.

## The precompile cache

Baseline compiles a component with Cranelift once, in a few milliseconds. It writes the result to
`BASELINE_EXT_CACHE` (default: `baseline-ext-cache` in the system's temporary folder), named by
the package's sha256 and the engine's compatibility hash. A server that starts later loads that
file in about 0.1 ms. Baseline loads these files as trusted machine code, so only the server may
write to that folder.

## Rebuild the test fixtures

The tests use prebuilt packages in `crates/baseline-ext/tests/fixtures`, so CI doesn't need the
WebAssembly target:

- `hello.bext` is the sample (`examples/ext-hello`), API 1.2.
- `hello-1.0.bext` and `hello-1.1.bext` are the sample as built for API 1.0 and 1.1. They are
  kept to show that older extensions still run. Don't rebuild them.
- `lab.bext` misbehaves on purpose, to test the limits, the sanitiser and the checker
  (`examples/ext-lab`). Never install it on a real site.

After changing either example or the WIT:

```sh
scripts/build-ext-fixtures.sh
```

Then commit the `.bext` files.

## WIT reference: `baseline:ext@1.2.0`

The file is `crates/baseline-ext-sdk/wit/baseline-ext.wit`. It is the source of truth; what
follows is a summary. Version 1.x only grows. New functions arrive marked `@since`, and nothing in
1.0 changes shape: a 1.0 component runs on a 1.1 host. Baseline runs the current major version
and the one before it for 12 months.

```wit
package baseline:ext@1.2.0;

interface types {
    record item {
        id: string,            // UUID
        type-name: string,     // content type machine name, e.g. page
        title: string,
        path: string,          // e.g. /events/budget-meeting
        values: string,        // field values, a JSON object
        published-at: string,  // RFC 3339
    }
}

interface content-read {        // granted by [access] read
    use types.{item};
    get: func(id: string) -> option<item>;
    %list: func(type-name: string, limit: u32) -> list<item>;   // newest first; limit capped at 50
}

interface section {
    record render-input {
        section-type: string,  // without the prefix: greeting
        section-id: string,    // UUID, stable across revisions
        values: string,        // JSON object
        lang: string,          // BCP 47
    }
    render: func(input: render-input) -> result<string, string>;
}

interface content-write {      // 1.1, granted by [access] write; tools and after-publish only
    create-draft: func(type-name: string, title: string, values: string) -> result<string, string>;
}

interface settings {           // 1.1
    get: func() -> string;     // JSON object
}

interface http {               // 1.2, granted by [access] http; tools, hooks and jobs only
    record request { method: string, url: string, headers: list<tuple<string, string>>, body: list<u8> }
    record response { status: u16, headers: list<tuple<string, string>>, body: list<u8> }
    fetch: func(req: request) -> result<response, string>;
}

interface kv {                 // 1.2: read anywhere; written in tools, hooks and jobs
    get: func(key: string) -> option<string>;
    set: func(key: string, value: string) -> result<_, string>;
    delete: func(key: string) -> result<_, string>;
    keys: func(prefix: string) -> list<string>;
}

interface jobs {               // 1.2
    run: func(name: string) -> result<string, string>;   // a note for E02, or why it failed
}

interface tools {              // 1.1
    call: func(name: string, args: string) -> result<string, string>;   // JSON in and out
}

interface hooks {              // 1.1
    use types.{item, problem}; // problem: { field: string, message: string }
    record save-input { type-name: string, title: string, values: string }
    check: func(input: save-input) -> list<problem>;
    after-publish: func(item: item) -> result<_, string>;
}

interface fields {             // 1.1
    validate: func(field-type: string, value: string) -> list<string>;
    display: func(field-type: string, value: string, lang: string) -> result<string, string>;
}

world extension {
    import content-read;
    import content-write;      // 1.1
    import settings;           // 1.1
    import http;               // 1.2
    import kv;                 // 1.2
    export section;
    export tools;              // 1.1
    export hooks;              // 1.1
    export fields;             // 1.1
    export jobs;               // 1.2
}
```

| Function | Notes |
|---|---|
| `content-read.get(id)` | A published, untrashed item on this site, of a type in `read`. Anything else reads as `none`. Adds `item:<id>` to the page's dependencies, found or not |
| `content-read.list(type, limit)` | The newest published items of `type`. Empty if `type` isn't in `read`. Adds `listing:<type>` |
| `section.render(input)` | Your HTML fragment. `err(reason)` draws nothing and is logged. It doesn't count as a crash |
| `content-write.create-draft(type, title, values)` | A draft of a type in `write` (its own by short name). Returns the id. An existing item with that type and title is returned instead |
| `settings.get()` | Its settings on this site, a JSON object. Read while drawing, it adds `ext-settings:<name>` |
| `tools.call(name, args)` | One of its `[[tool]]`s. `err(reason)` comes back to the caller as a 422 |
| `hooks.check(input)` | Problems with a save of one of its types under `[hooks] check` |
| `hooks.after-publish(item)` | After one of its types under `[hooks] after_publish` is published, in a job |
| `fields.validate(type, value)` / `fields.display(type, value, lang)` | Its field types: problems in words; the value as visitors see it (sanitised) |
| `http.fetch(req)` | A request to a declared host, through the SSRF guard. Refused while drawing or checking |
| `kv.get` / `set` / `delete` / `keys` | Its store on this site. Reading `k` while drawing adds `ext-data:<name>:<k>` |
| `jobs.run(name)` | One of its `[[job]]`s, on schedule. `ok(note)` and `err(reason)` show on E02 |

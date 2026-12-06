# Extensions

An extension adds section types to a Baseline site. It is a WebAssembly component, written in
any language that targets the component model (Rust is the easiest today), packed with a small
manifest into a `.bext` file and installed on one site.

Extensions run in a sandbox inside the server:

- An extension can reach only what its manifest asks for and the site grants. In API 1.0 that
  means reading published content.
- Its code runs when a page is published, never while a visitor waits. Visitors get the HTML it
  drew, from the page store.
- Each call gets a fresh sandbox with limits on time, memory, output and reads. An extension that
  crashes three times in a row is turned off.
- What it draws is sanitised (no scripts, styles or event handlers; theme classes only) and then
  checked for accessibility like any section.
- Extensions can't add JavaScript or CSS to public pages.

This is phase 1 of Extend. Content types, listings, agent tools, hooks, settings, the registry,
signed packages, updates and network access come in later phases.

- Runtime and packages: `crates/baseline-ext`.
- The API (WIT) and the Rust guest SDK: `crates/baseline-ext-sdk`. Both are MIT OR Apache-2.0,
  because they are compiled into every extension.
- Storage, the page store, the admin screens (E01, E02) and the JSON API:
  `crates/baseline/src/extensions`.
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
  at install instead of half-working. In API 1.0, `write` and `http` must be empty.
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

Every package installed from a file is **unsigned**. Signing and the registry come in a later
phase. Unsigned installs are refused unless the server allows them:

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
| `POST /api/v1/extensions` | `extensions.install` | `{"package": "<base64 .bext>"}` |
| `POST /api/v1/extensions/{name}/enable` | `extensions.enable` | Turn it on |
| `POST /api/v1/extensions/{name}/disable` | `extensions.disable` | Turn it off. Its sections stay in pages and draw nothing |
| `DELETE /api/v1/extensions/{name}` | `extensions.remove` | Remove it. Its sections stay in pages and come back if it is installed again |

All of them need the `settings.change` permission. Extensions are installed **per site**. One
installed on `parks.portalder.gov` doesn't exist on `portalder.gov`.

Baseline's own modules (Forms, Search, Redirects, Link checker and the Drupal importer) are
listed too and can be turned off per site, but not removed.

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

| | |
|---|---|
| Fuel | 200,000,000 (a normal section uses about 25,000) |
| Memory | 32 MB |
| Output | 256 KB |
| Content reads | 200 |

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

- `hello.bext` is the sample (`examples/ext-hello`).
- `lab.bext` misbehaves on purpose, to test the limits, the sanitiser and the checker
  (`examples/ext-lab`). Never install it on a real site.

After changing either example or the WIT:

```sh
scripts/build-ext-fixtures.sh
```

Then commit the `.bext` files.

## WIT reference: `baseline:ext@1.0.0`

The file is `crates/baseline-ext-sdk/wit/baseline-ext.wit`. Version 1.x only grows. New functions
arrive marked `@since`, and nothing in 1.0 changes shape. Baseline runs the current major version
and the one before it for 12 months.

```wit
package baseline:ext@1.0.0;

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

world extension {
    import content-read;
    export section;
}
```

| Function | Notes |
|---|---|
| `content-read.get(id)` | A published, untrashed item on this site, of a type in `read`. Anything else reads as `none`. Adds `item:<id>` to the page's dependencies, found or not |
| `content-read.list(type, limit)` | The newest published items of `type`. Empty if `type` isn't in `read`. Adds `listing:<type>` |
| `section.render(input)` | Your HTML fragment. `err(reason)` draws nothing and is logged. It doesn't count as a crash |

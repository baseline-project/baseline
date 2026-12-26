# Security

How Baseline protects a site, in plain language, and what you need to set up yourself when you
run one on the public internet. To report a security problem, see `SECURITY.md`.

## Before you open a site to the public

| Do this | Why |
|---|---|
| Serve the site over https and set `BASELINE_ORIGIN` to its `https://` address. | Sign-in cookies are then marked Secure and tied to the host, and browsers are told to use https only (HSTS). |
| Put Baseline behind a reverse proxy (Caddy, nginx) and make sure its own port can be reached only by that proxy: `BASELINE_BIND` on `127.0.0.1`, or a private container network as in `deploy/compose.yaml`. | Baseline does not terminate TLS. Anyone who could reach it directly could also write their own `X-Forwarded-For` and so pick the address the limits count. |
| Set `BASELINE_TRUST_PROXY` to the number of proxies in front of Baseline: `1` (or `true`) for Caddy alone, `2` for a CDN and then Caddy. | Limits on sign-in attempts and form posts are counted per visitor address. Without this every visitor looks like the proxy, and one person's wrong passwords lock sign-in for everyone. Set too high, a visitor could choose their own address. |
| Set `BASELINE_SECRET_KEY` (`openssl rand -base64 32`) and keep a copy somewhere safe. | It encrypts authenticator-app secrets, single sign-on client secrets and stored tokens. Without it those features stay off. If you lose it they must be set up again. |
| Set `BASELINE_SMTP_URL` and `BASELINE_MAIL_FROM`. | Without them, invitations and password-reset links are written to the server log instead of being sent. Anyone who can read the log can use them. |
| Set `BASELINE_INSTALL_TOKEN` (`openssl rand -hex 16`) and finish the first-run install yourself. | Until the first person exists, the installer makes whoever completes it the owner. With the token set it asks for that value (the "install code") first. |
| Set `BASELINE_EXT_CACHE` to a folder only the Baseline user can write. | Compiled extensions are cached there and loaded as code. The default is the shared temporary folder. |
| Leave `BASELINE_EXT_ALLOW_UNSIGNED` unset. | Then only extensions signed by a registry you have configured can be installed. |
| Never run `baseline session-cookie`, `agent-token`, `scim-token` or the load-test seed against a live site's database. | They exist for the test gates. `session-cookie` creates an administrator named "Load test" with a working session. The three commands refuse when `BASELINE_ORIGIN` is an `https://` address, unless `BASELINE_ALLOW_TEST_CREDENTIALS=1` says it is a test server. |
| Give `settings.change`, `people.manage` and `agents.connect` only to people you trust with the whole site. | See "Who can do what" below. |

## Signing in

- **Three ways in:** a passkey; a password followed by a code from an authenticator app (or a
  recovery code); or single sign-on with your identity provider (OpenID Connect).
- **Passwords** are at least 12 characters and stored with Argon2id (64 MiB, 2 passes). Baseline
  never stores or logs the password itself.
- **Guessing is limited.** Ten wrong passwords or codes for one account, or a hundred from one
  address, in 15 minutes, and sign-in for that account or address pauses until the 15 minutes
  are up. The same pause applies to someone who knows your email address and types wrong
  passwords on purpose; passkeys and single sign-on are not affected.
- **Sign-in does not say whether an account exists.** A wrong email and a wrong password get
  the same answer in the same time, and asking for a reset link always answers the same way.
- **Authenticator codes** work once. **Reset links** last 30 minutes, **invitations** 7 days;
  each works once and is stored only as a hash.
- **Single sign-on** uses the authorization-code flow with PKCE, a `state` value tied to the
  browser that started it, and a `nonce`; ID tokens are verified against the provider's keys.

## Sessions

- The session cookie holds a random token; the database holds only its hash. It is `HttpOnly`
  (scripts cannot read it), `SameSite=Lax`, and on https `Secure` with the `__Host-` prefix.
- A new session is made at every sign-in. It ends after 8 hours without use
  (`BASELINE_SESSION_IDLE_MINUTES`) or 14 days in all (`BASELINE_SESSION_MAX_HOURS`).
- **My account** lists your sessions; you can end one or all of them. Changing your password
  ends your other sessions. Turning an account off, resetting a password or resetting a second
  step ends all of that person's sessions.

## Sites for signed-in people only

With **Settings › Site basics › Only signed-in people**, pages and search send visitors
without a session to sign in. Uploaded files are still reachable by anyone who has a file's
address; the address is made from the file's contents and cannot be guessed. The same goes
for the site's own stylesheet and fonts.

## Requests from other sites

A request that changes anything and carries your session must come from one of Baseline's own
pages. Browsers say where a request came from; one that came from another site is refused
before it reaches any screen or API. This covers forms, file uploads, the editor and the JSON
API alike.

## What browsers are told

Every page and API answer carries:

- a **Content-Security-Policy**: scripts run only from Baseline's own files (and a few small
  built-in ones, by fingerprint). Markup that slipped into a page cannot run script. Pages can
  be framed only by the site itself;
- `X-Content-Type-Options: nosniff`, `X-Frame-Options: SAMEORIGIN`,
  `Referrer-Policy: strict-origin-when-cross-origin`, a `Permissions-Policy` that turns off
  camera, microphone, location and the like, and `Cross-Origin-Opener-Policy: same-origin`;
- on an https site, `Strict-Transport-Security` for one year (this host only, not subdomains).

Uploaded files are served with a stricter policy still: nothing in them can run.

If you add your own `<script>` to a theme or template, it must be a file served by Baseline;
inline scripts and `onclick=""` attributes are blocked.

The same goes for anything in front of Baseline that rewrites pages. A CDN feature that adds
its own script to every page or rewrites the ones that are there (script loaders, email
address obfuscation, analytics injected at the edge) will be blocked by the policy and can
leave pages half working: turn such features off, or load the script as a file from the site.

**A site's own stylesheet and fonts** (Settings › Stylesheet, [theme.md](theme.md)) are files
the site itself serves, so they load under the policy as it was: nothing was added to it for
them, `unsafe-inline` included.

- The policy already lets styles and fonts load from the site's own address and from no other
  site (`style-src 'self' 'unsafe-inline'`, where inline styles were allowed already, and
  `font-src 'self' data:`). That covers public pages, and the inline editor and the preview
  too: they show the page in a frame written into the admin page (`srcdoc`), and such a frame
  takes the admin page's policy and address.
- The policy does let pictures come from any https address (a media CDN, pictures in
  imported pages). So a stylesheet is read before it is kept, and refused if it could fetch
  anything but its own bundle: no `@import`, no `image-set()`, and `url()` only for a font
  uploaded with it or a `data:` URI. A page with a stylesheet still asks nothing of any other
  site.
- The files are served as what they are (`text/css`, `font/woff2`, `nosniff`), with a policy
  of their own under which nothing in them could run or load, even opened on their own.
- A stylesheet cannot run script, but it decides how every page looks and what stands out
  on it. Only people and agents whose role may change settings can set or remove it, and
  each change is in the audit log.

## Who can do what

- Everything is decided by **roles**, which are lists of permissions, held **per site**. A role
  on one site gives nothing on another. A person with no role on a site can sign in there but
  can do nothing.
- **You can only give what you hold.** Someone who may manage people, connect agents or change
  settings can hand out, change or map only roles whose every permission they hold themselves,
  and cannot change the account of someone who can do more than they can.
- The role of a site's last administrator cannot be taken away.
- `content.publish` covers what changes a live page at once: publishing, scheduling,
  unpublishing and archiving it, moving it to the trash or restoring it, and changing its
  address, title for search or sharing image. `content.edit` alone covers drafts and pages
  nobody has published.
- `structure.change` covers redirects, wherever they are changed. The redirect an address
  change makes by itself is part of that change.
- With several sites on one install, what every site shares (accounts, role definitions,
  sign-in settings) is changed only by an **install administrator**.
- `settings.change` covers single sign-on, provisioning, configuration import, backups, the
  Drupal importer and the site's stylesheet. Treat it as close to full control of the site.

## Agents (MCP and the API)

- An agent has its own tokens, a **role** and a **policy**: act alone, draft for people to
  publish, suggest only, or read only. Every call an agent makes is checked against both, and
  logged.
- What the policy does not allow becomes an **approval request** for a person; only a person
  who holds the permission for that action can approve it.
- A token works on one site, through `Authorization: Bearer` only. It is stored as a hash and
  can be revoked at any time; tokens issued over OAuth last an hour and are refreshed.
- MCP clients connect with OAuth 2.1 (PKCE required, exact redirect addresses). A person with
  `agents.connect` sees which client is asking, and that its name is unverified, before it gets
  anything. Client registration is open, as the MCP specification expects, and rate limited.

## Content

- **Formatted text** is a small, strict subset of HTML: paragraphs, headings, lists, quotes,
  bold, emphasis and links to web, mail and phone addresses. It is checked on the server every
  time it is saved, whoever saves it (a person, an agent, an import), and checked again when a
  page is drawn: anything that does not pass is shown as text.
- Everything else (titles, alt text, menu labels, form answers, names) is escaped wherever it
  is shown.
- **Redirects and menu links** go to paths on the site or to `http(s)`, `mailto:` or `tel:`
  addresses, nothing else.

## Uploads

- A file's type is decided from its contents, not its name or what the browser claims. Images,
  PDFs, office documents, audio and video are accepted; SVG, HTML and scripts are not.
- Files are stored under names made from their contents, so nothing a person types becomes part
  of a path.
- Size is limited (`BASELINE_MEDIA_MAX_MB`), and images to 50 megapixels, so a small file that
  unpacks into a huge picture is refused.
- Office documents are always downloaded, never shown in the browser.

## Public forms

- Each form carries a signed token made when the page was rendered; posts without one, or
  posted too fast, are dropped. A hidden field catches simple robots.
- An address can send a form 20 times in 10 minutes (`BASELINE_FORM_LIMIT`).
- A post without files is limited to 256 KB. Forms that accept files take two files of 25 MB,
  a few posts at a time.
- Answers are shown escaped in the admin, exported to CSV with spreadsheet formulas
  neutralised, and mailed as plain text.

## Extensions

- Extensions are WebAssembly modules that run in a sandbox with limits on memory and
  computation. They cannot read files, open sockets or see other extensions' or sites' data.
- An extension reaches the network only at the hosts its manifest names, over https, and never
  at private or local addresses.
- Only extensions signed by a registry whose key you have configured can be installed, unless
  you turn on `BASELINE_EXT_ALLOW_UNSIGNED`. What an extension draws on a page goes through the
  same kind of strict filter as formatted text.

## Requests Baseline makes

Some features fetch addresses that someone else chose. Each is kept from reaching into your
own network:

| Feature | May reach |
|---|---|
| Link checker (links in published pages) | Public addresses only. Names are resolved and checked by Baseline, and every redirect is checked again. |
| Drupal importer | The source site an administrator entered, wherever it is; everything that site points at (files, images, redirects) must be a public address. |
| Extensions | The hosts in the extension's manifest, public addresses only. |
| Single sign-on, copying to another environment | The addresses an administrator configured, including private networks (identity providers are often inside), but never the link-local range used by cloud metadata services. |
| Media and backup storage (S3), mail (SMTP) | Whatever you set in the environment. |

An administrator with `settings.change` chooses the importer's source and the single sign-on
and environment addresses, so can make the server call hosts that only it can reach.

## Secrets and logs

- No key or secret has a built-in default. Without `BASELINE_SECRET_KEY` the features that need
  it are off; the key that signs public-form tokens is made at random for each install.
- Session tokens, agent tokens, SCIM tokens, reset links and invitations are stored as hashes.
  Authenticator secrets, single sign-on client secrets and stored passwords for the importer
  are encrypted with `BASELINE_SECRET_KEY`.
- When something goes wrong on the server, the visitor sees a plain message; the SQL, file
  paths and other details go to the log, not the page. The log does not contain passwords,
  tokens or cookies. It does contain email messages when no SMTP server is configured (see
  the table at the top).
- The audit log (People › Audit log) records sign-ins, changes to people, roles and settings,
  and every change an agent makes.

## Limits worth knowing

- **A request gets a minute**, or fifteen for an upload. Past that the visitor gets an error
  and the work is dropped, so a stalled connection cannot hold memory or a database
  connection for ever. Long work (imports, backups, image copies) runs in the background.

- **Connections have 15 seconds to send a request's headers**, counted from when the
  connection opens or, on one kept open, from the first byte of the next request. A connection
  kept open with no request on it is closed after 3 minutes, which is longer than Caddy keeps
  its own idle connections to Baseline (2 minutes). The same on the public edition.

- **Rate limits per address are kept in memory** for forms and OAuth registration, so with
  several app servers each keeps its own count. Sign-in limits are kept in the database and
  hold across servers.
- **Passwords are checked four at a time.** Each check takes 64 MiB of memory on purpose;
  during a flood of sign-in attempts, people signing in with a password wait their turn.
- **`Server-Timing`** is sent on every response, so anyone can see how long the server spent.
- **Uploaded files are held in memory while they are sent**, one whole file per request. Keep
  `BASELINE_MEDIA_MAX_MB` modest, or serve media from object storage or a CDN
  (`BASELINE_MEDIA_PUBLIC_URL`).
- **Dependencies** are checked with `cargo audit`; `.cargo/audit.toml` lists the advisories
  that do not apply and why.

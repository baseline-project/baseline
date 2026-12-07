#!/usr/bin/env node
// The Extend screens' design check (E01 to E04 and their dialogs), for pages behind sign-in.
//
// 1. For every state at 320, 375 and 1440: print document.documentElement.scrollWidth and fail
//    if it is wider than the window (the page scrolls sideways).
// 2. Then scripts/content-check.mjs on the same states: full-page shots at 375 and 1440 (the
//    viewport for states with a dialog over the page), sideways scroll and clipped text again,
//    and axe (WCAG 2.2 AA + best practice) at rest, with :hover and with :focus forced.
//
// Usage: node scripts/extend-check.mjs <base url> <screenshot dir> [pages.json]
//   Without pages.json it checks the states below, which need the sample extension (Hello,
//   examples/ext-hello) installed from a file with its job run at least once, an Event item, the
//   Drupal importer turned off, and a registry (BASELINE_EXT_REGISTRY) listing Maps, with
//   Meeting agendas installed from it, in use, and a newer release of it that asks for more
//   access; Public notices installed, its Greeting section on a page and a release that drops
//   it (blocked); and an extension removed in the last 30 days (see docs/extensions.md).
//   BASELINE_SESSION_COOKIE=name=value (from `baseline session-cookie`) signs the browser in.
// Exit code 1 on any sideways scroll, clipped text or axe violation.
import { createRequire } from 'node:module';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const STATES = [
  { code: 'e01', path: '/admin/extend' },
  { code: 'e01-off-forms', path: '/admin/extend/forms/off?back=list', viewport: true },
  { code: 'e01-off-hello', path: '/admin/extend/hello/off?back=list', viewport: true },
  { code: 'e02-builtin', path: '/admin/extend/forms' },
  { code: 'e02-builtin-off', path: '/admin/extend/import' },
  { code: 'e02-hello', path: '/admin/extend/hello' },
  { code: 'e02-job-queued', path: '/admin/extend/hello?done=queued' },
  { code: 'e02-settings-saved', path: '/admin/extend/hello?done=settings' },
  { code: 'e02-off-hello', path: '/admin/extend/hello/off?back=page', viewport: true },
  { code: 'e02-remove-hello', path: '/admin/extend/hello/remove', viewport: true },
  // Phase 3: the registry, installing from it, updates, Remove with the 30-day hold.
  { code: 'e01-available', path: '/admin/extend/available' },
  { code: 'e03-install', path: '/admin/extend/available/maps/install', viewport: true },
  { code: 'e03-install-error', path: '/admin/extend/available/maps/install', viewport: true,
    actions: [{ submit: 'button[form="install-form"]' }] },
  { code: 'e02-registry', path: '/admin/extend/meetings' },
  { code: 'e03-remove', path: '/admin/extend/meetings/remove', viewport: true },
  { code: 'e01-available-maps', path: '/admin/extend/available/maps' },
  { code: 'e04', path: '/admin/extend/updates' },
  { code: 'e04-core', path: '/admin/extend/updates?open=core#up-core' },
  { code: 'e04-blocked', path: '/admin/extend/updates#up-notices' },
  { code: 'e04-access-error', path: '/admin/extend/updates',
    actions: [{ submit: '#up-meetings button[value="meetings"] >> visible=true' }] },
];

const here = path.dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/playwright';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);

const base = (process.argv[2] || 'http://127.0.0.1:8090').replace(/\/$/, '');
const out = process.argv[3] || 'extend-shots';
const pages = process.argv[4] ? JSON.parse(fs.readFileSync(process.argv[4], 'utf8')) : STATES;
const cookie = process.env.BASELINE_SESSION_COOKIE || '';

const browser = await chromium.launch({
  executablePath: CHROME,
  args: ['--use-mock-keychain', '--password-store=basic'],
});
let failures = 0;
for (const width of [320, 375, 1440]) {
  const ctx = await browser.newContext({ viewport: { width, height: 900 }, deviceScaleFactor: 1 });
  if (cookie) {
    const [name, ...rest] = cookie.split('=');
    await ctx.addCookies([{ name, value: rest.join('='), url: base }]);
  }
  for (const { code, path: p } of pages) {
    const page = await ctx.newPage();
    const res = await page.goto(base + p, { waitUntil: 'networkidle' });
    await page.evaluate(() => document.fonts.ready);
    const sw = await page.evaluate(() => document.documentElement.scrollWidth);
    const bad = res.status() >= 400 || sw > width;
    if (bad) failures += 1;
    console.log(`${bad ? 'FAIL' : 'ok  '} ${code}_${width}: scrollWidth ${sw} (window ${width})${res.status() >= 400 ? `, answered ${res.status()}` : ''}`);
    await page.close();
  }
  await ctx.close();
}
await browser.close();

const list = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'extend-check-')), 'pages.json');
fs.writeFileSync(list, JSON.stringify(pages));
const full = spawnSync(process.execPath, [path.join(here, 'content-check.mjs'), base, out, list], {
  stdio: 'inherit',
  env: process.env,
});
if (full.status !== 0) failures += 1;
console.log(failures ? `extend-check: ${failures} failure(s)` : 'extend-check: no sideways scroll at 320, 375 or 1440; content-check passed');
process.exit(failures ? 1 : 0);

#!/usr/bin/env node
// End-to-end browser test of the getting-in screens, on a fresh install:
//
//   install (G05 → G06 → G07 starter) → accept the owner's invitation with a password (G04)
//   → add an authenticator app (G02) → recovery codes → My account (H04) → sign out
//   → sign in with password + TOTP (G01, second step) → reset access (G03)
//   → add an OIDC provider against a mock IdP and test it (T12) → map its groups (P12)
//   → sign in through the provider in a fresh browser → 403 for that editor (G08)
//
// Every screen on the way is screenshotted at 375 and 1440, checked for sideways scroll at
// 320, 375 and 1440 and for text clipped by overflow, and run through axe (WCAG 2.2 AA + best practice) as rendered and with
// :hover and :focus/:focus-visible forced on every interactive element.
//
// Usage: node crates/baseline/tests/browser/auth_e2e.mjs --base-url http://localhost:8391 --shots DIR
//        [--nokey-url http://localhost:8392]   a second server on the same database without
//                                              BASELINE_SECRET_KEY, to show the 500 page
// The server must run against an empty, migrated database (the installer must be open) with
// BASELINE_ORIGIN equal to --base-url. Exit code 1 on any failure.
// SPDX-License-Identifier: GPL-2.0-or-later
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { clippedText, launchChromium, parseArgs, resolvePackageFile } from '../../../../tools/lib/common.mjs';
import { startMockIdp } from './mock_idp.mjs';

const args = parseArgs(process.argv.slice(2));
const B = (args['base-url'] || 'http://localhost:8391').replace(/\/$/, '');
const SHOTS = args.shots || 'auth-shots';
const NOKEY = args['nokey-url'];
fs.mkdirSync(SHOTS, { recursive: true });
const axeSrc = fs.readFileSync(resolvePackageFile('axe-core', 'axe.min.js'), 'utf8');

const INTERACTIVE = 'a[href], button, input, select, textarea, summary, label';
const STATES = [[], ['hover'], ['focus', 'focus-visible']];
let failures = 0;
const fail = (msg) => { failures += 1; console.log(`FAIL ${msg}`); };
const ok = (msg) => console.log(`ok   ${msg}`);
const expect = (cond, msg) => (cond ? ok(msg) : fail(msg));

// ---- TOTP (RFC 6238, SHA-1, 6 digits, 30 s) ----
const base32 = (s) => {
  const A = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
  let bits = '';
  for (const c of s.replace(/[\s=]/g, '').toUpperCase()) bits += A.indexOf(c).toString(2).padStart(5, '0');
  const out = [];
  for (let i = 0; i + 8 <= bits.length; i += 8) out.push(parseInt(bits.slice(i, i + 8), 2));
  return Buffer.from(out);
};
const totp = (secret, at = Date.now()) => {
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(at / 1000 / 30)));
  const h = crypto.createHmac('sha1', base32(secret)).update(counter).digest();
  const o = h[h.length - 1] & 15;
  return String((h.readUInt32BE(o) & 0x7fffffff) % 1_000_000).padStart(6, '0');
};
const nextWindow = async () => {
  const ms = 30_000 - (Date.now() % 30_000) + 500;
  console.log(`     waiting ${Math.round(ms / 1000)}s for a fresh TOTP step`);
  await new Promise((r) => setTimeout(r, ms));
};

// ---- Screenshots, sideways scroll and axe ----
async function audit(page, code) {
  const ctx = page.context();
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 900 });
    await page.evaluate(() => document.fonts.ready);
    // A resting shot: nothing hovered or focused by the last click.
    await page.mouse.move(0, 0);
    await page.evaluate(() => document.activeElement?.blur?.());
    await page.waitForTimeout(150);
    if (width !== 320) await page.screenshot({ path: path.join(SHOTS, `${code}_${width}.png`), fullPage: true });
    const sw = await page.evaluate(() => document.documentElement.scrollWidth);
    if (sw > width) fail(`${code} @${width} scrolls sideways (${sw}px)`);
    const clipped = await page.evaluate(clippedText);
    if (clipped.length) fail(`${code} @${width} clips text:\n    ${clipped.join('\n    ')}`);
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    const { root } = await cdp.send('DOM.getDocument', { depth: -1 });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });
    // Evaluated over CDP, so it also works on pages with script turned off.
    if (!(await page.evaluate(() => !!window.axe))) await page.evaluate(axeSrc);
    for (const forced of width === 320 ? [[]] : STATES) {
      for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: forced });
      await page.waitForTimeout(120);
      const v = await page.evaluate(async () => {
        const r = await window.axe.run(document, {
          runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'] },
        });
        return r.violations.map((x) => `${x.id} (${x.impact}): ${x.help}\n      ${x.nodes.slice(0, 4).map((n) => n.target.join(' ')).join('\n      ')}`);
      });
      const label = forced.length ? forced.join('+') : 'plain';
      if (v.length) fail(`${code} @${width} axe [${label}]\n    ${v.join('\n    ')}`);
    }
    for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: [] });
    await cdp.detach();
  }
  await page.setViewportSize({ width: 1440, height: 900 });
  ok(`${code}: shots, no sideways scroll or clipped text, axe`);
}

const at = (page, p) => new URL(page.url()).pathname === p;
const clickText = (page, role, name) => page.getByRole(role, { name, exact: true }).click();

const idp = await startMockIdp({ groupsFor: (email) => (email.startsWith('sam') ? ['Staff', 'All-Staff'] : ['All-Staff']) });
const browser = await launchChromium();
try {
  // ---------------- Install ----------------
  const owner = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const p = await owner.newPage();
  await p.goto(`${B}/install`);
  expect(await p.locator('h1', { hasText: 'Install Baseline' }).count() === 1, 'installer is open on a fresh database');
  await p.fill('#site_name', 'Port Alder');
  await p.fill('#name', 'Dana Okafor');
  await p.fill('#email', 'dana.okafor@portalder.test');
  await audit(p, 'G05');
  await clickText(p, 'button', 'Continue to database');
  expect(at(p, '/install/checks'), 'step 1 saves and goes to the checks');
  await audit(p, 'G06');
  await clickText(p, 'button', 'Continue');
  expect(at(p, '/install/start'), 'checks pass (warnings only)');
  await audit(p, 'G07');
  await p.check('#m-starter');
  await p.getByRole('button', { name: /^Install / }).click();
  expect(/^\/invite\//.test(new URL(p.url()).pathname), 'install ends at the owner invitation');
  const pub = await (await fetch(`${B}/services`)).text();
  expect(pub.includes('How to make a request'), 'starter pages are published');
  const locked = await (await fetch(`${B}/install`)).status;
  expect(locked === 200, 'installer answers while the owner has not signed in yet');

  // ---------------- Invitation (password) and second step setup ----------------
  await audit(p, 'G04');
  await p.check('#m-password');
  const PASSWORD = 'correct horse battery staple';
  await p.fill('#password', PASSWORD);
  await p.getByRole('button', { name: /^Join / }).click();
  expect(at(p, '/sign-in/set-up'), 'password invitation goes to set up a second step');
  await audit(p, 'G02');
  await clickText(p, 'button', 'Set up the app');
  expect(at(p, '/sign-in/set-up/app'), 'authenticator app setup page');
  expect(await p.locator('.qr svg').count() === 1, 'QR code is an inline SVG');
  await audit(p, 'G02-app');
  const secret = (await p.locator('.secret').textContent()).trim();
  await p.fill('#code', '000000');
  await clickText(p, 'button', 'Confirm');
  expect(await p.locator('.err-sum').count() === 1, 'a wrong code is refused with a message');
  await p.fill('#code', totp(secret));
  await clickText(p, 'button', 'Confirm');
  const codes = await p.locator('.codes li').allTextContents();
  expect(codes.length === 10, 'ten recovery codes shown once');
  await audit(p, 'G02-codes');
  await p.getByRole('link', { name: 'I have saved them' }).click();
  const lockedNow = await (await fetch(`${B}/install`)).text();
  expect(lockedNow.includes('Baseline is installed'), 'installer locks once an admin exists');

  // ---------------- My account ----------------
  await p.goto(`${B}/admin/account`);
  expect(at(p, '/admin/account'), 'signed in after the second step');
  await p.fill('#name', 'Dana Okafor');
  await clickText(p, 'button', 'Save preferences');
  expect((await p.locator('.au-ok').textContent()).includes('Saved your preferences'), 'preferences save without script');
  await audit(p, 'H04');

  // ---------------- 404 and offline ----------------
  await p.goto(`${B}/admin/no-such-page`);
  await audit(p, 'G08');
  await p.goto(`${B}/offline`);
  await audit(p, 'G08-offline');

  // ---------------- Sign out; sign in with password + TOTP (no script) ----------------
  await p.goto(`${B}/admin/account`);
  await p.evaluate(() => document.querySelector('form[action="/sign-out"]').submit());
  await p.waitForURL(/\/sign-in/);
  const nojs = await browser.newContext({ viewport: { width: 1440, height: 900 }, javaScriptEnabled: false });
  const n = await nojs.newPage();
  await n.goto(`${B}/sign-in?next=/admin/account`);
  await n.fill('#email', 'dana.okafor@portalder.test');
  await clickText(n, 'button', 'Continue');
  expect(await n.locator('#password').count() === 1, 'an email with no provider goes to passkey or password');
  expect(!n.url().includes('portalder'), 'the email is never put in the address');
  expect(!(await n.locator('summary', { hasText: 'Use a password instead' }).isVisible()), 'without script the password form is open, with no button above it');
  await n.fill('#password', 'wrong password!!');
  await clickText(n, 'button', 'Sign in');
  expect((await n.locator('.err-sum').first().textContent()).includes('do not match'), 'wrong password is refused');
  await n.fill('#password', PASSWORD);
  await clickText(n, 'button', 'Sign in');
  expect(at(n, '/sign-in/second-step'), 'password goes to the second step');
  await nextWindow();
  await n.fill('#code', totp(secret));
  await clickText(n, 'button', 'Sign in');
  expect(at(n, '/admin/account'), 'password + TOTP signs in and follows next, without script');
  // And a recovery code instead of the app.
  await n.evaluate(() => document.querySelector('form[action="/sign-out"]').submit());
  await n.waitForURL(/\/sign-in/);
  await n.goto(`${B}/sign-in/local?email=dana.okafor%40portalder.test`);
  await n.fill('#password', PASSWORD);
  await clickText(n, 'button', 'Sign in');
  await n.locator('summary', { hasText: 'Use a recovery code' }).click();
  await n.fill('#recovery_code', codes[0]);
  await clickText(n, 'button', 'Sign in');
  expect(new URL(n.url()).pathname === '/admin', 'a recovery code signs in too');
  await nojs.close();

  // ---------------- Reset access ----------------
  const anon = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const r = await anon.newPage();
  await r.goto(`${B}/reset`);
  await r.fill('#email', 'dana.okafor@portalder.test');
  await audit(r, 'G03');
  await clickText(r, 'button', 'Send reset link');
  expect((await r.locator('.au-ok').textContent()).includes('Check your email'), 'reset says a link is on its way');
  await audit(r, 'G03-sent');
  await r.goto(`${B}/reset/not-a-real-token`);
  await audit(r, 'G03-expired');

  // ---------------- Sign in again (password + TOTP) for the admin screens ----------------
  // (axe cannot run with script off, so the sign-in screens are checked here.)
  await p.goto(`${B}/sign-in?next=/admin/settings/single-sign-on`);
  await audit(p, 'G01');
  await p.goto(`${B}/sign-in/local?email=dana.okafor%40portalder.test&next=/admin/settings/single-sign-on`);
  expect(await p.locator('[data-passkey-signin]').getAttribute('data-next') === '/admin/settings/single-sign-on', 'the passkey button follows next too');
  // With passkeys the password form waits behind an outlined button, which goes once it opens.
  await audit(p, 'G01-local');
  await p.locator('summary', { hasText: 'Use a password instead' }).click();
  expect(!(await p.locator('summary', { hasText: 'Use a password instead' }).isVisible()), 'the open password form has no button above it');
  expect(await p.waitForFunction(() => document.activeElement?.id === 'email', null, { timeout: 2000 }).then(() => true, () => false), 'opening the password form moves focus to it');
  await audit(p, 'G01-local-open');
  await p.fill('#password', PASSWORD);
  await clickText(p, 'button', 'Sign in');
  await audit(p, 'G01-second-step');
  await nextWindow();
  await p.fill('#code', totp(secret));
  await clickText(p, 'button', 'Sign in');
  expect(at(p, '/admin/settings/single-sign-on'), 'signed in to Settings › Single sign-on');

  // ---------------- T12: add a provider, test it ----------------
  await p.getByRole('link', { name: 'Add a provider' }).click();
  await p.fill('#name', 'Town staff accounts');
  await p.fill('#vendor', 'Mock IdP');
  await p.fill('#issuer_url', idp.issuer);
  await p.fill('#client_id', 'baseline-test');
  await p.fill('#client_secret', 'mock-secret-4f2a');
  await p.fill('#email_domains', 'portalder-staff.test');
  await p.check('#jit_create');
  await clickText(p, 'button', 'Test connection');
  expect((await p.locator('#test-result').textContent()).includes('Connection works'), 'test connection (unsaved) works');
  await clickText(p, 'button', 'Save provider');
  expect((await p.locator('#edit-title').textContent()).includes('Editing: Town staff accounts'), 'provider saved');
  await p.goto(`${B}/admin/settings/single-sign-on`);
  await p.locator('details.actions summary').first().click();
  await p.getByRole('button', { name: 'Test connection' }).click();
  expect((await p.locator('#test-result').textContent()).includes('Connection works'), 'test connection (saved) records the result');
  expect(!(await p.locator('#test-result').textContent()).includes('Add the client secret'), 'a secret typed before testing is kept and saved');
  await audit(p, 'T12');
  await p.goto(`${B}/admin/settings/single-sign-on`);
  expect((await p.locator('.ptbl').textContent()).includes('Working'), 'provider shows as working');
  await audit(p, 'T12-list');

  // ---------------- P12: map groups to roles ----------------
  const editor = await p.evaluate(async () => {
    const res = await fetch('/api/v1/people/roles', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ name: 'Editor', description: 'Editors write and change pages, news and events.', permissions: ['content.edit'] }),
    });
    const made = await res.json();
    if (made.id) return made.id;
    // The install may already have made an Editor role.
    const all = await (await fetch('/api/v1/people/roles')).json();
    return (all.roles || all.items || all).find((r) => r.name === "Editor").id;
  });
  await p.goto(`${B}/admin/people/role-mapping`);
  await p.getByRole('link', { name: 'Add a rule' }).click();
  await p.fill('#add-group', 'Staff');
  await p.selectOption('#add-role', editor);
  await p.fill('#add-deps', 'Public Works, Parks');
  await clickText(p, 'button', 'Add rule');
  await p.getByRole('link', { name: 'Add a rule' }).click();
  await p.fill('#add-group', 'WEB-Admins');
  await p.selectOption('#add-role', { label: 'Site administrator' });
  await clickText(p, 'button', 'Add rule');
  expect((await p.locator('.rtbl').textContent()).includes('WEB-Admins'), 'rules added');
  await p.locator('details.actions summary').nth(1).click();
  await p.getByRole('button', { name: 'Move up' }).click();
  expect((await p.locator('.rtbl tbody tr').first().textContent()).includes('WEB-Admins'), 'rule moved up');
  await clickText(p, 'button', 'Save mapping');
  expect((await p.locator('.au-ok').textContent()).includes('Mapping saved'), 'mapping saved');

  // ---------------- OIDC sign-in through the mock provider ----------------
  const staff = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const s = await staff.newPage();
  await s.goto(`${B}/sign-in?next=/admin/account`);
  await s.fill('#email', 'sam.reyes@portalder-staff.test');
  await s.locator('#email').blur();
  await s.waitForTimeout(300);
  expect(await s.locator('[data-sso-hint]').isVisible(), 'the email hint names the provider as you type');
  await audit(s, 'G01-sso');
  await clickText(s, 'button', 'Continue');
  await s.waitForURL(`${B}/admin/account`);
  expect((await s.locator('#name').inputValue()) === 'Sam Reyes', 'OIDC sign-in created the account and signed in');
  await s.goto(`${B}/admin/settings/single-sign-on`);
  expect(await s.locator('h1', { hasText: 'You do not have access' }).count() === 1, 'an editor gets the 403 page');
  expect((await s.locator('.problem p').first().textContent()).includes('Dana Okafor'), '403 names who can give access');
  await audit(s, 'G08-403');
  await staff.close();

  await p.goto(`${B}/admin/people/role-mapping?check=sam.reyes%40portalder-staff.test`);
  expect((await p.locator('.check-result').textContent()).includes('Would get 1 role'), 'check a person reads their last groups');
  await audit(p, 'P12');

  // ---------------- 500 (a server with no secret key) ----------------
  if (NOKEY) {
    const k = await owner.newPage();
    await k.goto(`${NOKEY}/admin/account/second-step`);
    await k.getByRole('radio', { name: /Authenticator app/ }).check();
    await clickText(k, 'button', 'Replace your authenticator app');
    expect(await k.locator('h1', { hasText: 'Something broke' }).count() === 1, '500 page with a reference');
    await audit(k, 'G08-500');
  }
} finally {
  await browser.close();
  idp.close();
}
console.log(failures ? `\n${failures} failure(s)` : '\nall passed');
process.exit(failures ? 1 : 0);

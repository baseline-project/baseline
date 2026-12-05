#!/usr/bin/env node
// End-to-end check of the inline editor against a running server:
// open the editor, edit text, autosave, see the accessibility strip update, add a section,
// accept a suggestion, Send for review blocked and then unblocked. Then axe on the editor
// (hover and focus forced; the admin chrome must have zero violations, the canvas's theme is
// reported apart), and screenshots at 375 and 1440.
// SPDX-License-Identifier: GPL-2.0-or-later
//
//   BASELINE_SESSION_COOKIE=$(baseline session-cookie) node editor/e2e/editor.e2e.mjs \
//     [--base-url http://localhost:8090] [--shots DIR]
//
// Playwright and axe-core come from $PLAYWRIGHT_MODULE / $AXE_CORE_MODULE, else
// tools/node_modules. Chrome from /Applications when it is there.
import { createRequire } from 'node:module';
import { existsSync, mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';

const args = Object.fromEntries(process.argv.slice(2).reduce((acc, a, i, all) => (a.startsWith('--') ? [...acc, [a.slice(2), all[i + 1]]] : acc), []));
const BASE = args['base-url'] || 'http://localhost:8090';
const SHOTS = args.shots || '';
const require = createRequire(import.meta.url);
const root = path.resolve(path.dirname(new URL(import.meta.url).pathname), '../..');
const pick = (env, name) => process.env[env] || [path.join(root, 'tools/node_modules', name)].find(existsSync) || name;
const { chromium } = require(pick('PLAYWRIGHT_MODULE', 'playwright'));
const axeSource = readFileSync(path.join(pick('AXE_CORE_MODULE', 'axe-core'), 'axe.min.js'), 'utf8');
const COOKIE = process.env.BASELINE_SESSION_COOKIE;
if (!COOKIE) throw new Error('set BASELINE_SESSION_COOKIE (baseline session-cookie)');
const [cname, cvalue] = [COOKIE.slice(0, COOKIE.indexOf('=')), COOKIE.slice(COOKIE.indexOf('=') + 1)];

let failures = 0;
const ok = (cond, what) => {
  console.log(`${cond ? 'ok  ' : 'FAIL'} ${what}`);
  if (!cond) failures++;
};

async function api(method, url, body) {
  const res = await fetch(BASE + url, {
    method,
    headers: { cookie: COOKIE, 'content-type': 'application/json', accept: 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`${method} ${url}: ${res.status} ${text}`);
  return text ? JSON.parse(text) : {};
}

// --- A page to edit: three text sections, one with a heading that skips a level, one with a
// pending suggestion.
const stamp = Date.now().toString(36);
const item = await api('POST', '/api/v1/content', {
  type: 'page',
  path: `/e2e-permit-${stamp}`,
  values: { title: 'Apply for a building permit', summary: '<p>What you need before you start, what it costs, and how long a decision takes.</p>' },
  sections: [
    { type: 'text', values: { body: '<p>Most work on a building needs a permit: new construction, additions, decks and roofing.</p>' } },
    { type: 'text', values: { body: '<p>A complete application is reviewed within 30 days.</p>' } },
    { type: 'text', values: { body: '<p>Fees depend on the work.</p><h4>Costs</h4><p>See the fee schedule.</p>' } },
  ],
});
const [secEdit, secSugg, secBad] = item.latest_revision.sections.map((s) => s.id);
// An agent's suggestion (the seed's "Permit Desk agent", principal kind agent) if the server
// trusts the dev header; else the signed-in person's.
const AGENT = process.env.E2E_AGENT;
const suggestAs = AGENT
  ? (url, body) =>
      fetch(BASE + url, { method: 'POST', headers: { 'content-type': 'application/json', 'x-baseline-principal': AGENT }, body: JSON.stringify(body) }).then(async (r) => {
        if (!r.ok) throw new Error(`suggest as agent: ${r.status} ${await r.text()}`);
        return r.json();
      })
  : (url, body) => api('POST', url, body);
const sugg = await suggestAs(`/api/v1/content/${item.id}/suggestions`, {
  section_id: secSugg,
  values: { body: '<p>A complete application is reviewed within 21 days.</p>' },
  note: 'to match the fee schedule updated Nov 30',
});
console.log(`page ${item.id}, suggestion ${sugg.id}`);
let imageUpload = null;
let imageId = null;
const EDIT = `${BASE}/admin/content/${item.id}/edit`;

const chromePath = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const browser = await chromium.launch({
  executablePath: existsSync(chromePath) ? chromePath : undefined,
  args: ['--use-mock-keychain', '--password-store=basic'],
});
const ctx = await browser.newContext({ viewport: { width: 1440, height: 1000 } });
await ctx.addCookies([{ name: cname, value: cvalue, url: BASE }]);
const page = await ctx.newPage();
const errors = [];
page.on('pageerror', (e) => errors.push(e.message));
page.on('console', (m) => m.type() === 'error' && errors.push(m.text()));

const open = async () => {
  await page.goto(EDIT);
  await page.waitForSelector('body.ie-ready');
};
const canvas = () => page.frameLocator('#ie-frame');
const section = (id) => canvas().locator(`[data-section="${id}"]`);
const state = () => page.locator('#ie-state .ie-state-long').innerText();
const saved = async () => {
  await page.waitForFunction(() => /saved \d/.test(document.querySelector('#ie-state .ie-state-long')?.textContent || ''), null, { timeout: 8000 });
};
/** A full-page shot, scrolled to the top first: Playwright draws a sticky band where the page
 *  was scrolled to, which is not where a person sees it. */
async function full(pg, path) {
  await pg.evaluate(() => window.scrollTo(0, 0));
  await pg.waitForTimeout(150);
  await pg.screenshot({ path, fullPage: true });
}
const sendBlocked = () => page.locator('#ie-send').getAttribute('aria-disabled');

await open();

// 1. The strip counts the problem; Send for review is blocked.
ok(await page.locator('#ie-strip').isVisible(), 'accessibility strip shows on load');
ok(/1 accessibility problem/.test(await page.locator('#ie-strip-text').innerText()), 'strip counts 1 problem');
ok((await sendBlocked()) === 'true', 'Send for review is blocked while a problem remains');
await page.locator('#ie-send').click({ force: true });
ok((await api('GET', `/api/v1/content/${item.id}`)).status === 'draft', 'clicking blocked Send does not submit');
// The server refuses too, whatever the client does.
let refused = false;
try {
  await api('POST', `/admin/content/${item.id}/edit/submit`, { session: '00000000-0000-7000-8000-000000000001' });
} catch (e) {
  refused = /409/.test(e.message);
}
ok(refused, 'the server refuses Send for review with problems (409)');

// 2. A tracked change on the suggested section.
ok((await section(secSugg).locator('del[data-bl-track]').innerText()) === '30', 'suggestion: removed words struck through');
ok((await section(secSugg).locator('ins[data-bl-track]').innerText()) === '21', 'suggestion: added words marked');

// 3. Edit text in place, autosave.
await section(secEdit).locator('.text p').click();
ok((await section(secEdit).getAttribute('data-bl-selected')) !== null, 'clicking a section selects it');
ok(await section(secEdit).locator('bl-ui[data-part=bar] [role=toolbar]').isVisible(), 'the black bar is attached');
await page.keyboard.press('ControlOrMeta+ArrowDown');
await page.keyboard.type(' Painting does not.');
await saved();
ok(/saved/.test(await state()), `autosaved: "${await state()}"`);
const r1 = await api('GET', `/api/v1/content/${item.id}`);
ok(r1.latest_revision.number === 1, 'autosave made no revision (working copy only)');

// Formatting: bold via the toolbar.
await page.keyboard.down('Shift');
for (let i = 0; i < 4; i++) await page.keyboard.press('ArrowLeft');
await page.keyboard.up('Shift');
await section(secEdit).locator('bl-ui[data-part=bar] button[aria-label="Bold"]').click();
await saved();

if (SHOTS) {
  mkdirSync(SHOTS, { recursive: true });
  await full(page, `${SHOTS}/editor-C05_1440.png`);
}

// 4. Fix the problem in place: the foot offers the heading level the checker asks for.
await section(secBad).locator('h4').click();
if (SHOTS) await full(page, `${SHOTS}/editor-C16_1440.png`);
ok(await section(secBad).locator('bl-ui[data-part=foot] .ie-foot-problem').isVisible(), 'the problem shows at the foot of the selected section');
ok(await section(secBad).locator('bl-ui[data-part=bar] select[aria-label="Text style"]').isVisible(), 'the bar has a text-style control');
await section(secBad).locator('bl-ui[data-part=foot] button', { hasText: 'Make it a level 2 heading' }).click();
await saved();
await page.waitForFunction(() => document.getElementById('ie-strip').hidden, null, { timeout: 8000 });
ok(await page.locator('#ie-strip').isHidden(), 'the strip clears once the problem is fixed');
ok((await sendBlocked()) === null, 'Send for review is unblocked');
ok((await section(secBad).locator('h2').innerText()) === 'Costs', 'the heading is level 2 now');
// The text-style control: the caret's paragraph becomes a level 3 heading, then back.
await section(secBad).locator('.text p').last().click();
await section(secBad).locator('bl-ui[data-part=bar] select[aria-label="Text style"]').selectOption('h3');
ok((await section(secBad).locator('.text h3').count()) === 1, 'Text style makes a heading');
await section(secBad).locator('bl-ui[data-part=bar] select[aria-label="Text style"]').selectOption('p');
await saved();

// 5. Add a section from the menu (C06).
await section(secSugg).click();
const add = canvas().locator('bl-ui[data-part=add] .ie-add-btn');
await add.click();
ok(await page.locator('#ie-add-list').isVisible(), 'the add menu opens, over the canvas');
if (SHOTS) await full(page, `${SHOTS}/editor-C06_1440.png`);
await page.keyboard.type('numbered');
await page.keyboard.press('Enter');
await page.waitForFunction(() => {
  const d = document.getElementById('ie-frame').contentDocument;
  return [...d.querySelectorAll('[data-section]')].some((w) => w.querySelector('section.steps li[contenteditable]'));
}, null, { timeout: 8000 });
await page.keyboard.type('Check whether your project needs a permit');
await page.keyboard.press('Enter');
await page.keyboard.type('Gather your plans');
await saved();
const stepsCount = await canvas().locator('section.steps li').count();
ok(stepsCount === 2, `a Steps section was added with two steps (${stepsCount})`);

// 5b. An image: its caption is typed on the page, the rest is in the rail (C07).
await canvas().locator('bl-ui[data-part=add] .ie-add-btn').click();
await page.keyboard.type('image');
await page.keyboard.press('Enter');
await page.waitForSelector('#ie-p-settings:not([hidden])', { timeout: 8000 });
ok(await page.locator('#ie-settings-body legend', { hasText: 'Image' }).isVisible(), 'image settings are in the rail');
ok(await page.locator('#ie-p-sections').isHidden(), 'the rail shows the settings in place of the list');
ok(await canvas().locator('[data-bl-empty-image]').last().isVisible(), 'an empty Image section shows the placeholder');
await page.waitForFunction(() => document.getElementById('ie-frame').contentDocument.activeElement?.tagName === 'FIGCAPTION', null, { timeout: 8000 });
await page.keyboard.type('The Inspections counter, first floor of Town Hall.');
await saved();
// Choose the file with the media picker (M06), as an editor does: it comes back to the editor.
const png = Buffer.from(
  (await page.evaluate(() => {
    const c = document.createElement('canvas');
    [c.width, c.height] = [1200, 800];
    const g = c.getContext('2d');
    g.fillStyle = '#c9d3dc';
    g.fillRect(0, 0, 1200, 800);
    g.fillStyle = '#1b2b45';
    g.fillRect(0, 520, 1200, 280);
    g.fillStyle = '#ffffff';
    g.fillRect(140, 240, 380, 280);
    g.fillRect(680, 240, 380, 280);
    return c.toDataURL('image/png');
  })).split(',')[1],
  'base64',
);
const upload = (imageUpload = await api('POST', '/api/v1/media', {
  filename: `inspections-counter-${stamp}.png`,
  data: png.toString('base64'),
  alt_text: 'The Inspections counter on the first floor of Town Hall',
}));
imageId = upload.id;
await page.locator('#ie-settings-body a', { hasText: 'Choose an image' }).click();
await page.waitForURL(/\/admin\/media\/picker/);
await page.locator('.md-tile', { hasText: upload.filename }).click();
await page.locator('.md-use-btn').click();
await page.waitForSelector('body.ie-ready');
await page.waitForFunction((n) => !!document.querySelector('#ie-settings-body .media-name') && document.querySelector('#ie-settings-body .media-name').textContent === n, upload.filename, { timeout: 8000 });
ok(await page.locator('#ie-settings-body .media-alt', { hasText: 'Alt text: The Inspections counter' }).isVisible(), 'the rail shows the file name and its alt text, not an id');
ok(await page.locator('#ie-settings-body button', { hasText: 'Remove' }).isVisible(), 'Change and Remove are there');
await page.waitForFunction(() => !!document.getElementById('ie-frame').contentDocument.querySelector('figure.image img'), null, { timeout: 8000 });
ok(true, 'the canvas draws the chosen image with the theme');
if (SHOTS) {
  await page.locator('#ie-rail').evaluate((r) => r.scrollTo(0, 0));
  await full(page, `${SHOTS}/editor-C07_1440.png`);
}
await page.locator('#ie-settings-back').click();
ok(await page.locator('#ie-p-sections').isVisible(), '"All sections" goes back to the list');

// 6. Accept the suggestion (C08): the session is committed first, then the suggestion.
await section(secSugg).locator('.text').click();
if (SHOTS) await full(page, `${SHOTS}/editor-C08_1440.png`);
await Promise.all([page.waitForEvent('load'), section(secSugg).locator('bl-ui[data-part=foot] button', { hasText: 'Accept' }).click()]);
await page.waitForSelector('body.ie-ready');
const text = await section(secSugg).innerText();
ok(/21 days/.test(text) && !/30 days/.test(text), 'the accepted suggestion is the text now');
ok((await section(secSugg).locator('del, ins').count()) === 0, 'no tracked marks after accepting');
const r2 = await api('GET', `/api/v1/content/${item.id}`);
ok(r2.latest_revision.number === 4, `one revision per session (two: the picker ended one) and one for the suggestion (latest is ${r2.latest_revision.number})`);
const body0 = r2.latest_revision.sections.find((s) => s.id === secEdit)?.values.body || '';
ok(/<strong>/.test(body0) && /Painting does <strong>not\.<\/strong>/.test(body0) && !/<b>|style=/.test(body0), `the edit and the bold were kept, as the allowed subset: ${body0}`);
ok(r2.latest_revision.sections.some((s) => s.type === 'steps'), 'the added section was kept');

// 7. Send for review.
await page.locator('#ie-send').click();
await page.waitForFunction(() => /In review/.test(document.querySelector('#ie-state .ie-state-long')?.textContent || ''), null, { timeout: 8000 });
ok((await api('GET', `/api/v1/content/${item.id}`)).status === 'in_review', 'sent for review');

// 8. Stale saves are refused with a clear message.
let stale = '';
try {
  await api('PUT', `/api/v1/content/${item.id}/draft`, { base_revision_id: item.latest_revision.id, values: { title: 'x' }, sections: [] });
} catch (e) {
  stale = e.message;
}
ok(/409/.test(stale) && /newer revision/.test(stale), 'the API refuses a stale save with a clear message');

// --- axe: the admin chrome with hover and focus forced; the theme apart -----------------------
await section(secSugg).locator('.text').click();
const cdp = await ctx.newCDPSession(page);
await cdp.send('DOM.enable');
await cdp.send('CSS.enable');
const INTERACTIVE = 'a[href],button,input,select,textarea,summary,label,[tabindex]:not([tabindex="-1"]),[contenteditable]';
async function force(classes) {
  const { root } = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
  const ids = [];
  for (const sel of INTERACTIVE.split(',')) {
    const r = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: sel }).catch(() => ({ nodeIds: [] }));
    ids.push(...r.nodeIds);
  }
  await Promise.all(ids.map((nodeId) => cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: classes }).catch(() => {})));
}
async function axeRun() {
  await page.evaluate(axeSource);
  const frame = await (await page.$('#ie-frame')).contentFrame();
  await frame.evaluate(axeSource);
  const tags = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
  const top = await page.evaluate(async (tags) => {
    const r = await window.axe.run({ exclude: [['#ie-frame']] }, { runOnly: { type: 'tag', values: tags }, resultTypes: ['violations'] });
    return r.violations.map((v) => ({ id: v.id, targets: v.nodes.map((n) => JSON.stringify(n.target)) }));
  }, tags);
  const inFrame = await frame.evaluate(async (tags) => {
    const r = await window.axe.run(document, { runOnly: { type: 'tag', values: tags }, resultTypes: ['violations'] });
    return r.violations.map((v) => ({ id: v.id, targets: v.nodes.map((n) => JSON.stringify(n.target)) }));
  }, tags);
  const chrome = [];
  const theme = [];
  for (const v of inFrame) {
    for (const t of v.targets) (/bl-ui/.test(t) ? chrome : theme).push(`${v.id} ${t}`);
  }
  return { top: top.flatMap((v) => v.targets.map((t) => `${v.id} ${t}`)), chrome, theme };
}
for (const [label, classes] of [['at rest', []], ['hover', ['hover']], ['focus', ['focus', 'focus-visible']]]) {
  await force(classes);
  const r = await axeRun();
  ok(r.top.length === 0 && r.chrome.length === 0, `axe ${label}: admin chrome ${r.top.length + r.chrome.length} violations${r.top.length + r.chrome.length ? ': ' + [...r.top, ...r.chrome].join('; ') : ''}`);
  console.log(`     axe ${label}: canvas theme ${r.theme.length} violations${r.theme.length ? ': ' + r.theme.join('; ') : ''}`);
}
await force([]);

// --- Screenshots at 375 too, and the preview and presence frames ---------------------------------
if (SHOTS) {
  await full(page, `${SHOTS}/editor-C08-after_1440.png`);
  // The same moment as a person sees it, scrolled down: the band stays on top, the notice under it.
  await page.evaluate(() => window.scrollTo(0, 400));
  await page.waitForTimeout(150);
  await page.screenshot({ path: `${SHOTS}/editor-C08-after-scrolled-viewport_1440.png` });
  // X05: someone else on the Steps section.
  const steps = r2.latest_revision.sections.find((s) => s.type === 'steps').id;
  await fetch(`${BASE}/admin/content/${item.id}/edit/presence`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-baseline-principal': '0190d5a8-0000-7000-8000-0000000000aa' },
    body: JSON.stringify({ session: '0190d5a8-0000-7000-8000-0000000000ab', section: steps }),
  });
  await open();
  await section(steps).click();
  await page.waitForTimeout(400);
  await full(page, `${SHOTS}/editor-X05_1440.png`);
  await page.goto(`${BASE}/admin/content/${item.id}/preview`);
  await page.locator('label[for=pv-w-tablet]').click();
  await page.screenshot({ path: `${SHOTS}/editor-C11_1440.png` });
  const phone = await browser.newContext({ viewport: { width: 375, height: 1500 }, isMobile: true, hasTouch: true });
  await phone.addCookies([{ name: cname, value: cvalue, url: BASE }]);
  const p = await phone.newPage();
  await p.goto(EDIT);
  await p.waitForSelector('body.ie-ready');
  await p.frameLocator('#ie-frame').locator(`[data-section="${secSugg}"] .text`).click();
  await p.waitForTimeout(300);
  await p.screenshot({ path: `${SHOTS}/editor-C05-C08_375.png` });
  await p.frameLocator('#ie-frame').locator(`[data-section="${secSugg}"] bl-ui[data-part=bar] button[aria-label^="More for"]`).click();
  ok(await p.frameLocator('#ie-frame').locator('bl-ui[data-part=bar] .ie-more button', { hasText: 'Link' }).isVisible(), 'phone: Link is under "…"');
  await p.screenshot({ path: `${SHOTS}/editor-C05-more_375.png` });
  await p.keyboard.press('Escape');
  await p.frameLocator('#ie-frame').locator('bl-ui[data-part=add] .ie-add-btn').click();
  await p.screenshot({ path: `${SHOTS}/editor-C06_375.png` });
  await p.locator('#ie-tabs a[data-tab=sections]').click();
  await p.screenshot({ path: `${SHOTS}/editor-C05-sections_375.png` });
  await p.locator('#ie-tabs a[data-tab=settings]').click();
  await p.screenshot({ path: `${SHOTS}/editor-C05-settings_375.png` });
  await p.goto(`${BASE}/admin/content/${item.id}/preview`);
  await p.screenshot({ path: `${SHOTS}/editor-C11_375.png` });
  // C16 at 375: a page with a problem.
  const bad = await api('POST', '/api/v1/content', {
    type: 'page', path: `/e2e-problem-${stamp}`,
    values: { title: 'Apply for a building permit', summary: '<p>What you need before you start.</p>' },
    sections: [
      { type: 'text', values: { body: '<p>Most work on a building needs a permit.</p>' } },
      { type: 'steps', values: { heading: 'How to apply', steps: ['Check whether your project needs a permit', 'Gather your plans'] } },
      { type: 'text', values: { body: '<h4>Fees</h4><p>See the fee schedule.</p>' } },
    ],
  });
  await p.goto(`${BASE}/admin/content/${bad.id}/edit`);
  await p.waitForSelector('body.ie-ready');
  await p.screenshot({ path: `${SHOTS}/editor-C16_375.png` });
  await p.frameLocator('#ie-frame').locator('h4').click();
  await p.waitForTimeout(300);
  await p.screenshot({ path: `${SHOTS}/editor-C16-selected_375.png` });
  await page.goto(`${BASE}/admin/content/${bad.id}/edit`);
  await page.waitForSelector('body.ie-ready');
  await full(page, `${SHOTS}/editor-C16-rest_1440.png`);
}

if (SHOTS) {
  // Contact details typed on the page.
  const c = await api('POST', '/api/v1/content', {
    type: 'page', path: `/e2e-contact-${stamp}`, values: { title: 'Inspections office' },
    sections: [{ type: 'contact', values: { name: 'Inspections', email: 'inspections@portalder.gov', phone: '207-555-0142', hours: 'Monday to Friday, 8 to 4:30' } }],
  });
  await page.goto(`${BASE}/admin/content/${c.id}/edit`);
  await page.waitForSelector('body.ie-ready');
  const contact = canvas().locator('[data-section] section.contact');
  await contact.locator('a[href^="tel:"]').click();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.type('207-555-0199');
  await saved();
  ok(true, 'contact phone edited on the page');
  await full(page, `${SHOTS}/editor-contact-inline_1440.png`);
  // A new item opens in the inline editor.
  await page.goto(`${BASE}/admin/content/new/page`);
  await page.locator('form.ed-new [name="v.title"]').fill('Pay a parking ticket');
  await Promise.all([page.waitForURL(/\/edit\?done=create/), page.getByRole('button', { name: 'Create draft' }).click()]);
  await page.waitForSelector('body.ie-ready');
  ok(/\/edit\?done=create$/.test(page.url()) || /\/edit$/.test(page.url()), 'a new item opens in the inline editor');
  await full(page, `${SHOTS}/editor-new-item-inline_1440.png`);
  // C09's Lead image card: name, thumbnail, alt text, Change and Remove.
  const n = await api('POST', '/api/v1/content', {
    type: 'news', path: `/news/e2e-${stamp}`,
    values: { title: 'New hours at the Inspections counter', summary: '<p>Open until 4:30 from Monday.</p>', lead_image: imageId },
  });
  await page.goto(`${BASE}/admin/content/${n.id}`);
  await page.locator('.ed-media').scrollIntoViewIfNeeded();
  ok(await page.locator('.ed-media .media-name').isVisible(), "C09's Lead image shows the file, not an id");
  await full(page, `${SHOTS}/editor-C09-lead-image_1440.png`);
}

ok(errors.length === 0, `no script errors${errors.length ? ': ' + errors.join(' | ') : ''}`);
await browser.close();
console.log(failures ? `${failures} failed` : 'all passed');
process.exit(failures ? 1 : 0);

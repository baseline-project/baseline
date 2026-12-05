#!/usr/bin/env node
// The site-building screens' design check (S07–S13) and the default public theme (extends
// kit-check.mjs): screenshot each page at 320, 375 and 1440 (full page), fail if a page scrolls
// sideways or clips text, and run axe-core (WCAG 2.2 AA) as rendered, with :hover forced and
// with :focus + :focus-visible forced on every interactive element (CDP CSS.forcePseudoState).
//
// Usage: node scripts/sitebuild-check.mjs <base url> <screenshot dir>
//   BASELINE_SESSION_COOKIE=name=value (from `baseline session-cookie`) signs the browser in.
// Shots are named <code>_<width>.png. Exit code 1 on any violation or sideways scroll.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/playwright';
const AXE = process.env.AXE || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/axe-core/axe.min.js';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);
const axeSrc = fs.readFileSync(AXE, 'utf8');

const base = (process.argv[2] || 'http://localhost:8097').replace(/\/$/, '');
const out = process.argv[3] || 'structure-shots';
const cookie = process.env.BASELINE_SESSION_COOKIE || '';
const S = '/admin/structure';
const SCREENS = [
  ['S07', `${S}/taxonomies`],
  ['S08', `${S}/taxonomies/topics`],
  ['S08-edit', `${S}/taxonomies/topics?edit=${process.env.TERM || ''}`],
  ['S08-add', `${S}/taxonomies/topics?add=1`],
  ['S07-new', `${S}/taxonomies/new`],
  ['S09', `${S}/menus`],
  ['S10', `${S}/menus/main`],
  ['S10-edit', `${S}/menus/main?edit=${process.env.LINK || ''}`],
  ['S11', `${S}/listings`],
  ['S12', `${S}/listings/permit_pages`],
  ['S12-new', `${S}/listings/new`],
  ['S12-any', `${S}/listings/recent_changes`],
  ['S13', `${S}/page-frame?region=footer`],
  ['S13-edit', `${S}/page-frame?region=footer&edit=${process.env.BLOCK || ''}`],
  ['S13-add', `${S}/page-frame?region=side&add=text`],
  // Third element: a step run before the shot (focus, open a select, add a rule).
  ['S08-focus', `${S}/taxonomies/topics`, async (p) => { await p.keyboard.press('Tab'); await p.focus('.sb-end a.link'); await p.keyboard.press('Shift+Tab'); await p.keyboard.press('Tab'); }],
  ['S12-rule-open', `${S}/listings/permit_pages`, async (p) => { await p.evaluate(() => { const s = document.getElementById('new_rule'); s.size = s.options.length; s.style.height = (s.options.length * 26 + 16) + 'px'; s.style.backgroundImage = 'none'; }); }],
  // The date-field rule as saved ("Meeting date is today or later", soonest first), then
  // switched to "before today" with the preview updated.
  ['S12-date', `${S}/listings/upcoming_meetings`],
  ['S12-date-past', `${S}/listings/upcoming_meetings`, async (p) => { await p.selectOption('#rule0', 'before_today'); await Promise.all([p.waitForNavigation({ waitUntil: 'networkidle' }), p.getByRole('button', { name: 'Update preview' }).click()]); }],
  ['S10-edit-focus', `${S}/menus/main?edit=${process.env.LINK || ''}`, async (p) => { await p.keyboard.press('Tab'); await p.focus('.sb-edit-actions a.btn'); }],
  ['S13-edit-focus', `${S}/page-frame?region=footer&edit=${process.env.BLOCK || ''}`, async (p) => { await p.keyboard.press('Tab'); await p.focus('.sb-edit-actions a.btn'); }],
  ['S12-remove-focus', `${S}/listings/permit_pages`, async (p) => { await p.keyboard.press('Tab'); await p.focus('button[name=remove_rule]'); }],
  ['S08-edit-focus', `${S}/taxonomies/topics?edit=${process.env.TERM || ''}`, async (p) => { await p.keyboard.press('Tab'); await p.focus('.sb-edit-actions a.btn-danger'); }],
  ['public-home', `/`],
  ['public-sections', `/services/permits`],
  ['public-listing', `/news`],
  ['public-services', `/services`],
  ['public-contact', `/contact`],
  ['public-every-section', `/services/sample`],
];
// Ops screens that need a step (OPS=1 adds them; shoot with PAGES=...).
if (process.env.OPS) {
  const submitEmpty = (form) => async (p) => {
    await Promise.all([p.waitForNavigation({ waitUntil: 'networkidle' }), p.locator(`${form} [type=submit]`).first().click()]);
  };
  // T12: what a person typed, with a wrong issuer address, by Save and by Test connection.
  const typed = async (p) => {
    await p.fill('#name', 'Library staff');
    await p.fill('#vendor', 'Okta');
    await p.fill('#issuer_url', 'login dot example');
    await p.fill('#client_id', 'lib-77');
    await p.fill('#client_secret', 'typed-secret');
    await p.fill('#email_domains', 'library.portalder.gov');
  };
  const press = (sel) => async (p) => { await Promise.all([p.waitForNavigation({ waitUntil: 'networkidle' }), p.locator(sel).first().click()]); };
  SCREENS.push(
    ['T12-error', '/admin/settings/single-sign-on?new=1', async (p) => { await typed(p); await press('#provider-form button[type=submit]:not([formaction])')(p); }],
    // A real failed test: a proper https address whose server cannot be reached.
    ['T12-test-error', '/admin/settings/single-sign-on?new=1', async (p) => { await typed(p); await p.fill('#issuer_url', 'https://login.portalder.invalid/v2.0'); await press('#provider-form button[formaction$="/test"]')(p); }],
    // A short row (few hits), so its bar track shows on the grey edited row.
    ['R05-error', '/admin/reports/not-found', async (p) => {
      await press('tbody tr:nth-child(20) a.nf-act')(p);
      await p.locator('#make input[type=text], #make input:not([type])').first().fill('');
      await submitEmpty('#make form')(p);
    }],
  );
}
if (process.env.EXTRA) for (const e of process.env.EXTRA.split(',')) { const i = e.indexOf('='); SCREENS.push([e.slice(0, i), e.slice(i + 1)]); }
const only = process.env.PAGES ? process.env.PAGES.split(',') : null;
const widths = (process.env.WIDTHS || '320,375,1440').split(',').map(Number);
const INTERACTIVE = 'a[href], button, input, select, textarea, summary, label';
const STATES = [[], ['hover'], ['focus', 'focus-visible']];
fs.mkdirSync(out, { recursive: true });

const browser = await chromium.launch({
  executablePath: CHROME,
  args: ['--use-mock-keychain', '--password-store=basic'],
});
let failures = 0;
for (const width of widths) {
  const ctx = await browser.newContext({ viewport: { width, height: 900 }, deviceScaleFactor: 1 });
  if (cookie) {
    const [name, ...rest] = cookie.split('=');
    await ctx.addCookies([{ name, value: rest.join('='), url: base }]);
  }
  for (const [code, url, prep] of SCREENS) {
    if (only && !only.includes(code)) continue;
    const page = await ctx.newPage();
    const res = await page.goto(base + url, { waitUntil: 'networkidle' });
    if (!res || res.status() !== 200) {
      failures += 1;
      console.log(`FAIL ${code}_${width} answered ${res && res.status()} (${page.url()})`);
      await page.close();
      continue;
    }
    await page.evaluate(() => document.fonts.ready);
    if (prep) await prep(page);
    const name = `${code}_${width}`;
    // A dialog scrolls inside the fixed overlay; grow the window to show all of it.
    const tall = await page.evaluate(() => {
      const o = document.querySelector('.overlay');
      return o ? Math.max(document.documentElement.scrollHeight, o.scrollHeight) : 0;
    });
    if (tall > 900) await page.setViewportSize({ width, height: tall });
    await page.screenshot({ path: path.join(out, `${name}.png`), fullPage: true });
    const sw = await page.evaluate(() => document.documentElement.scrollWidth);
    if (sw > width) {
      failures += 1;
      console.log(`FAIL ${name} scrolls sideways: scrollWidth ${sw} > ${width}`);
    }
    // Clipped text: an element that hides overflow and has more content than room.
    const clipped = await page.evaluate(() => [...document.querySelectorAll('body *')].filter((el) => {
      const cs = getComputedStyle(el);
      if (!['hidden', 'clip'].includes(cs.overflowX) && !['hidden', 'clip'].includes(cs.overflowY)) return false;
      if (el.closest('.sr-only, [hidden], .skip') || cs.position === 'absolute' && el.clientWidth <= 1) return false;
      if (!el.textContent.trim()) return false;
      return el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1;
    }).slice(0, 5).map((el) => el.tagName.toLowerCase() + '.' + [...el.classList].join('.') + ' :: ' + el.textContent.trim().slice(0, 40)));
    if (clipped.length) {
      failures += clipped.length;
      console.log(`FAIL ${name} clips text:\n    ${clipped.join('\n    ')}`);
    }
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    const { root } = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });
    await page.addScriptTag({ content: axeSrc });
    for (const forced of STATES) {
      for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: forced });
      await page.waitForTimeout(150);
      // public-* pages use the raw-HTML theme: target-size off there only (tools/lib/common.mjs).
      const off = code.startsWith('public-') ? ['target-size'] : [];
      const res = await page.evaluate(async (off) => {
        const r = await window.axe.run(document, {
          runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'] },
          rules: Object.fromEntries(off.map((id) => [id, { enabled: false }])),
        });
        return r.violations.map((v) => ({ id: v.id, impact: v.impact, help: v.help, nodes: v.nodes.slice(0, 5).map((n) => n.target.join(' ') + ' :: ' + n.failureSummary.split('\n').slice(1, 2).join('')) }));
      }, off);
      const label = forced.length ? forced.join('+') : 'plain';
      if (res.length) {
        failures += res.length;
        console.log(`FAIL ${name} [${label}]`);
        for (const v of res) console.log(`  ${v.id} (${v.impact}): ${v.help}\n    ${v.nodes.join('\n    ')}`);
      } else {
        console.log(`ok   ${name} [${label}] (${nodeIds.length} elements forced)`);
      }
    }
    if (tall > 900) await page.setViewportSize({ width, height: 900 });
    await page.close();
  }
  await ctx.close();
}
await browser.close();
console.log(failures ? `${failures} failure(s)` : 'axe: 0 violations; no sideways scroll');
process.exit(failures ? 1 : 0);

#!/usr/bin/env node
// H05 site switcher and the Sites pages: design check (same as people-check.mjs): screenshots
// at 320, 375 and 1440, sideways scroll, clipped text, axe-core (WCAG 2.2 AA) plain, :hover and
// :focus-visible forced.
//
// Usage: node scripts/sites-check.mjs <base url> <screenshot dir>
//   BASELINE_SESSION_COOKIE=name=value signs the browser in. IDS=site=<uuid of another site>.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/playwright';
const AXE = process.env.AXE || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/axe-core/axe.min.js';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);
const axeSrc = fs.readFileSync(AXE, 'utf8');

const base = (process.argv[2] || 'http://localhost:18605').replace(/\/$/, '');
const out = process.argv[3] || 'sites-shots';
const cookie = process.env.BASELINE_SESSION_COOKIE || '';
const ids = Object.fromEntries((process.env.IDS || '').split(',').filter(Boolean).map((p) => p.split('=')));
const P = '/admin/people';

// Force a pseudo-state on the elements matching `sel` (for the state shots).
const force = (sel, states) => async (page, cdp) => {
  const { root } = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
  const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: sel });
  for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: states });
};
const submit = (fill, button) => async (page) => {
  await fill(page);
  await Promise.all([page.waitForNavigation(), page.click(button)]);
  await page.waitForLoadState('networkidle');
};

const SCREENS = [
  ['H05', '/admin', async (page) => { await page.click('details.sw > summary'); await page.mouse.move(1, 899); }],
  ['H05-closed', '/admin'],
  ['H05-hover', '/admin', async (page, cdp) => { await page.click('details.sw > summary'); await force('.sw-row:not([aria-current]), .sw-add', ['hover'])(page, cdp); }],
  ['H05-focus', '/admin', async (page, cdp) => { await page.click('details.sw > summary'); await force('.sw-row, .sw-add, .sw > summary', ['focus', 'focus-visible'])(page, cdp); }],
  ['settings-sites', '/admin/settings'],
  ['sites', '/admin/sites'],
  ['sites-new', '/admin/sites/new'],
  ['sites-new-error', '/admin/sites/new', submit(async (page) => { await page.fill('#address', 'parks.portalder.gov'); }, '.sites-form .pp-actions button[type=submit]')],
  ['sites-site', `/admin/sites/${ids.site}`],
  ['sites-remove', `/admin/sites/${ids.site}/remove`],
  ['sites-remove-error', `/admin/sites/${ids.site}/remove`, submit(async (page) => { await page.fill('#confirm', 'Parks'); }, '.dialog-foot button[type=submit]')],
  // The hand-over page, held still (its refresh taken out) so it can be seen. ARRIVE is a
  // code made for the shot (see the report's notes); the page is on the other site's address.
  ['sites-arrive', null, async (page) => {
    await page.route('**/admin/sites/arrive**', async (route) => {
      const res = await route.fetch({ maxRedirects: 0 });
      const body = (await res.text()).replace(/<meta http-equiv="refresh"[^>]*>/, '');
      await route.fulfill({ response: res, body });
    });
    await page.goto(process.env.ARRIVE, { waitUntil: 'networkidle' });
  }],

];
if (process.env.EXTRA) for (const e of process.env.EXTRA.split(',')) SCREENS.push(e.split('='));
const only = process.env.PAGES ? process.env.PAGES.split(',') : null;
const widths = (process.env.WIDTHS || '320,375,1440').split(',').map(Number);
const INTERACTIVE = 'a[href], button, input, select, textarea, summary, label';
const STATES = process.env.NO_STATES ? [[]] : [[], ['hover'], ['focus', 'focus-visible']];
fs.mkdirSync(out, { recursive: true });

// Text that does not fit its box (the kit band's site name is shortened on purpose): an element that hides overflow and whose content is wider
// or taller than it, or a text input whose value is wider than the input.
const CLIPPED = () => {
  const bad = [];
  for (const el of document.querySelectorAll('body *')) {
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden' || cs.clipPath.includes('inset(50%)') || el.closest('.sr-only, [hidden], .pp-default, .band-name')) continue;
    if (!el.childNodes.length || ![...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim())) continue;
    const hides = ['hidden', 'clip'].includes(cs.overflowX) || ['hidden', 'clip'].includes(cs.overflowY) || cs.textOverflow === 'ellipsis';
    if (hides && (el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1)) {
      bad.push(`${el.tagName.toLowerCase()}.${[...el.classList].join('.')}: "${el.textContent.trim().slice(0, 40)}"`);
    }
  }
  for (const el of document.querySelectorAll('input[type=text], input:not([type]), input[type=email], input[type=search]')) {
    if (el.value && el.scrollWidth > el.clientWidth + 1) bad.push(`input#${el.id}: value wider than the field`);
  }
  return bad;
};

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
    const res = url === null ? { status: () => 200 } : await page.goto(base + url, { waitUntil: 'networkidle' });
    if (!res || res.status() !== 200) {
      failures += 1;
      console.log(`FAIL ${code}_${width} answered ${res && res.status()} (${page.url()})`);
      await page.close();
      continue;
    }
    await page.evaluate(() => document.fonts.ready);
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    if (prep) {
      await prep(page, cdp);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForTimeout(200);
    }
    const name = `${code}_${width}`;
    await page.screenshot({ path: path.join(out, `${name}.png`), fullPage: true });
    const sw = await page.evaluate(() => document.documentElement.scrollWidth);
    if (sw > width) {
      failures += 1;
      console.log(`FAIL ${name} scrolls sideways: scrollWidth ${sw} > ${width}`);
    }
    const clipped = await page.evaluate(CLIPPED);
    if (clipped.length) {
      failures += 1;
      console.log(`FAIL ${name} clips text:\n    ${clipped.slice(0, 8).join('\n    ')}`);
    }
    // The open switcher is axe-checked too; other state shots are pictures only.
    if (prep && !['H05', 'sites-remove-error', 'sites-new-error'].includes(code)) {
      await page.close();
      continue; // state shots: axe runs on the plain screens, with every state forced
    }
    const { root } = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });
    await page.addScriptTag({ content: axeSrc });
    for (const forced of STATES) {
      for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: forced });
      await page.waitForTimeout(150);
      const r = await page.evaluate(async () => {
        const x = await window.axe.run(document, {
          runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'] },
        });
        return x.violations.map((v) => ({ id: v.id, impact: v.impact, help: v.help, nodes: v.nodes.slice(0, 5).map((n) => n.target.join(' ') + ' :: ' + n.failureSummary.split('\n').slice(1, 2).join('')) }));
      });
      const label = forced.length ? forced.join('+') : 'plain';
      if (r.length) {
        failures += r.length;
        console.log(`FAIL ${name} [${label}]`);
        for (const v of r) console.log(`  ${v.id} (${v.impact}): ${v.help}\n    ${v.nodes.join('\n    ')}`);
      } else {
        console.log(`ok   ${name} [${label}] (${nodeIds.length} elements forced)`);
      }
    }
    await page.close();
  }
  await ctx.close();
}
await browser.close();
console.log(failures ? `${failures} failure(s)` : 'axe: 0 violations; no sideways scroll; no clipped text');
process.exit(failures ? 1 : 0);

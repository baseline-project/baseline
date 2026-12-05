#!/usr/bin/env node
// The People and Agents screens' design check (extends kit-check.mjs and structure-check.mjs):
// screenshot each screen at 320, 375 and 1440 (full page), fail if a page scrolls sideways or
// any text is clipped, and run axe-core (WCAG 2.2 AA) as rendered, with :hover forced and with
// :focus + :focus-visible forced on every interactive element (CDP CSS.forcePseudoState).
// States (hover, focus, error, open menus) are extra screens with a `prep` step.
//
// Usage: node scripts/people-check.mjs <base url> <screenshot dir>
//   BASELINE_SESSION_COOKIE=name=value (from `baseline session-cookie`) signs the browser in.
//   IDS=editor1=<uuid>,agent0=<uuid>,approval0=<uuid>,consent=<request uuid>
// Shots are named <code>_<width>.png. Exit code 1 on any violation, sideways scroll or clip.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match-wt-owner/node_modules/playwright';
const AXE = process.env.AXE || '/Users/matthewcrist/Dev/WFA/civic-match-wt-owner/node_modules/axe-core/axe.min.js';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);
const axeSrc = fs.readFileSync(AXE, 'utf8');

const base = (process.argv[2] || 'http://localhost:8144').replace(/\/$/, '');
const out = process.argv[3] || 'people-shots';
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
  ['P01', `${P}`],
  ['P01-hover', `${P}`, force('.pp-people tbody tr:first-child a.row-title, .chip:not([aria-current]), .header .btn', ['hover'])],
  ['P01-focus', `${P}`, async (page, cdp) => { await page.focus('#people-q'); await force('#people-q, .pp-people tbody tr:first-child a.row-title', ['focus', 'focus-visible'])(page, cdp); }],
  ['P02', `${P}/${ids.editor1}`],
  ['P02-focus', `${P}/${ids.editor1}`, async (page, cdp) => { await page.focus('.pp-session .pp-linkbtn'); await force('.pp-session .pp-linkbtn', ['focus', 'focus-visible'])(page, cdp); }],
  ['P03', `${P}/invite`],
  ['P03-hover', `${P}/invite`, force('.pp-actions .btn', ['hover'])],
  ['P03-focus', `${P}/invite`, async (page, cdp) => { await page.focus('#emails'); await force('#emails, .pp-actions .btn:first-child', ['focus', 'focus-visible'])(page, cdp); }],
  ['P03-error', `${P}/invite`, submit(async (page) => {
    await page.fill('#emails', 'aisha.karim@portalder.gov, jon.pruitt');
  }, '.pp-actions button[type=submit]')],
  ['P04', `${P}/roles`],
  ['P05', `${P}/roles/01938a00-0000-7000-8000-00000000e001`],
  ['P05-new', `${P}/roles/new`],
  ['P06', `${P}/roles/who-can?action=content.publish:page`],
  ['P07', `${P}/agents`],
  ['P08', `${P}/agents/new`],
  ['P09', `${P}/agents/${ids.agent0}`],
  ['P10', `${P}/waiting-for-approval`],
  // "See changes" is a link: the page comes back with the change open and the menu closed.
  ['P10-open', `${P}/waiting-for-approval?show=${ids.approval0}`],
  ['P10-menu', `${P}/waiting-for-approval`, async (page) => { await page.click('.pp-req:nth-child(2) details.actions > summary'); }],
  ['P10-hover', `${P}/waiting-for-approval`, force('details.actions > summary, .chip:not([aria-current])', ['hover'])],
  ['P10-focus', `${P}/waiting-for-approval`, force('details.actions > summary, .pp-req-title a', ['focus', 'focus-visible'])],
  ['P10-error', `${P}/waiting-for-approval?decline=${ids.approval0}`, submit(async () => {}, '.pp-decline button[type=submit]')],
  ['P11', `${P}/audit-log`],
  ['P11-filtered', `${P}/audit-log?who=agents&days=7`],
  ['P01-page2', `${P}?page=2`],
  ['R07', '/admin/reports/agent-activity'],
  ['consent', `/admin/agents/authorize?request=${ids.consent}`],
  // The can/cannot list follows the choice without script (CSS :has).
  ['consent-draft', `/admin/agents/authorize?request=${ids.consent}`, async (page) => { await page.check('#policy-draft'); }],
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
    const res = await page.goto(base + url, { waitUntil: 'networkidle' });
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
    if (prep) {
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

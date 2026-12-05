#!/usr/bin/env node
// The Content admin screens' design check: kit-check.mjs's approach for pages behind sign-in.
// For each page: full-page screenshots at 375 and 1440 (and 320 for the sideways-scroll check),
// fail if it scrolls sideways at 320, 375 or 1440, and run axe-core (WCAG 2.2 AA + best
// practice) as rendered, then with :hover, and with :focus + :focus-visible forced on every
// interactive element (CDP CSS.forcePseudoState).
//
// Usage: node scripts/content-check.mjs <base url> <screenshot dir> <pages.json>
//   pages.json: [{"code": "C01", "path": "/admin/content"}, ...]; optional "click" (a selector
//   to click first, e.g. to open the phone filter sheet), "only" (widths) and "viewport" (shoot the
//   viewport, for pages with a fixed dialog over them).
//   BASELINE_SESSION_COOKIE=name=value (from `baseline session-cookie`) signs the browser in.
// Needs Playwright and axe-core; set PLAYWRIGHT and AXE to override the paths below.
// Exit code 1 on any axe violation or sideways scroll.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match-wt-owner/node_modules/playwright';
const AXE = process.env.AXE || '/Users/matthewcrist/Dev/WFA/civic-match-wt-owner/node_modules/axe-core/axe.min.js';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);
const axeSrc = fs.readFileSync(AXE, 'utf8');

const base = (process.argv[2] || 'http://127.0.0.1:8090').replace(/\/$/, '');
const out = process.argv[3] || 'content-shots';
const pages = JSON.parse(fs.readFileSync(process.argv[4], 'utf8'));
const cookie = process.env.BASELINE_SESSION_COOKIE || '';
const widths = [320, 375, 1440];
const shotWidths = new Set([375, 1440]);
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
  for (const { code, path: p, only, click, viewport } of pages) {
    if (only && !only.includes(width)) continue;
    const page = await ctx.newPage();
    const res = await page.goto(base + p, { waitUntil: 'networkidle' });
    await page.evaluate(() => document.fonts.ready);
    if (click) { await page.click(click); await page.waitForTimeout(200); }
    const name = `${code}_${width}`;
    if (res.status() >= 400) {
      failures += 1;
      console.log(`FAIL ${name} answered ${res.status()}`);
    }
    if (shotWidths.has(width)) await page.screenshot({ path: path.join(out, `${name}.png`), fullPage: !viewport });
    const sw = await page.evaluate(() => document.documentElement.scrollWidth);
    if (sw > width) {
      failures += 1;
      console.log(`FAIL ${name} scrolls sideways: scrollWidth ${sw} > ${width}`);
    }
    if (width === 320) { await page.close(); continue; }
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    const { root } = await cdp.send('DOM.getDocument', { depth: -1 });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });
    await page.addScriptTag({ content: axeSrc });
    for (const forced of STATES) {
      for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: forced });
      await page.waitForTimeout(250);
      const r = await page.evaluate(async () => {
        const r = await window.axe.run(document, {
          runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'] },
        });
        return r.violations.map((v) => ({ id: v.id, impact: v.impact, help: v.help, nodes: v.nodes.slice(0, 5).map((n) => n.target.join(' ') + ' :: ' + n.failureSummary.split('\n').slice(1, 2).join('')) }));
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
console.log(failures ? `${failures} failure(s)` : 'axe: 0 violations; no sideways scroll');
process.exit(failures ? 1 : 0);

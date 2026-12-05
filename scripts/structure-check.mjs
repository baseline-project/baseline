#!/usr/bin/env node
// The Structure screens' design check (extends kit-check.mjs): screenshot each screen at 320,
// 375 and 1440 (full page), fail if a page scrolls sideways, and run axe-core (WCAG 2.2 AA)
// as rendered, with :hover forced and with :focus + :focus-visible forced on every
// interactive element (CDP CSS.forcePseudoState).
//
// Usage: node scripts/structure-check.mjs <base url> <screenshot dir>
//   BASELINE_SESSION_COOKIE=name=value (from `baseline session-cookie`) signs the browser in.
// Shots are named <code>_<width>.png. Exit code 1 on any violation or sideways scroll.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match-wt-owner/node_modules/playwright';
const AXE = process.env.AXE || '/Users/matthewcrist/Dev/WFA/civic-match-wt-owner/node_modules/axe-core/axe.min.js';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);
const axeSrc = fs.readFileSync(AXE, 'utf8');

const base = (process.argv[2] || 'http://localhost:8097').replace(/\/$/, '');
const out = process.argv[3] || 'structure-shots';
const cookie = process.env.BASELINE_SESSION_COOKIE || '';
const S = '/admin/structure';
const SCREENS = [
  ['S01', `${S}`],
  ['S02', `${S}/content-types/service`],
  ['S03', `${S}/content-types/service/add-field?kind=number`],
  ['S04', `${S}/content-types/service/fields/fee`],
  ['S05', `${S}/sections`],
  ['S06', `${S}/sections/new?draft=1&label=Callout&description=A+notice+that+stands+out&icon=megaphone&allowed_on=page&allowed_on=service&allowed_on=news`],
  ['S06-edit', `${S}/sections/callout`],
  ['S14', `${S}/addresses`],
  ['S14-patterns', `${S}/addresses?show=patterns`],
  ['S14-redirect', `${S}/addresses/redirects/new`],
  ['X02', `${S}/addresses?show=conflicts`],
  ['X04', `${S}/content-types/service/fields/fee/delete`],
  ['X04-kind', `${S}/content-types/service/fields/fee/kind?kind=text`],
  ['S02-icon', `${S}/content-types/service/icon`],
];
if (process.env.EXTRA) for (const e of process.env.EXTRA.split(',')) SCREENS.push(e.split('='));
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
  for (const [code, url] of SCREENS) {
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
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    const { root } = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });
    await page.addScriptTag({ content: axeSrc });
    for (const forced of STATES) {
      for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: forced });
      await page.waitForTimeout(150);
      const res = await page.evaluate(async () => {
        const r = await window.axe.run(document, {
          runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice'] },
        });
        return r.violations.map((v) => ({ id: v.id, impact: v.impact, help: v.help, nodes: v.nodes.slice(0, 5).map((n) => n.target.join(' ') + ' :: ' + n.failureSummary.split('\n').slice(1, 2).join('')) }));
      });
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

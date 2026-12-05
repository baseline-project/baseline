#!/usr/bin/env node
// The Media screens' design check (extends kit-check.mjs): screenshot each screen at 320,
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
const out = process.argv[3] || 'media-shots';
const cookie = process.env.BASELINE_SESSION_COOKIE || '';
const M = '/admin/media';
const ITEM = process.env.MEDIA_ID || '364d5d8d-600b-8c0b-b65c-b0f8e42a26c5';
const SCREENS = [
  ['M01', `${M}`],
  ['M01-list', `${M}?view=list`],
  ['M02', `${M}/upload${process.env.BATCH ? '?batch=' + process.env.BATCH : ''}`],
  ['M02-progress', `${M}/upload?batch=${process.env.BATCH || ''}`],
  ['M03', `${M}/${ITEM}`],
  ['M04', `${M}/${ITEM}/replace`],
  ['X04', `${M}/${ITEM}/delete`],
  ['M06', `${M}/picker?field=v.image&kind=image&return_to=%2Fadmin%2Fcontent&selected=${ITEM}`],
  ['X02', `${M}?q=nothing-matches-this`],
  // The viewport only, so the pinned footer shows where a phone or laptop would show it.
  ['M06-view', `${M}/picker?field=v.image&kind=image&return_to=%2Fadmin%2Fcontent&selected=${ITEM}`],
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
    if (code === 'M02-progress' && process.env.UPLOADS) {
      // Slow the network so the first file is part-way and the rest are waiting.
      const net = await ctx.newCDPSession(page);
      await net.send('Network.enable');
      await net.send('Network.emulateNetworkConditions', { offline: false, latency: 20, downloadThroughput: 1e7, uploadThroughput: 150 * 1024 });
      await page.setInputFiles('#m02-files', process.env.UPLOADS.split(','));
      await page.waitForTimeout(900);
    }
    const name = `${code}_${width}`;
    // A dialog scrolls inside the fixed overlay; grow the window to show all of it.
    const tall = await page.evaluate(() => {
      const o = document.querySelector('.overlay');
      return o ? Math.max(document.documentElement.scrollHeight, o.scrollHeight) : 0;
    });
    const viewOnly = code.endsWith('-view');
    if (viewOnly && width === 375) await page.setViewportSize({ width, height: 812 });
    if (tall > 900 && !viewOnly) await page.setViewportSize({ width, height: tall });
    await page.screenshot({ path: path.join(out, `${name}.png`), fullPage: !viewOnly });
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
    if (tall > 900 || viewOnly) await page.setViewportSize({ width, height: 900 });
    await page.close();
  }
  await ctx.close();
}
await browser.close();
console.log(failures ? `${failures} failure(s)` : 'axe: 0 violations; no sideways scroll');
process.exit(failures ? 1 : 0);

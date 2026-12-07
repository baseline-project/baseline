#!/usr/bin/env node
// Screenshot every /_kit page at 320, 375 and 1440 (full page and viewport), fail if any page
// scrolls sideways (document scrollWidth > viewport width), and run axe-core (WCAG 2.2 AA) on each, first as
// rendered, then with :hover, :focus + :focus-visible and :active forced on every interactive
// element through CDP (CSS.forcePseudoState).
//
// Usage: node scripts/kit-check.mjs <base url> <screenshot dir>
//   e.g. corgi run -p baseline-ui --example kit_export -- /tmp/kit
//        python3 -m http.server -d /tmp/kit 8765 &
//        node scripts/kit-check.mjs http://127.0.0.1:8765 /tmp/kit-shots
// Needs Playwright and axe-core; set PLAYWRIGHT and AXE to override the paths below.
// SCHEMES=light,dark (the default) runs it all with the system in light, then in dark; dark shots
// end "-dark".
// Exit code 1 if axe finds any violation or a page scrolls sideways.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/playwright';
const AXE = process.env.AXE || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/axe-core/axe.min.js';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);
const axeSrc = fs.readFileSync(AXE, 'utf8');

const base = (process.argv[2] || 'http://127.0.0.1:8765').replace(/\/$/, '');
const out = process.argv[3] || 'kit-shots';
const pages = (process.env.PAGES || ',n01,c02,x01,x02,x03,x04,x05,x06,g08').split(',');
const widths = [320, 375, 1440];
const SCHEMES = (process.env.SCHEMES || 'light,dark').split(',').filter(Boolean);
const INTERACTIVE = 'a[href], button, input, select, textarea, summary, label';
const STATES = [[], ['hover'], ['focus', 'focus-visible'], ['active']];
fs.mkdirSync(out, { recursive: true });

const browser = await chromium.launch({
  executablePath: CHROME,
  args: ['--use-mock-keychain', '--password-store=basic'],
});
let failures = 0;
for (const scheme of SCHEMES) for (const width of widths) {
  const ctx = await browser.newContext({ viewport: { width, height: 900 }, deviceScaleFactor: 1, colorScheme: scheme });
  for (const slug of pages) {
    const page = await ctx.newPage();
    const url = `${base}/_kit${slug ? '/' + slug : ''}`;
    await page.goto(url, { waitUntil: 'networkidle' });
    await page.evaluate(() => document.fonts.ready);
    const name = `${slug || 'index'}${scheme === 'dark' ? '-dark' : ''}_${width}`;
    await page.screenshot({ path: path.join(out, `${name}.png`), fullPage: true });
    await page.screenshot({ path: path.join(out, `${name}_view.png`) });
    const sw = await page.evaluate(() => document.documentElement.scrollWidth);
    if (sw > width) {
      failures += 1;
      console.log(`FAIL ${name} scrolls sideways: scrollWidth ${sw} > ${width}`);
    }

    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    const { root } = await cdp.send('DOM.getDocument', { depth: -1 });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });
    await page.addScriptTag({ content: axeSrc });
    for (const forced of STATES) {
      for (const nodeId of nodeIds) await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: forced });
      await page.waitForTimeout(400); // let any transition finish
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
    await page.close();
  }
  await ctx.close();
}
await browser.close();
console.log(failures ? `${failures} failure(s)` : 'axe: 0 violations; no sideways scroll');
process.exit(failures ? 1 : 0);

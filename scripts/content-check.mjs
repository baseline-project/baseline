#!/usr/bin/env node
// The Content admin screens' design check: kit-check.mjs's approach for pages behind sign-in.
// For each page: full-page screenshots at 375 and 1440 (and 320 for the sideways-scroll check),
// fail if it scrolls sideways at 320, 375 or 1440, and run axe-core (WCAG 2.2 AA + best
// practice) as rendered, then with :hover, and with :focus + :focus-visible forced on every
// interactive element (CDP CSS.forcePseudoState).
//
// It also fails on text clipped by overflow (tools/lib/common.mjs clippedText) at every width.
//
// Usage: node scripts/content-check.mjs <base url> <screenshot dir> <pages.json>
//   pages.json: [{"code": "C01", "path": "/admin/content"}, ...]; optional "click" (a selector
//   to click first, e.g. to open the phone filter sheet), "only" (widths) and "viewport" (shoot the
//   viewport, for pages with a fixed dialog over them). For states: "actions" (run in order:
//   {"fill": sel, "value": "…"}, {"click": sel}, {"novalidate": form sel} (to show the server's errors) or {"submit": sel}, which waits for the page it
//   loads), "hover" (a selector given :hover; name the control in "code", e.g. C09-hover-save), "focus" (a selector given :focus and
//   :focus-visible), "anon" (not signed in) and "nojs" (script off). The shot is named after
//   "code", e.g. "C09-error" → C09-error_375.png.
//   BASELINE_SESSION_COOKIE=name=value (from `baseline session-cookie`) signs the browser in.
//   SCHEMES=light,dark (the default) runs everything with the system in light, then in dark
//   (prefers-color-scheme); dark shots are named "<code>-dark_<width>.png". A page's "scheme"
//   ("light" or "dark") limits it to one.
// Needs Playwright and axe-core; set PLAYWRIGHT and AXE to override the paths below.
// Exit code 1 on any axe violation or sideways scroll.
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { clippedText } from '../tools/lib/common.mjs';

const require = createRequire(import.meta.url);
const PW = process.env.PLAYWRIGHT || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/playwright';
const AXE = process.env.AXE || '/Users/matthewcrist/Dev/WFA/civic-match/node_modules/axe-core/axe.min.js';
const CHROME = process.env.CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const { chromium } = require(PW);
const axeSrc = fs.readFileSync(AXE, 'utf8');

const base = (process.argv[2] || 'http://127.0.0.1:8090').replace(/\/$/, '');
const out = process.argv[3] || 'content-shots';
const pages = JSON.parse(fs.readFileSync(process.argv[4], 'utf8'));
const cookie = process.env.BASELINE_SESSION_COOKIE || '';
const widths = [320, 375, 1440];
const SCHEMES = (process.env.SCHEMES || 'light,dark').split(',').filter(Boolean);
const shotWidths = new Set([375, 1440]);
const INTERACTIVE = 'a[href], button, input, select, textarea, summary, label';
const STATES = [[], ['hover'], ['focus', 'focus-visible']];
fs.mkdirSync(out, { recursive: true });

const browser = await chromium.launch({
  executablePath: CHROME,
  args: ['--use-mock-keychain', '--password-store=basic'],
});
let failures = 0;
for (const scheme of SCHEMES) for (const width of widths) {
  const contexts = {};
  const context = async (anon, nojs) => {
    const key = `${anon}-${nojs}`;
    if (!contexts[key]) {
      const c = await browser.newContext({ viewport: { width, height: 900 }, deviceScaleFactor: 1, javaScriptEnabled: !nojs, colorScheme: scheme });
      if (cookie && !anon) {
        const [name, ...rest] = cookie.split('=');
        await c.addCookies([{ name, value: rest.join('='), url: base }]);
      }
      contexts[key] = c;
    }
    return contexts[key];
  };
  for (const { code, path: p, only, click, viewport, actions, hover, focus, anon, nojs, scheme: just } of pages) {
    if (only && !only.includes(width)) continue;
    if (just && just !== scheme) continue;
    const ctx = await context(!!anon, !!nojs);
    const page = await ctx.newPage();
    let res = await page.goto(base + p, { waitUntil: 'networkidle' });
    await page.evaluate(() => document.fonts.ready);
    for (const a of actions || []) {
      if (a.fill) await page.fill(a.fill, a.value);
      if (a.novalidate) await page.$eval(a.novalidate, (f) => { f.noValidate = true; });
      if (a.click) { await page.click(a.click); await page.waitForTimeout(200); }
      if (a.submit) {
        const [nav] = await Promise.all([page.waitForNavigation({ waitUntil: 'networkidle' }), page.click(a.submit)]);
        // A form that fails validation answers 4xx on purpose; that is the state being shot.
        res = { status: () => (nav && nav.status() >= 500 ? nav.status() : 200) };
      }
    }
    if (click) { await page.click(click); await page.waitForTimeout(200); }
    const name = `${code}${scheme === 'dark' ? '-dark' : ''}_${width}`;
    if (res.status() >= 400) {
      failures += 1;
      console.log(`FAIL ${name} answered ${res.status()}`);
    }
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    // Resting shots have nothing hovered or focused by accident: the mouse goes to a corner and
    // focus left by a click is dropped. A state shot forces just its one element.
    await page.mouse.move(0, 0);
    await page.evaluate(() => document.activeElement?.blur?.());
    if (hover) {
      const { root: r0 } = await cdp.send('DOM.getDocument', { depth: -1 });
      const { nodeId } = await cdp.send('DOM.querySelector', { nodeId: r0.nodeId, selector: hover });
      await page.$eval(hover, (el) => el.scrollIntoView({ block: 'center' }));
      await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: ['hover'] });
      await page.waitForTimeout(150);
    }
    if (focus) {
      const { root: r0 } = await cdp.send('DOM.getDocument', { depth: -1 });
      const { nodeId } = await cdp.send('DOM.querySelector', { nodeId: r0.nodeId, selector: focus });
      await page.focus(focus);
      await cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: ['focus', 'focus-visible'] });
      await page.waitForTimeout(150);
    }
    if (shotWidths.has(width)) await page.screenshot({ path: path.join(out, `${name}.png`), fullPage: !viewport });
    const sw = await page.evaluate(() => document.documentElement.scrollWidth);
    if (sw > width) {
      failures += 1;
      console.log(`FAIL ${name} scrolls sideways: scrollWidth ${sw} > ${width}`);
    }
    const clipped = await page.evaluate(clippedText);
    if (clipped.length) {
      failures += clipped.length;
      console.log(`FAIL ${name} clips text:\n  ${clipped.join('\n  ')}`);
    }
    // axe needs script (its checks are async), so a script-off page is shot and measured only.
    if (width === 320 || hover || focus || nojs) { await page.close(); continue; }
    const { root } = await cdp.send('DOM.getDocument', { depth: -1 });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });
    await page.evaluate(axeSrc);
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
  // A page left with a modal <dialog> can stall close(); don't let that hang the run.
  const settle = (p) => Promise.race([p, new Promise((r) => setTimeout(r, 5000))]);
  for (const c of Object.values(contexts)) await settle(c.close());
}
await Promise.race([browser.close(), new Promise((r) => setTimeout(r, 5000))]);
console.log(failures ? `${failures} failure(s)` : 'axe: 0 violations; no sideways scroll; no clipped text');
process.exit(failures ? 1 : 0);

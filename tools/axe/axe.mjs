#!/usr/bin/env node
// axe-core gate: zero WCAG 2.2 A/AA violations on every registered HTML route,
// at rest, with :hover forced on every interactive element, and with
// :focus/:focus-visible forced (Chrome DevTools Protocol CSS.forcePseudoState).
// SPDX-License-Identifier: GPL-2.0-or-later
//
//   node tools/axe/axe.mjs --base-url http://127.0.0.1:8090 [options]
//
//   --base-url URL    server to scan (default http://127.0.0.1:8090)
//   --manifest F      route manifest JSON (else `<bin> routes`)
//   --bin PATH        baseline binary (default target/release/baseline)
//   --only-changed    PR mode: only routes whose templates changed (see docs/performance.md)
//   --urls LIST       comma-separated extra URLs or paths to scan
//   --json FILE       write violations as JSON
//   --schemes LIST    colour schemes to scan each page in (default light,dark): the admin follows the
//                     system setting (prefers-color-scheme), so dark mode must pass contrast too
import { readFileSync, writeFileSync } from 'node:fs';
import { exemptRules, htmlRoutes, launchChromium, loadManifest, parseArgs, resolvePackageFile, sessionCookie, waitReady } from '../lib/common.mjs';

const args = parseArgs(process.argv.slice(2), ['only-changed']);
const baseUrl = args['base-url'] || 'http://127.0.0.1:8090';
const SCHEMES = (args.schemes || 'light,dark').split(',').filter(Boolean);
const TAGS = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22a', 'wcag22aa'];
const INTERACTIVE = [
  'a[href]', 'area[href]', 'button', 'input:not([type=hidden])', 'select', 'textarea', 'summary', 'label',
  '[tabindex]:not([tabindex="-1"])', '[contenteditable]:not([contenteditable=false])',
  '[role=button]', '[role=link]', '[role=tab]', '[role=menuitem]', '[role=option]', '[role=checkbox]',
  '[role=radio]', '[role=switch]', '[role=slider]', '[role=combobox]', '[role=treeitem]',
].join(',');

const targets = [];
if (!args.urls || args.manifest || args.bin) {
  for (const r of htmlRoutes(loadManifest(args), { onlyChanged: !!args['only-changed'] })) targets.push({ route: r, url: new URL(r.sample_path, baseUrl).href });
}
for (const u of (args.urls || '').split(',').filter(Boolean)) targets.push({ route: { path: u, auth: 'public' }, url: new URL(u, baseUrl).href });
if (!targets.length) {
  console.log('axe: no HTML routes to scan' + (args['only-changed'] ? ' (no templates changed)' : ''));
  process.exit(0);
}
if (targets.some((t) => t.url.startsWith('http'))) await waitReady(baseUrl);

const axeSource = readFileSync(resolvePackageFile('axe-core', 'axe.min.js'), 'utf8');

// Let transitions and finite animations triggered by the forced state finish.
async function settle(page) {
  await page.evaluate(async () => {
    const finite = document.getAnimations().filter((a) => {
      const t = a.effect && a.effect.getComputedTiming();
      return t && Number.isFinite(t.endTime);
    });
    await Promise.race([Promise.all(finite.map((a) => a.finished.catch(() => {}))), new Promise((r) => setTimeout(r, 3000))]);
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  });
}

async function forceAll(cdp, nodeIds, classes) {
  await Promise.all(nodeIds.map((nodeId) => cdp.send('CSS.forcePseudoState', { nodeId, forcedPseudoClasses: classes }).catch(() => {})));
}

// `off`: rules switched off for this page (target-size on raw-theme pages that carry no CSS;
// see common.mjs).
const runAxe = (page, off = []) =>
  page.evaluate(async ([tags, off]) => {
    const rules = Object.fromEntries(off.map((id) => [id, { enabled: false }]));
    const r = await window.axe.run(document, { runOnly: { type: 'tag', values: tags }, rules, resultTypes: ['violations'] });
    return r.violations.map((v) => ({ id: v.id, impact: v.impact, help: v.help, helpUrl: v.helpUrl, targets: v.nodes.map((n) => n.target.join(' ')), summary: v.nodes[0]?.failureSummary }));
  }, [TAGS, off]);

const browser = await launchChromium();
const found = [];
try {
  for (const { route, url } of targets) for (const scheme of SCHEMES) {
    // bypassCSP: the pages' script-src allows only their own scripts, and axe is added inline.
    const ctx = await browser.newContext({ reducedMotion: 'no-preference', colorScheme: scheme, bypassCSP: true });
    const cookie = url.startsWith('http') ? sessionCookie(route, baseUrl) : null;
    if (cookie) await ctx.addCookies([cookie]);
    const page = await ctx.newPage();
    const res = await page.goto(url, { waitUntil: 'load' });
    // A route that answers an error on purpose (404, 410 pages) is scanned as that page.
    if (res && res.status() >= 400 && res.status() !== route.expect_status) throw new Error(`${url} answered ${res.status()}`);
    // The page as it arrived, before anything is added to it.
    const off = exemptRules(route, await page.content());
    await page.addScriptTag({ content: axeSource });
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('DOM.enable');
    await cdp.send('CSS.enable');
    const { root } = await cdp.send('DOM.getDocument', { depth: -1, pierce: true });
    const { nodeIds } = await cdp.send('DOM.querySelectorAll', { nodeId: root.nodeId, selector: INTERACTIVE });

    const states = [
      ['rest', []],
      ['hover', ['hover']],
      ['focus', ['focus', 'focus-visible', 'focus-within']],
    ];
    const seen = new Set();
    for (const [state, classes] of states) {
      await forceAll(cdp, nodeIds, classes);
      await settle(page);
      for (const v of await runAxe(page, off)) {
        for (const target of v.targets) {
          const key = `${v.id}|${scheme}|${target}`;
          if (seen.has(key)) continue;
          seen.add(key);
          found.push({ url, scheme, state, rule: v.id, impact: v.impact, help: v.help, helpUrl: v.helpUrl, target, summary: v.summary });
        }
      }
    }
    await forceAll(cdp, nodeIds, []);
    console.log(`${seen.size ? 'FAIL' : 'PASS'}  ${url} [${scheme}]  (${nodeIds.length} interactive elements, ${seen.size} violations)`);
    await ctx.close();
  }
} finally {
  await browser.close();
}

for (const f of found) console.log(`\n[${f.impact}] ${f.rule} (${f.scheme}, ${f.state}) ${f.url}\n  ${f.target}\n  ${f.help}\n  ${f.helpUrl}`);
if (args.json) writeFileSync(args.json, JSON.stringify({ pass: !found.length, violations: found }, null, 2));
console.log(`\naxe: ${targets.length} pages x ${SCHEMES.join('+')}, ${found.length} WCAG 2.2 A/AA violations. ${found.length ? 'FAIL' : 'PASS'}`);
process.exit(found.length ? 1 : 0);

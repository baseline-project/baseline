#!/usr/bin/env node
// Browser time-to-first-byte gate: p95 of Navigation Timing
// (responseStart - startTime) per URL, cold and warm, must be under budget.
// SPDX-License-Identifier: GPL-2.0-or-later
//
//   node tools/ttfb/ttfb.mjs --base-url https://example.gov [options]
//
//   --base-url URL     site to test (or $TTFB_BASE_URL)
//   --routes LIST      comma-separated paths, e.g. /,/about
//   --routes-file F    one path per line (# comments allowed)
//   --manifest F       else: public GET routes from the route manifest
//   --bin PATH         ... or from `<bin> routes` (default target/release/baseline)
//   --cold N           cold loads per URL: new browser context, new connection (default 5)
//   --warm N           warm loads per URL: one context, connection reused, cache off (default 20)
//   --budget-ms MS     p95 budget (default 50)
//   --json FILE        write the report as JSON
import { readFileSync, writeFileSync } from 'node:fs';
import { launchChromium, loadManifest, parseArgs, percentile, sessionCookie } from '../lib/common.mjs';

const args = parseArgs(process.argv.slice(2));
const baseUrl = args['base-url'] || process.env.TTFB_BASE_URL;
if (!baseUrl) {
  console.error('ttfb: --base-url or TTFB_BASE_URL is required');
  process.exit(2);
}
const cold = Number(args.cold ?? 5);
const warm = Number(args.warm ?? 20);
const budget = Number(args['budget-ms'] ?? 50);

let routes;
if (args.routes) routes = args.routes.split(',').map((p) => ({ path: p.trim(), sample_path: p.trim(), auth: 'public' }));
else if (args['routes-file'])
  routes = readFileSync(args['routes-file'], 'utf8')
    .split('\n')
    .map((l) => l.replace(/#.*/, '').trim())
    .filter(Boolean)
    .map((p) => ({ path: p, sample_path: p, auth: 'public' }));
else
  routes = loadManifest(args).filter((r) => r.method === 'GET' && r.auth === 'public' && r.expect_status === 200);
if (!routes.length) {
  console.error('ttfb: no routes');
  process.exit(2);
}

const ttfbOf = (page) =>
  page.evaluate(() => {
    const n = performance.getEntriesByType('navigation')[0];
    return { ttfb: n.responseStart - n.startTime, serverTiming: n.serverTiming.map((s) => `${s.name}=${s.duration}`).join(' ') };
  });

async function newContext(browser, route) {
  const ctx = await browser.newContext();
  const cookie = sessionCookie(route, baseUrl);
  if (cookie) await ctx.addCookies([cookie]);
  return ctx;
}

async function load(page, url) {
  const res = await page.goto(url, { waitUntil: 'commit' });
  if (!res || res.status() >= 400) throw new Error(`${url} answered ${res ? res.status() : 'nothing'}`);
  await page.waitForLoadState('domcontentloaded');
  return ttfbOf(page);
}

const browser = await launchChromium();
const results = [];
let failed = false;
try {
  for (const route of routes) {
    const url = new URL(route.sample_path, baseUrl).href;
    const samples = { cold: [], warm: [] };
    let lastServerTiming = '';
    for (let i = 0; i < cold; i++) {
      const ctx = await newContext(browser, route);
      const page = await ctx.newPage();
      const t = await load(page, url);
      samples.cold.push(t.ttfb);
      await ctx.close();
    }
    const ctx = await newContext(browser, route);
    const page = await ctx.newPage();
    const cdp = await ctx.newCDPSession(page);
    await cdp.send('Network.setCacheDisabled', { cacheDisabled: true });
    await load(page, url); // opens the connection
    for (let i = 0; i < warm; i++) {
      const t = await load(page, url);
      samples.warm.push(t.ttfb);
      lastServerTiming = t.serverTiming;
    }
    await ctx.close();
    const r = { url, server_timing: lastServerTiming };
    for (const mode of ['cold', 'warm']) {
      if (!samples[mode].length) continue;
      const p95 = percentile(samples[mode], 95);
      r[mode] = {
        n: samples[mode].length,
        p50: +percentile(samples[mode], 50).toFixed(2),
        p95: +p95.toFixed(2),
        max: +Math.max(...samples[mode]).toFixed(2),
        pass: p95 <= budget,
      };
      if (p95 > budget) failed = true;
    }
    results.push(r);
  }
} finally {
  await browser.close();
}

const all = results.flatMap((r) => ['cold', 'warm'].filter((m) => r[m]).map((m) => r[m].p95));
const report = { pass: !failed, budget_ms: budget, base_url: baseUrl, cold, warm, worst_p95_ms: Math.max(...all), routes: results };
if (args.json) writeFileSync(args.json, JSON.stringify(report, null, 2));

const pad = (s, n) => String(s).padEnd(n);
const w = Math.min(70, Math.max(5, ...results.map((r) => r.url.length)));
console.log(`${pad('URL', w)}  ${pad('COLD p50/p95 ms', 18)}${pad('WARM p50/p95 ms', 18)}RESULT`);
for (const r of results) {
  const f = (m) => (r[m] ? `${r[m].p50}/${r[m].p95}` : '-');
  const ok = ['cold', 'warm'].every((m) => !r[m] || r[m].pass);
  console.log(`${pad(r.url, w)}  ${pad(f('cold'), 18)}${pad(f('warm'), 18)}${ok ? 'PASS' : 'FAIL'}`);
}
console.log(`\nTTFB p95 budget ${budget}ms per URL, cold and warm. ${failed ? 'FAIL' : 'PASS'}`);
process.exit(failed ? 1 : 0);

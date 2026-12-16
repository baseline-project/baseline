#!/usr/bin/env node
// Lighthouse CI gate: every registered HTML route scores 1 (100) in
// performance, accessibility, best practices and SEO, mobile profile.
// SPDX-License-Identifier: GPL-2.0-or-later
//
//   node tools/lhci/lhci.mjs --base-url http://127.0.0.1:8090 [--manifest F | --bin PATH] [--only-changed] [--runs N]
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import { join } from 'node:path';
import { RAW_THEME_EXEMPT_RULES, chromePath, exemptRules, htmlRoutes, isRawTheme, loadManifest, parseArgs, repoRoot, waitReady } from '../lib/common.mjs';

const args = parseArgs(process.argv.slice(2), ['only-changed']);
const serverUrl = args['base-url'] || 'http://127.0.0.1:8090';
// Lighthouse will not audit a page that answers an error (it stops with "unable to reliably load
// the page"), so routes that answer 4xx on purpose (an expired reset link, a missing page) are
// left to the axe gate, which scans them as served.
const all = htmlRoutes(loadManifest(args), { onlyChanged: !!args['only-changed'] });
const routes = all.filter((r) => (r.expect_status ?? 200) < 400);
if (routes.length < all.length) console.log(`lhci: ${all.length - routes.length} error pages left to axe: ${all.filter((r) => !routes.includes(r)).map((r) => r.sample_path).join(', ')}`);
if (!routes.length) {
  console.log('lhci: no HTML routes to audit' + (args['only-changed'] ? ' (no templates changed)' : ''));
  process.exit(0);
}
await waitReady(serverUrl);

// Lighthouse counts only localhost as a secure origin over http, so a server reached by another
// name (`serve` in CI) fails its HTTPS audit. It is audited through a local port forwarded to it.
let baseUrl = serverUrl;
const target = new URL(serverUrl);
if (!['localhost', '127.0.0.1', '[::1]'].includes(target.hostname)) {
  const proxy = net.createServer((c) => {
    const u = net.connect(Number(target.port || 80), target.hostname.replace(/^\[|\]$/g, ''));
    c.pipe(u).pipe(c);
    c.on('error', () => u.destroy());
    u.on('error', () => c.destroy());
  });
  await new Promise((ok) => proxy.listen(0, '127.0.0.1', ok));
  proxy.unref();
  baseUrl = `http://127.0.0.1:${proxy.address().port}`;
  console.log(`lhci: auditing ${serverUrl} through ${baseUrl}`);
}

const settings = {
  formFactor: 'mobile',
  screenEmulation: { mobile: true, width: 412, height: 823, deviceScaleFactor: 1.75, disabled: false },
  throttlingMethod: 'simulate',
  // --disable-dev-shm-usage: a container's 64 MB /dev/shm crashed the tab on large pages.
  chromeFlags: '--headless=new --no-sandbox --disable-dev-shm-usage --use-mock-keychain --password-store=basic',
};
if (routes.some((r) => r.auth !== 'public')) {
  if (!process.env.BASELINE_SESSION_COOKIE) {
    console.error('lhci: auth routes need BASELINE_SESSION_COOKIE');
    process.exit(2);
  }
  settings.extraHeaders = JSON.stringify({ Cookie: process.env.BASELINE_SESSION_COOKIE });
}

const outDir = join(repoRoot, 'target', 'lhci');
mkdirSync(outDir, { recursive: true });
const local = join(repoRoot, 'tools', 'node_modules', '.bin', 'lhci');
const lhci = existsSync(local) ? local : 'lhci';

// Two runs: raw-theme visitor pages skip Lighthouse's target-size audit (WCAG 2.5.8 exempts
// sizes the browser sets; see common.mjs), every other page gets all of it. A raw-theme page
// that carries CSS (its site has a stylesheet) is not exempt: each is fetched once to find out.
const plain = new Set();
for (const r of routes.filter(isRawTheme)) {
  try {
    const res = await fetch(new URL(r.sample_path, baseUrl));
    if (exemptRules(r, await res.text()).length) plain.add(r);
  } catch {
    // Not reachable: Lighthouse will say so, with the full check.
  }
}
const groups = [
  ['raw-theme', routes.filter((r) => plain.has(r)), { ...settings, skipAudits: RAW_THEME_EXEMPT_RULES }],
  ['admin', routes.filter((r) => !plain.has(r)), settings],
].filter(([, rs]) => rs.length);
let status = 0;
for (const [name, rs, groupSettings] of groups) {
  const urls = rs.map((r) => new URL(r.sample_path, baseUrl).href);
  console.log(`lhci ${name}: ${urls.length} URLs, mobile, minScore 1 on all four categories${name === 'raw-theme' ? ' (target-size skipped)' : ''}`);
  let code = await audit(name, urls, groupSettings, Number(args.runs ?? 1), 'median');
  if (code === 0) continue;
  // On a shared runner a page's total blocking time varies from run to run, and a page at the
  // edge scores 0.99 one run in a few. A page below 1 is audited twice more and passes only if
  // both score 1: the median of its three runs. A real regression fails all three.
  const failed = printFailures(join(outDir, name));
  if (failed.length) {
    console.log(`lhci ${name}: ${failed.length} pages below 1; each is audited twice more and passes only if both runs score 1`);
    code = await audit(`${name}-again`, failed, groupSettings, 2, 'pessimistic');
    if (code !== 0) printFailures(join(outDir, `${name}-again`));
  }
  if (code !== 0) status = code;
}
process.exit(status);

// One lhci run over `urls`, `runs` times each, every category asserted at 1 over the runs by
// `aggregationMethod`. Async, so the forwarding port above keeps serving while Lighthouse runs.
async function audit(name, urls, groupSettings, runs, aggregationMethod) {
  const minScore1 = ['error', { minScore: 1, aggregationMethod }];
  const dir = join(outDir, name);
  const config = {
    ci: {
      collect: { url: urls, numberOfRuns: runs, chromePath: chromePath(), settings: groupSettings },
      assert: {
        assertions: {
          'categories:performance': minScore1,
          'categories:accessibility': minScore1,
          'categories:best-practices': minScore1,
          'categories:seo': minScore1,
        },
      },
      upload: { target: 'filesystem', outputDir: dir },
    },
  };
  const configPath = join(outDir, `lighthouserc-${name}.json`);
  writeFileSync(configPath, JSON.stringify(config, null, 2));
  rmSync(dir, { recursive: true, force: true });
  return new Promise((ok) => spawn(lhci, ['autorun', `--config=${configPath}`], { stdio: 'inherit' }).on('exit', (c) => ok(c ?? 1)));
}

// The audits that cost each page its points, so a failure explains itself in the log, with the
// machine's CPU benchmark (Lighthouse's benchmarkIndex). Returns the pages that scored below 1.
function printFailures(dir) {
  const failed = new Set();
  if (!existsSync(dir)) return [];
  for (const f of readdirSync(dir).filter((f) => f.endsWith('.json') && f !== 'manifest.json')) {
    let lhr;
    try {
      lhr = JSON.parse(readFileSync(join(dir, f), 'utf8'));
    } catch {
      continue;
    }
    if (!lhr.categories) continue;
    for (const [id, cat] of Object.entries(lhr.categories)) {
      if (cat.score === null || cat.score >= 1) continue;
      const lost = cat.auditRefs
        .filter((a) => a.weight > 0 && lhr.audits[a.id] && lhr.audits[a.id].score !== null && lhr.audits[a.id].score < 1)
        .map((a) => `${a.id} (${lhr.audits[a.id].score})`);
      console.log(`lhci: ${lhr.requestedUrl} ${id} ${cat.score}: ${lost.join(', ') || 'see report'} (benchmarkIndex ${Math.round(lhr.environment?.benchmarkIndex ?? 0)})`);
      failed.add(lhr.requestedUrl);
    }
  }
  return [...failed];
}

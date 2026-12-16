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

const minScore1 = ['error', { minScore: 1 }];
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
  const config = {
    ci: {
      collect: {
        url: rs.map((r) => new URL(r.sample_path, baseUrl).href),
        numberOfRuns: Number(args.runs ?? 1),
        chromePath: chromePath(),
        settings: groupSettings,
      },
      assert: {
        assertions: {
          'categories:performance': minScore1,
          'categories:accessibility': minScore1,
          'categories:best-practices': minScore1,
          'categories:seo': minScore1,
        },
      },
      upload: { target: 'filesystem', outputDir: join(outDir, name) },
    },
  };
  const configPath = join(outDir, `lighthouserc-${name}.json`);
  writeFileSync(configPath, JSON.stringify(config, null, 2));
  console.log(`lhci ${name}: ${rs.length} URLs, mobile, minScore 1 on all four categories${name === 'raw-theme' ? ' (target-size skipped)' : ''}`);
  // Async, so the forwarding port above keeps serving while Lighthouse runs.
  const groupDir = join(outDir, name);
  rmSync(groupDir, { recursive: true, force: true });
  const code = await new Promise((ok) => spawn(lhci, ['autorun', `--config=${configPath}`], { stdio: 'inherit' }).on('exit', (c) => ok(c ?? 1)));
  if (code !== 0) {
    status = code;
    printFailures(groupDir);
  }
}
process.exit(status);

// The audits that cost each page its points, so a failure explains itself in the log.
function printFailures(dir) {
  if (!existsSync(dir)) return;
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
      console.log(`lhci: ${lhr.finalDisplayedUrl || lhr.requestedUrl} ${id} ${cat.score}: ${lost.join(', ') || 'see report'}`);
    }
  }
}

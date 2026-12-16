#!/usr/bin/env node
// Lighthouse CI gate: every registered HTML route scores 1 (100) in
// performance, accessibility, best practices and SEO, mobile profile.
// SPDX-License-Identifier: GPL-2.0-or-later
//
//   node tools/lhci/lhci.mjs --base-url http://127.0.0.1:8090 [--manifest F | --bin PATH] [--only-changed] [--runs N]
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { RAW_THEME_EXEMPT_RULES, chromePath, exemptRules, htmlRoutes, isRawTheme, loadManifest, parseArgs, repoRoot, waitReady } from '../lib/common.mjs';

const args = parseArgs(process.argv.slice(2), ['only-changed']);
const baseUrl = args['base-url'] || 'http://127.0.0.1:8090';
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
await waitReady(baseUrl);

const settings = {
  formFactor: 'mobile',
  screenEmulation: { mobile: true, width: 412, height: 823, deviceScaleFactor: 1.75, disabled: false },
  throttlingMethod: 'simulate',
  chromeFlags: '--headless=new --no-sandbox --use-mock-keychain --password-store=basic',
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
  const r = spawnSync(lhci, ['autorun', `--config=${configPath}`], { stdio: 'inherit' });
  if ((r.status ?? 1) !== 0) status = r.status ?? 1;
}
process.exit(status);

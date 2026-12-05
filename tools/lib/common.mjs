// Shared helpers for the browser gates (ttfb, axe, lhci).
// SPDX-License-Identifier: GPL-2.0-or-later
import { createRequire } from 'node:module';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
export const repoRoot = join(here, '..', '..');
const require = createRequire(import.meta.url);

// Where to find a package: $<NAME>_MODULE, then tools/node_modules (CI),
// then a maintainer's shared local install.
const LOCAL_NODE_MODULES = '/Users/matthewcrist/Dev/WFA/civic-match-wt-owner/node_modules';

export function requirePackage(name) {
  const envName = name.replace(/[^a-z0-9]/gi, '_').toUpperCase() + '_MODULE';
  const candidates = [process.env[envName], name, join(LOCAL_NODE_MODULES, name)].filter(Boolean);
  for (const c of candidates) {
    try {
      return require(c);
    } catch {}
  }
  throw new Error(`can't load ${name}; run \`npm install\` in tools/ or set ${envName}`);
}

export function resolvePackageFile(name, file) {
  for (const base of [process.env[name.replace(/[^a-z0-9]/gi, '_').toUpperCase() + '_MODULE'], name, join(LOCAL_NODE_MODULES, name)].filter(Boolean)) {
    try {
      return require.resolve(join(base, file));
    } catch {}
  }
  throw new Error(`can't find ${name}/${file}`);
}

// Chrome on a Mac (with the flags that keep it off the keychain), else
// $CHROME_PATH, else Playwright's own Chromium (CI image).
const MAC_CHROME = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
export function chromePath() {
  if (process.env.CHROME_PATH) return process.env.CHROME_PATH;
  if (existsSync(MAC_CHROME)) return MAC_CHROME;
  return undefined;
}
export const CHROME_ARGS = ['--use-mock-keychain', '--password-store=basic', '--no-first-run'];

export async function launchChromium() {
  const { chromium } = requirePackage('playwright');
  return chromium.launch({ executablePath: chromePath(), args: CHROME_ARGS, headless: true });
}

// --key value / --key=value / --flag. `flags` names options without a value.
export function parseArgs(argv, flags = []) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (!a.startsWith('--')) throw new Error(`unexpected argument ${a}`);
    const [k, v] = a.slice(2).split(/=(.*)/s);
    if (v !== undefined) out[k] = v;
    else if (flags.includes(k)) out[k] = true;
    else {
      if (i + 1 >= argv.length) throw new Error(`--${k} needs a value`);
      out[k] = argv[++i];
    }
  }
  return out;
}

// The route manifest: --manifest FILE, else `<bin> routes`.
export function loadManifest({ manifest, bin } = {}) {
  if (manifest) return JSON.parse(readFileSync(manifest, 'utf8'));
  const exe = bin || join(repoRoot, 'target/release/baseline');
  return JSON.parse(execFileSync(exe, ['routes'], { encoding: 'utf8' }));
}

// Files changed in this change: Woodpecker's CI_PIPELINE_FILES, else
// `git diff` against BASE (default origin/main). null means "unknown: test everything".
export function changedFiles(base = 'origin/main') {
  const env = process.env.CI_PIPELINE_FILES;
  if (env) {
    try {
      const files = JSON.parse(env);
      if (Array.isArray(files) && files.length) return files;
    } catch {}
    return null;
  }
  try {
    const out = execFileSync('git', ['diff', '--name-only', `${base}...HEAD`], { cwd: repoRoot, encoding: 'utf8' });
    return out.split('\n').filter(Boolean);
  } catch {
    return null;
  }
}

// Files that affect every page: re-scan everything when they change.
const GLOBAL = [/^tools\/(axe|lhci|lib)\//, /^crates\/baseline\/templates\/(base|layout)/];
// The shared kit: a change re-scans /_kit, which renders every component.
const KIT = /^crates\/baseline-ui\//;

// HTML GET routes to scan. With `onlyChanged`, only those whose templates
// changed (plus /_kit for kit changes); everything when the diff is unknown.
export function htmlRoutes(manifest, { onlyChanged = false } = {}) {
  const html = manifest.filter((r) => r.kind === 'html' && r.method === 'GET');
  if (!onlyChanged) return html;
  const files = changedFiles();
  if (files === null || files.some((f) => GLOBAL.some((g) => g.test(f)))) return html;
  const kit = files.some((f) => KIT.test(f));
  return html.filter((r) => (kit && r.path === '/_kit') || r.templates.some((t) => files.includes(t)));
}

// Routes that need a session get BASELINE_SESSION_COOKIE; without it they fail.
export function sessionCookie(route, baseUrl) {
  if (route.auth === 'public') return null;
  const raw = process.env.BASELINE_SESSION_COOKIE;
  if (!raw) throw new Error(`${route.path} needs a ${route.auth} session: set BASELINE_SESSION_COOKIE`);
  const [name, ...rest] = raw.split('=');
  return { name, value: rest.join('='), url: baseUrl };
}

export async function waitReady(baseUrl, timeoutMs = 60000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      const r = await fetch(new URL('/healthz', baseUrl));
      if (r.ok) return;
    } catch {}
    if (Date.now() > deadline) throw new Error(`${baseUrl} not ready after ${timeoutMs}ms`);
    await new Promise((r) => setTimeout(r, 250));
  }
}

// Nearest-rank percentile.
export function percentile(values, p) {
  if (!values.length) return NaN;
  const s = [...values].sort((a, b) => a - b);
  return s[Math.min(s.length, Math.max(1, Math.ceil((p / 100) * s.length))) - 1];
}

// Static guards for the PWA controller (SECURITY.md §9.1 / acceptance S-19).
// These are source-text checks; behavioural checks live in the other test files
// and in the manual/headless browser smoke run described in README.md.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, existsSync, statSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(path.join(ROOT, rel), 'utf8');

const SHELL_FILES = [
  'index.html',
  'app.js',
  'styles.css',
  'manifest.webmanifest',
  'sw.js',
  'icons/icon-180.png',
  'icons/icon-192.png',
  'icons/icon-512.png',
  'src/api.js',
  'src/features.js',
  'src/frame.js',
  'src/input.js',
  'src/p2p.js',
  'src/protocol.js',
  'src/reconnect.js',
  'src/state.js',
  'src/stats.js',
  'src/ws.js',
];

// Drops comment-only lines (`//`, `/*`, `*` block continuations) so that
// "never use innerHTML" style comments do not trip the guards. This is a
// line-level filter on purpose: a regex-based stripper can swallow code that
// contains `//` inside strings or regex literals.
function stripComments(source) {
  return source
    .split('\n')
    .filter((line) => !/^\s*(\/\/|\/\*|\*)/.test(line))
    .join('\n');
}

test('static: every shell file exists and is non-empty', () => {
  for (const rel of SHELL_FILES) {
    assert.ok(existsSync(path.join(ROOT, rel)), `missing ${rel}`);
    assert.ok(statSync(path.join(ROOT, rel)).size > 0, `empty ${rel}`);
  }
});

test('static: no HTML sinks (innerHTML/insertAdjacentHTML/document.write/eval) in app code', () => {
  const files = ['app.js', ...readdirSync(path.join(ROOT, 'src')).filter((f) => f.endsWith('.js')).map((f) => `src/${f}`)];
  const sink = /\b(innerHTML|outerHTML|insertAdjacentHTML|document\.write|eval\s*\(|new\s+Function|srcdoc)\b/;
  for (const rel of files) {
    const code = stripComments(read(rel));
    const hit = sink.exec(code);
    assert.equal(hit, null, `${rel} must not use ${hit?.[1] ?? 'HTML sink'}`);
  }
});

test('static: index.html is a self-contained shell with a locking CSP meta', () => {
  const html = read('index.html');
  const csp = /<meta[^>]+http-equiv="Content-Security-Policy"[^>]+content="([^"]+)"/i.exec(html);
  assert.ok(csp, 'CSP meta present');
  const policy = csp[1];
  for (const directive of ["default-src 'self'", "script-src 'self'", "style-src 'self'", "object-src 'none'", "base-uri 'none'", "form-action 'none'"]) {
    assert.ok(policy.includes(directive), `CSP must contain ${directive}`);
  }
  assert.match(policy, /connect-src 'self' ws: wss:/);
  // exactly one script tag: local module entry, nothing inline / remote
  const scripts = [...html.matchAll(/<script\b[^>]*>/gi)].map((m) => m[0]);
  assert.equal(scripts.length, 1, 'single script tag');
  assert.match(scripts[0], /type="module"/);
  // entry script must carry the cache-busting query (Cloudflare edge cache)
  const entry = /src="\.\/app\.js\?v=([\w.-]+)"/.exec(scripts[0]);
  assert.ok(entry, 'app.js script src must be versioned: ./app.js?v=VER');
  assert.match(html, new RegExp(`<link rel="stylesheet" href="\\./styles\\.css\\?v=${entry[1]}"`), 'styles.css uses the same version');
  assert.match(html, new RegExp(`<link rel="manifest" href="\\./manifest\\.webmanifest\\?v=${entry[1]}"`), 'manifest uses the same version');
  assert.ok(!/\son\w+\s*=/i.test(html), 'no inline event handlers');
  assert.ok(!/(?:src|href)\s*=\s*["']https?:\/\//i.test(html), 'no third-party src/href');
  // iOS: viewport-fit=cover + web-app meta so safe areas and standalone work
  assert.match(html, /viewport-fit=cover/);
  assert.match(html, /name="apple-mobile-web-app-capable"\s+content="yes"/);
  assert.match(html, /rel="apple-touch-icon"[^>]*href="\.\/icons\/icon-180\.png"/);
});

test('static: manifest is installable and references only local icons', () => {
  const m = JSON.parse(read('manifest.webmanifest'));
  assert.equal(typeof m.name, 'string');
  assert.ok(m.name.length > 0 && m.short_name.length > 0);
  assert.equal(m.display, 'standalone');
  assert.ok(m.start_url && m.scope);
  const sizes = m.icons.map((i) => i.sizes);
  for (const s of ['180x180', '192x192', '512x512']) assert.ok(sizes.includes(s), `icon ${s}`);
  for (const i of m.icons) assert.match(i.src, /^\.\/icons\/[\w.-]+\.png$/);
});

test('static: service worker caches only the same-origin static shell and never live traffic', () => {
  const sw = read('sw.js');
  // Shell entries may carry a ?v= query; compare by path.
  const shellRaw = [...sw.matchAll(/'(\.\/[^']*)'/g)].map((m) => m[1]);
  const shell = shellRaw.map((u) => u.split('?')[0]);
  for (const rel of ['index.html', 'app.js', 'styles.css', 'manifest.webmanifest']) {
    assert.ok(shell.includes(`./${rel}`), `SHELL must include ./${rel}`);
  }
  // every module app.js imports must be precached too, otherwise offline boot breaks
  const app = read('app.js');
  for (const imp of [...app.matchAll(/from\s+'(\.\/src\/[\w.-]+\.js)(?:\?[^']*)?'/g)].map((m) => m[1])) {
    assert.ok(shell.includes(`./${imp.replace(/^\.\//, '')}`), `SHELL must include ${imp}`);
  }
  // no external origins anywhere in the worker
  assert.ok(!/https?:\/\//.test(sw), 'sw.js must not reference external origins');
  // fetch handler guards
  assert.match(sw, /req\.method\s*!==\s*'GET'\)\s*return/);
  assert.match(sw, /url\.origin\s*!==\s*self\.location\.origin\)\s*return/);
  assert.match(sw, /startsWith\('\/api\/'\)/);
  assert.match(sw, /'\/ws'/);
  // no caching API used inside fetch beyond read-only match
  const fetchPart = sw.slice(sw.indexOf("addEventListener('fetch'"));
  assert.ok(!/cache\.put|caches\.open|addAll/.test(stripComments(fetchPart)), 'fetch handler must not write to cache');
});

test('static: one cache-busting version (VER) across sw.js, index.html, app.js and every module import', () => {
  const sw = read('sw.js');
  const html = read('index.html');
  const app = read('app.js');
  const ver = /const VER = '([\w.-]+)'/.exec(sw);
  assert.ok(ver, 'sw.js must declare const VER');
  const V = ver[1];
  // CACHE name is versioned so activate retires the previous precache
  assert.match(sw, new RegExp(`const CACHE = \`rd-shell-v\\d+-\\$\\{VER\\}\``));
  // every versioned shell entry uses the same VER
  const versioned = [...sw.matchAll(/'(\.\/[^']*\?v=([\w.-]+))'/g)];
  assert.ok(versioned.length >= 10, 'SHELL assets must be versioned');
  for (const [, , v] of versioned) assert.equal(v, V, `sw.js shell version ${v} != VER ${V}`);
  for (const rel of ['./index.html', './app.js', './styles.css', './manifest.webmanifest', './src/protocol.js', './src/state.js']) {
    assert.ok(versioned.some(([, u]) => u === `${rel}?v=${V}`), `SHELL must pin ${rel}?v=${V}`);
  }
  // app.js entry script + module imports share the same version
  assert.match(html, new RegExp(`src="\\./app\\.js\\?v=${V}"`));
  const appImports = [...app.matchAll(/from\s+'(\.\/src\/[\w.-]+\.js)(?:\?v=([\w.-]+))?'/g)];
  assert.ok(appImports.length >= 9, 'app.js imports the src modules');
  for (const [, spec, v] of appImports) assert.equal(v, V, `app.js import ${spec} must carry ?v=${V}`);
  // src/*.js internal imports carry the same version too
  for (const f of readdirSync(path.join(ROOT, 'src')).filter((n) => n.endsWith('.js'))) {
    const src = read(`src/${f}`);
    for (const [, spec, v] of src.matchAll(/from\s+'(\.\/[\w.-]+\.js)(?:\?v=([\w.-]+))?'/g)) {
      assert.equal(v, V, `src/${f} import ${spec} must carry ?v=${V}`);
    }
  }
});

test('static: localStorage keys are limited to account session, controller token, relay URL and UI prefs', () => {
  const app = read('app.js');
  const keys = [...app.matchAll(/(?:accountToken|accountUsername|token|id|platform|name|relay|preset|mode|fps|quality|bitrate):\s*'(rd\.[\w.]+)'/g)].map((m) => m[1]);
  assert.deepEqual(new Set(keys), new Set([
    'rd.account.token',
    'rd.account.username',
    'rd.controller.token',
    'rd.controller.id',
    'rd.controller.platform',
    'rd.controller.name',
    'rd.relay.url',
    'rd.ui.preset',
    'rd.ui.mode',
    'rd.ui.fps',
    'rd.ui.quality',
    'rd.ui.bitrate',
  ]));
  assert.ok(keys.includes('rd.controller.token'));
  assert.ok(keys.includes('rd.account.token'));
  for (const k of keys) {
    assert.ok(!/code|frame|session|password/i.test(k), `forbidden storage key ${k}`);
  }
  // only the storage helper touches localStorage
  const direct = [...stripComments(app).matchAll(/localStorage\.(getItem|setItem|removeItem|clear)/g)];
  assert.equal(direct.length, 3, 'only the 3 storage helper calls touch localStorage');
});

test('static: app registers the service worker by same-origin relative path only', () => {
  const app = read('app.js');
  const sw = read('sw.js');
  const V = /const VER = '([\w.-]+)'/.exec(sw)?.[1];
  assert.match(app, /navigator\.serviceWorker/);
  const reg = /\.register\('\.\/sw\.js\?v=([\w.-]+)'\)/.exec(app);
  assert.ok(reg, "app must register './sw.js?v=VER' (same-origin relative, versioned)");
  assert.equal(reg[1], V, 'SW registration version matches sw.js VER');
  assert.match(app, /relayBase|normalizeRelayBase/);
  // the app never hard-codes a relay port
  assert.ok(!/27183|8787/.test(stripComments(app)), 'no hard-coded relay port');
});

test('static: protocol helpers restrict navigation/relay URLs to http(s)/ws(s)', () => {
  const proto = read('src/protocol.js');
  for (const scheme of ['http:', 'https:', 'ws:', 'wss:']) {
    assert.ok(proto.includes(`'${scheme}'`), `protocol.js must whitelist ${scheme}`);
  }
  assert.ok(!/javascript:/i.test(proto));
});

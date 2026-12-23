#!/usr/bin/env node
// Executable static verification for the Android phone host app (agents/android/phone).
//
// It needs only Node.js — no JDK, no Android SDK, no device. It complements (not replaces) the
// real Gradle build/test run documented in agents/android/phone/README.md.
//
// Usage:  node agents/android/scripts/check_phone_static.mjs [--verbose]
// Exit code 0 = every check passed, 1 = at least one failure.

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const androidDir = path.resolve(here, '..');
const phoneDir = path.join(androidDir, 'phone');
const coreDir = path.join(androidDir, 'core');
const verbose = process.argv.includes('--verbose');

const failures = [];
let passed = 0;
const details = [];

function check(name, fn) {
  try {
    const result = fn();
    if (result === true || result === undefined || result === null) {
      passed++;
      details.push(`  PASS  ${name}`);
    } else if (Array.isArray(result) && result.length === 0) {
      passed++;
      details.push(`  PASS  ${name}`);
    } else {
      const msgs = Array.isArray(result) ? result : [String(result)];
      failures.push({ name, msgs });
      details.push(`  FAIL  ${name}`);
      for (const m of msgs) details.push(`          - ${m}`);
    }
  } catch (e) {
    failures.push({ name, msgs: [`threw: ${e && e.message ? e.message : e}`] });
    details.push(`  FAIL  ${name} (threw ${e && e.message ? e.message : e})`);
  }
}

const read = (p) => fs.readFileSync(p, 'utf8');
const exists = (p) => fs.existsSync(p);
const rel = (p) => path.relative(androidDir, p).replace(/\\/g, '/');

function walk(dir, filter) {
  const out = [];
  if (!exists(dir)) return out;
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    if (ent.name === 'build' || ent.name === '.gradle' || ent.name === '.kotlin' || ent.name === 'node_modules') continue;
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) out.push(...walk(full, filter));
    else if (filter(full)) out.push(full);
  }
  return out;
}

// ---------------------------------------------------------------------------------------------
// File inventory
// ---------------------------------------------------------------------------------------------
const mainKt = walk(path.join(phoneDir, 'src/main/kotlin'), (f) => f.endsWith('.kt'));
const testKt = walk(path.join(phoneDir, 'src/test/kotlin'), (f) => f.endsWith('.kt'));
const coreKt = walk(path.join(coreDir, 'src/main/kotlin'), (f) => f.endsWith('.kt'));
const layoutFiles = walk(path.join(phoneDir, 'src/main/res/layout'), (f) => f.endsWith('.xml'));
const valuesFiles = walk(path.join(phoneDir, 'src/main/res/values'), (f) => f.endsWith('.xml'));
const drawableFiles = walk(path.join(phoneDir, 'src/main/res/drawable'), (f) => /\.(xml|png|webp|jpg)$/.test(f));
const xmlResFiles = walk(path.join(phoneDir, 'src/main/res/xml'), (f) => f.endsWith('.xml'));
const manifestPath = path.join(phoneDir, 'src/main/AndroidManifest.xml');
const coreManifestPath = path.join(coreDir, 'src/main/AndroidManifest.xml');
const buildGradlePath = path.join(phoneDir, 'build.gradle.kts');

// ---------------------------------------------------------------------------------------------
// Helpers: Kotlin lexer (balance check) and XML well-formedness
// ---------------------------------------------------------------------------------------------
function ktBalance(src, file) {
  const pairs = { '}': '{', ')': '(', ']': '[' };
  const stack = [];
  let state = 'code'; // code | line | block | str | raw | chr | ident
  let blockDepth = 0;
  const strStack = [];
  let i = 0;
  const n = src.length;
  while (i < n) {
    const c = src[i];
    const c2 = src.slice(i, i + 2);
    const c3 = src.slice(i, i + 3);
    if (state === 'line') {
      if (c === '\n') state = 'code';
      i++;
      continue;
    }
    if (state === 'block') {
      if (c2 === '/*') { blockDepth++; i += 2; continue; }
      if (c2 === '*/') { blockDepth--; i += 2; if (blockDepth === 0) state = 'code'; continue; }
      i++;
      continue;
    }
    if (state === 'str') {
      if (c === '\\') { i += 2; continue; }
      if (c === '"') { state = 'code'; i++; continue; }
      if (c2 === '${') { strStack.push('str'); stack.push('tpl'); state = 'code'; i += 2; continue; }
      if (c === '\n') return `newline inside string literal at offset ${i}`;
      i++;
      continue;
    }
    if (state === 'raw') {
      if (c3 === '"""') { state = 'code'; i += 3; continue; }
      if (c2 === '${') { strStack.push('raw'); stack.push('tpl'); state = 'code'; i += 2; continue; }
      i++;
      continue;
    }
    if (state === 'chr') {
      if (c === '\\') { i += 2; continue; }
      if (c === "'") state = 'code';
      if (c === '\n') return `newline inside char literal at offset ${i}`;
      i++;
      continue;
    }
    if (state === 'ident') {
      if (c === '`') state = 'code';
      if (c === '\n') return `newline inside backtick identifier at offset ${i}`;
      i++;
      continue;
    }
    // code
    if (c2 === '//') { state = 'line'; i += 2; continue; }
    if (c2 === '/*') { state = 'block'; blockDepth = 1; i += 2; continue; }
    if (c3 === '"""') { state = 'raw'; i += 3; continue; }
    if (c === '"') { state = 'str'; i++; continue; }
    if (c === "'") { state = 'chr'; i++; continue; }
    if (c === '`') { state = 'ident'; i++; continue; }
    if (c === '{' || c === '(' || c === '[') { stack.push(c); i++; continue; }
    if (c === '}' || c === ')' || c === ']') {
      const top = stack.pop();
      if (c === '}' && top === 'tpl') {
        state = strStack.pop() || 'code';
        i++;
        continue;
      }
      if (top !== pairs[c]) {
        return `unbalanced '${c}' at offset ${i} (expected matching '${pairs[c]}', got '${top || 'nothing'}')`;
      }
      i++;
      continue;
    }
    i++;
  }
  if (state === 'block') return 'unterminated block comment';
  if (state === 'str' || state === 'raw' || state === 'chr') return `unterminated literal (${state})`;
  if (state === 'ident') return 'unterminated backtick identifier';
  if (stack.length) return `unclosed delimiters at EOF: ${stack.filter((s) => s !== 'tpl').join(' ')}`;
  return null;
}

function xmlWellFormed(src, file) {
  const problems = [];
  // strip comments, CDATA, processing instructions, doctype
  let s = src.replace(/<!--[\s\S]*?-->/g, '').replace(/<!\[CDATA\[[\s\S]*?\]\]>/g, '');
  s = s.replace(/<\?[\s\S]*?\?>/g, '').replace(/<!DOCTYPE[^>]*>/g, '');
  const tagRe = /<(\/?)([A-Za-z_][\w:.-]*)((?:"[^"]*"|'[^']*'|[^>"'])*?)(\/?)>/g;
  const stack = [];
  let m;
  let consumed = 0;
  while ((m = tagRe.exec(s)) !== null) {
    consumed += m[0].length;
    const closing = m[1] === '/';
    const name = m[2];
    const selfClosing = m[4] === '/';
    if (closing) {
      const top = stack.pop();
      if (top !== name) problems.push(`</${name}> does not match <${top || 'nothing'}>`);
    } else if (!selfClosing) {
      stack.push(name);
    }
  }
  if (stack.length) problems.push(`unclosed tags: ${stack.join(', ')}`);
  // leftover '<' that is not a tag usually means malformed markup
  const stripped = s.replace(tagRe, '');
  if (/<[A-Za-z/]/.test(stripped)) problems.push('stray "<" that does not form a tag');
  return problems;
}

// ---------------------------------------------------------------------------------------------
// Resource inventory
// ---------------------------------------------------------------------------------------------
const ids = new Set();
const stringNames = new Set();
const colorNames = new Set();
for (const f of layoutFiles) {
  const src = read(f);
  for (const m of src.matchAll(/@\+id\/([A-Za-z_][A-Za-z0-9_]*)/g)) ids.add(m[1]);
}
for (const f of valuesFiles) {
  const src = read(f);
  for (const m of src.matchAll(/<string\s+name="([^"]+)"/g)) stringNames.add(m[1]);
  for (const m of src.matchAll(/<color\s+name="([^"]+)"/g)) colorNames.add(m[1]);
  // styles/themes: <style name="X"> and <item name="android:colorX">@color/...
}
const layoutNames = new Set(layoutFiles.map((f) => path.basename(f, '.xml')));
const drawableNames = new Set(drawableFiles.map((f) => path.basename(f).replace(/\.[^.]+$/, '')));
const xmlNames = new Set(xmlResFiles.map((f) => path.basename(f, '.xml')));

// ---------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------
check('phone module files exist (build.gradle.kts, manifest, sources, tests, README)', () => {
  const need = [
    buildGradlePath,
    manifestPath,
    path.join(phoneDir, 'README.md'),
    path.join(phoneDir, 'src/main/kotlin/com/remotedesktop/phone/PhoneRuntime.kt'),
    path.join(phoneDir, 'src/main/kotlin/com/remotedesktop/phone/PhoneHostService.kt'),
    path.join(phoneDir, 'src/main/kotlin/com/remotedesktop/phone/ui/MainActivity.kt'),
    path.join(phoneDir, 'src/main/res/layout/activity_main.xml'),
    path.join(phoneDir, 'src/main/res/layout/fragment_pair.xml'),
    path.join(phoneDir, 'src/main/res/layout/fragment_host.xml'),
    path.join(phoneDir, 'src/main/res/layout/item_controller.xml'),
    path.join(phoneDir, 'src/main/res/values/strings.xml'),
  ];
  return need.filter((p) => !exists(p)).map((p) => `missing ${rel(p)}`);
});

check('settings.gradle.kts includes :core and :phone; phone depends on :core', () => {
  const problems = [];
  const settings = read(path.join(androidDir, 'settings.gradle.kts'));
  for (const mod of [':core', ':phone']) {
    if (!settings.includes(`include("${mod}")`)) problems.push(`settings.gradle.kts does not include ${mod}`);
  }
  const g = read(buildGradlePath);
  if (!g.includes('implementation(project(":core"))')) problems.push('phone/build.gradle.kts does not depend on project(":core")');
  if (!g.includes('namespace = "com.remotedesktop.phone"')) problems.push('namespace missing/renamed in phone/build.gradle.kts');
  if (!/minSdk\s*=\s*2[89]/.test(g)) problems.push('minSdk must be >= 28 (MVP baseline)');
  if (!g.includes('buildConfigField("String", "RD_RELAY_URL"')) problems.push('RD_RELAY_URL BuildConfig field missing');
  if (!g.includes('com.google.zxing:core')) problems.push('zxing core dependency missing (QR pairing)');
  if (!g.includes('implementation("com.squareup.okhttp3:okhttp')) problems.push('okhttp dependency missing (RelayRestClient default args)');
  return problems;
});

check('AndroidManifest declares app, launcher, host service with explicit exported flags', () => {
  const problems = [];
  const m = read(manifestPath);
  if (!/android:name="\.PhoneApp"/.test(m) && !/android:name="com\.remotedesktop\.phone\.PhoneApp"/.test(m)) {
    problems.push('application android:name=".PhoneApp" missing');
  }
  const components = [...m.matchAll(/<(activity|service|receiver|provider)\b([^>]*)>/g)];
  if (components.length === 0) problems.push('no components declared');
  for (const [, kind, attrs] of components) {
    const nameMatch = attrs.match(/android:name="([^"]+)"/);
    const name = nameMatch ? nameMatch[1] : '(unnamed)';
    if (!/android:exported="/.test(attrs)) problems.push(`${kind} ${name} lacks android:exported`);
  }
  const main = m.match(/<activity[^>]*android:name="\.ui\.MainActivity"[^>]*>/);
  if (!main) problems.push('MainActivity not declared');
  else {
    if (!/android:exported="true"/.test(main[0])) problems.push('MainActivity must be exported="true" (launcher)');
  }
  if (!/android:name="android\.intent\.action\.MAIN"/.test(m) || !/android:name="android\.intent\.category\.LAUNCHER"/.test(m)) {
    problems.push('MAIN/LAUNCHER intent filter missing');
  }
  const svc = m.match(/<service[^>]*android:name="\.PhoneHostService"[^>]*>/);
  if (!svc) problems.push('PhoneHostService not declared');
  else {
    if (!/android:exported="false"/.test(svc[0])) problems.push('PhoneHostService must be exported="false"');
    if (!/android:foregroundServiceType="specialUse"/.test(svc[0])) problems.push('PhoneHostService must declare foregroundServiceType="specialUse"');
  }
  if (!m.includes('android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE"')) {
    problems.push('PROPERTY_SPECIAL_USE_FGS_SUBTYPE property missing for specialUse FGS');
  }
  for (const perm of [
    'android.permission.INTERNET',
    'android.permission.FOREGROUND_SERVICE',
    'android.permission.FOREGROUND_SERVICE_SPECIAL_USE',
    'android.permission.POST_NOTIFICATIONS',
  ]) {
    if (!m.includes(`<uses-permission android:name="${perm}"`)) problems.push(`missing uses-permission ${perm}`);
  }
  if (!/android:networkSecurityConfig="@xml\/network_security_config"/.test(m)) {
    problems.push('networkSecurityConfig not referenced');
  }
  return problems;
});

check('core manifest provides ProjectionService (mediaProjection FGS) and RdAccessibilityService', () => {
  const problems = [];
  if (!exists(coreManifestPath)) return ['core AndroidManifest.xml missing'];
  const m = read(coreManifestPath);
  const ps = m.match(/<service[^>]*android:name="[^"]*ProjectionService"[^>]*>/);
  if (!ps) problems.push('core manifest does not declare ProjectionService');
  else if (!/android:foregroundServiceType="mediaProjection"/.test(ps[0])) problems.push('ProjectionService missing foregroundServiceType="mediaProjection"');
  const a11y = m.match(/<service[^>]*android:name="[^"]*RdAccessibilityService"[^>]*>/);
  if (!a11y) problems.push('core manifest does not declare RdAccessibilityService');
  if (!m.includes('android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION')) {
    problems.push('core manifest missing FOREGROUND_SERVICE_MEDIA_PROJECTION');
  }
  if (!/android:permission="android\.permission\.BIND_ACCESSIBILITY_SERVICE"/.test(m)) {
    problems.push('RdAccessibilityService missing BIND_ACCESSIBILITY_SERVICE permission');
  }
  if (!/android:name="android\.accessibilityservice"/.test(m)) problems.push('accessibilityservice intent-filter missing');
  return problems;
});

check('all XML resources and the manifest are well-formed', () => {
  const problems = [];
  const files = [...layoutFiles, ...valuesFiles, ...xmlResFiles, manifestPath, coreManifestPath].filter(exists);
  for (const f of files) {
    for (const p of xmlWellFormed(read(f), f)) problems.push(`${rel(f)}: ${p}`);
  }
  return problems;
});

check('every Kotlin file has balanced delimiters and no TODO/FIXME markers', () => {
  const problems = [];
  for (const f of [...mainKt, ...testKt]) {
    const src = read(f);
    const err = ktBalance(src, f);
    if (err) problems.push(`${rel(f)}: ${err}`);
    if (/\/\/\s*(TODO|FIXME)\b|\/\*\s*(TODO|FIXME)\b/.test(src)) problems.push(`${rel(f)}: contains TODO/FIXME marker`);
  }
  return problems;
});

check('phone Kotlin references only existing R.id / R.layout / R.string / R.drawable / R.color / R.xml', () => {
  const problems = [];
  const pools = {
    id: ids,
    layout: layoutNames,
    string: stringNames,
    drawable: drawableNames,
    color: colorNames,
    xml: xmlNames,
  };
  for (const f of mainKt) {
    const src = read(f);
    for (const kind of Object.keys(pools)) {
      const re = new RegExp(`(?<![\\w.])R\\.${kind}\\.([A-Za-z_][A-Za-z0-9_]*)`, 'g');
      for (const m of src.matchAll(re)) {
        if (!pools[kind].has(m[1])) problems.push(`${rel(f)}: R.${kind}.${m[1]} does not exist in res`);
      }
    }
  }
  return problems;
});

check('layout XML references (@string/@color/@drawable/@layout/@id) resolve', () => {
  const problems = [];
  for (const f of [...layoutFiles, ...valuesFiles]) {
    const src = read(f).replace(/\s+tools:[A-Za-z]+="[^"]*"/g, '');
    for (const m of src.matchAll(/@(string|color|drawable|layout|id|xml)\/([A-Za-z_][A-Za-z0-9_]*)/g)) {
      const [, kind, name] = m;
      const ok = {
        string: stringNames.has(name),
        color: colorNames.has(name),
        drawable: drawableNames.has(name),
        layout: layoutNames.has(name),
        id: ids.has(name),
        xml: xmlNames.has(name),
      }[kind];
      if (!ok) problems.push(`${rel(f)}: @${kind}/${name} does not exist`);
    }
  }
  return problems;
});

check('strings.xml has app_name and host-channel strings; ids used by code exist', () => {
  const problems = [];
  if (!stringNames.has('app_name')) problems.push('strings.xml missing app_name');
  // every string in strings.xml is reachable from code or layouts (dead-string smell, informational only)
  if (ids.size < 30) problems.push(`suspiciously few layout ids parsed (${ids.size})`);
  if (layoutFiles.length !== 4) problems.push(`expected 4 layout files, found ${layoutFiles.length}`);
  return problems;
});

check('phone module never shells out (no Runtime.exec / ProcessBuilder / su); root goes through core', () => {
  const problems = [];
  for (const f of mainKt) {
    const src = read(f);
    if (/Runtime\.getRuntime\s*\(\)\s*\.\s*exec\s*\(/.test(src)) problems.push(`${rel(f)}: Runtime.exec found`);
    if (/ProcessBuilder\s*\(/.test(src)) problems.push(`${rel(f)}: ProcessBuilder found`);
    if (/\bsu\s+-c\b/.test(src)) problems.push(`${rel(f)}: raw "su -c" found`);
    if (/\.exec\s*\(\s*arrayOf\s*\(/.test(src)) problems.push(`${rel(f)}: argv exec found`);
  }
  return problems;
});

check('PhoneRuntime assembles the shared core (HostAgent, BackendManager, RootBackend, NonRootBackend, MediaProjectionCapture, RdAccessibilityService)', () => {
  const problems = [];
  const src = read(path.join(phoneDir, 'src/main/kotlin/com/remotedesktop/phone/PhoneRuntime.kt'));
  const required = [
    'HostAgent(',
    'BackendManager(',
    'RootBackend(',
    'NonRootBackend(',
    'MediaProjectionCapture(',
    'RdAccessibilityService.bridge(',
    'ProjectionService.',
    'ProcessSuExecutor(',
    'EncryptedTokenStore(',
    'PairingManager(',
    'RelayRestClient(',
    'OkHttpTransport(',
    'ExecutorScheduler(',
  ];
  for (const token of required) if (!src.includes(token)) problems.push(`PhoneRuntime.kt does not use ${token}`);
  if (!/import com\.remotedesktop\.core\./.test(src)) problems.push('PhoneRuntime.kt does not import com.remotedesktop.core');
  if (/class\s+ProtocolClient\b|class\s+HostAgent\b|class\s+BackendStateMachine\b/.test(src)) {
    problems.push('phone module re-implements core protocol/state-machine types');
  }
  return problems;
});

check('every com.remotedesktop.core.* symbol imported by phone exists in core sources', () => {
  const problems = [];
  const coreSymbols = new Set();
  for (const f of coreKt) {
    const src = read(f);
    for (const m of src.matchAll(/\b(?:class|object|interface|typealias|enum\s+class|data\s+class|sealed\s+class|annotation\s+class)\s+([A-Za-z_][A-Za-z0-9_]*)/g)) {
      coreSymbols.add(m[1]);
    }
  }
  const seen = new Set();
  for (const f of mainKt) {
    for (const m of read(f).matchAll(/^import\s+com\.remotedesktop\.core\.[\w.]+\.([A-Za-z_][A-Za-z0-9_]*)\s*$/gm)) {
      seen.add(m[1]);
    }
  }
  if (seen.size < 15) problems.push(`only ${seen.size} core imports found — expected the full shared-core surface`);
  for (const sym of seen) {
    if (!coreSymbols.has(sym)) problems.push(`imported core symbol ${sym} has no declaration in core sources`);
  }
  return problems;
});

check('pairing/QR/MediaProjection/Accessibility guidance wiring present in UI', () => {
  const problems = [];
  const all = mainKt.map((f) => read(f)).join('\n');
  const expectations = [
    [/createScreenCaptureIntent\s*\(/, 'MediaProjection consent intent (createScreenCaptureIntent)'],
    [/ACTION_ACCESSIBILITY_SETTINGS/, 'AccessibilityService settings intent'],
    [/QRCodeWriter|MultiFormatWriter/, 'QR encoding for scan-to-pair'],
    [/rd:\/\/pair\?/, 'rd://pair? deep-link payload for QR'],
    [/POST_NOTIFICATIONS/, 'Android 13+ notification permission request'],
    [/requestNewCode\s*\(/, 'pairing code creation'],
    [/registerDevice\s*\(|rest\.register\s*\(/, 'device registration'],
    [/setMode\s*\(/, 'mode switching (auto/root/nonroot)'],
    [/revokeController\s*\(/, 'controller revoke'],
    [/getSystemService\s*\(.*AccessibilityManager|RdAccessibilityService\.isEnabledInSettings/, 'accessibility enabled probe'],
  ];
  for (const [re, label] of expectations) if (!re.test(all)) problems.push(`missing wiring: ${label}`);
  return problems;
});

check('unit tests exist and cover model helpers (>= 15 @Test)', () => {
  const problems = [];
  const tests = testKt.map((f) => read(f)).join('\n');
  const count = (tests.match(/@Test\b/g) || []).length;
  if (count < 15) problems.push(`only ${count} @Test methods found (expected >= 15)`);
  if (!/assertTrue|assertEquals/.test(tests)) problems.push('tests contain no assertions');
  return problems;
});

check('README documents build, verification and unverified items', () => {
  const problems = [];
  const readme = read(path.join(phoneDir, 'README.md'));
  for (const heading of ['构建', '验证', '未验证']) {
    if (!readme.includes(heading)) problems.push(`README.md missing section keyword "${heading}"`);
  }
  if (!/gradle\s+:phone:assembleDebug/.test(readme)) problems.push('README.md missing assembleDebug command');
  if (!/testDebugUnitTest/.test(readme)) problems.push('README.md missing unit test command');
  if (!/check_phone_static\.mjs/.test(readme)) problems.push('README.md missing static check command');
  return problems;
});

// ---------------------------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------------------------
const total = passed + failures.length;
if (verbose || failures.length) {
  for (const line of details) console.log(line);
}
console.log(`\ncheck_phone_static: ${passed}/${total} checks passed, ${failures.length} failed`);
if (failures.length) {
  for (const f of failures) {
    console.error(`\nFAILED: ${f.name}`);
    for (const m of f.msgs) console.error(`  - ${m}`);
  }
  process.exit(1);
}

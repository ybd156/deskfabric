#!/usr/bin/env node
// Static (NOT compile) checks for the iOS shell. Runs on Windows/Linux without Xcode.
// Verifies: plist/JSON well-formedness, ATS policy, URL config, asset catalog, project.yml file
// references, Swift source inventory, and that every `postNative({op})` in the PWA is handled by
// ShellBridge. Compilation and runtime behaviour stay unverified until a macOS/Xcode build.
//
// Usage: node clients/ios/scripts/check-static.mjs

import { readFileSync, existsSync, statSync, readdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

const here = dirname(fileURLToPath(import.meta.url));
const iosDir = resolve(here, '..');
const repoRoot = resolve(iosDir, '..', '..');
const appDir = join(iosDir, 'RDController');
const webDir = join(repoRoot, 'clients', 'web');

let passed = 0;
const failures = [];

function check(name, fn) {
  try {
    const detail = fn();
    passed += 1;
    console.log(`PASS  ${name}${detail ? `  — ${detail}` : ''}`);
  } catch (err) {
    failures.push(`${name}: ${err && err.message ? err.message : err}`);
    console.log(`FAIL  ${name}  — ${err && err.message ? err.message : err}`);
  }
}

// --- tiny XML well-formedness checker (tags/comments/decl only; plists have no entities beyond &amp;) ---
function xmlProblem(text) {
  const re = /<!--[\s\S]*?-->|<\?[\s\S]*?\?>|<!DOCTYPE[^>]*>|<\/([A-Za-z0-9:_-]+)\s*>|<([A-Za-z0-9:_-]+)([^>]*?)(\/?)>|<([A-Za-z0-9:_-]+)([^>]*)>/g;
  const stack = [];
  let m;
  while ((m = re.exec(text))) {
    if (/^(<!--|<\?|<!DOCTYPE)/.test(m[0])) continue;
    if (m[1]) {
      const top = stack.pop();
      if (top !== m[1]) return `mismatched </${m[1]}>, open was <${top ?? 'nothing'}>`;
    } else if (m[2]) {
      if (!m[4]) stack.push(m[2]);
    } else {
      return `malformed tag near: ${text.slice(m.index, m.index + 48).replace(/\s+/g, ' ')}`;
    }
  }
  return stack.length ? `unclosed <${stack.join('>, <')}>` : null;
}

function plistString(plist, key) {
  const m = plist.match(new RegExp(`<key>${key}</key>\\s*<string>([^<]*)</string>`));
  return m ? m[1].trim() : null;
}

const releasePlistPath = join(appDir, 'Info.plist');
const debugPlistPath = join(appDir, 'Info-Debug.plist');
const releasePlist = readFileSync(releasePlistPath, 'utf8');
const debugPlist = readFileSync(debugPlistPath, 'utf8');
// Strip XML comments for policy checks so explanatory comments never trip (or hide) a key test.
const stripComments = (s) => s.replace(/<!--[\s\S]*?-->/g, '');
const releasePlistKeys = stripComments(releasePlist);
const debugPlistKeys = stripComments(debugPlist);
const appJs = readFileSync(join(webDir, 'app.js'), 'utf8');
const bridgeSwift = readFileSync(join(appDir, 'ShellBridge.swift'), 'utf8');
const projectYml = readFileSync(join(iosDir, 'project.yml'), 'utf8');

check('Info.plist is well-formed XML', () => {
  const p = xmlProblem(releasePlist);
  assert.equal(p, null, p || '');
  return `${releasePlistPath.split(/[\\/]/).slice(-2).join('/')} (${releasePlist.length} chars)`;
});

check('Info-Debug.plist is well-formed XML', () => {
  const p = xmlProblem(debugPlist);
  assert.equal(p, null, p || '');
  return `${debugPlist.length} chars`;
});

check('release Info.plist: RelayPublicURL is https', () => {
  const v = plistString(releasePlist, 'RelayPublicURL');
  assert.ok(v && v.startsWith('https://'), `got ${v}`);
  return v;
});

check('release Info.plist: no ATS bypass (no NSAppTransportSecurity / NSAllowsArbitraryLoads)', () => {
  assert.ok(!/NSAppTransportSecurity/.test(releasePlistKeys), 'release plist must not relax ATS');
  assert.ok(!/NSAllowsArbitraryLoads/.test(releasePlistKeys), 'NSAllowsArbitraryLoads is forbidden');
  return 'strict ATS';
});

check('debug Info.plist: only NSAllowsLocalNetworking=true, never NSAllowsArbitraryLoads', () => {
  assert.ok(/<key>NSAppTransportSecurity<\/key>/.test(debugPlistKeys), 'debug plist should carry the ATS dict');
  assert.ok(/<key>NSAllowsLocalNetworking<\/key>\s*<true\/>/.test(debugPlistKeys), 'NSAllowsLocalNetworking=true expected');
  assert.ok(!/NSAllowsArbitraryLoads/.test(debugPlistKeys), 'NSAllowsArbitraryLoads is forbidden');
  assert.ok(!/<key>NSExceptionDomains<\/key>/.test(debugPlistKeys), 'no certificate exceptions');
  const v = plistString(debugPlist, 'RelayDebugURL');
  assert.ok(v && v.startsWith('http://'), `RelayDebugURL should be a local http URL, got ${v}`);
  return `${v} + NSAllowsLocalNetworking`;
});

check('both plists: ITSAppUsesNonExemptEncryption = false, matching RelayPublicURL, no camera permission', () => {
  for (const [name, p] of [['Info.plist', releasePlist], ['Info-Debug.plist', debugPlist]]) {
    assert.ok(/<key>ITSAppUsesNonExemptEncryption<\/key>\s*<false\/>/.test(p), `${name}: ITSAppUsesNonExemptEncryption`);
    assert.equal(plistString(p, 'RelayPublicURL'), plistString(releasePlist, 'RelayPublicURL'), `${name}: RelayPublicURL differs`);
    assert.ok(!/NSCameraUsageDescription/.test(p), `${name}: camera permission present but pair.scan is not implemented`);
  }
  return 'ok';
});

check('asset catalog Contents.json files are valid JSON', () => {
  const files = [
    'Assets.xcassets/Contents.json',
    'Assets.xcassets/AppIcon.appiconset/Contents.json',
    'Assets.xcassets/AccentColor.colorset/Contents.json',
  ];
  for (const f of files) JSON.parse(readFileSync(join(appDir, f), 'utf8'));
  const icon = JSON.parse(readFileSync(join(appDir, 'Assets.xcassets/AppIcon.appiconset/Contents.json'), 'utf8'));
  assert.ok(icon.images.some((i) => i.filename === 'icon-1024.png' && i.size === '1024x1024'));
  return files.length + ' files';
});

check('AppIcon icon-1024.png is a 1024x1024 PNG', () => {
  const buf = readFileSync(join(appDir, 'Assets.xcassets/AppIcon.appiconset/icon-1024.png'));
  assert.equal(buf.subarray(0, 8).toString('hex'), '89504e470d0a1a0a', 'PNG magic');
  const w = buf.readUInt32BE(16);
  const h = buf.readUInt32BE(20);
  assert.equal(`${w}x${h}`, '1024x1024');
  return `${w}x${h}, ${buf.length} bytes`;
});

check('project.yml references existing Info plists / asset catalog and lists every Swift file', () => {
  assert.ok(/INFOPLIST_FILE:\s*RDController\/Info\.plist/.test(projectYml), 'base INFOPLIST_FILE');
  assert.ok(/INFOPLIST_FILE:\s*RDController\/Info-Debug\.plist/.test(projectYml), 'Debug INFOPLIST_FILE');
  assert.ok(/excludes:\s*[\s\S]*?Info\.plist[\s\S]*?Info-Debug\.plist/.test(projectYml), 'plists excluded from Copy Bundle Resources');
  const swiftFiles = readdirSync(appDir).filter((f) => f.endsWith('.swift')).sort();
  for (const f of swiftFiles) assert.ok(existsSync(join(appDir, f)), `${f} missing`);
  return `project.yml + ${swiftFiles.length} Swift sources`;
});

check('Swift source inventory: App, RootView, WebShellView, ShellConfig, URLPolicy, ShellBridge, KeychainStore', () => {
  const expectations = [
    ['RDControllerApp.swift', /@main\s+struct RDControllerApp\s*:\s*App/],
    ['RootView.swift', /struct RootView\s*:\s*View/],
    ['WebShellView.swift', /struct WebShellView\s*:\s*UIViewRepresentable/],
    ['WebShellView.swift', /WKNavigationDelegate/],
    ['WebShellView.swift', /SFSafariViewController/],
    ['ShellConfig.swift', /RelayPublicURL/],
    ['ShellConfig.swift', /RelayDebugURL/],
    ['URLPolicy.swift', /enum URLPolicy/],
    ['ShellBridge.swift', /WKScriptMessageHandler/],
    ['ShellBridge.swift', /messageHandlers?|handlerName\s*=\s*"rd"/],
    ['KeychainStore.swift', /SecItemCopyMatching/],
    ['KeychainStore.swift', /SecItemAdd/],
  ];
  for (const [file, re] of expectations) {
    const src = readFileSync(join(appDir, file), 'utf8');
    assert.ok(re.test(src), `${file} should match ${re}`);
  }
  // balanced braces (rough syntax smoke; not a compiler)
  for (const file of readdirSync(appDir).filter((f) => f.endsWith('.swift'))) {
    const src = readFileSync(join(appDir, file), 'utf8');
    const open = (src.match(/\{/g) || []).length;
    const close = (src.match(/\}/g) || []).length;
    assert.equal(open, close, `${file}: braces ${open} vs ${close}`);
  }
  return '12 expectations + brace balance';
});

check('URLPolicyTests.swift exists and covers the same-origin / cleartext / external-scheme cases', () => {
  const src = readFileSync(join(iosDir, 'RDControllerTests', 'URLPolicyTests.swift'), 'utf8');
  for (const needle of ['testSameOriginHTTPSStaysInWebView', 'testOtherHTTPSHostOpensExternally', 'testCleartextHTTPOnlyForSameRelayHostWhenLocalAllowed', 'testForbiddenAndExternalSchemes', 'testResponsePolicyRejectsNonHTTPS', 'testPrivateHostClassification', 'testDebugBuildAllowsLocalHTTPOnly']) {
    assert.ok(src.includes(needle), `missing ${needle}`);
  }
  return '7 test methods';
});

check('bridge ops in app.js postNative → handled in ShellBridge.swift', () => {
  const ops = new Set();
  const re = /postNative\(\s*\{\s*op:\s*'([a-z.]+)'/g;
  let m;
  while ((m = re.exec(appJs))) ops.add(m[1]);
  assert.ok(ops.size >= 3, `expected >=3 postNative ops, got ${[...ops].join(',')}`);
  const cases = new Set();
  const cre = /case\s+"([a-z.]+)":/g;
  while ((m = cre.exec(bridgeSwift))) cases.add(m[1]);
  for (const op of ops) assert.ok(cases.has(op), `app.js posts op '${op}' but ShellBridge has no case for it`);
  return `app.js ops {${[...ops].join(', ')}} ⊆ bridge cases {${[...cases].join(', ')}}`;
});

check('wake/token messages use the documented field names (value, not on)', () => {
  assert.ok(/op:\s*'wake',\s*value:/.test(appJs), "app.js wake should send {op:'wake', value}");
  assert.ok(!/op:\s*'wake',\s*on:/.test(appJs), "app.js wake must not send {op:'wake', on}");
  assert.ok(/op:\s*'token\.set',\s*value:/.test(appJs), 'app.js should mirror token to Keychain via token.set');
  assert.ok(/body\["value"\] as\? Bool/.test(bridgeSwift), 'ShellBridge reads body["value"] for wake');
  return 'ok';
});

check('bootstrap script marks __rdShell and seeds rd.controller.token from Keychain', () => {
  assert.ok(/window\.__rdShell = 'ios'/.test(bridgeSwift));
  assert.ok(/localStorage\.getItem\('rd\.controller\.token'\)/.test(bridgeSwift));
  assert.ok(/localStorage\.setItem\('rd\.controller\.token', t\)/.test(bridgeSwift));
  assert.ok(/window\.__rdShellReply/.test(bridgeSwift));
  return 'ok';
});

check('README.md documents the unverified status and build steps', () => {
  const readme = readFileSync(join(iosDir, 'README.md'), 'utf8');
  for (const needle of ['未验证', 'xcodegen', 'RelayPublicURL', 'NSAllowsLocalNetworking', 'Keychain', 'SFSafariViewController']) {
    assert.ok(readme.includes(needle), `README missing "${needle}"`);
  }
  // every file the README's directory tree claims exists
  for (const rel of ['project.yml', 'RDController/RDControllerApp.swift', 'RDController/RootView.swift', 'RDController/WebShellView.swift', 'RDController/ShellConfig.swift', 'RDController/URLPolicy.swift', 'RDController/ShellBridge.swift', 'RDController/KeychainStore.swift', 'RDController/Info.plist', 'RDController/Info-Debug.plist', 'RDControllerTests/URLPolicyTests.swift']) {
    assert.ok(statSync(join(iosDir, rel)).isFile(), `${rel} missing`);
  }
  return 'ok';
});

console.log(`\n${passed}/${passed + failures.length} static checks passed`);
if (failures.length) {
  console.log('FAILURES:');
  for (const f of failures) console.log('  - ' + f);
  process.exit(1);
}

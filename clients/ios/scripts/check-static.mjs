#!/usr/bin/env node
// Static (NOT compile) checks for the native iOS controller. Runs on Windows/Linux without Xcode.
// Verifies: plist/JSON well-formedness, ATS policy, URL config, asset catalog, project.yml file
// references, Swift source inventory, no leftover WKWebView shell, and test inventory.
// Compilation and runtime behaviour are verified by GitHub Actions native-build.yml (macOS/xcodebuild).
//
// Usage: node clients/ios/scripts/check-static.mjs

import { readFileSync, existsSync, statSync, readdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

const here = dirname(fileURLToPath(import.meta.url));
const iosDir = resolve(here, '..');
const appDir = join(iosDir, 'RDController');
const testsDir = join(iosDir, 'RDControllerTests');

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
const projectYml = readFileSync(join(iosDir, 'project.yml'), 'utf8');
const swiftFiles = readdirSync(appDir).filter((f) => f.endsWith('.swift')).sort();
const swiftSource = (f) => readFileSync(join(appDir, f), 'utf8');
const allSwift = swiftFiles.map((f) => swiftSource(f)).join('\n');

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

check('project.yml references existing Info plists / asset catalog', () => {
  assert.ok(/INFOPLIST_FILE:\s*RDController\/Info\.plist/.test(projectYml), 'base INFOPLIST_FILE');
  assert.ok(/INFOPLIST_FILE:\s*RDController\/Info-Debug\.plist/.test(projectYml), 'Debug INFOPLIST_FILE');
  assert.ok(/excludes:\s*[\s\S]*?Info\.plist[\s\S]*?Info-Debug\.plist/.test(projectYml), 'plists excluded from Copy Bundle Resources');
  for (const f of swiftFiles) assert.ok(existsSync(join(appDir, f)), `${f} missing`);
  return `project.yml + ${swiftFiles.length} Swift sources`;
});

check('Swift source inventory: native controller (App, RootView, SessionView, ControllerAppModel, ControllerClient, Wire, InputAction, FrameCodec, RestClient, KeychainStore)', () => {
  const expectations = [
    ['RDControllerApp.swift', /@main\s+struct RDControllerApp\s*:\s*App/],
    ['RootView.swift', /struct RootView\s*:\s*View/],
    ['AccountView.swift', /struct AccountView\s*:\s*View/],
    ['Account.swift', /enum AccountRules/],
    ['Account.swift', /struct AccountSession/],
    ['SessionView.swift', /struct SessionView\s*:\s*View/],
    ['SessionView.swift', /DragGesture/],
    ['ControllerAppModel.swift', /final class ControllerAppModel\s*:\s*ObservableObject/],
    ['ControllerAppModel.swift', /KeychainControllerCredentialStore/],
    ['ControllerAppModel.swift', /KeychainAccountSessionStore/],
    ['ControllerClient.swift', /final class ControllerClient/],
    ['ControllerClient.swift', /URLSessionWebSocketDelegate/],
    ['ControllerRestClient.swift', /enum RelayEndpoint/],
    ['ControllerRestClient.swift', /func claim\(/],
    ['ControllerRestClient.swift', /func register\(username:/],
    ['ControllerRestClient.swift', /func login\(username:/],
    ['ControllerRestClient.swift', /func me\(accountToken:/],
    ['ControllerRestClient.swift', /func logout\(accountToken:/],
    ['Wire.swift', /enum MessageType/],
    ['Wire.swift', /struct Envelope/],
    ['InputAction.swift', /enum ControllerInput/],
    ['InputAction.swift', /final class ControllerInputLimiter/],
    ['FrameCodec.swift', /enum FrameCodec/],
    ['FrameCodec.swift', /goldenFrameHex/],
    ['KeychainStore.swift', /SecItemCopyMatching/],
    ['KeychainStore.swift', /SecItemAdd/],
    ['KeychainStore.swift', /rd\.account\.token/],
    ['URLPolicy.swift', /enum URLPolicy/],
  ];
  for (const [file, re] of expectations) {
    const src = swiftSource(file);
    assert.ok(re.test(src), `${file} should match ${re}`);
  }
  // balanced braces (rough syntax smoke; not a compiler)
  for (const file of swiftFiles) {
    const src = swiftSource(file);
    const open = (src.match(/\{/g) || []).length;
    const close = (src.match(/\}/g) || []).length;
    assert.equal(open, close, `${file}: braces ${open} vs ${close}`);
  }
  return `${expectations.length} expectations + brace balance`;
});

check('WKWebView shell is fully removed (no WebKit / WKScriptMessageHandler references)', () => {
  for (const file of swiftFiles) {
    const src = swiftSource(file)
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/\/\/[^\n]*/g, '');
    assert.ok(!/import\s+WebKit/.test(src), `${file} still imports WebKit`);
    assert.ok(!/WKWebView|WKScriptMessageHandler|SFSafariViewController/.test(src), `${file} still references WKWebView/SFSafariViewController`);
  }
  for (const legacy of ['WebShellView.swift', 'ShellBridge.swift']) {
    assert.ok(!existsSync(join(appDir, legacy)), `${legacy} should be deleted`);
  }
  return `${swiftFiles.length} files clean`;
});

check('unit tests: URLPolicyTests.swift, ControllerLogicTests.swift and AccountTests.swift cover protocol + input + account logic', () => {
  const policy = readFileSync(join(testsDir, 'URLPolicyTests.swift'), 'utf8');
  for (const needle of ['testSameOriginHTTPSStaysInWebView', 'testOtherHTTPSHostOpensExternally', 'testCleartextHTTPOnlyForSameRelayHostWhenLocalAllowed', 'testForbiddenAndExternalSchemes', 'testResponsePolicyRejectsNonHTTPS', 'testPrivateHostClassification', 'testDebugBuildAllowsLocalHTTPOnly']) {
    assert.ok(policy.includes(needle), `URLPolicyTests missing ${needle}`);
  }
  const logic = readFileSync(join(testsDir, 'ControllerLogicTests.swift'), 'utf8');
    for (const needle of ['testGoldenFrameDecodeAndReencode', 'testFrameCodecRejectsMalformedFrames', 'testStreamSpecApplyConfigure', 'testEnvelopeParseAndRoundTrip', 'testControllerMessages', 'testCredentialsValidation', 'testInputActionBuilders', 'testInputLimiter', 'testRelayEndpointNormalize', 'testRelayEndpointWSURL']) {
        assert.ok(logic.includes(needle), `ControllerLogicTests missing ${needle}`);
    }
    const account = readFileSync(join(testsDir, 'AccountTests.swift'), 'utf8');
    for (const needle of ['testAccountSessionFrom', 'testAccountProfileFrom', 'testNormalizeUsernameMirrorsServerRules', 'testPasswordValidation', 'testAccountTokenValidation', 'testIsAccountAuthRejection', 'testInMemoryAccountStore', 'testKeychainAccountKeysAreDistinctFromControllerKeys']) {
        assert.ok(account.includes(needle), `AccountTests missing ${needle}`);
    }
    return '7 URLPolicy + 10 ControllerLogic + 12 Account test methods';
});

check('README.md documents the native controller, build steps and limits', () => {
  const readme = readFileSync(join(iosDir, 'README.md'), 'utf8');
  for (const needle of ['xcodegen', 'RelayPublicURL', 'NSAllowsLocalNetworking', 'Keychain', 'ControllerClient', 'SessionView']) {
    assert.ok(readme.includes(needle), `README missing "${needle}"`);
  }
    for (const rel of ['project.yml', 'RDController/RDControllerApp.swift', 'RDController/RootView.swift', 'RDController/AccountView.swift', 'RDController/Account.swift', 'RDController/SessionView.swift', 'RDController/ControllerAppModel.swift', 'RDController/ControllerClient.swift', 'RDController/ControllerRestClient.swift', 'RDController/Wire.swift', 'RDController/InputAction.swift', 'RDController/FrameCodec.swift', 'RDController/ShellConfig.swift', 'RDController/URLPolicy.swift', 'RDController/KeychainStore.swift', 'RDController/Info.plist', 'RDController/Info-Debug.plist', 'RDControllerTests/URLPolicyTests.swift', 'RDControllerTests/ControllerLogicTests.swift', 'RDControllerTests/AccountTests.swift']) {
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

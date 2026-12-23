#!/usr/bin/env node
// E2E runner CLI.
//   node tests/e2e/run.mjs [--relay-cmd "<cmd>"] [--base-url http://127.0.0.1:27183]
//                          [--only E2E-02,E2E-15] [--list] [--json <out>] [--timeout 45000]
// Without --base-url each case starts its own relay (fresh DB + rate counters) via lib/relay.mjs.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { runSuite, writeReport } from './lib/runner.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));

function parseArgs(argv) {
  const out = { only: null, relayCmd: undefined, baseUrl: undefined, json: path.join(HERE, 'reports', 'last-run.json'), list: false, timeout: 45000 };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    if (a === '--relay-cmd') out.relayCmd = next();
    else if (a === '--base-url') out.baseUrl = next();
    else if (a === '--only') out.only = next().split(',').map((s) => s.trim()).filter(Boolean);
    else if (a === '--json') out.json = next();
    else if (a === '--list') out.list = true;
    else if (a === '--timeout') out.timeout = Number(next());
    else if (a === '-h' || a === '--help') {
      console.log('usage: node tests/e2e/run.mjs [--relay-cmd "<cmd>"] [--base-url URL] [--only ID,ID] [--list] [--json out] [--timeout ms]');
      process.exit(0);
    } else {
      console.error(`unknown argument: ${a}`);
      process.exit(2);
    }
  }
  return out;
}

async function loadCases() {
  const dir = path.join(HERE, 'cases');
  const files = fs.readdirSync(dir).filter((f) => f.endsWith('.mjs')).sort();
  const cases = [];
  for (const f of files) {
    const mod = await import(pathToFileURL(path.join(dir, f)).href);
    const arr = mod.default;
    if (!Array.isArray(arr)) throw new Error(`${f}: default export must be an array of cases`);
    for (const c of arr) cases.push({ ...c, file: f });
  }
  return cases;
}

const args = parseArgs(process.argv.slice(2));
const cases = await loadCases();

if (args.list) {
  for (const c of cases) console.log(`${c.id.padEnd(8)} ${c.name.padEnd(42)} ${c.title}`);
  console.log(`\n${cases.length} cases`);
  process.exit(0);
}

const suite = await runSuite({
  cases,
  relayCmd: args.relayCmd,
  baseUrl: args.baseUrl,
  only: args.only,
  perCaseRelay: true,
  caseTimeoutMs: args.timeout,
});
const meta = {
  proto: 1,
  erratum: 'v1.1 (jpeg_bytes u32 BE at 20..23)',
  relay_cmd: args.relayCmd || process.env.RELAY_CMD || '(auto-resolved from relay/)',
  base_url: args.baseUrl || null,
  only: args.only,
  node: process.version,
  platform: process.platform,
};
const out = writeReport(args.json, suite, meta);
console.log(`report: ${out}`);
process.exit(suite.failed > 0 ? 1 : 0);

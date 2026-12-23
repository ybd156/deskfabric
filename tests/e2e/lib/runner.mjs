// Tiny zero-dependency E2E runner. Each case runs against a fresh relay
// instance (fresh DB + fresh rate-limit counters) unless --base-url is given.
import fs from 'node:fs';
import path from 'node:path';
import { startRelay, waitHealthz } from './relay.mjs';
import { Api } from './api.mjs';

function withTimeout(promise, ms, label) {
  let t;
  const timeout = new Promise((_, reject) => {
    t = setTimeout(() => reject(new Error(`case timeout after ${ms}ms: ${label}`)), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(t));
}

export async function runSuite({ cases, relayCmd, baseUrl, only, perCaseRelay = true, env = {}, caseTimeoutMs = 45000 }) {
  const selected = cases.filter((c) => !only || only.some((o) => c.id === o || c.id.includes(o) || c.name.includes(o)));
  const results = [];
  let shared = null;

  if (baseUrl) {
    await waitHealthz(baseUrl, 10000);
    shared = { base: baseUrl, external: true, stop: async () => {} };
  }

  for (const c of selected) {
    const started = Date.now();
    const sockets = [];
    const cleanups = [];
    let relay = null;
    let ctx;
    const logs = [];
    const log = (...a) => logs.push(a.map((x) => (typeof x === 'string' ? x : JSON.stringify(x))).join(' '));
    const track = (ws) => {
      sockets.push(ws);
      return ws;
    };
    const onCleanup = (fn) => cleanups.push(fn);

    try {
      if (c.standalone) {
        relay = { base: null, external: true, logs: () => '', stop: async () => {} };
      } else if (shared) {
        relay = shared;
      } else if (perCaseRelay) {
        relay = await startRelay({ explicitCmd: relayCmd, env: { ...env, ...(c.relayEnv || {}) }, readyTimeoutMs: 45000 });
      } else {
        if (!shared) shared = await startRelay({ explicitCmd: relayCmd, env, readyTimeoutMs: 45000 });
        relay = shared;
      }
      ctx = {
        base: relay.base,
        api: relay.base ? new Api(relay.base) : null,
        relay,
        log,
        track,
        onCleanup,
        env: relay.env,
      };
      const outcome = await withTimeout(Promise.resolve().then(() => c.fn(ctx)), c.timeoutMs || caseTimeoutMs, c.id);
      if (outcome && outcome.skip) {
        results.push({ id: c.id, name: c.name, title: c.title, status: 'skipped', ms: Date.now() - started, reason: outcome.skip });
        console.log(`SKIP ${c.id} ${c.title} (${Date.now() - started}ms) — ${outcome.skip}`);
      } else {
        results.push({ id: c.id, name: c.name, title: c.title, status: 'passed', ms: Date.now() - started });
        console.log(`PASS ${c.id} ${c.title} (${Date.now() - started}ms)`);
      }
    } catch (e) {
      const detail = e && e.stack ? e.stack : String(e);
      results.push({
        id: c.id,
        name: c.name,
        title: c.title,
        status: 'failed',
        ms: Date.now() - started,
        error: detail,
        logs,
        relayLogTail: relay && relay.logs ? relay.logs().slice(-4000) : '',
      });
      console.log(`FAIL ${c.id} ${c.title} (${Date.now() - started}ms)`);
      console.log(String(detail).split('\n').map((l) => '     ' + l).join('\n'));
    } finally {
      for (const fn of cleanups.reverse()) {
        try {
          await fn();
        } catch {}
      }
      for (const ws of sockets) {
        try {
          ws.destroy();
        } catch {}
      }
      if (relay && !relay.external && !shared) {
        await relay.stop();
      } else if (relay && relay === shared && !shared.external && perCaseRelay === false) {
        // keep shared running until suite end
      }
    }
  }

  if (shared && !shared.external) await shared.stop();

  const passed = results.filter((r) => r.status === 'passed').length;
  const skipped = results.filter((r) => r.status === 'skipped').length;
  const failed = results.length - passed - skipped;
  console.log(`\n=== ${passed} passed, ${failed} failed, ${skipped} skipped (of ${results.length}) ===`);
  return { results, passed, failed, skipped };
}

export function writeReport(outPath, suiteResult, meta = {}) {
  const doc = {
    generated_at: new Date().toISOString(),
    ...meta,
    ...suiteResult,
  };
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  fs.writeFileSync(outPath, JSON.stringify(doc, null, 2));
  return outPath;
}

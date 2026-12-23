// E2E-20 凭据与日志脱敏：
//  - REST 响应不回显 device_token / controller_token；
//  - relay stdout/stderr 日志不含完整 token、配对码明文、输入文本明文；
//  - REST/WS 错误响应不含配对码明文；
//  - relay DB 原始字节不含完整 token 与输入文本；
//  - audit_log 行不含配对码（pair_codes 表按 docs/SECURITY.md 设计保留活跃码明文，属已记录残余风险，
//    此处仅作为事实断言并在 TEST_REPORT 说明，不当作缺陷）。
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {
  registerHost,
  pairController,
  connectHost,
  connectController,
  openSession,
  sleep,
} from '../lib/api.mjs';
import { goldenFrame } from '../lib/frames.mjs';

/** Read audit_log rows via node:sqlite readOnly; returns null if node:sqlite unavailable. */
async function readAuditRows(dbPath) {
  if (!dbPath || !fs.existsSync(dbPath)) return null;
  try {
    const { DatabaseSync } = await import('node:sqlite');
    const db = new DatabaseSync(dbPath, { readOnly: true });
    try {
      const rows = db.prepare('SELECT event, detail FROM audit_log').all();
      return rows.map((r) => `${r.event ?? ''} ${r.detail ?? ''}`).join('\n');
    } finally {
      db.close();
    }
  } catch {
    return null;
  }
}

export default [
  {
    id: 'E2E-20',
    name: 'secret-redaction',
    title: '日志/响应/DB(除设计内的 pair_codes 明文码) 不含完整 token、配对码明文、输入文本明文',
    async fn({ api, base, track, relay }) {
      const host = await registerHost(api, { name: 'PC-20', platform: 'windows' });
      const ctl = await pairController(api, host, { name: 'web-20', platform: 'web' });

      // claim/create responses must not contain any token field
      const c2 = await api.createCode(host.token);
      const bodyText = JSON.stringify(c2.json);
      assert.ok(!/device_token|controller_token/.test(bodyText), 'createCode response must not carry tokens');

      const hostWs = track(await connectHost(base, host));
      const ctlWs = track(await connectController(base, ctl));
      const { session_id } = await openSession({ controllerWs: ctlWs, hostWs, hostDeviceId: host.device_id });

      // send a distinctive input text + a frame so the relay has something it must not log verbatim
      const secretText = 'SECRET_TEXT_9f3a7c';
      ctlWs.sendJson({ type: 'input', id: 'in-secret', session_id, payload: { action: { kind: 'text', text: secretText } } });
      await hostWs.waitJson('input', { timeoutMs: 3000, where: (j) => j.id === 'in-secret' });
      hostWs.sendBinary(goldenFrame());
      await ctlWs.waitFor((m) => m.kind === 'binary', { timeoutMs: 3000 });

      // API surface inspection (success + error responses)
      const surfaces = [];
      const addSurface = (name, res) => surfaces.push({ name, text: typeof res === 'string' ? res : JSON.stringify(res?.json ?? res ?? '') });
      addSurface('hostPairings', await api.hostPairings(host.token));
      addSurface('controllerPairings', await api.controllerPairings(ctl.token));
      addSurface('healthz', await api.healthz());
      addSurface('claim-bad', await api.claim({ code: '000000', controller: { name: 'x', platform: 'web' } }));
      // re-claim an already-used code: error response must not echo the code either
      addSurface('claim-used-code', await api.claim({ code: ctl.code, controller: { name: 'x', platform: 'web' } }));

      // WS error response on an unknown session
      ctlWs.sendJson({ type: 'mode.get', id: 'x', session_id: 'ses_0000000000000000', payload: {} });
      const wsErr = await ctlWs.waitJson('error', { timeoutMs: 3000 });
      addSurface('ws-error', wsErr.json);
      await sleep(100);

      const logs = relay.logs ? relay.logs() : '';
      const logText = typeof logs === 'string' ? logs : JSON.stringify(logs);

      // DB bytes (main + wal/shm if present)
      let dbBuf = Buffer.alloc(0);
      if (relay.dbPath) {
        for (const suffix of ['', '-wal', '-shm']) {
          const p = relay.dbPath + suffix;
          if (fs.existsSync(p)) dbBuf = Buffer.concat([dbBuf, fs.readFileSync(p)]);
        }
      }
      const dbText = dbBuf.toString('latin1');

      // 1) token & input text must appear nowhere: API responses, logs, raw DB bytes
      for (const s of [
        { name: 'host token', value: host.token },
        { name: 'controller token', value: ctl.token },
        { name: 'input text', value: secretText },
      ]) {
        for (const surf of surfaces) assert.ok(!surf.text.includes(s.value), `${s.name} leaked in API response ${surf.name}`);
        assert.ok(!logText.includes(s.value), `${s.name} leaked in relay logs`);
        if (dbBuf.length) assert.ok(!dbText.includes(s.value), `${s.name} leaked in relay DB bytes`);
      }

      // 2) pairing code must not appear in logs or any API/WS response
      for (const surf of surfaces) {
        assert.ok(!surf.text.includes(ctl.code), `pairing code leaked in API response ${surf.name}`);
      }
      const codeLines = logText.split(/\r?\n/).filter((l) => l.includes(ctl.code));
      assert.equal(codeLines.length, 0, `pairing code appears verbatim in logs: ${codeLines.slice(0, 2).join(' / ')}`);

      // 3) audit_log must not carry the pairing code (pair_codes table holds the active code by design)
      const auditText = await readAuditRows(relay.dbPath);
      if (auditText !== null) {
        assert.ok(!auditText.includes(ctl.code), 'pairing code leaked into audit_log');
      }

      for (const surf of surfaces) assert.ok(surf.text.length < 20000, `unexpected huge response ${surf.name}`);
    },
  },
];

// Black-box E2E: real rd-relay + real rd-pc-agent (GDI capture + SendInput).
//
// Acts as a controller over the frozen protocol (docs/PROTOCOL.md v1.1):
//   register (agent itself) → pairing code (agent CLI) → claim → WS hello →
//   session.request → session.opened (agent auto-accepts) → binary frames →
//   stream.configure → mode.get / mode.set → input (move + invalid) →
//   session.close → new session → unpair.
//
// Usage:
//   node agents/pc/tests/e2e_with_relay.mjs
// Env:
//   RDPC_AGENT_EXE  path to rd-pc-agent(.exe); otherwise release/debug under
//                   agents/pc/target or $CARGO_TARGET_DIR/rd-pc-agent.
//
// Requirements: Windows desktop session (GDI capture + SendInput), relay built
// at relay/target/{debug,release}/relay(.exe). The run moves the mouse cursor
// (pointer.move only — no clicks/keystrokes are injected into your desktop).

import { spawn, spawnSync, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

import { Api, connectController, sleep } from '../../../tests/e2e/lib/api.mjs';
import { startRelay } from '../../../tests/e2e/lib/relay.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, '..', '..', '..');

function findAgentExe() {
  const cands = [];
  if (process.env.RDPC_AGENT_EXE) cands.push(process.env.RDPC_AGENT_EXE);
  if (process.env.CARGO_TARGET_DIR) {
    cands.push(path.join(process.env.CARGO_TARGET_DIR, 'rd-pc-agent', 'release', 'rd-pc-agent.exe'));
    cands.push(path.join(process.env.CARGO_TARGET_DIR, 'rd-pc-agent', 'debug', 'rd-pc-agent.exe'));
  }
  for (const prof of ['release', 'debug']) {
    cands.push(path.join(REPO, 'agents', 'pc', 'target', prof, 'rd-pc-agent.exe'));
    cands.push(path.join(REPO, 'agents', 'pc', 'target', prof, 'rd-pc-agent'));
  }
  for (const c of cands) if (fs.existsSync(c)) return c;
  throw new Error(`rd-pc-agent binary not found (tried: ${cands.join(', ')})`);
}

function runAgent(exe, dataDir, args, timeoutMs = 15000) {
  const r = spawnSync(exe, ['--data-dir', dataDir, ...args], {
    encoding: 'utf8',
    timeout: timeoutMs,
    env: { ...process.env, RDPC_AGENT_LOG_LEVEL: process.env.RDPC_AGENT_LOG_LEVEL || 'warn' },
  });
  return { code: r.status, out: `${r.stdout || ''}${r.stderr || ''}` };
}

async function waitUntil(fn, { timeoutMs = 20000, intervalMs = 250, label = 'condition' } = {}) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeoutMs) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      last = e;
    }
    await sleep(intervalMs);
  }
  throw new Error(`timeout waiting for ${label}${last ? `: ${last.message}` : ''}`);
}

function parseFrame(buf) {
  return {
    magic: buf.subarray(0, 2).toString('latin1'),
    version: buf[2],
    flags: buf[3],
    seq: buf.readUInt32BE(4),
    ts: Number(buf.readBigUInt64BE(8)),
    width: buf.readUInt16BE(16),
    height: buf.readUInt16BE(18),
    // PROTOCOL v1.1: jpeg_bytes is u32 BE at offset 20 (no reserved field)
    jpegBytes: buf.readUInt32BE(20),
  };
}

function ps(script, timeoutMs = 8000) {
  const r = spawnSync('powershell', ['-NoProfile', '-Command', script], { encoding: 'utf8', timeout: timeoutMs });
  return (r.stdout || '').trim();
}

function screenSize() {
  const s = ps('Add-Type -AssemblyName System.Windows.Forms; $b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; "$($b.Width),$($b.Height)"');
  const m = /(\d+),(\d+)/.exec(s);
  return m ? { w: Number(m[1]), h: Number(m[2]) } : { w: 0, h: 0 };
}

function cursorPos() {
  const m = /(-?\d+),(-?\d+)/.exec(ps('Add-Type -AssemblyName System.Windows.Forms; $p=[System.Windows.Forms.Cursor]::Position; "$($p.X),$($p.Y)"'));
  return m ? { x: Number(m[1]), y: Number(m[2]) } : null;
}

// Poll the cursor for up to `timeoutMs` until it sits within ±2 px of `exp`.
function waitCursor(exp, timeoutMs = 1200) {
  const s = ps(
    `Add-Type -AssemblyName System.Windows.Forms; $sw=[Diagnostics.Stopwatch]::StartNew(); ` +
      `while($sw.ElapsedMilliseconds -lt ${timeoutMs}){ $p=[System.Windows.Forms.Cursor]::Position; ` +
      `if([Math]::Abs($p.X-${exp.x}) -le 2 -and [Math]::Abs($p.Y-${exp.y}) -le 2){ "$($p.X),$($p.Y)"; exit 0 }; ` +
      `Start-Sleep -Milliseconds 40 }; $p=[System.Windows.Forms.Cursor]::Position; "$($p.X),$($p.Y)"`,
    timeoutMs + 6000
  );
  const m = /(-?\d+),(-?\d+)/.exec(s);
  return m ? { x: Number(m[1]), y: Number(m[2]) } : null;
}

// Send pointer.move and wait for the cursor to land on the expected pixel.
// In an RDP session an injected absolute move can occasionally be overridden by
// the client's own cursor sync, so retry a few times before declaring failure.
async function moveTo(ws, sid, id, nx, ny, exp) {
  let last = null;
  for (let attempt = 0; attempt < 4; attempt++) {
    ws.sendJson({ type: 'input', id: `${id}-${attempt}`, session_id: sid, payload: { action: { kind: 'pointer.move', x: nx, y: ny } } });
    last = waitCursor(exp, 900);
    if (last && Math.abs(last.x - exp.x) <= 2 && Math.abs(last.y - exp.y) <= 2) return { ok: true, pos: last, attempts: attempt + 1 };
  }
  return { ok: false, pos: last, attempts: 4 };
}

const checks = [];
function check(name, ok, detail) {
  checks.push({ name, ok: !!ok, detail });
  console.log(`${ok ? '[PASS]' : '[FAIL]'} ${name.padEnd(34)} ${detail ?? ''}`);
  if (!ok) process.exitCode = 1;
}

async function collectFrames(ws, { durationMs, maxFrames = 400 }) {
  const frames = [];
  const t0 = Date.now();
  while (Date.now() - t0 < durationMs && frames.length < maxFrames) {
    try {
      const m = await ws.waitFor((x) => x.kind === 'binary', { timeoutMs: 1200, label: 'frame' });
      const h = parseFrame(m.data);
      frames.push({ h, len: m.data.length, data: m.data, at: Date.now() });
    } catch {
      break;
    }
  }
  return frames;
}

function validateFrames(frames) {
  let ok = frames.length > 0;
  let lastSeq = 0;
  for (const f of frames) {
    const { h, data, len } = f;
    const good =
      h.magic === 'RD' &&
      h.version === 1 &&
      h.flags === 1 &&
      h.jpegBytes === len - 24 &&
      len >= 25 &&
      len <= 524288 &&
      h.width >= 1 &&
      h.height >= 1 &&
      data[24] === 0xff &&
      data[25] === 0xd8 &&
      data[len - 2] === 0xff &&
      data[len - 1] === 0xd9 &&
      h.seq > lastSeq;
    if (!good) {
      console.log('  bad frame header', JSON.stringify({ ...h, len, seq_prev: lastSeq }));
      ok = false;
      break;
    }
    lastSeq = h.seq;
  }
  return ok;
}

async function main() {
  const agentExe = findAgentExe();
  console.log(`agent   : ${agentExe}`);
  const relay = await startRelay({ readyTimeoutMs: 20000 });
  const api = new Api(relay.base);
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rdpc-e2e-'));
  console.log(`relay   : ${relay.base}  data: ${dataDir}`);

  let agent;
  const agentLog = [];
  let ctlWs;
  try {
    agent = spawn(agentExe, ['run', '--relay', relay.base, '--data-dir', dataDir, '--name', 'e2e-pc', '--preset', 'balanced', '--log-level', 'debug'], {
      cwd: REPO,
      env: { ...process.env },
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    agent.stdout.on('data', (b) => agentLog.push(b.toString('utf8')));
    agent.stderr.on('data', (b) => agentLog.push(b.toString('utf8')));

    // ---- 1. agent registers + connects (wait for hello.ok in its log) ----
    await waitUntil(() => agentLog.join('').includes('hello.ok'), { label: 'agent hello.ok', timeoutMs: 25000 });
    check('agent.connects_ws', true, 'hello.ok logged by agent');

    // ---- 2. pairing code via agent CLI (uses DPAPI token from the agent) ----
    const pair = await waitUntil(
      () => {
        const r = runAgent(agentExe, dataDir, ['pair', 'code']);
        const m = /配对码:\s*([0-9]{6})/.exec(r.out);
        return m ? { code: m[1], out: r.out } : null;
      },
      { label: 'pairing code', timeoutMs: 15000 }
    );
    check('pairing.code_created', /^[0-9]{6}$/.test(pair.code), `code=${pair.code}`);

    // ---- 3. controller claims the code ----
    const claim = await api.claim({ code: pair.code, controller: { name: 'e2e-ctl', platform: 'web' } });
    assert.equal(claim.status, 200, `claim failed: ${claim.status} ${claim.text}`);
    const ctl = {
      controller_id: claim.json.controller_id,
      token: claim.json.controller_token,
      name: 'e2e-ctl',
      platform: 'web',
    };
    const host = claim.json.host;
    check('pairing.controller_claims', !!host && !!host.device_id, `host=${host?.device_id} online=${host?.online}`);

    // ---- 4. wait until the host is online, connect controller WS ----
    await waitUntil(
      async () => {
        const r = await api.controllerPairings(ctl.token);
        const h = (r.json?.hosts || r.json?.controllers || []).find((x) => (x.device_id || x.host_device_id) === host.device_id);
        return h && h.online === true;
      },
      { label: 'host online', timeoutMs: 15000 }
    );
    ctlWs = await connectController(relay.base, ctl);
    check('controller.ws_hello_ok', ctlWs.hello?.payload?.role === 'controller', 'hello.ok');

    // ---- 5. session.request → agent auto-accepts → session.opened ----
    ctlWs.sendJson({
      type: 'session.request',
      id: 'c-1',
      payload: { host_device_id: host.device_id, stream: { preset: 'high' } },
    });
    const opened = await ctlWs.waitJson('session.opened', { timeoutMs: 6000 });
    const op = opened.json;
    const sid = op.session_id;
    const caps = op.payload.capabilities;
    const stream = op.payload.stream;
    check(
      'session.opened',
      /^ses_[0-9a-f]{16}$/.test(sid) &&
        stream.preset === 'high' &&
        stream.fps === 60 &&
        stream.long_edge === 1280 &&
        stream.quality === 70 &&
        stream.max_bitrate_kbps === 25000,
      `sid=${sid} stream=${stream.preset}/${stream.fps}fps/${stream.long_edge}px/q${stream.quality}/cap${stream.max_bitrate_kbps}kbps`
    );
    check(
      'session.capabilities',
      caps.input?.keys?.includes('Enter') &&
        caps.input?.pointer?.includes('click') &&
        caps.input?.text === 'sendinput' &&
        ['dxgi', 'gdi'].includes(caps.capture?.backend) &&
        [30, 60].includes(caps.capture?.max_fps) &&
        caps.backend?.active === 'nonroot',
      `capture=${caps.capture?.backend} max_fps=${caps.capture?.max_fps} text=${caps.input?.text} keys=${caps.input?.keys?.length} pointer=${caps.input?.pointer?.join(',')}`
    );

    // ---- 6. frames at 'high' (1280 long edge) ----
    const highFrames = await collectFrames(ctlWs, { durationMs: 2500 });
    const fpsHigh = (highFrames.length / 2.5).toFixed(1);
    const widthsHigh = [...new Set(highFrames.map((f) => `${f.h.width}x${f.h.height}`))];
    const jpegAvgHigh = highFrames.length
      ? Math.round(highFrames.reduce((a, f) => a + f.h.jpegBytes, 0) / highFrames.length)
      : 0;
    check('frames.valid_high', validateFrames(highFrames), `${highFrames.length} frames ${widthsHigh.join('/')} avg ${jpegAvgHigh} B jpeg, seq ${highFrames[0]?.h.seq}..${highFrames.at(-1)?.h.seq}`);
    check('frames.fps_high', highFrames.length >= 8, `~${fpsHigh} fps in 2.5 s (target 60)`);
    const longEdgeHigh = Math.max(highFrames[0]?.h.width || 0, highFrames[0]?.h.height || 0);
    check('frames.dims_high', longEdgeHigh === 1280, `long edge=${longEdgeHigh}`);
    // §9 adaptive step-down: 1280x800 capture+encode costs ~110 ms here, above
    // 1.5×(1000/15)=100 ms, so the host must step high→balanced (960 long edge)
    // and say so in its log + stream.state.
    const steppedLogged = agentLog.join('').includes('adaptive stepdown');
    check(
      'adaptive.stepdown',
      steppedLogged && widthsHigh.includes('960x600'),
      `logged=${steppedLogged} dims=${widthsHigh.join('/')} (expected 1280x800 → 960x600 on this machine)`
    );

    // host pushes stream.state at most 1/s
    const stateHigh = await ctlWs.waitJson('stream.state', { timeoutMs: 4000 });
    check(
      'stream.state_pushed',
      stateHigh.json.session_id === sid &&
        typeof stateHigh.json.payload.actual_fps === 'number' &&
        typeof stateHigh.json.payload.actual_kbps === 'number' &&
        typeof stateHigh.json.payload.max_bitrate_kbps === 'number',
      `preset=${stateHigh.json.payload.preset} actual_fps=${stateHigh.json.payload.actual_fps} actual_kbps=${stateHigh.json.payload.actual_kbps} max_kbps=${stateHigh.json.payload.max_bitrate_kbps} frame_seq=${stateHigh.json.payload.frame_seq} dropped=${stateHigh.json.payload.dropped}`
    );

    // ---- 7. stream.configure → low preset ----
    ctlWs.sendJson({ type: 'stream.configure', id: 'cfg-1', session_id: sid, payload: { preset: 'low' } });
    const stateLow = await ctlWs.waitJson('stream.state', {
      timeoutMs: 5000,
      where: (j) => j.payload?.preset === 'low',
    });
    check(
      'stream.configure_low',
      stateLow.json.payload.fps === 30 &&
        stateLow.json.payload.long_edge === 640 &&
        stateLow.json.payload.quality === 50 &&
        stateLow.json.payload.max_bitrate_kbps === 4000,
      `fps=${stateLow.json.payload.fps} long_edge=${stateLow.json.payload.long_edge} q=${stateLow.json.payload.quality} max_kbps=${stateLow.json.payload.max_bitrate_kbps}`
    );
    // give the pump a moment to switch; drop frames already queued from the
    // previous spec, then collect only frames at the new long edge (640).
    await sleep(400);
    ctlWs.drain();
    const lowFrames = [];
    {
      const t0 = Date.now();
      let first = null;
      while (Date.now() - t0 < 2500) {
        let m;
        try {
          m = await ctlWs.waitFor((x) => x.kind === 'binary', { timeoutMs: 1200, label: 'low frame' });
        } catch {
          break;
        }
        const h = parseFrame(m.data);
        if (!first) {
          if (Math.max(h.width, h.height) !== 640) continue; // stale frame from previous spec
          first = { h, len: m.data.length, data: m.data };
        }
        lowFrames.push({ h, len: m.data.length, data: m.data });
        if (lowFrames.length >= 12) break;
      }
    }
    const longEdgeLow = Math.max(lowFrames[0]?.h.width || 0, lowFrames[0]?.h.height || 0);
    const lowDims = [...new Set(lowFrames.map((f) => `${f.h.width}x${f.h.height}`))];
    check('frames.valid_low', validateFrames(lowFrames) && longEdgeLow === 640 && lowDims.length === 1, `${lowFrames.length} frames ${lowDims.join('/')} seq ${lowFrames[0]?.h.seq}..${lowFrames.at(-1)?.h.seq}`);

    // ---- 8. mode.get / mode.set ----
    ctlWs.sendJson({ type: 'mode.get', id: 'mg-1', session_id: sid, payload: {} });
    const modeState = await ctlWs.waitJson('mode.state', { timeoutMs: 3000 });
    check(
      'mode.get',
      modeState.json.payload.active === 'nonroot' && modeState.json.payload.root_available === false,
      `active=${modeState.json.payload.active} root_available=${modeState.json.payload.root_available}`
    );
    // Windows advertises backend.remote_switch_allowed=false, so the relay
    // rejects mode.set with FORBIDDEN and attaches the current mode.state
    // (PROTOCOL §11.3); the host is never asked to switch.
    ctlWs.sendJson({ type: 'mode.set', id: 'ms-1', session_id: sid, payload: { mode: 'root' } });
    const modeErr = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'ms-1' });
    check(
      'mode.set_root_forbidden',
      modeErr.json.payload.code === 'FORBIDDEN' && modeErr.json.payload.mode_state?.active === 'nonroot',
      `code=${modeErr.json.payload.code} active=${modeErr.json.payload.mode_state?.active}`
    );

    // ---- 9. input: invalid action rejected by relay; valid pointer.move hits the cursor ----
    ctlWs.sendJson({ type: 'input', id: 'in-bad', session_id: sid, payload: { action: { kind: 'pointer.click', x: 1.5, y: 0.5 } } });
    const badErr = await ctlWs.waitJson('error', { timeoutMs: 3000, where: (j) => j.payload?.ref === 'in-bad' });
    check('input.invalid_rejected', badErr.json.payload.code === 'INVALID_ACTION', `code=${badErr.json.payload.code}`);

    const scr = screenSize();
    const before = cursorPos();
    const exp1 = { x: Math.floor(0.25 * scr.w), y: Math.floor(0.25 * scr.h) };
    const exp2 = { x: Math.floor(0.75 * scr.w), y: Math.floor(0.75 * scr.h) };
    const m1 = await moveTo(ctlWs, sid, 'in-move-1', 0.25, 0.25, exp1);
    const m2 = await moveTo(ctlWs, sid, 'in-move-2', 0.75, 0.75, exp2);
    check(
      'input.pointer_move',
      m1.ok && m2.ok,
      `screen=${scr.w}x${scr.h} target1=(${exp1.x},${exp1.y}) got=(${m1.pos?.x},${m1.pos?.y}) tries=${m1.attempts}; target2=(${exp2.x},${exp2.y}) got=(${m2.pos?.x},${m2.pos?.y}) tries=${m2.attempts}`
    );
    // restore the user's cursor position (best effort)
    if (before) {
      await sleep(120);
      ps(`Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point(${before.x}, ${before.y})`);
    }

    // ---- 10. session.close → session.closed; then a fresh session works ----
    ctlWs.sendJson({ type: 'session.close', id: 'sc-1', session_id: sid, payload: { reason: 'user_closed' } });
    const closed = await ctlWs.waitJson('session.closed', { timeoutMs: 4000, where: (j) => j.session_id === sid });
    check('session.close_ack', !!closed.json.payload?.reason, `reason=${closed.json.payload?.reason}`);
    await sleep(400);
    // no stray binary frames after close
    ctlWs.drain();
    await sleep(600);
    const stray = (ctlWs.inbox || []).filter((m) => m.kind === 'binary').length;
    check('session.frames_stop_after_close', stray === 0, `stray frames after close: ${stray}`);

    ctlWs.drain();
    ctlWs.sendJson({ type: 'session.request', id: 'c-2', payload: { host_device_id: host.device_id, stream: { preset: 'balanced' } } });
    const opened2 = await ctlWs.waitJson('session.opened', { timeoutMs: 6000 });
    check('session.reopen_after_close', opened2.json.payload.stream.preset === 'balanced', `sid=${opened2.json.session_id}`);

    // ---- 11. CLI pairings / unpair ----
    const listOut = runAgent(agentExe, dataDir, ['pairings']).out;
    check('cli.pairings_lists_controller', listOut.includes('e2e-ctl') && listOut.includes(ctl.controller_id), listOut.trim().split(/\r?\n/).slice(0, 2).join(' | '));
    const unpairOut = runAgent(agentExe, dataDir, ['unpair', ctl.controller_id]).out;
    check('cli.unpair', /已解除配对/.test(unpairOut), unpairOut.trim());
  } finally {
    try {
      if (ctlWs) ctlWs.destroy();
    } catch {}
    try {
      if (agent && agent.exitCode === null) {
        spawnSync('taskkill', ['/PID', String(agent.pid), '/T', '/F'], { stdio: 'ignore' });
      }
    } catch {}
    try {
      await relay.stop();
    } catch {}
    try {
      fs.rmSync(dataDir, { recursive: true, force: true });
    } catch {}
  }

  const failed = checks.filter((c) => !c.ok);
  console.log(`\n${checks.length - failed.length}/${checks.length} checks passed`);
  if (failed.length) {
    console.log('--- agent log tail ---');
    console.log(agentLog.join('').split(/\r?\n/).slice(-40).join('\n'));
    process.exit(1);
  }
}

main().catch((e) => {
  console.error('E2E failed:', e);
  process.exit(1);
});

// Relay process lifecycle for black-box E2E: pick a free port, spawn a fresh
// relay with a throwaway DB, wait for /healthz, and tear it down afterwards.
import { spawn, spawnSync } from 'node:child_process';
import net from 'node:net';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const E2E_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const REPO_ROOT = path.resolve(E2E_ROOT, '..', '..');

export function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.unref();
    s.on('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const p = s.address().port;
      s.close(() => resolve(p));
    });
  });
}

export async function waitHealthz(base, timeoutMs = 20000, proc) {
  const start = Date.now();
  let lastErr = '';
  while (Date.now() - start < timeoutMs) {
    if (proc && proc.exitCode !== null) {
      throw new Error(`relay exited early with code ${proc.exitCode}\n${proc.logs ? proc.logs() : ''}`);
    }
    try {
      const r = await fetch(`${base}/healthz`, { signal: AbortSignal.timeout(1500) });
      if (r.ok) {
        const j = await r.json();
        if (j && j.proto === 1) return j;
        lastErr = `healthz proto=${j && j.proto}`;
      } else lastErr = `healthz HTTP ${r.status}`;
    } catch (e) {
      lastErr = e.message;
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`relay did not become healthy in ${timeoutMs}ms: ${lastErr}`);
}

function findExecutable() {
  const names = ['rd-relay.exe', 'rd-relay', 'relay.exe', 'relay', 'relay-server.exe', 'relay-server'];
  for (const prof of ['debug', 'release']) {
    for (const n of names) {
      const p = path.join(REPO_ROOT, 'relay', 'target', prof, n);
      if (fs.existsSync(p)) return p;
    }
  }
  return null;
}

/** Resolve how to launch the relay. Returns {cmd, args, cwd, kind}. */
export function resolveRelayLaunch(explicitCmd) {
  const cmd = explicitCmd || process.env.RELAY_CMD;
  if (cmd) {
    // `--relay-cmd tests/e2e/mock/mock-relay.mjs` or `--relay-cmd "node script.mjs"` → run via node.
    const m = /^(?:node|node\.exe)\s+(.+)$/i.exec(cmd.trim());
    const script = m ? m[1].trim().replace(/^["']|["']$/g, '') : cmd.trim();
    if (/\.(?:mjs|cjs|js)$/i.test(script) && fs.existsSync(path.resolve(REPO_ROOT, script))) {
      return { cmd: process.execPath, args: [path.resolve(REPO_ROOT, script)], cwd: REPO_ROOT, kind: 'node-script' };
    }
    return { cmd, args: [], cwd: REPO_ROOT, kind: 'explicit' };
  }
  const exe = findExecutable();
  if (exe) return { cmd: exe, args: [], cwd: REPO_ROOT, kind: 'binary' };
  const cargoToml = path.join(REPO_ROOT, 'relay', 'Cargo.toml');
  if (fs.existsSync(cargoToml)) {
    const cargo = process.env.CARGO || (fs.existsSync('D:\\AItool\\rust\\cargo\\bin\\cargo.exe') ? 'D:\\AItool\\rust\\cargo\\bin\\cargo.exe' : 'cargo');
    return { cmd: cargo, args: ['run', '--manifest-path', cargoToml], cwd: REPO_ROOT, kind: 'cargo' };
  }
  return null;
}

function killTree(pid) {
  if (process.platform === 'win32') {
    spawnSync('taskkill', ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore' });
  } else {
    try {
      process.kill(-pid, 'SIGKILL');
    } catch {
      try {
        process.kill(pid, 'SIGKILL');
      } catch {}
    }
  }
}

/**
 * Start a fresh relay instance.
 * @returns {Promise<{base:string, port:number, pid:number, logs:()=>string, stop:()=>Promise<void>, env:object}>}
 */
export async function startRelay({ explicitCmd, env = {}, readyTimeoutMs = 30000 } = {}) {
  const launch = resolveRelayLaunch(explicitCmd);
  if (!launch) {
    throw new Error(
      'No relay launcher found: pass --relay-cmd, set RELAY_CMD, or build relay/ (relay/target/debug/rd-relay[.exe])'
    );
  }
  const port = await freePort();
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rd-e2e-'));
  const dbPath = path.join(tmpDir, 'relay.db');
  const base = `http://127.0.0.1:${port}`;
  const fullEnv = {
    ...process.env,
    RELAY_BIND: '127.0.0.1',
    RELAY_PORT: String(port),
    RELAY_DB_PATH: dbPath,
    RELAY_LOG_LEVEL: process.env.RELAY_LOG_LEVEL || 'info',
    // Legacy anonymous flow by default (the protocol suite predates accounts, 2026-12-24).
    // Account-gated cases opt in explicitly via relayEnv: { RELAY_REQUIRE_ACCOUNT: '1', ... }.
    RELAY_REQUIRE_ACCOUNT: '0',
    ...env,
  };
  // Never inherit an enroll secret / allowed origins from the outer shell unless requested.
  if (!('RELAY_ENROLL_SECRET' in env)) delete fullEnv.RELAY_ENROLL_SECRET;
  if (!('RELAY_ALLOWED_ORIGINS' in env)) delete fullEnv.RELAY_ALLOWED_ORIGINS;
  if (!('RELAY_TRUST_PROXY' in env)) delete fullEnv.RELAY_TRUST_PROXY;
  // Account switches are likewise hermetic unless the case asks for them.
  for (const k of ['RELAY_ALLOW_REGISTRATION', 'RELAY_SIGNUP_CODE', 'RELAY_SESSION_TTL_DAYS', 'RELAY_MAX_HOSTS_PER_USER', 'RELAY_AUTH_PER_MIN']) {
    if (!(k in env)) delete fullEnv[k];
  }

  const child = spawn(launch.cmd, launch.args, {
    cwd: launch.cwd,
    env: fullEnv,
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
    detached: process.platform !== 'win32',
  });
  let out = '';
  const append = (b) => {
    out += b.toString('utf8');
    if (out.length > 200000) out = out.slice(-100000);
  };
  child.stdout.on('data', append);
  child.stderr.on('data', append);
  const proc = { exitCode: null, logs: () => out };
  child.on('exit', (code) => {
    proc.exitCode = code ?? -1;
  });

  let stopped = false;
  const stop = async () => {
    if (stopped) return;
    stopped = true;
    if (child.exitCode === null) {
      killTree(child.pid);
      await new Promise((r) => {
        const t = setTimeout(r, 3000);
        child.once('exit', () => {
          clearTimeout(t);
          r();
        });
      });
    }
    try {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    } catch {}
  };

  try {
    await waitHealthz(base, readyTimeoutMs, proc);
  } catch (e) {
    await stop();
    throw e;
  }
  return { base, port, pid: child.pid, logs: () => out, stop, env: fullEnv, dbPath, tmpDir };
}

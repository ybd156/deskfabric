// In-page mock "remote host" for the spike's "本地回环演示" mode (no server
// needed): renders a synthetic desktop into a JPEG stream and reacts to the
// very same input actions a real host agent will receive.

const FONT = "'Segoe UI', system-ui, -apple-system, 'PingFang SC', 'Microsoft YaHei', sans-serif";

export class MockHost {
  constructor({ fps = 12, width = 960, height = 600, quality = 0.55, onFrame = null, onLog = null } = {}) {
    this.fps = fps;
    this.width = width;
    this.height = height;
    this.quality = quality;
    this.onFrame = onFrame;
    this.onLog = onLog;

    this.canvas = document.createElement('canvas');
    this.canvas.width = width;
    this.canvas.height = height;
    this.ctx = this.canvas.getContext('2d');
    this._blobCanvas = document.createElement('canvas');
    this._blobCanvas.width = width;
    this._blobCanvas.height = height;
    this._blobCtx = this._blobCanvas.getContext('2d');

    this.running = false;
    this.busy = false;
    this.timer = null;
    this.frameNo = 0;
    this.bytes = 0;
    this.fpsMeter = [];

    // Remote desktop state
    this.px = 0.5;
    this.py = 0.5;
    this.cursorVisible = true;
    this.text = '';
    this.scroll = 0;
    this.keysDown = new Set();
    this.log = [];
    this.ripples = [];
    this.mouseButton = 'left';
    this.pressed = false;
    this.mode = 'desktop';
    this.lastInputAt = 0;
    this.fpsOverride = null;
  }

  start() {
    if (this.running) return;
    this.running = true;
    this._tick();
  }

  stop() {
    this.running = false;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
  }

  setFps(fps) {
    this.fps = Math.max(1, Math.min(30, fps));
    this.fpsOverride = this.fps;
  }

  setQuality(q) {
    this.quality = Math.max(0.2, Math.min(0.95, q));
  }

  resize(width, height) {
    this.width = width;
    this.height = height;
    this.canvas.width = width;
    this.canvas.height = height;
    this._blobCanvas.width = width;
    this._blobCanvas.height = height;
    if (!this.running) this.draw();
  }

  note(text) {
    const t = Math.round(performance.now() / 10) / 100;
    this.log.push(`${t.toFixed(1)}s ${text}`);
    if (this.log.length > 7) this.log.shift();
    this.onLog?.(this.log[this.log.length - 1]);
  }

  _now() {
    return performance.now();
  }

  handleAction(action) {
    if (!action || typeof action !== 'object') return;
    this.lastInputAt = this._now();
    const type = action.type;
    if (type === 'click') {
      const x = action.x ?? this.px;
      const y = action.y ?? this.py;
      this.px = x;
      this.py = y;
      this.mouseButton = action.button || 'left';
      this.ripples.push({ x, y, t: this._now(), button: this.mouseButton, long: !!action.longPress });
      const btn = action.button === 'right' ? 'R' : action.button === 'middle' ? 'M' : 'L';
      let what = '';
      if (y < 0.09) {
        what = '  → title bar';
      } else if (x > 0.33 && x < 0.78 && y > 0.24 && y < 0.86) {
        what = '  → window body';
      }
      this.note(`click ${btn} (${Math.round(x * this.width)},${Math.round(y * this.height)})×${action.count || 1}${action.longPress ? ' long' : ''}${what}`);
      if (action.button === 'right') this.note('context: 右键菜单占位（Demo）');
      return;
    }
    if (type === 'pointer') {
      if (typeof action.x === 'number') this.px = action.x;
      if (typeof action.y === 'number') this.py = action.y;
      if (typeof action.dx === 'number') this.px = clamp01(this.px + action.dx);
      if (typeof action.dy === 'number') this.py = clamp01(this.py + action.dy);
      this.cursorVisible = action.cancel ? true : true;
      if (action.action === 'down') this.pressed = true;
      if (action.action === 'up' || action.action === 'cancel') this.pressed = false;
      return;
    }
    if (type === 'scroll') {
      this.scroll += (action.dy || 0) / this.height + (action.dx || 0) / this.width;
      this.scroll = Math.max(-1.5, Math.min(1.5, this.scroll));
      this.note(`scroll dx=${Math.round(action.dx || 0)} dy=${Math.round(action.dy || 0)}`);
      return;
    }
    if (type === 'key') {
      const key = action.key || '';
      const name = key.length === 1 ? `'${key}'` : key;
      if (action.action === 'down') {
        this.keysDown.add(action.code || key);
        if (!action.repeat) this.note(`key ${name} down${mods(action.modifiers)}`);
        this._applyKey(key, action);
      } else {
        this.keysDown.delete(action.code || key);
      }
      return;
    }
    if (type === 'text') {
      this._appendText(action.text || '');
      this.note(`text "${truncate(action.text || '', 24)}"`);
      return;
    }
    this.note(`unknown action ${type}`);
  }

  _applyKey(key, action) {
    if (key === 'Backspace') {
      const chars = Array.from(this.text);
      chars.pop();
      this.text = chars.join('');
      return;
    }
    if (key === 'Enter') {
      this.text += '\n';
      return;
    }
    if (key === 'ArrowLeft') {
      this.px = clamp01(this.px - 0.02);
      return;
    }
    if (key === 'ArrowRight') {
      this.px = clamp01(this.px + 0.02);
      return;
    }
    if (key === 'ArrowUp') {
      this.py = clamp01(this.py - 0.02);
      return;
    }
    if (key === 'ArrowDown') {
      this.py = clamp01(this.py + 0.02);
      return;
    }
    if (key === 'Tab') {
      this.text += '  ';
      return;
    }
    if (key === 'Escape') {
      this.text += '';
      return;
    }
    if (action.modifiers && (action.modifiers.ctrl || action.modifiers.meta)) {
      const k = key.toLowerCase();
      if (k === 'a') {
        this.note('Ctrl+A（全选占位）');
      } else if (k === 'v') {
        this.note('Ctrl+V（粘贴占位）');
      }
      return;
    }
    if (action.modifiers && action.modifiers.alt) return; // Alt combos do not type
    if (key.length === 1 && !action.modifiers?.ctrl && !action.modifiers?.meta) this._appendText(key);
  }

  _appendText(t) {
    this.text += t;
    if (this.text.length > 300) this.text = this.text.slice(-300);
  }

  _tick() {
    if (!this.running) return;
    if (this.busy) {
      this.timer = setTimeout(() => this._tick(), 16);
      return;
    }
    this.busy = true;
    const t0 = this._now();
    this.draw();
    this._blobCtx.drawImage(this.canvas, 0, 0);
    const cb = (blob) => {
      this.busy = false;
      if (!blob) {
        this.timer = setTimeout(() => this._tick(), 50);
        return;
      }
      this.frameNo++;
      this.bytes = blob.size;
      this.fpsMeter.push(t0);
      while (this.fpsMeter.length && t0 - this.fpsMeter[0] > 1000) this.fpsMeter.shift();
      this.onFrame?.({
        blob,
        width: this.width,
        height: this.height,
        frameNo: this.frameNo,
        bytes: blob.size,
        produceMs: this._now() - t0,
        fps: this.fpsMeter.length,
      });
      const interval = 1000 / this.fps;
      const wait = Math.max(0, interval - (this._now() - t0));
      if (this.running) this.timer = setTimeout(() => this._tick(), wait);
    };
    this._blobCanvas.toBlob(cb, 'image/jpeg', this.quality);
  }

  /** Draws one frame into the internal canvas (also used for the local preview). */
  draw() {
    const ctx = this.ctx;
    const W = this.width;
    const H = this.height;
    const now = this._now();

    // Wallpaper
    const g = ctx.createLinearGradient(0, 0, W, H);
    g.addColorStop(0, '#0b1e3a');
    g.addColorStop(0.55, '#16365f');
    g.addColorStop(1, '#2b1d4a');
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, W, H);

    // Subtle grid
    ctx.strokeStyle = 'rgba(140,180,255,0.06)';
    ctx.lineWidth = 1;
    const step = Math.round(H / 12);
    for (let x = 0; x < W; x += step) {
      ctx.beginPath();
      ctx.moveTo(x + 0.5, 0);
      ctx.lineTo(x + 0.5, H);
      ctx.stroke();
    }
    for (let y = 0; y < H; y += step) {
      ctx.beginPath();
      ctx.moveTo(0, y + 0.5);
      ctx.lineTo(W, y + 0.5);
      ctx.stroke();
    }

    // Top bar
    ctx.fillStyle = 'rgba(4,10,22,0.82)';
    ctx.fillRect(0, 0, W, H * 0.09);
    ctx.fillStyle = '#e7eefc';
    ctx.textBaseline = 'middle';
    ctx.font = `600 ${Math.round(H * 0.028)}px ${FONT}`;
    ctx.fillText('Mock Host · 合成桌面（spike）', H * 0.06, H * 0.045);
    ctx.textAlign = 'right';
    ctx.fillStyle = '#8fb4e8';
    ctx.font = `500 ${Math.round(H * 0.022)}px ${FONT}`;
    ctx.fillText(`#${this.frameNo}  ${this.width}×${this.height}  q=${this.quality.toFixed(2)}  ${this.fpsMeter.length}fps`, W - H * 0.04, H * 0.046);
    ctx.textAlign = 'left';

    // Desktop icons
    const iconY = H * 0.17;
    const icons = [
      ['此电脑', '#7cc4ff'],
      ['回收站', '#9ad7a2'],
      ['设置', '#ffd37c'],
      ['文档', '#e6b3ff'],
      ['TV 助手', '#ff9d9d'],
    ];
    icons.forEach(([label, color], i) => {
      const x = W * 0.045 + i * W * 0.085;
      const s = Math.round(H * 0.06);
      roundRect(ctx, x, iconY, s, s, s * 0.22);
      ctx.fillStyle = color;
      ctx.fill();
      ctx.fillStyle = 'rgba(5,12,25,0.35)';
      roundRect(ctx, x + s * 0.22, iconY + s * 0.3, s * 0.56, s * 0.36, s * 0.06);
      ctx.fill();
      ctx.fillStyle = '#dbe7fb';
      ctx.font = `500 ${Math.round(H * 0.02)}px ${FONT}`;
      ctx.textAlign = 'center';
      ctx.fillText(label, x + s / 2, iconY + s + H * 0.026);
      ctx.textAlign = 'left';
    });

    // Main window (moves a little with scroll to make wheel input visible)
    const winX = W * 0.35;
    const winW = W * 0.42;
    const winY = H * 0.24 + this.scroll * H * 0.06;
    const winH = H * 0.6;
    ctx.save();
    ctx.shadowColor = 'rgba(0,0,0,0.45)';
    ctx.shadowBlur = 24;
    ctx.shadowOffsetY = 8;
    roundRect(ctx, winX, winY, winW, winH, H * 0.022);
    ctx.fillStyle = 'rgba(13,22,40,0.94)';
    ctx.fill();
    ctx.restore();

    // Title bar of window
    roundRect(ctx, winX, winY, winW, H * 0.055, H * 0.022);
    ctx.fillStyle = 'rgba(60,100,170,0.55)';
    ctx.fill();
    ctx.fillStyle = '#eef4ff';
    ctx.font = `600 ${Math.round(H * 0.024)}px ${FONT}`;
    ctx.fillText('输入测试窗口', winX + H * 0.025, winY + H * 0.0285);
    ['#ff6b6b', '#ffd166', '#62d49a'].forEach((c, i) => {
      ctx.beginPath();
      ctx.arc(winX + winW - H * 0.035 - i * H * 0.032, winY + H * 0.028, H * 0.0085, 0, Math.PI * 2);
      ctx.fillStyle = c;
      ctx.fill();
    });

    // Typed text area
    const tx = winX + H * 0.028;
    let ty = winY + H * 0.1;
    ctx.fillStyle = '#7fa6db';
    ctx.font = `600 ${Math.round(H * 0.021)}px ${FONT}`;
    ctx.fillText('文本输入（手机键盘 → text / 按键）', tx, ty);
    ty += H * 0.035;
    roundRect(ctx, tx, ty, winW - H * 0.056, H * 0.12, H * 0.015);
    ctx.fillStyle = 'rgba(255,255,255,0.06)';
    ctx.fill();
    ctx.strokeStyle = 'rgba(130,170,240,0.35)';
    ctx.lineWidth = 1.5;
    roundRect(ctx, tx, ty, winW - H * 0.056, H * 0.12, H * 0.015);
    ctx.stroke();

    ctx.fillStyle = '#f2f7ff';
    ctx.font = `500 ${Math.round(H * 0.03)}px ${FONT}`;
    const shown = this.text.length ? this.text.slice(-80) : '（在此输入…点按屏幕唤起软键盘）';
    ctx.fillStyle = this.text.length ? '#f2f7ff' : 'rgba(190,210,240,0.45)';
    const lineHeight = H * 0.038;
    drawWrapped(ctx, shown, tx + H * 0.02, ty + H * 0.03, winW - H * 0.1, lineHeight, 2);
    ty += H * 0.155;

    // Event log
    ctx.fillStyle = '#7fa6db';
    ctx.font = `600 ${Math.round(H * 0.021)}px ${FONT}`;
    ctx.fillText('最新输入事件', tx, ty);
    ty += H * 0.032;
    ctx.font = `500 ${Math.round(H * 0.021)}px ${FONT}`;
    if (!this.log.length) {
      ctx.fillStyle = 'rgba(190,210,240,0.45)';
      ctx.fillText('等待输入…（触摸 / 触控板 / 键盘 / 滚轮 / 方向键）', tx, ty);
    }
    this.log.forEach((line, i) => {
      ctx.fillStyle = i === this.log.length - 1 ? '#ffe6a8' : 'rgba(206,222,248,0.78)';
      ctx.fillText(truncate(line, 60), tx, ty + i * H * 0.032);
    });

    // Status footer inside window
    const footY = winY + winH - H * 0.04;
    ctx.fillStyle = 'rgba(190,210,240,0.55)';
    ctx.font = `500 ${Math.round(H * 0.019)}px ${FONT}`;
    ctx.fillText(`scroll=${this.scroll.toFixed(2)}  pos=(${this.px.toFixed(3)}, ${this.py.toFixed(3)})  pressed=${this.pressed ? 'yes' : 'no'}`, tx, footY);

    // Cursor
    this._drawCursor(ctx, W, H, now);

    // Bottom taskbar
    ctx.fillStyle = 'rgba(4,10,22,0.86)';
    ctx.fillRect(0, H * 0.935, W, H * 0.065);
    ctx.fillStyle = 'rgba(140,175,240,0.85)';
    ctx.font = `500 ${Math.round(H * 0.021)}px ${FONT}`;
    ctx.fillText('spike · 合成画面仅用于验证采集/传输/渲染链路，不代表真实系统画质', H * 0.03, H * 0.967);

    // Frame stamp (helps verify freshness / stall detection in screenshots)
    ctx.textAlign = 'right';
    ctx.fillStyle = 'rgba(255,255,255,0.75)';
    ctx.font = `600 ${Math.round(H * 0.024)}px ${FONT}`;
    ctx.fillText(new Date().toLocaleTimeString('zh-CN', { hour12: false }), W - H * 0.03, H * 0.967);
    ctx.textAlign = 'left';
  }

  _drawCursor(ctx, W, H, now) {
    const x = this.px * W;
    const y = this.py * H;
    // Ripples from recent clicks
    this.ripples = this.ripples.filter((r) => now - r.t < 500);
    for (const r of this.ripples) {
      const age = (now - r.t) / 500;
      const rad = H * (0.012 + 0.035 * age);
      ctx.beginPath();
      ctx.arc(r.x * W, r.y * H, rad, 0, Math.PI * 2);
      ctx.strokeStyle = r.button === 'right' ? `rgba(255,170,90,${1 - age})` : `rgba(255,230,120,${1 - age})`;
      ctx.lineWidth = 2.5;
      ctx.stroke();
    }
    const s = H * 0.036;
    ctx.save();
    ctx.translate(x, y);
    ctx.shadowColor = 'rgba(0,0,0,0.6)';
    ctx.shadowBlur = 6;
    ctx.beginPath();
    ctx.moveTo(0, 0);
    ctx.lineTo(0, s);
    ctx.lineTo(s * 0.3, s * 0.74);
    ctx.lineTo(s * 0.52, s * 1.08);
    ctx.lineTo(s * 0.72, s * 0.98);
    ctx.lineTo(s * 0.5, s * 0.66);
    ctx.lineTo(s * 0.86, s * 0.66);
    ctx.closePath();
    ctx.fillStyle = this.pressed ? '#ffe08a' : '#ffffff';
    ctx.fill();
    ctx.strokeStyle = '#0a1220';
    ctx.lineWidth = 2;
    ctx.stroke();
    ctx.restore();
  }
}

function clamp01(v) {
  return Math.max(0, Math.min(1, v));
}

function truncate(s, n) {
  const chars = Array.from(String(s));
  if (chars.length <= n) return s;
  return chars.slice(0, n - 1).join('') + '…';
}

function mods(m) {
  if (!m) return '';
  const parts = [];
  if (m.ctrl) parts.push('Ctrl');
  if (m.alt) parts.push('Alt');
  if (m.shift) parts.push('Shift');
  if (m.meta) parts.push('Meta');
  return parts.length ? ' [' + parts.join('+') + ']' : '';
}

function roundRect(ctx, x, y, w, h, r) {
  const rr = Math.min(r, w / 2, h / 2);
  ctx.beginPath();
  ctx.moveTo(x + rr, y);
  ctx.arcTo(x + w, y, x + w, y + h, rr);
  ctx.arcTo(x + w, y + h, x, y + h, rr);
  ctx.arcTo(x, y + h, x, y, rr);
  ctx.arcTo(x, y, x + w, y, rr);
  ctx.closePath();
}

function drawWrapped(ctx, text, x, y, maxWidth, lineHeight, maxLines) {
  const lines = [];
  let cur = '';
  for (const ch of Array.from(String(text))) {
    if (ch === '\n') {
      lines.push(cur);
      cur = '';
      if (lines.length >= maxLines) break;
      continue;
    }
    const test = cur + ch;
    if (ctx.measureText(test).width > maxWidth && cur) {
      lines.push(cur);
      cur = ch;
      if (lines.length >= maxLines) break;
    } else {
      cur = test;
    }
  }
  if (lines.length < maxLines && cur) lines.push(cur);
  lines.forEach((line, i) => ctx.fillText(line, x, y + i * lineHeight));
}

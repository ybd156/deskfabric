// Latest-frame-wins JPEG renderer: WebSocket binary frame -> canvas.
// Targets Safari/iOS: createImageBitmap(blob) when available (Safari 15+),
// <img> + blob URL fallback otherwise. Never builds a queue of stale frames:
// if decoding is slower than the stream, the newest pending frame replaces the
// older pending one (and is counted as dropped).

import { computeContainRect } from './input-map.js';

const BG = '#05070c';

export class FrameRenderer {
  constructor(canvas, { onFrame = null, onResize = null } = {}) {
    this.canvas = canvas;
    this.ctx = canvas.getContext('2d', { alpha: false });
    this.onFrame = onFrame;
    this.onResize = onResize;

    this.pending = null;
    this.busy = false;
    this.disposed = false;
    this.useBitmap = typeof createImageBitmap === 'function';

    this.frameWidth = 0;
    this.frameHeight = 0;

    this.received = 0;
    this.decoded = 0;
    this.dropped = 0;
    this.errors = 0;
    this.totalBytes = 0;
    this.frames = []; // recent {t, decodeMs, totalMs, bytes}
    this.lastBytes = 0;

    this._lastBitmap = null;
    this._lastImage = null;
    this._lastURL = null;

    this.resizeObserver =
      typeof ResizeObserver === 'function'
        ? new ResizeObserver(() => this.resize())
        : null;
    this.resizeObserver?.observe(canvas);

    this.resize();
  }

  resize() {
    const rect = this.canvas.getBoundingClientRect();
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(1, Math.round(rect.width * dpr));
    const h = Math.max(1, Math.round(rect.height * dpr));
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
      this.redraw();
    }
    this.onResize?.({ cssWidth: rect.width, cssHeight: rect.height });
  }

  redraw() {
    const src = this._lastBitmap || this._lastImage;
    if (!src || !this.frameWidth || !this.frameHeight) {
      this._clear();
      return;
    }
    this._draw(src, this.frameWidth, this.frameHeight);
  }

  _clear() {
    this.ctx.fillStyle = BG;
    this.ctx.fillRect(0, 0, this.canvas.width, this.canvas.height);
  }

  _draw(source, w, h) {
    const cw = this.canvas.width;
    const ch = this.canvas.height;
    const r = computeContainRect(cw, ch, w, h);
    this.ctx.fillStyle = BG;
    this.ctx.fillRect(0, 0, cw, ch);
    this.ctx.imageSmoothingEnabled = true;
    this.ctx.imageSmoothingQuality = 'medium';
    this.ctx.drawImage(source, r.offsetX, r.offsetY, r.dispW, r.dispH);
  }

  /** Push an ArrayBuffer / Uint8Array / Blob containing one JPEG. */
  pushFrame(data) {
    if (this.disposed || !data) return;
    const bytes = data.byteLength ?? data.size ?? 0;
    this.received++;
    this.totalBytes += bytes;
    if (this.pending) this.dropped++;
    this.pending = { data, bytes, pushedAt: performance.now() };
    if (!this.busy) this._drain();
  }

  async _drain() {
    if (this.busy) return;
    this.busy = true;
    try {
      while (this.pending && !this.disposed) {
        const job = this.pending;
        this.pending = null;
        await this._decodeAndDraw(job);
      }
    } finally {
      this.busy = false;
    }
  }

  async _decodeAndDraw(job) {
    const t0 = performance.now();
    const blob = job.data instanceof Blob ? job.data : new Blob([job.data], { type: 'image/jpeg' });
    try {
      if (this.useBitmap) {
        let bitmap;
        try {
          bitmap = await createImageBitmap(blob);
        } catch (err) {
          // Some Safari builds reject createImageBitmap for certain blobs; fall back.
          if (!this._fallbackWarned) {
            this._fallbackWarned = true;
            console.warn('[renderer] createImageBitmap failed, falling back to <img>:', err);
          }
          this.useBitmap = false;
          return await this._decodeWithImage(blob, job, t0);
        }
        if (this.disposed) {
          bitmap.close?.();
          return;
        }
        const decodeMs = performance.now() - t0;
        this._adoptBitmap(bitmap);
        this._finish(job, decodeMs, t0, bitmap.width, bitmap.height);
        return;
      }
      await this._decodeWithImage(blob, job, t0);
    } catch (err) {
      this.errors++;
      this._emit({ type: 'error', message: String(err && err.message ? err.message : err), bytes: job.bytes });
    }
  }

  async _decodeWithImage(blob, job, t0) {
    const url = URL.createObjectURL(blob);
    const img = new Image();
    img.decoding = 'async';
    img.src = url;
    try {
      if (typeof img.decode === 'function') await img.decode();
      else {
        await new Promise((resolve, reject) => {
          img.onload = resolve;
          img.onerror = () => reject(new Error('image decode failed'));
        });
      }
      if (this.disposed) {
        URL.revokeObjectURL(url);
        return;
      }
      const decodeMs = performance.now() - t0;
      this._adoptImage(img, url);
      this._finish(job, decodeMs, t0, img.naturalWidth, img.naturalHeight);
    } catch (err) {
      URL.revokeObjectURL(url);
      throw err;
    }
  }

  _adoptBitmap(bitmap) {
    this._lastBitmap?.close?.();
    this._lastBitmap = bitmap;
    if (this._lastImage) {
      this._lastImage = null;
      if (this._lastURL) {
        URL.revokeObjectURL(this._lastURL);
        this._lastURL = null;
      }
    }
  }

  _adoptImage(img, url) {
    this._lastBitmap?.close?.();
    this._lastBitmap = null;
    if (this._lastURL && this._lastURL !== url) URL.revokeObjectURL(this._lastURL);
    this._lastImage = img;
    this._lastURL = url;
  }

  _finish(job, decodeMs, t0, width, height) {
    const sizeChanged = width !== this.frameWidth || height !== this.frameHeight;
    if (width > 0 && height > 0) {
      this.frameWidth = width;
      this.frameHeight = height;
    }
    if (sizeChanged) this.onResize?.({ frameWidth: this.frameWidth, frameHeight: this.frameHeight });
    const src = this._lastBitmap || this._lastImage;
    if (src) this._draw(src, this.frameWidth, this.frameHeight);

    const totalMs = performance.now() - t0;
    this.decoded++;
    this.lastBytes = job.bytes;
    const now = performance.now();
    this.frames.push({ t: now, decodeMs, totalMs, bytes: job.bytes });
    if (this.frames.length > 240) this.frames.splice(0, this.frames.length - 240);

    this.onFrame?.({
      seq: this.decoded,
      bytes: job.bytes,
      width: this.frameWidth,
      height: this.frameHeight,
      decodeMs,
      totalMs,
      fps: this.getStats().fps,
      dropped: this.dropped,
      received: this.received,
    });
  }

  _emit(ev) {
    this.onFrame?.(ev);
  }

  getStats() {
    const now = performance.now();
    let fps = 0;
    let decodeSum = 0;
    let totalSum = 0;
    let n = 0;
    for (let i = this.frames.length - 1; i >= 0; i--) {
      const f = this.frames[i];
      if (now - f.t > 1000) break;
      fps++;
      if (n < 20) {
        decodeSum += f.decodeMs;
        totalSum += f.totalMs;
        n++;
      }
    }
    return {
      fps,
      avgDecodeMs: n ? decodeSum / n : 0,
      avgTotalMs: n ? totalSum / n : 0,
      lastBytes: this.lastBytes,
      received: this.received,
      decoded: this.decoded,
      dropped: this.dropped,
      errors: this.errors,
      totalBytes: this.totalBytes,
      frameWidth: this.frameWidth,
      frameHeight: this.frameHeight,
      pending: !!this.pending,
      busy: this.busy,
      useBitmap: this.useBitmap,
    };
  }

  resetStats() {
    this.received = 0;
    this.decoded = 0;
    this.dropped = 0;
    this.errors = 0;
    this.totalBytes = 0;
    this.frames = [];
    this.lastBytes = 0;
  }

  dispose() {
    this.disposed = true;
    this.resizeObserver?.disconnect();
    this.pending = null;
    this._lastBitmap?.close?.();
    this._lastBitmap = null;
    if (this._lastURL) URL.revokeObjectURL(this._lastURL);
    this._lastURL = null;
    this._lastImage = null;
  }
}

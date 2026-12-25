// Session statistics for the controller (fps, throughput, drops, RTT, decode).
// Pure: callers pass timestamps; no DOM, no timers.

import { createFpsMeter } from './frame.js?v=20261225b';

export function createStats() {
  const fps = createFpsMeter(1000);
  const videoFps = createFpsMeter(1000);
  let frames = 0;
  let videoFrames = 0;
  let bytes = 0;
  let dropped = 0;
  let duplicates = 0;
  let invalid = 0;
  let lastSeq = 0;
  let width = 0;
  let height = 0;
  let videoWidth = 0;
  let videoHeight = 0;
  let lastBytes = 0;
  let firstAt = 0;
  let lastAt = 0;
  let rttMs = 0;
  let rttSamples = 0;
  let decodeTotalMs = 0;
  let decodeSamples = 0;
  let decodeLastMs = 0;

  return {
    /** Record an accepted frame. Returns the gap (frames skipped before it). */
    onFrame(seq, byteLength, nowMs) {
      let gap = 0;
      if (Number.isInteger(seq) && seq > 0) {
        if (lastSeq === 0) gap = Math.max(0, seq - 1);
        else if (seq > lastSeq) gap = seq - lastSeq - 1;
        else duplicates += 1; // stale / out-of-order seq
        if (seq > lastSeq) lastSeq = seq;
      }
      dropped += gap;
      frames += 1;
      bytes += byteLength;
      lastBytes = byteLength;
      if (!firstAt) firstAt = nowMs;
      lastAt = nowMs;
      fps.push(nowMs);
      return gap;
    },
    onFrameSize(w, h) {
      width = w;
      height = h;
    },
    /** Record one presented video frame (requestVideoFrameCallback). */
    onVideoFrame(nowMs, meta) {
      videoFrames += 1;
      if (meta) {
        if (Number.isFinite(meta.width) && meta.width > 0) videoWidth = meta.width;
        if (Number.isFinite(meta.height) && meta.height > 0) videoHeight = meta.height;
      }
      videoFps.push(nowMs);
    },
    onDecode(ms) {
      const v = Number(ms);
      if (!Number.isFinite(v) || v < 0) return;
      decodeLastMs = v;
      decodeTotalMs += v;
      decodeSamples += 1;
    },
    onInvalid() {
      invalid += 1;
    },
    onRtt(ms) {
      const v = Number(ms);
      if (!Number.isFinite(v) || v < 0) return;
      rttMs = Math.round(v * 10) / 10;
      rttSamples += 1;
    },
    snapshot(nowMs) {
      const span = firstAt && lastAt > firstAt ? (lastAt - firstAt) / 1000 : 0;
      return {
        frames,
        videoFrames,
        bytes,
        lastBytes,
        dropped,
        duplicates,
        invalid,
        lastSeq,
        width,
        height,
        videoWidth,
        videoHeight,
        fps: fps.value(nowMs),
        videoFps: videoFps.value(nowMs),
        kbps: span > 0 ? Math.round((bytes * 8) / span / 1000) : 0,
        rttMs,
        rttSamples,
        decodeLastMs: Math.round(decodeLastMs * 10) / 10,
        decodeAvgMs: decodeSamples ? Math.round((decodeTotalMs / decodeSamples) * 10) / 10 : 0,
        decodeSamples,
      };
    },
    reset() {
      fps.reset();
      videoFps.reset();
      frames = 0;
      videoFrames = 0;
      bytes = 0;
      dropped = 0;
      duplicates = 0;
      invalid = 0;
      lastSeq = 0;
      width = 0;
      height = 0;
      videoWidth = 0;
      videoHeight = 0;
      lastBytes = 0;
      firstAt = 0;
      lastAt = 0;
      rttMs = 0;
      rttSamples = 0;
      decodeTotalMs = 0;
      decodeSamples = 0;
      decodeLastMs = 0;
    },
  };
}

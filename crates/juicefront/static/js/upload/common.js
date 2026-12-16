import { JuiceboxUploadErrors } from "./upload-errors.js"
const { classifyFailure } = JuiceboxUploadErrors;;

export function extractServerId(url) {
  const m = url.match(/\/f\/([A-Za-z0-9_-]+)/);
  return m ? m[1] : "";
}
export function generateId() {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return Math.random().toString(36).slice(2) + Date.now().toString(36);
}
/**
 * Turns a thrown upload error into a specific code/message via the shared
 * taxonomy. Callers may pass `{status, body, code, message}` as `extra` when a
 * server response is available. The original signature is kept for all
 * existing call sites.
 */
function uploadFailure(phase, item, err, extra) {
  return classifyFailure({ phase, item, err, ...(extra || {}) });
}

// rAF is absent in workers and tests; fall back so LiveProgress stays usable there.
const _raf = typeof requestAnimationFrame !== "undefined" ? requestAnimationFrame : (cb) => setTimeout(cb, 16);
const _caf = typeof cancelAnimationFrame !== "undefined" ? cancelAnimationFrame : clearTimeout;

class LiveProgress {
  loaded = 0;
  total = 0;
  shown = 0;
  lastTime = 0;
  speed = 0;
  raf = null;
  callback;
  maxProjectAhead;
  constructor(callback, options = {}) {
    this.callback = callback;
    this.maxProjectAhead = Number.isFinite(options.maxProjectAhead) ? Math.max(0, options.maxProjectAhead) : Infinity;
  }
  begin(totalBytes) {
    this.total = totalBytes;
    this.loaded = 0;
    this.shown = 0;
    this.speed = 0;
    this.lastTime = performance.now();
    this.emit(this.loaded);
    if (this.raf === null)
      this.startLoop();
  }
  setTotal(bytes) {
    if (bytes > 0 && Number.isFinite(bytes))
      this.total = bytes;
  }
  set(bytes) {
    const now = performance.now();
    const dt = (now - this.lastTime) / 1000;
    if (dt >= 0.15 && bytes > this.loaded) {
      const inst = (bytes - this.loaded) / dt;
      const clamped = Math.min(inst, Math.max(this.speed * 3, 64 * 1024 * 1024));
      this.speed = this.speed ? this.speed * 0.7 + clamped * 0.3 : clamped;
    }
    if (bytes > this.loaded) {
      this.loaded = bytes;
      this.lastTime = now;
    }
    this.emit(this.loaded);
  }
  emit(bytes) {
    if (this.total <= 0)
      return;
    const pct = Math.min(bytes / this.total * 100, 100);
    if (!Number.isFinite(pct) || pct <= this.shown)
      return;
    this.shown = pct;
    this.callback(pct);
  }
  startLoop() {
    const tick = () => {
      const dt = (performance.now() - this.lastTime) / 1000;
      if (this.speed > 0 && this.total > 0) {
        const projected = Math.min(
          this.loaded + this.speed * dt,
          this.loaded + this.speed * 2,
          this.loaded + this.maxProjectAhead,
          this.total
        );
        this.emit(projected);
      }
      this.raf = _raf(tick);
    };
    this.raf = _raf(tick);
  }
  destroy() {
    if (this.raf !== null) {
      _caf(this.raf);
      this.raf = null;
    }
  }
}

async function gzipBlob(blob) {
  return new Response(blob.stream().pipeThrough(new CompressionStream("gzip"))).blob();
}

export { uploadFailure, LiveProgress, gzipBlob };

/** Public API for JuiceboxCommon. */
export class JuiceboxCommon {
  static extractServerId = extractServerId;
  static generateId = generateId;
  static uploadFailure = uploadFailure;
  static LiveProgress = LiveProgress;
  static gzipBlob = gzipBlob;
}

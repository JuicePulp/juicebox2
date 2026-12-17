import { JuiceboxUploadConfig } from "./upload-config.js"
const { TUS_THRESHOLD, DIRECT_PARALLEL_THRESHOLD, REMOTE_STREAM_MAX_BYTES, readUploadMode, uploadMethodFor, preferStream, lastUploadBps } = JuiceboxUploadConfig;
import { JuiceboxUtil } from "../core/util.js"
const { announce } = JuiceboxUtil;
import { JuiceboxDirect } from "./direct.js"
const { startDirectUpload, startDirectTicketUpload } = JuiceboxDirect;
import { JuiceboxDirectParallel } from "./direct-parallel.js"
const { startDirectParallelUpload } = JuiceboxDirectParallel;
import { JuiceboxTusParts } from "./tus-parts.js"
const { startTusUpload } = JuiceboxTusParts;
import { JuiceboxTusStream } from "./tus-stream.js"
const { startTusStreamUpload } = JuiceboxTusStream;
import { JuiceboxCommon } from "./common.js"
const { extractServerId, generateId } = JuiceboxCommon;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession } = JuiceboxHttp;
import { JuiceboxApi } from "../core/api.js"
const { apiPreflight, apiPreflightRegister } = JuiceboxApi;

// WebCrypto has no incremental digest: small files are read in chunks into one
// buffer and hashed with crypto.subtle, larger files stream through the
// SHA-256 core below. Both paths produce the same hex digest.
const HASH_CHUNK_BYTES = 4 * 1024 * 1024;
const SUBTLE_MAX_BYTES = 16 * 1024 * 1024;

const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
]);

/** Minimal incremental SHA-256; used when the file is too large for one digest. */
class Sha256 {
  constructor() {
    this.h = new Uint32Array([
      0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19
    ]);
    this.w = new Uint32Array(64);
    this.buffer = new Uint8Array(64);
    this.bufferLen = 0;
    this.bytes = 0;
  }
  update(data) {
    this.bytes += data.length;
    let offset = 0;
    if (this.bufferLen) {
      const take = Math.min(64 - this.bufferLen, data.length);
      this.buffer.set(data.subarray(0, take), this.bufferLen);
      this.bufferLen += take;
      offset = take;
      if (this.bufferLen === 64) {
        this.block(this.buffer, 0);
        this.bufferLen = 0;
      }
    }
    while (offset + 64 <= data.length) {
      this.block(data, offset);
      offset += 64;
    }
    if (offset < data.length) {
      this.buffer.set(data.subarray(offset), 0);
      this.bufferLen = data.length - offset;
    }
  }
  block(data, off) {
    const w = this.w;
    for (let i = 0; i < 16; i++) {
      const j = off + i * 4;
      w[i] = ((data[j] << 24) | (data[j + 1] << 16) | (data[j + 2] << 8) | data[j + 3]) >>> 0;
    }
    for (let i = 16; i < 64; i++) {
      const w15 = w[i - 15], w2 = w[i - 2];
      const s0 = ((w15 >>> 7) | (w15 << 25)) ^ ((w15 >>> 18) | (w15 << 14)) ^ (w15 >>> 3);
      const s1 = ((w2 >>> 17) | (w2 << 15)) ^ ((w2 >>> 19) | (w2 << 13)) ^ (w2 >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let a = this.h[0], b = this.h[1], c = this.h[2], d = this.h[3];
    let e = this.h[4], f = this.h[5], g = this.h[6], h = this.h[7];
    for (let i = 0; i < 64; i++) {
      const s1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const t1 = (h + s1 + ch + SHA256_K[i] + w[i]) >>> 0;
      const s0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (s0 + maj) >>> 0;
      h = g; g = f; f = e; e = (d + t1) >>> 0;
      d = c; c = b; b = a; a = (t1 + t2) >>> 0;
    }
    this.h[0] = (this.h[0] + a) >>> 0; this.h[1] = (this.h[1] + b) >>> 0;
    this.h[2] = (this.h[2] + c) >>> 0; this.h[3] = (this.h[3] + d) >>> 0;
    this.h[4] = (this.h[4] + e) >>> 0; this.h[5] = (this.h[5] + f) >>> 0;
    this.h[6] = (this.h[6] + g) >>> 0; this.h[7] = (this.h[7] + h) >>> 0;
  }
  digest() {
    const tail = new Uint8Array(this.bufferLen < 56 ? 64 : 128);
    tail.set(this.buffer.subarray(0, this.bufferLen));
    tail[this.bufferLen] = 0x80;
    const view = new DataView(tail.buffer);
    // Bytes are counted as a JS number; the high word is length / 2^29.
    view.setUint32(tail.length - 8, Math.floor(this.bytes / 0x20000000) >>> 0);
    view.setUint32(tail.length - 4, (this.bytes << 3) >>> 0);
    for (let off = 0; off < tail.length; off += 64)
      this.block(tail, off);
    const out = new Uint8Array(32);
    const outView = new DataView(out.buffer);
    for (let i = 0; i < 8; i++)
      outView.setUint32(i * 4, this.h[i]);
    return out;
  }
}

function toHex(bytes) {
  let out = "";
  for (const byte of bytes)
    out += byte.toString(16).padStart(2, "0");
  return out;
}

/** Full-content SHA-256 of a File, read in chunks so large files stay bounded. */
async function sha256Hex(file, signal) {
  if (!file || typeof file.slice !== "function" || !Number.isFinite(file.size))
    return "";
  const subtle = typeof crypto !== "undefined" && crypto.subtle && typeof crypto.subtle.digest === "function";
  if (subtle && file.size <= SUBTLE_MAX_BYTES) {
    const buffer = new Uint8Array(file.size);
    for (let offset = 0; offset < file.size; offset += HASH_CHUNK_BYTES) {
      if (signal?.aborted)
        return "";
      const chunk = new Uint8Array(await file.slice(offset, Math.min(offset + HASH_CHUNK_BYTES, file.size)).arrayBuffer());
      buffer.set(chunk, offset);
    }
    return toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", buffer)));
  }
  const hasher = new Sha256;
  for (let offset = 0; offset < file.size; offset += HASH_CHUNK_BYTES) {
    if (signal?.aborted)
      return "";
    hasher.update(new Uint8Array(await file.slice(offset, Math.min(offset + HASH_CHUNK_BYTES, file.size)).arrayBuffer()));
  }
  return toHex(hasher.digest());
}

async function preflightContent(sha256, size, signal) {
  const res = await fetch(apiPreflight, {
    method: "POST",
    headers: { "Content-Type": "application/json", "Accept": "application/json" },
    body: JSON.stringify({ sha256, size }),
    credentials: "same-origin",
    cache: "no-store",
    signal
  });
  if (!res.ok)
    return null;
  return await res.json();
}

/** Best effort: the index is an optimization, never a reason to fail an upload. */
function registerContent(sha256, size, id) {
  try {
    fetch(apiPreflightRegister, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ sha256, size, id }),
      credentials: "same-origin",
      keepalive: true
    }).catch(() => {});
  } catch {}
}

/** Wraps the transport's update sink so a completed upload is indexed once. */
function registerOnComplete(controls, sha256, size) {
  const update = controls?.update;
  if (typeof update !== "function")
    return controls;
  let registered = false;
  return {
    ...controls,
    update: (patch) => {
      update(patch);
      if (registered || !patch || patch.state !== "done")
        return;
      const id = patch.serverId || extractServerId(patch.url || "");
      if (!id)
        return;
      registered = true;
      registerContent(sha256, size, id);
    }
  };
}

/** Resume state wins, and protected uploads must not be deduplicated. */
function shouldPreflight(item, file) {
  if (!item || !file || !file.size)
    return false;
  if (item.password || item.requiresPassword)
    return false;
  if (item.tusId || item.tusSessionId || item.reserveId || item.resumeAttempt)
    return false;
  return true;
}

/** Entry point for one upload; resume state on `item` wins over a fresh transport choice. Returns `{ abort }`. */
export function startUpload(item, file, controls) {
  if (!shouldPreflight(item, file))
    return startTransport(item, file, controls);
  return startPreflightedUpload(item, file, controls);
}

function startPreflightedUpload(item, file, controls) {
  const ctrl = new AbortController;
  let inner = null;
  let cancelled = false;
  let started = false;
  const begin = (nextControls) => {
    if (started || cancelled || ctrl.signal.aborted)
      return;
    started = true;
    inner = startTransport(item, file, nextControls);
  };
  (async () => {
    let sha256 = "";
    try {
      await ensureUploadSession();
      if (!cancelled && !ctrl.signal.aborted)
        sha256 = await sha256Hex(file, ctrl.signal);
      if (sha256 && !cancelled && !ctrl.signal.aborted) {
        const hit = await preflightContent(sha256, file.size, ctrl.signal).catch(() => null);
        // A match expiring moments from now is worse than a fresh upload.
        const expiresAt = Number(hit?.expires_at) || 0;
        const tooClose = expiresAt > 0 && expiresAt <= Math.floor(Date.now() / 1000) + 30;
        if (!cancelled && !ctrl.signal.aborted && hit?.exists && hit.id && !tooClose) {
          try {
            controls?.update?.({
              id: item.id,
              serverId: hit.id,
              url: hit.url || "",
              rawUrl: hit.raw_url || "",
              downloadUrl: hit.download_url || "",
              expiresAt,
              protected: !!hit.protected,
              state: "done",
              progress: 100
            });
          } catch {}
          try { announce("Already uploaded: reused existing file"); } catch {}
          return;
        }
      }
    } catch {}
    begin(sha256 ? registerOnComplete(controls, sha256, file.size) : controls);
  })().catch(() => {
    begin(controls);
  });
  return {
    abort: () => {
      cancelled = true;
      try { ctrl.abort(); } catch {}
      try { inner?.abort?.(); } catch {}
    }
  };
}

function startTransport(item, file, controls) {
  // A selected storage host is behind Cloudflare; never stream a file large
  // enough to cross its ~100MB request-body limit in a single push. This has
  // to run before resume handling, or an already-started TUS session keeps
  // streaming into the same wall on every retry.
  if (item.customHost && file.size >= REMOTE_STREAM_MAX_BYTES) {
    item.method = "direct-parallel";
    updateMethod(controls, item, "direct-parallel");
    return startDirectParallelUpload(item, file, controls);
  }
  if (item.method === "direct-stream" && item.tusId)
    return startTusStreamUpload(item, file, controls);
  if (item.method === "tus" && item.tusSessionId)
    return startTusUpload(item, file, controls);
  if (item.password) {
    try {
      announce("Protected upload: using secure relay");
    } catch {}
    updateMethod(controls, item, "direct");
    return startDirectUpload(item, file, controls);
  }
  const mode = item.clientMode || readUploadMode();
  if (mode === "direct-prefer") {
    if (preferStream(mode, file.size, lastUploadBps())) {
      updateMethod(controls, item, "direct-stream");
      return startTusStreamUpload(item, file, controls);
    }
    if (file.size >= DIRECT_PARALLEL_THRESHOLD) {
      updateMethod(controls, item, "direct-parallel");
      return startDirectParallelUpload(item, file, controls);
    }
    updateMethod(controls, item, "direct");
    return startDirectTicketUpload(item, file, controls);
  }
  const label = uploadMethodFor(mode, file.size, 0);
  updateMethod(controls, item, label);
  return file.size > TUS_THRESHOLD ? startTusUpload(item, file, controls) : startDirectUpload(item, file, controls);
}

function updateMethod(controls, item, method) {
  try {
    controls?.update?.({ id: item.id, method });
  } catch {}
}

/** The public engine API. All transports are plain functions underneath. */
export class JuiceboxEngine {
  static start(item, file, controls) {
    return startUpload(item, file, controls);
  }
  static ensureUploadSession() {
    return ensureUploadSession();
  }
  static extractServerId(url) {
    return extractServerId(url);
  }
  static generateId() {
    return generateId();
  }
}

#!/usr/bin/env node
// Shaped upload test with a fake Cloudflare edge: same shaped-link harness as
// shaped-upload-test.mjs, but requests pass through an edge that enforces a
// request-body cap (413), a request timeout (524), edge latency, and a
// TUS-faithful origin that discards partial PATCH bodies.
//
// README / what is simulated
// -------------------------
// - Bandwidth: one shared token bucket (64 KiB burst) refilled at LINK_BPS.
//   Every request body slice and every response consumes the same bucket, so
//   concurrent parts compete for a single link instead of each getting the
//   full rate. This is the "shared token bucket for bandwidth" model.
// - Latency: the edge delays the request leg RTT_MS/2 and the response leg
//   RTT_MS/2 (round-trip latency injection).
// - CF edge body cap: any request body larger than CF_MAX_BODY is cut off with
//   a 413 (like Cloudflare's upload limit).
// - CF edge timeout: if the origin has not finished within CF_TIMEOUT_MS the
//   edge answers 524 and tears the connection down (like Cloudflare's 100s
//   timeout).
// - Origin: TUS-faithful AND out-of-order safe. PATCH bodies are stored by
//   absolute offset (Upload-Offset) in a range list and the acknowledged
//   Upload-Offset is always the contiguous prefix, because the client may
//   pipeline chunks that arrive out of order. Aborted/partial bodies are never
//   committed.
// - The engine is imported from the checkout this script lives in. Set
//   JS_ROOT to import a patched copy of the JS instead.
//
// Usage:
//   node scripts/shaped-cf-upload-test.mjs [fileBytes] [bytesPerSec] [rttMs] [cfTimeoutMs] [cfMaxBody]
//
// Defaults: 8 MiB, 125000 B/s, 300 ms RTT, 125000 ms CF timeout, 100 MiB body cap.
// Example:  node scripts/shaped-cf-upload-test.mjs 1048576 125000 300 125000 104857600
//
// Exit code: 0 when the upload reports "done", 1 on error or timeout.
// Runtime is bounded by a 15 minute deadline.
import http from "node:http";
import crypto from "node:crypto";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const FILE_BYTES = Number(process.argv[2]) || 8 * 1024 * 1024;
const LINK_BPS = Number(process.argv[3]) || 125_000;
const RTT_MS = Number(process.argv[4]) || 300;
const CF_TIMEOUT_MS = Number(process.argv[5]) || 125_000;
const CF_MAX_BODY = Number(process.argv[6]) || 100 * 1024 * 1024;

// Repo root is the parent of this script's directory (scripts/).
const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(SCRIPT_DIR, "..");
const JS_ROOT = process.env.JS_ROOT || path.join(REPO, "crates/juicefront/static/js");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---------------------------------------------------------------- link shaper
let tokens = 64 * 1024;
let lastRefill = Date.now();
const BURST = 64 * 1024;
async function takeTokens(n) {
  for (;;) {
    const now = Date.now();
    tokens = Math.min(BURST, tokens + ((now - lastRefill) / 1000) * LINK_BPS);
    lastRefill = now;
    if (tokens >= n) {
      tokens -= n;
      return;
    }
    await sleep(Math.max(5, ((n - tokens) / LINK_BPS) * 1000));
  }
}

// ------------------------------------------------- fake origin (TUS-faithful)
const sessions = new Map();
let nextId = 1;
// Like juiceback: PATCHes may arrive out of order (the client pipelines two
// chunks), so store by absolute offset and report the contiguous prefix.
function newSession(length) {
  return { length, buf: Buffer.alloc(length), ranges: [] };
}
function contiguousEnd(s) {
  const sorted = [...s.ranges].sort((a, b) => a[0] - b[0]);
  let end = 0;
  for (const [start, stop] of sorted) {
    if (start > end) break;
    end = Math.max(end, stop);
  }
  return end;
}
const origin = http.createServer(async (req, res) => {
  const url = new URL(req.url, "http://x");
  const respond = (status, headers = {}, body = "") => {
    res.writeHead(status, headers);
    res.end(body);
  };
  const idMatch = url.pathname.match(/^\/api\/tus\/([^/]+)(\/health)?$/);
  if (req.method === "HEAD" && url.pathname === "/api/client-files") {
    req.resume();
    return respond(204);
  }
  if (req.method === "POST" && url.pathname === "/api/tus") {
    req.resume();
    const id = `tus${nextId++}`;
    sessions.set(id, newSession(Number(req.headers["upload-length"]) || 0));
    return respond(201, { Location: `/api/tus/${id}` });
  }
  if (idMatch) {
    const s = sessions.get(idMatch[1]);
    if (!s) {
      req.resume();
      return respond(404);
    }
    if (req.method === "GET" && idMatch[2]) {
      req.resume();
      return respond(200, { "content-type": "application/json" }, JSON.stringify({ offset: contiguousEnd(s), length: s.length, storage: { found: true, ready: true } }));
    }
    if (req.method === "GET") {
      req.resume();
      return respond(200, { "Upload-Offset": String(contiguousEnd(s)), "Upload-Length": String(s.length) });
    }
    if (req.method === "PATCH") {
      let aborted = false;
      req.on("aborted", () => (aborted = true));
      const chunks = [];
      let total = 0;
      try {
        for await (const c of req) {
          chunks.push(c);
          total += c.length;
        }
      } catch {}
      if (aborted) return; // partial body: never commit
      const off = Number(req.headers["upload-offset"] || 0);
      if (total === 0) {
        if (contiguousEnd(s) === s.length)
          return respond(200, { "content-type": "application/json" }, JSON.stringify({
            id: "abc12345",
            url: "http://localhost:9999/f/abc12345",
            raw_url: "http://localhost:9999/v/abc12345.bin",
            download_url: "http://localhost:9999/d/abc12345.bin",
            expires_at: Math.floor(Date.now() / 1000) + 86400,
            delete_token: "tok",
          }));
        return respond(409, { "Upload-Offset": String(contiguousEnd(s)) });
      }
      if (off + total > s.length)
        return respond(413, { "Upload-Offset": String(contiguousEnd(s)) });
      Buffer.concat(chunks).copy(s.buf, off);
      s.ranges.push([off, off + total]);
      return respond(204, { "Upload-Offset": String(contiguousEnd(s)) });
    }
    req.resume();
    return respond(405);
  }
  if (req.method === "GET" && /^\/file\/[^/]+\/info$/.test(url.pathname)) {
    req.resume();
    return respond(200, { "content-type": "application/json" }, JSON.stringify({ status: "ready", url: "http://localhost:9999/f/abc12345" }));
  }
  req.resume();
  respond(404);
});
await new Promise((r) => origin.listen(0, "127.0.0.1", r));
const ORIGIN_PORT = origin.address().port;

// ------------------------------------------------------ fake Cloudflare edge
const stats = { requests: 0, cf524: 0, cf413: 0 };
const cf = http.createServer((req, res) => {
  stats.requests++;
  let finished = false;
  const finish = (fn) => {
    if (finished) return;
    finished = true;
    clearTimeout(timer);
    fn();
  };
  const upstream = http.request(
    { host: "127.0.0.1", port: ORIGIN_PORT, method: req.method, path: req.url, headers: req.headers },
    (ures) => {
      const chunks = [];
      ures.on("data", (c) => chunks.push(c));
      ures.on("end", () => {
        finish(async () => {
          await sleep(RTT_MS / 2); // response leg through the edge
          res.writeHead(ures.statusCode, ures.headers);
          res.end(Buffer.concat(chunks));
        });
      });
    },
  );
  const timer = setTimeout(() => {
    stats.cf524++;
    finish(() => {
      try {
        res.writeHead(524, { "content-type": "text/plain" });
        res.end("524: A timeout occurred");
      } catch {}
      req.destroy();
      upstream.destroy();
    });
  }, CF_TIMEOUT_MS);
  let bodyBytes = 0;
  req.on("data", (c) => {
    bodyBytes += c.length;
    if (bodyBytes > CF_MAX_BODY) {
      stats.cf413++;
      finish(() => {
        try {
          res.writeHead(413, { "content-type": "text/plain" });
          res.end("413: Payload Too Large");
        } catch {}
        req.destroy();
        upstream.destroy();
      });
    }
  });
  req.on("error", () => upstream.destroy());
  upstream.on("error", () => finish(() => res.destroy()));
  sleep(RTT_MS / 2).then(() => {
    if (!finished) req.pipe(upstream);
  }); // request leg through the edge
});
await new Promise((r) => cf.listen(0, "127.0.0.1", r));
const BASE = `http://127.0.0.1:${cf.address().port}`;

// ------------------------------------------------------------- browser stubs
const store = new Map();
globalThis.localStorage = {
  getItem: (k) => (store.has(k) ? store.get(k) : null),
  setItem: (k, v) => store.set(k, String(v)),
  removeItem: (k) => store.delete(k),
};
const realFetch = globalThis.fetch;
globalThis.fetch = (input, init) =>
  realFetch(typeof input === "string" && input.startsWith("/") ? BASE + input : input, init);

class XMLHttpRequest {
  upload = {};
  _headers = {};
  _aborted = false;
  status = 0;
  responseText = "";
  open(method, url) {
    this._method = method;
    this._url = url;
  }
  setRequestHeader(k, v) {
    this._headers[k] = v;
  }
  getResponseHeader(k) {
    const v = this._resHeaders?.[String(k).toLowerCase()];
    return v === undefined ? null : v;
  }
  abort() {
    if (this._aborted) return;
    this._aborted = true;
    this._req?.destroy();
    this.onabort?.();
  }
  async send(body) {
    try {
      const buf = body instanceof Blob ? Buffer.from(await body.arrayBuffer()) : Buffer.from(body ?? []);
      const req = http.request(BASE + this._url, { method: this._method, headers: { ...this._headers } });
      this._req = req;
      req.on("response", (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          this._resHeaders = res.headers;
          this.status = res.statusCode;
          this.responseText = Buffer.concat(chunks).toString();
          this.onload?.();
        });
      });
      req.on("error", () => {
        if (!this._aborted) this.onerror?.();
      });
      let sent = 0;
      const SLICE = 16 * 1024;
      while (sent < buf.length) {
        if (this._aborted) return;
        const slice = buf.subarray(sent, sent + SLICE);
        await takeTokens(slice.length);
        if (this._aborted) return;
        const ok = req.write(slice);
        sent += slice.length;
        this.upload.onprogress?.({ lengthComputable: true, loaded: sent, total: buf.length });
        if (!ok) await new Promise((r) => req.once("drain", r));
      }
      req.end();
    } catch {
      if (!this._aborted) this.onerror?.();
    }
  }
}
globalThis.XMLHttpRequest = XMLHttpRequest;
globalThis.btoa ??= (s) => Buffer.from(s, "binary").toString("base64");

// ------------------------------------------------------------- run the engine
let startTusUpload;
try {
  ({ startTusUpload } = await import(pathToFileURL(path.join(JS_ROOT, "upload/tus-parts.js")).href));
} catch (e) {
  console.error(`failed to import TUS engine from ${JS_ROOT}: ${e?.message ?? e}`);
  origin.close();
  cf.close();
  process.exit(1);
}
const file = new File([crypto.randomBytes(FILE_BYTES)], "shaped-cf-test.bin", { type: "application/octet-stream" });
const dbgLog = [];
const warnings = [];
const origWarn = console.warn;
console.warn = (...a) => {
  warnings.push(a.join(" "));
  origWarn(...a);
};
let lastProgress = 0;
let finalState = null;
let errorMsg = "";
const started = performance.now();
const controls = {
  update(patch) {
    if (patch.dbg) dbgLog.push({ ...patch.dbg, at: (performance.now() - started) / 1000 });
    if (typeof patch.progress === "number") lastProgress = patch.progress;
    if (patch.state === "done" || patch.state === "error") finalState = patch;
    if (patch.errorMessage) errorMsg = patch.errorMessage;
  },
};
const item = {
  id: "item1",
  filename: "shaped-cf-test.bin",
  mimeType: "application/octet-stream",
  ttlHours: 24,
  uploadMode: "standard",
  progress: 0,
  safeUpload: false,
};
const handle = startTusUpload(item, file, controls);
const deadline = started + 15 * 60 * 1000;
while (!finalState && performance.now() < deadline) await sleep(500);
if (!finalState) {
  handle.abort();
  await sleep(1000);
}
const elapsed = (performance.now() - started) / 1000;
const acked = finalState?.state === "done" ? FILE_BYTES : Math.round((lastProgress / 100) * FILE_BYTES);

// ------------------------------------------------------------------- summary
const chunkSizes = [...new Set(dbgLog.map((d) => d.k).filter(Boolean))];
const workerMax = Math.max(0, ...dbgLog.map((d) => d.w || 0));
console.log("---------------------------------------------");
console.log(`fake CF            : timeout ${CF_TIMEOUT_MS} ms, body cap ${(CF_MAX_BODY / 1048576).toFixed(0)} MiB, edge RTT ${RTT_MS} ms`);
console.log(`link shaped to     : ${LINK_BPS} B/s (${((LINK_BPS * 8) / 1e6).toFixed(2)} Mbps)`);
console.log(`file size          : ${(FILE_BYTES / 1048576).toFixed(2)} MiB`);
console.log(`outcome            : ${finalState?.state ?? "timeout"} ${errorMsg}`);
console.log(`acked bytes        : ${acked} (${((acked / FILE_BYTES) * 100).toFixed(1)}%)`);
console.log(`wall time          : ${elapsed.toFixed(1)} s`);
console.log(`achieved goodput   : ${(acked / elapsed).toFixed(0)} B/s (${(((acked / elapsed) / LINK_BPS) * 100).toFixed(1)}% of link)`);
console.log(`CF 524s / 413s     : ${stats.cf524} / ${stats.cf413} (of ${stats.requests} requests)`);
console.log(`client retries     : ${warnings.length} part-retry warnings`);
console.log(`max workers        : ${workerMax}`);
console.log(`chunk sizes seen   : ${chunkSizes.map((c) => (c / 1024).toFixed(0) + "KiB").join(", ")}`);
origin.close();
cf.close();
process.exit(finalState?.state === "done" ? 0 : 1);

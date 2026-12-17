#!/usr/bin/env node
// Shaped upload test: drives the REAL Juicebox TUS upload engine
// (crates/juicefront/static/js/upload) in Node against a local fake TUS server,
// with all traffic shaped by a shared token bucket (fake bandwidth) and added
// response latency (fake RTT).
//
// README / what is simulated
// -------------------------
// - Bandwidth: one shared token bucket (64 KiB burst) refilled at LINK_BPS.
//   Every request body slice and every response consumes the same bucket, so
//   concurrent parts compete for a single link instead of each getting the
//   full rate. This is the "shared token bucket for bandwidth" model.
// - Latency: each request is delayed RTT_MS/2 before the server handles it and
//   RTT_MS/2 before the response is sent (round-trip latency injection).
// - Origin: a TUS-faithful fake server (create/head/get/patch/finalize) that
//   acks committed offsets, exactly like the engine expects.
// - No Cloudflare edge in this variant (see shaped-cf-upload-test.mjs for that).
//
// The engine is imported from the checkout this script lives in, so it runs
// from any checkout. Set JS_ROOT to import a patched copy of the JS instead
// (e.g. JS_ROOT=/tmp/patched/js).
//
// Usage:
//   node scripts/shaped-upload-test.mjs [fileBytes] [bytesPerSec] [rttMs]
//
// Defaults: 8 MiB, 125000 B/s (1 Mbps), 300 ms RTT.
// Example:  node scripts/shaped-upload-test.mjs 1048576 125000 300
//
// Exit code: 0 when the upload reports "done", 1 on error or timeout.
// Runtime is bounded by a 15 minute deadline.
import http from "node:http";
import crypto from "node:crypto";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const FILE_BYTES = Number(process.argv[2]) || 8 * 1024 * 1024;
const LINK_BPS = Number(process.argv[3]) || 125_000; // 1 Mbps
const RTT_MS = Number(process.argv[4]) || 300;

// Repo root is the parent of this script's directory (scripts/).
const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(SCRIPT_DIR, "..");
const JS_ROOT = process.env.JS_ROOT || path.join(REPO, "crates/juicefront/static/js");

// ---------------------------------------------------------------- link shaper
let tokens = 64 * 1024;
let lastRefill = Date.now();
const BURST = 64 * 1024;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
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

// ------------------------------------------------------------------ fake TUS
const sessions = new Map();
let nextId = 1;
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, "http://x");
  await sleep(RTT_MS / 2); // request-side latency
  const respond = (status, headers = {}, body = "") => {
    setTimeout(() => {
      res.writeHead(status, headers);
      res.end(body);
    }, RTT_MS / 2); // response-side latency
  };
  const idMatch = url.pathname.match(/^\/api\/tus\/([^/]+)(\/health)?$/);
  if (req.method === "HEAD" && url.pathname === "/api/client-files") {
    req.resume();
    return respond(204);
  }
  if (req.method === "POST" && url.pathname === "/api/tus") {
    req.resume();
    const id = `tus${nextId++}`;
    sessions.set(id, { offset: 0, length: Number(req.headers["upload-length"]) || 0 });
    return respond(201, { Location: `/api/tus/${id}` });
  }
  if (idMatch) {
    const id = idMatch[1];
    const s = sessions.get(id);
    if (!s) {
      req.resume();
      return respond(404);
    }
    if (req.method === "GET" && idMatch[2]) {
      req.resume();
      return respond(200, { "content-type": "application/json" }, JSON.stringify({ offset: s.offset, length: s.length, storage: { found: true, ready: true } }));
    }
    if (req.method === "GET") {
      req.resume();
      return respond(200, { "Upload-Offset": String(s.offset), "Upload-Length": String(s.length) });
    }
    if (req.method === "PATCH") {
      let len = 0;
      for await (const chunk of req) len += chunk.length;
      if (len === 0) {
        // finalize
        s.offset = s.length;
        return respond(200, { "content-type": "application/json" }, JSON.stringify({
          id: "abc12345",
          url: "http://localhost:9999/f/abc12345",
          raw_url: "http://localhost:9999/v/abc12345.bin",
          download_url: "http://localhost:9999/d/abc12345.bin",
          expires_at: Math.floor(Date.now() / 1000) + 86400,
          delete_token: "tok",
        }));
      }
      s.offset += len;
      return respond(204, { "Upload-Offset": String(s.offset) });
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
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const BASE = `http://127.0.0.1:${server.address().port}`;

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
        await takeTokens(slice.length); // the shaped link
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
  server.close();
  process.exit(1);
}
const file = new File([crypto.randomBytes(FILE_BYTES)], "shaped-test.bin", { type: "application/octet-stream" });
const dbgLog = [];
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
  filename: "shaped-test.bin",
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
const partsSeen = Math.max(0, ...dbgLog.map((d) => d.n || 0));
console.log("---------------------------------------------");
console.log(`link shaped to     : ${LINK_BPS} B/s (${((LINK_BPS * 8) / 1e6).toFixed(2)} Mbps), RTT ${RTT_MS} ms`);
console.log(`file size          : ${(FILE_BYTES / 1048576).toFixed(1)} MiB`);
console.log(`outcome            : ${finalState?.state ?? "timeout"} ${errorMsg}`);
console.log(`acked bytes        : ${acked} (${((acked / FILE_BYTES) * 100).toFixed(1)}%)`);
console.log(`wall time          : ${elapsed.toFixed(1)} s`);
console.log(`achieved goodput   : ${(acked / elapsed).toFixed(0)} B/s (${(((acked / elapsed) / LINK_BPS) * 100).toFixed(1)}% of link)`);
console.log(`ideal time at link : ${(FILE_BYTES / LINK_BPS).toFixed(1)} s`);
console.log(`parts              : ${partsSeen}`);
console.log(`max workers        : ${workerMax}`);
console.log(`chunk sizes seen   : ${chunkSizes.map((c) => (c / 1024).toFixed(0) + "KiB").join(", ")}`);
server.close();
process.exit(finalState?.state === "done" ? 0 : 1);

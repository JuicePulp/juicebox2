import { JuiceboxUploadConfig } from "./upload-config.js"
const { UPLOAD_URL, RESERVE_URL } = JuiceboxUploadConfig;
import { JuiceboxApi } from "../core/api.js"
const { publicFileInfo } = JuiceboxApi;
import { sendBytesStreaming } from "./stream-body.js"

// Only a genuine transport failure is retried. Server-side failures (5xx and
// Cloudflare origin errors) must surface immediately rather than restarting
// the request.
function isTransientStatus(status) {
  return status === 0;
}
/** `Retry-After` (or legacy `x-ratelimit-after`) in seconds, clamped to 60 s; `fallbackMs` when absent or unparsable. */
function retryAfterMs(res, fallbackMs) {
  try {
    const raw = res.headers.get("Retry-After") || res.headers.get("x-ratelimit-after");
    if (raw) {
      const secs = Number(String(raw).split(",")[0].trim());
      if (Number.isFinite(secs) && secs >= 0)
        return Math.min(secs * 1000, 60000);
    }
  } catch {}
  return fallbackMs;
}
/** Retries with exponential backoff and jitter, honouring `Retry-After` on 429; non-transient responses are returned so callers inspect status. */
async function fetchWithRetry(input, init, maxRetries = 3, baseDelayMs = 1000, timeoutMs) {
  let lastErr;
  for (let attempt = 0;attempt <= maxRetries; attempt++) {
    try {
      const res = await fetchWithTimeout(input, init, timeoutMs);
      if (res.ok || attempt === maxRetries) {
        return res;
      }
      if (res.status === 429) {
        lastErr = new Error(`HTTP 429`);
        await new Promise((r) => setTimeout(r, retryAfterMs(res, baseDelayMs * Math.pow(2, attempt))));
        continue;
      }
      if (!isTransientStatus(res.status)) {
        return res;
      }
      lastErr = new Error(`HTTP ${res.status}`);
    } catch (err) {
      lastErr = err;
      if (attempt === maxRetries)
        throw err;
    }
    const delay = baseDelayMs * Math.pow(2, attempt) + Math.random() * 500;
    await new Promise((r) => setTimeout(r, delay));
  }
  throw lastErr;
}
// Slow create/health calls can spend most of their time in RTT; 45 s stays
// below the edge's proxy cutoff while giving high-latency links room.
const FETCH_TIMEOUT_MS = 45000;
let sessionBootstrap = null;

/**
 * Establish the anonymous session cookie before any upload starts. Two tabs
 * (or two files) that reserve at the same time otherwise get different
 * one-off anonymous identities, and the completion ticket belongs to only one
 * of them. Web Locks serializes the bootstrap across tabs and workers, and the
 * promise is shared by every upload started in this context.
 */
export function ensureUploadSession() {
  if (sessionBootstrap)
    return sessionBootstrap;
  let clearBootstrap;
  const bootstrap = async () => {
    try {
      const res = await fetchWithTimeout("/api/client-files", {
        method: "HEAD",
        headers: { "Accept": "application/json" },
        cache: "no-store",
        credentials: "same-origin"
      }, 15000);
      if (!res.ok)
        throw new Error(`HTTP ${res.status}`);
    } catch {
      // Best effort: an existing cookie still lets uploads work, and a failed
      // bootstrap must not be the reason an upload cannot start. Only clear the
      // cache if a newer caller has not already replaced it.
      clearBootstrap?.();
    }
  };
  const locks = typeof navigator !== "undefined" ? navigator.locks : undefined;
  const thisPromise = locks?.request
    ? locks.request("juicebox-upload-session", bootstrap)
    : bootstrap();
  // The cached promise never rejects: every awaiter sees a resolved result and
  // a late failure cannot turn into an unhandled rejection in main or worker.
  const cached = thisPromise.then(
    () => ({ ok: true }),
    () => {
      clearBootstrap?.();
      return { ok: false };
    },
  );
  clearBootstrap = () => {
    if (sessionBootstrap === cached)
      sessionBootstrap = null;
  };
  sessionBootstrap = cached;
  return sessionBootstrap;
}
/** `fetch` bounded by `ms` and linked to the caller's signal; caller abort wins. */
function fetchWithTimeout(input, init, ms) {
  const ctrl = new AbortController;
  const userSignal = init ? init.signal : undefined;
  const timer = setTimeout(() => {
    try {
      ctrl.abort();
    } catch {}
  }, ms === undefined ? FETCH_TIMEOUT_MS : ms);
  const onAbort = () => {
    clearTimeout(timer);
    try {
      ctrl.abort();
    } catch {}
  };
  if (userSignal) {
    if (userSignal.aborted)
      onAbort();
    else
      userSignal.addEventListener("abort", onAbort, { once: true });
  }
  return fetch(input, { ...init, signal: ctrl.signal }).finally(() => {
    clearTimeout(timer);
    if (userSignal)
      userSignal.removeEventListener("abort", onAbort);
  });
}
// Safe mode polls TUS health on this cadence to notice session loss before the next PATCH.
const SAFE_HEALTH_MS = 15000;
/** `{ lost: true }` means the session is gone for good (404); `null` means unknown and must not be read as lost. */
async function tusHealth(tusId, signal) {
  if (!tusId)
    return null;
  try {
    const res = await fetchWithTimeout(
      `${UPLOAD_URL}/api/tus/${encodeURIComponent(tusId)}/health`,
      {
        method: "GET",
        headers: { "Tus-Resumable": "1.0.0" },
        signal
      },
      12000
    );
    if (res.status === 404)
      return { lost: true };
    if (!res.ok)
      return null;
    const data = await res.json();
    return data && typeof data === "object" ? data : null;
  } catch {
    return null;
  }
}
function healthOffset(health) {
  const value = Number(health?.offset);
  return Number.isFinite(value) ? Math.max(0, value) : null;
}
function healthStorageReady(health) {
  const storage = health?.storage;
  return !!storage && storage.found !== false && storage.ready === true;
}
async function directPartHealth(uploadUrl, id, expectedSize) {
  if (!uploadUrl || !id)
    return null;
  try {
    const base = new URL(uploadUrl, typeof location !== "undefined" ? location.href : "http://localhost");
    const res = await fetchWithTimeout(
      `${base.origin}/api/upload-progress/${encodeURIComponent(id)}`,
      {},
      10000
    );
    if (!res.ok)
      return null;
    const data = await res.json();
    if (!data || data.ready !== true)
      return null;
    if (Number.isFinite(expectedSize) && Number(data.total) !== expectedSize)
      return null;
    return data;
  } catch {
    return null;
  }
}

/** Normalises "already exists": a 409 carries the resume location, and a 400 mentioning it is retried once. */
async function createTusSession(input, init) {
  const readText = async (r) => r.text().catch(() => "");
  const echo = (r, text) => new Response(text, { status: r.status, headers: r.headers });
  const parseConflict = (res) => {
    const location = res.headers.get("Location");
    if (location) {
      const offset = Number(res.headers.get("Upload-Offset"));
      return {
        res,
        alreadyExists: false,
        completing: false,
        existing: {
          location,
          offset: Number.isFinite(offset) ? Math.max(0, offset) : 0
        }
      };
    }
    if (res.headers.get("X-Juicebox-Part-Completing") === "1") {
      return { res, alreadyExists: false, completing: true, existing: null };
    }
    return { res, alreadyExists: false, completing: false, existing: null };
  };
  let res = await fetchWithTimeout(input, init);
  if (res.status === 409)
    return parseConflict(res);
  if (res.status === 400) {
    const text = await readText(res);
    if (!/already exists/i.test(text)) {
      return { res: echo(res, text), alreadyExists: false, completing: false, existing: null };
    }
    await new Promise((r) => setTimeout(r, 500));
    res = await fetchWithTimeout(input, init);
    if (res.status === 409)
      return parseConflict(res);
    if (res.status === 400) {
      const text2 = await readText(res);
      return {
        res: echo(res, text2),
        alreadyExists: /already exists/i.test(text2),
        completing: false,
        existing: null
      };
    }
  }
  return { res, alreadyExists: false, completing: false, existing: null };
}
/** Polls until the file is ready; `null` on timeout (60 s), abort, or 410 (reservation dropped). */
async function waitForReservedFile(id, signal, timeoutMs = 60000) {
  const deadline = performance.now() + timeoutMs;
  while (!signal.aborted && performance.now() < deadline) {
    try {
      const res = await fetchWithTimeout(publicFileInfo(id), { signal });
      if (res.ok) {
        const info = await res.json();
        if (info?.status === "ready" && info.url)
          return info;
      } else if (res.status === 410) {
        return null;
      }
    } catch {
      if (signal.aborted)
        return null;
    }
    await new Promise((r) => setTimeout(r, 2000));
  }
  return null;
}

async function reserveQuickLink(item, signal) {
  const reserveRes = await fetchWithTimeout(RESERVE_URL, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      filename: item.filename,
      mime_type: item.mimeType || "application/octet-stream",
      file_size: Number(item.size) || 0,
      ttl_hours: Number(item.ttlHours),
      host: item.customHost || undefined,
      password: item.password || undefined
    }),
    ...signal ? { signal } : {}
  });
  if (!reserveRes.ok)
    return null;
  const reserve = await reserveRes.json();
  return {
    id: reserve.id || "",
    url: reserve.url || "",
    rawUrl: reserve.raw_url || "",
    downloadUrl: reserve.download_url || "",
    deleteToken: reserve.delete_token || ""
  };
}

/** Raw octet-stream POST with a one-shot ticket; an idle watchdog aborts after 30 s without progress. */
function xhrSendBytesLegacy(uploadUrl, blob, ticket, onBytes, runState, xhrRef, timeoutMs = 0) {
  return new Promise((resolve, reject) => {
    const request = new XMLHttpRequest;
    xhrRef.current = request;
    request.open("POST", uploadUrl, true);
    request.setRequestHeader("Authorization", `Bearer ${ticket}`);
    request.setRequestHeader("Content-Type", "application/octet-stream");
    if (timeoutMs > 0)
      request.timeout = timeoutMs;
    let idleTimer = null;
    const armIdle = () => {
      clearTimeout(idleTimer);
      idleTimer = setTimeout(() => {
        try {
          request.abort();
        } catch {}
      }, 30000);
    };
    const clearIdle = () => clearTimeout(idleTimer);
    request.upload.onprogress = (ev) => {
      armIdle();
      if (!ev.lengthComputable || !ev.total || ev.total <= 0)
        return;
      if (Number.isFinite(ev.loaded))
        onBytes(ev.loaded);
    };
    request.onload = () => {
      clearIdle();
      resolve({
        status: request.status,
        ok: request.status >= 200 && request.status < 300,
        body: request.responseText
      });
    };
    request.onerror = () => {
      clearIdle();
      reject(new Error("Connection to the server was interrupted. Check your connection and try again."));
    };
    request.onabort = () => {
      clearIdle();
      if (runState.cancelled)
        reject(new Error("Upload cancelled"));
      else
        reject(new Error("Upload was interrupted before completion. Try again."));
    };
    request.ontimeout = () => {
      clearIdle();
      const error = new Error("This upload part took too long. Retrying at a lower speed.");
      error.code = "PART_TIMEOUT";
      reject(error);
    };
    armIdle();
    request.send(blob);
  });
}

/**
 * Streams the body through fetch where the browser allows it (a duplex:"half"
 * stream body over HTTP/2+), keeping the XHR path above as a one-shot
 * fallback. The signature and `{ status, ok, body }` result are unchanged for
 * direct.js and direct-parallel.js.
 */
function xhrSendBytes(uploadUrl, blob, ticket, onBytes, runState, xhrRef, timeoutMs = 0) {
  const headers = {
    "Authorization": `Bearer ${ticket}`,
    "Content-Type": "application/octet-stream"
  };
  const ctrl = new AbortController;
  // The callers abort through xhrRef.current; an AbortController exposes the
  // same abort() method the XHR path relies on.
  xhrRef.current = ctrl;
  let timedOut = false;
  let sentBytes = 0;
  let idleTimer = null;
  let timeoutTimer = null;
  const clearTimers = () => {
    clearTimeout(idleTimer);
    clearTimeout(timeoutTimer);
  };
  const onTimeout = () => {
    timedOut = true;
    try {
      ctrl.abort();
    } catch {}
  };
  const armIdle = () => {
    clearTimeout(idleTimer);
    idleTimer = setTimeout(onTimeout, 30000);
  };
  if (timeoutMs > 0)
    timeoutTimer = setTimeout(onTimeout, timeoutMs);
  armIdle();
  const attempt = async () => {
    try {
      return await sendBytesStreaming(uploadUrl, {
        headers,
        blob,
        onProgress: (sent) => {
          sentBytes = sent;
          armIdle();
          onBytes(sent);
        },
        signal: ctrl.signal
      });
    } catch (err) {
      if (runState.cancelled)
        throw new Error("Upload cancelled");
      if (timedOut) {
        const error = new Error("This upload part took too long. Retrying at a lower speed.");
        error.code = "PART_TIMEOUT";
        throw error;
      }
      if (err && err.name === "AbortError")
        throw new Error("Upload was interrupted before completion. Try again.");
      throw new Error("Connection to the server was interrupted. Check your connection and try again.");
    } finally {
      clearTimers();
    }
  };
  return attempt().then((result) => {
    if (result)
      return result;
    if (runState.cancelled)
      throw new Error("Upload cancelled");
    // A fallback after bytes already left the client would resend the blob and
    // risk a duplicate write; surface it as a retryable failure instead.
    if (sentBytes > 0)
      throw new Error("Connection to the server was interrupted. Check your connection and try again.");
    // Streaming was unsupported or the runtime refused it with a TypeError
    // before any response: fall back to XHR exactly once.
    return xhrSendBytesLegacy(uploadUrl, blob, ticket, onBytes, runState, xhrRef, timeoutMs);
  });
}

export {
  fetchWithRetry, fetchWithTimeout, reserveQuickLink, waitForReservedFile,
  createTusSession, tusHealth, healthOffset, healthStorageReady,
  directPartHealth, xhrSendBytes, SAFE_HEALTH_MS
};

/** Public API for JuiceboxHttp. */
export class JuiceboxHttp {
  static ensureUploadSession = ensureUploadSession;
  static fetchWithRetry = fetchWithRetry;
  static fetchWithTimeout = fetchWithTimeout;
  static reserveQuickLink = reserveQuickLink;
  static waitForReservedFile = waitForReservedFile;
  static createTusSession = createTusSession;
  static tusHealth = tusHealth;
  static healthOffset = healthOffset;
  static healthStorageReady = healthStorageReady;
  static directPartHealth = directPartHealth;
  static xhrSendBytes = xhrSendBytes;
  static SAFE_HEALTH_MS = SAFE_HEALTH_MS;
}

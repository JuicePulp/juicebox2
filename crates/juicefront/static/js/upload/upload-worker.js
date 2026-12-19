import { JuiceboxEngine } from "./engine.js";
import { JuiceboxUploadConfig } from "./upload-config.js"
const { UPLOAD_URL, setUploadModeHint, setNetHints, setLearnedSpeedSink } = JuiceboxUploadConfig;
import { JuiceboxTus } from "./tus.js"
const { deleteTus, uniqueTusIds } = JuiceboxTus;
import { JuiceboxUploadErrors } from "./upload-errors.js"
const { E, isResumableError } = JuiceboxUploadErrors;
import { JuiceboxUploadStore } from "./upload-store.js"
const { queueItem, queueItemNow, removeQueueItem } = JuiceboxUploadStore;
import { JuiceboxCommon } from "./common.js"
const { releaseReservation } = JuiceboxCommon;
const ctx = self;
const WORKER_VERSION = (() => {
  try {
    return new URL(import.meta.url).searchParams.get("v") || "";
  } catch {
    return "";
  }
})();
const entries = new Map;
// A removed id must stay gone even if a late engine callback still reports it.
const dismissed = new Set;
const ports = new Set;
// Bounds worker memory; finished entries are evicted oldest-first once this is exceeded.
const MAX_ITEMS = 100;
const ACTIVE_STATES = new Set(["queued", "compressing", "uploading", "finalizing"]);
// Latches when a broadcast last reached at least one port; reported to clients so a
// worker that answers direct probe/ping messages but cannot broadcast is detectable.
let lastEmitOkAt = Date.now();
function emit(message) {
  let payload;
  try {
    // Clone once outside the loop: an uncloneable payload must never purge the
    // Set of otherwise healthy ports.
    payload = typeof structuredClone === "function" ? structuredClone(message) : message;
  } catch (err) {
    try {
      console.error("upload worker: could not clone message", { type: message?.type, name: err?.name, err });
    } catch {}
    return;
  }
  for (const port of ports) {
    try {
      port.postMessage(payload);
      lastEmitOkAt = Date.now();
    } catch (err) {
      // Only the port that actually threw is closed; keep every other port.
      ports.delete(port);
      try {
        console.error("upload worker: postMessage failed", { type: message?.type, name: err?.name, err });
      } catch {}
    }
  }
}
// The worker cannot write localStorage; the page that owns the port records
// the throughput the upload engine learned.
setLearnedSpeedSink((bps) => emit({ type: "learned-speed", bps }));
function entryItem(item) {
  if (dismissed.has(item.id))
    return;
  emit({ type: "item", item });
}
function upsert(patch) {
  if (dismissed.has(patch.id))
    return;
  // Only transient failures stay resumable; a general worker error surfaces.
  if (patch.state === "error" && isResumableError(patch.errorCode)) {
    patch = {
      ...patch,
      state: "paused",
      pausedAt: Date.now(),
      autoResume: true,
      errorCode: 0,
      errorMessage: ""
    };
  }
  let entry = entries.get(patch.id);
  if (!entry) {
    entry = { item: {}, handle: null, tusIds: [] };
    entries.set(patch.id, entry);
  }
  Object.assign(entry.item, patch);
  const state = entry.item.state;
  if (state === "done") {
    queueItemNow(entry.item);
  } else if (state === "error" || state === "cancelled") {
    void removeQueueItem(entry.item.id);
  } else {
    queueItem(entry.item);
  }
  entryItem(entry.item);
  if (!ACTIVE_STATES.has(state)) {
    entry.handle = null;
    entry.tusIds = [];
  }
  trim();
}
function trim() {
  if (entries.size <= MAX_ITEMS)
    return;
  const finished = [...entries.values()].filter((e) => e.item.state === "done" || e.item.state === "error" || e.item.state === "cancelled").sort((a, b) => a.item.createdAt - b.item.createdAt);
  while (entries.size > MAX_ITEMS && finished.length) {
    const oldest = finished.shift();
    entries.delete(oldest.item.id);
  }
}
// The same file can be dropped in several tabs or pages at once. Share the one
// running entry instead of starting a second copy in the worker.
function findDuplicateEntry(msg) {
  const fingerprint = (msg.item && msg.item.fingerprint) || msg.fingerprint || "";
  const filename = msg.filename || "";
  const size = Number(msg.size) || 0;
  const lastModified = msg.lastModified;
  for (const entry of entries.values()) {
    const it = entry.item;
    if (!it || it.id === msg.id || !ACTIVE_STATES.has(it.state))
      continue;
    if (fingerprint && it.fingerprint === fingerprint)
      return entry;
    if (filename && it.filename === filename && Number(it.size) === size && lastModified != null && it.lastModified === lastModified)
      return entry;
  }
  return null;
}
function handleEnqueue(msg, _port) {
  const duplicate = findDuplicateEntry(msg);
  if (duplicate) {
    // Drop the requester's copy and point it at the upload already running.
    try {
      _port.postMessage({ type: "removed", id: msg.id });
      _port.postMessage({ type: "item", item: duplicate.item });
    } catch {}
    return;
  }
  if (entries.has(msg.id)) {
    const existing = entries.get(msg.id);
    const state = existing?.item?.state;
    const paused = state === "paused";
    const terminal = state === "done" || state === "error" || state === "cancelled";
    if (paused || (!terminal && msg.file)) {
      // Paused items resume from the saved offset. A live entry that is re-enqueued
      // with a fresh File must be replaced, not echoed back as a stale item.
      try {
        existing.handle?.abort();
      } catch {}
      if (!paused) {
        for (const tusId of uniqueTusIds(existing.item, existing.tusIds)) {
          deleteTus(UPLOAD_URL, tusId);
        }
        if (existing.item.state !== "done")
          releaseReservation(existing.item.reserveCleanupId, existing.item.reserveCleanupToken);
      }
      entries.delete(msg.id);
    } else {
      if (existing)
        entryItem(existing.item);
      return;
    }
  }
  if (msg.clientMode)
    setUploadModeHint(msg.clientMode);
  const base = msg.item && typeof msg.item === "object" ? { ...msg.item } : {};
  const options = msg.options || {};
  const item = {
    ...base,
    id: msg.id,
    filename: msg.filename || base.filename || "upload",
    mimeType: msg.mimeType || base.mimeType || "application/octet-stream",
    size: Number(msg.size ?? base.size) || 0,
    lastModified: msg.lastModified ?? base.lastModified,
    clientMode: msg.clientMode || base.clientMode || "",
    method: base.method || "",
    state: "queued",
    progress: Number(base.progress) || 0,
    ttlHours: msg.ttlHours ?? base.ttlHours,
    quickLink: options.quickLink ?? base.quickLink,
    customHost: options.customHost ?? base.customHost,
    uploadMode: options.uploadMode ?? base.uploadMode,
    tusOffset: Number(base.tusOffset) || 0,
    tusParts: base.tusParts && typeof base.tusParts === "object" ? base.tusParts : undefined,
    password: options.password || base.password || "",
    createdAt: base.createdAt || Date.now()
  };
  delete item.pausedAt;
  delete item.errorCode;
  delete item.errorMessage;
  const entry = { item, handle: null, tusIds: uniqueTusIds(base) };
  entries.set(item.id, entry);
  queueItemNow(item);
  entryItem(item);
  try {
    entry.handle = JuiceboxEngine.start(item, msg.file, {
      update: upsert,
      onHandle: (handle) => {
        entry.handle = handle;
      },
      onTusCreate: (tusId, info) => {
        if (!entry.tusIds.includes(tusId))
          entry.tusIds.push(tusId);
        const patch = { id: item.id, tusIds: [...entry.tusIds] };
        if (info && info.kind === "stream")
          patch.tusId = tusId;
        upsert(patch);
      },
      onTusDelete: (tusId) => {
        deleteTus(UPLOAD_URL, tusId);
      }
    });
  } catch (err) {
    // A synchronous failure would otherwise leave the item queued with no handle.
    entry.handle = null;
    try {
      console.error("upload worker: startUpload failed", { item: item.id, err });
    } catch {}
    upsert({
      id: item.id,
      state: "error",
      errorCode: E.UPLOAD_FAILED,
      errorMessage: err?.message || (err == null ? "" : String(err)) || "The upload worker could not start the upload",
    });
  }
}
function handleCancel(id) {
  const entry = entries.get(id);
  if (!entry)
    return;
  entry.handle?.abort();
  for (const tusId of uniqueTusIds(entry.item, entry.tusIds)) {
    deleteTus(UPLOAD_URL, tusId);
  }
  if (entry.item.state !== "done")
    releaseReservation(entry.item.reserveCleanupId, entry.item.reserveCleanupToken);
  void removeQueueItem(id);
  if (entry.item.state === "queued" || entry.item.state === "compressing") {
    upsert({ id, state: "cancelled" });
  }
}
function handleRemove(id) {
  const entry = entries.get(id);
  if (entry) {
    entry.handle?.abort();
    for (const tusId of uniqueTusIds(entry.item, entry.tusIds)) {
      deleteTus(UPLOAD_URL, tusId);
    }
    if (entry.item.state !== "done")
      releaseReservation(entry.item.reserveCleanupId, entry.item.reserveCleanupToken);
  }
  dismissed.add(id);
  entries.delete(id);
  void removeQueueItem(id);
  emit({ type: "removed", id });
}
ctx.onconnect = (event) => {
  const port = event.ports[0];
  ports.add(port);
  port.onmessage = (e) => {
    const msg = e.data || {};
    if (msg.type === "probe" && msg.nonce) {
      try {
        port.postMessage({
          type: "probe-ok",
          nonce: msg.nonce,
          version: WORKER_VERSION,
          idleMs: Date.now() - lastEmitOkAt,
        });
      } catch {}
    } else if (msg.type === "net-hints") {
      // The page reads navigator.connection/localStorage; the worker cannot.
      setNetHints(msg);
    } else if (msg.type === "enqueue") {
      handleEnqueue(msg, port);
    } else if (msg.type === "cancel" && msg.id) {
      handleCancel(msg.id);
    } else if (msg.type === "remove" && msg.id) {
      handleRemove(msg.id);
    } else if (msg.type === "patch" && msg.id && msg.patch) {
      upsert({ id: msg.id, ...msg.patch });
    } else if (msg.type === "status" && Array.isArray(msg.ids)) {
      for (const id of msg.ids) {
        const entry = entries.get(id);
        if (entry && !dismissed.has(id))
          entryItem(entry.item);
      }
    } else if (msg.type === "ping") {
      // Ping/pong is answered on this port directly, so it proves only that the
      // worker thread is alive, but not that item/snapshot broadcasts still work.
      try { port.postMessage({ type: "pong", idleMs: Date.now() - lastEmitOkAt }); } catch {}
    } else if (msg.type === "disconnect") {
      // The page is going away; drop its port so broadcast work stays proportional to open tabs.
      ports.delete(port);
      try { port.close(); } catch {}
    }
  };
  port.start();
  port.postMessage({
    type: "snapshot",
    items: [...entries.values()]
      .filter((e) => !dismissed.has(e.item.id) && ACTIVE_STATES.has(e.item.state))
      .map((e) => e.item)
  });
  lastEmitOkAt = Date.now();
  port.addEventListener("close", () => {
    ports.delete(port);
  });
};

/** Public API for JuiceboxUploadWorker. */
export class JuiceboxUploadWorker {

}

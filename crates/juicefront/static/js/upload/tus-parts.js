import { JuiceboxUploadConfig } from "./upload-config.js"
const { UPLOAD_URL, PARALLEL_STREAMS, TUNER_INTERVAL_MS, INITIAL_WORKERS, MAX_PART_RUNS, LAST_SPEED_KEY, TUS_MAX_PARTS, tusPartCount, tusPartMaxChunk, tusChunkForRate, initialTusChunk, tusPipelineWindow, gzipEligible, isKnownCompressed, DIRECT_COMPLETE_TIMEOUT_MS, streamsForRate, detectNetTier, TIER_DEFAULT_BPS } = JuiceboxUploadConfig;
import { JuiceboxUploadTweaks } from "./upload-tweaks.js"
const { tweakEngineEnabled } = JuiceboxUploadTweaks;
import { JuiceboxStreamLimiter } from "./stream-limiter.js"
const { tryAcquireStream, releaseStream } = JuiceboxStreamLimiter;
import { JuiceboxTus } from "./tus.js"
const { encodeTusMeta } = JuiceboxTus;
import { JuiceboxApi } from "../core/api.js"
const { publicFileInfo } = JuiceboxApi;
import { JuiceboxUploadErrors } from "./upload-errors.js"
const { E } = JuiceboxUploadErrors;
import { JuiceboxCommon } from "./common.js"
const { generateId, gzipBlob, uploadFailure, LiveProgress } = JuiceboxCommon;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession, fetchWithTimeout, fetchWithRetry, reserveQuickLink, waitForReservedFile, createTusSession, tusHealth, healthOffset, healthStorageReady, SAFE_HEALTH_MS } = JuiceboxHttp;

async function uploadTusPart(item, file, sessionId, partIndex, totalParts, signal, hooks, reserveReady, getReserveId, getReserveToken, clearReserve, controls, netTier, probeShared, safe, hintBps) {
  const partSize = Math.ceil(file.size / totalParts);
  const start = partIndex * partSize;
  const end = Math.min(start + partSize, file.size);
  const partFile = file.slice(start, end);
  const knownText = gzipEligible(item.filename, item.mimeType);
  const knownCompressed = !knownText && isKnownCompressed(item.filename, item.mimeType);
  // Gzip is decided once: text-like names start compressed, others follow the first chunk.
  let probeDone = knownText || knownCompressed || probeShared.done;
  let useGzip = knownText || probeShared.done && probeShared.use;
  const runSession = async () => {
    const partCtrl = new AbortController;
    const partSignal = partCtrl.signal;
    const relayCancel = () => partCtrl.abort();
    signal.addEventListener("abort", relayCancel);
    let inflight = new Map;
    let partTusId = "";
    let healthTimer = null;
    let stallTimer = null;
    let healthLost = false;
    let lastPartActivity = performance.now();
    const markPartActivity = () => {
      lastPartActivity = performance.now();
    };
    try {
      await reserveReady;
      const liveReserveId = getReserveId();
      const liveReserveToken = getReserveToken();
      const meta = {
        filename: item.filename,
        mimetype: item.mimeType || "application/octet-stream",
        ttl: String(item.ttlHours),
        file_size: String(file.size),
        session_id: sessionId,
        part_index: String(partIndex),
        total_parts: String(totalParts)
      };
      if (item.customHost)
        meta.host = item.customHost;
      if (liveReserveId) {
        meta.reserve_id = liveReserveId;
        if (liveReserveToken)
          meta.delete_token = liveReserveToken;
      }
      meta.upload_mode = item.uploadMode;
      const metadata = encodeTusMeta(meta);
      const created = await createTusSession(`${UPLOAD_URL}/api/tus`, {
        method: "POST",
        headers: {
          "Upload-Length": String(partFile.size),
          "Upload-Metadata": metadata,
          "Tus-Resumable": "1.0.0"
        },
        signal
      });
      if (created.res && created.res.status === 400 && liveReserveId) {
        await clearReserve?.();
        throw new Error("Upload reservation expired");
      }
      if (created.res && created.res.status === 413) {
        let body = "";
        try { body = await created.res.text(); } catch {}
        const err = new Error("File exceeds the maximum allowed size");
        err.status = 413;
        err.body = body;
        err.nonRetryable = true;
        throw err;
      }
      if (created.completing) {
        hooks.onPartState?.({ offset: partFile.size, length: partFile.size, done: true });
        return { status: 202 };
      }
      if (created.alreadyExists)
        throw new Error("TUS part already exists without a resume location");
      let uploadUrl;
      let resumeOffset = 0;
      if (created.existing) {
        uploadUrl = `${UPLOAD_URL}${created.existing.location}`;
        resumeOffset = Math.min(partFile.size, created.existing.offset);
        const tusIdMatch = created.existing.location.match(/\/api\/tus\/(.+)$/);
        if (tusIdMatch) {
          partTusId = tusIdMatch[1];
          controls.onTusCreate(partTusId, { kind: "part", partIndex });
        }
      } else {
        if (!created.res.ok)
          throw new Error(`TUS create failed: ${created.res.status}`);
        const location = created.res.headers.get("Location");
        if (!location)
          throw new Error("No TUS location");
        uploadUrl = `${UPLOAD_URL}${location}`;
        const tusIdMatch = location.match(/\/api\/tus\/(.+)$/);
        if (tusIdMatch) {
          partTusId = tusIdMatch[1];
          controls.onTusCreate(partTusId, { kind: "part", partIndex });
        }
      }
      if (resumeOffset > 0) {
        hooks.onWire?.(resumeOffset);
        hooks.onAcked?.(resumeOffset);
      }
      if (safe && partTusId) {
        hooks.onPartState?.({
          id: partTusId,
          offset: resumeOffset,
          length: partFile.size,
          done: false
        });
        healthTimer = setInterval(async () => {
          const health = await tusHealth(partTusId, partSignal);
          if (!health)
            return;
          if (health.lost) {
            healthLost = true;
            clearInterval(healthTimer);
            // A lost session cannot make progress. Abort the current XHR so a
            // pending chunk does not sit forever while the health timer fires.
            try {
              partCtrl.abort();
            } catch {}
            return;
          }
          if (healthStorageReady(health) && Number(health.length) >= partFile.size) {
            hooks.onPartState?.({
              id: partTusId,
              offset: partFile.size,
              length: partFile.size,
              done: false
            });
          }
        }, SAFE_HEALTH_MS);
      }
      const patchChunk = (body, chunkOffset, rawSize) => new Promise((resolve, reject) => {
        let last = 0;
        let idleTimer = null;
        let idleFired = false;
        const finalizingChunk = chunkOffset + rawSize >= partFile.size;
        const idleMs = finalizingChunk ? DIRECT_COMPLETE_TIMEOUT_MS : 30000;
        const armIdle = () => {
          clearTimeout(idleTimer);
          idleTimer = setTimeout(() => {
            idleFired = true;
            try {
              x.abort();
            } catch {}
          }, idleMs);
        };
        const attempt = (tries) => {
          markPartActivity();
          const x = new XMLHttpRequest;
          x.open("PATCH", uploadUrl, true);
          x.setRequestHeader("Content-Type", "application/offset+octet-stream");
          x.setRequestHeader("Upload-Offset", String(chunkOffset));
          x.setRequestHeader("Tus-Resumable", "1.0.0");
          if (useGzip || !probeDone)
            x.setRequestHeader("X-File-Encoding", "gzip");
          const onAbort = () => x.abort();
          partSignal.addEventListener("abort", onAbort);
          const cleanup = () => {
            clearTimeout(idleTimer);
            partSignal.removeEventListener("abort", onAbort);
          };
          const discoverOffset = async () => {
            if (safe && partTusId) {
              const health = await tusHealth(partTusId, partSignal);
              if (health?.lost)
                return null;
              const fromHealth = healthOffset(health);
              if (fromHealth !== null)
                return fromHealth;
            }
            try {
              const res = await fetchWithTimeout(uploadUrl, {
                method: "GET",
                headers: { "Tus-Resumable": "1.0.0" },
                signal: partSignal
              });
              if (!res.ok)
                return null;
              const off = Number(res.headers.get("Upload-Offset"));
              return Number.isFinite(off) ? off : null;
            } catch {
              return null;
            }
          };
          // Discovery uses health + HEAD/GET; all are timeout-bounded, but a
          // hung proxy can still leave the promise pending. Never let that
          // promise hold the whole part hostage.
          const discoverOffsetBounded = async (ms = 20000) => {
            let timer = null;
            try {
              return await Promise.race([
                discoverOffset(),
                new Promise((resolve) => {
                  timer = setTimeout(() => resolve(null), ms);
                })
              ]);
            } catch {
              return null;
            } finally {
              if (timer)
                clearTimeout(timer);
            }
          };
          const topUp = () => {
            if (body.size > last) {
              hooks.onWire(body.size - last);
              last = body.size;
            }
          };
          x.upload.onprogress = (ev) => {
            armIdle();
            markPartActivity();
            if (ev.lengthComputable && ev.loaded > last) {
              hooks.onWire(ev.loaded - last);
              last = ev.loaded;
            }
          };
          const retry = () => {
            cleanup();
            if (tries < 3 && !partSignal.aborted) {
              setTimeout(() => attempt(tries + 1), 500 * 2 ** tries + Math.random() * 250);
            } else {
              reject(new Error(`TUS patch failed: ${x.status || "network"}`));
            }
          };
          x.onload = () => {
            topUp();
            cleanup();
            if (x.status === 429 && tries < 6 && !partSignal.aborted) {
              let waitMs = 1000;
              try {
                const raw = x.getResponseHeader("Retry-After") || x.getResponseHeader("x-ratelimit-after");
                if (raw) {
                  const secs = Number(String(raw).split(",")[0].trim());
                  if (Number.isFinite(secs) && secs >= 0)
                    waitMs = Math.min(secs * 1000, 60000);
                }
              } catch {}
              setTimeout(() => attempt(tries + 1), waitMs + Math.random() * 250);
              return;
            }
            const transient = x.status === 0 || x.status === 408 || x.status >= 500;
            // A 409 means the server offset moved under us; adopt it if it is ahead.
            if (x.status === 409 && !partSignal.aborted) {
              discoverOffsetBounded().then((serverOff) => {
                if (partSignal.aborted) {
                  reject(new Error("Upload cancelled"));
                  return;
                }
                if (serverOff !== null && serverOff > chunkOffset) {
                  resolve({ status: 204, newOffset: serverOff, text: "" });
                } else if (tries < 3) {
                  setTimeout(() => attempt(tries + 1), (serverOff === null ? 500 : 150) * 2 ** tries + Math.random() * 150);
                } else {
                  reject(new Error(`TUS patch failed: 409 at offset ${chunkOffset}`));
                }
              });
              return;
            }
            if (transient && tries < 3) {
              if (!partSignal.aborted) {
                setTimeout(() => attempt(tries + 1), 500 * 2 ** tries + Math.random() * 250);
                return;
              }
            }
            resolve({
              status: x.status,
              newOffset: Number(x.getResponseHeader("Upload-Offset")) || 0,
              text: x.responseText || ""
            });
          };
          x.onerror = retry;
          x.ontimeout = retry;
          x.onabort = () => {
            cleanup();
            if (idleFired && tries < 6 && !partSignal.aborted) {
              setTimeout(() => attempt(tries + 1), 1000);
              return;
            }
            reject(new Error(signal.aborted ? "Upload cancelled" : "chunk dropped"));
          };
          armIdle();
          x.send(body);
        };
        attempt(0);
      });
      const partMaxChunk = tusPartMaxChunk(netTier, partFile.size);
      let chunkSize = initialTusChunk(netTier, hintBps, partMaxChunk);
      hooks.onChunk?.(chunkSize);
      let adaptBytes = 0;
      let adaptSince = performance.now();
      let ackedOffset = resumeOffset;
      const noteAcked = (bytes) => {
        markPartActivity();
        hooks.onAcked(bytes);
        ackedOffset += bytes;
        hooks.onPartOffset?.(ackedOffset);
        adaptBytes += bytes;
        const dt = (performance.now() - adaptSince) / 1000;
        if (dt >= 1 && adaptBytes > 0) {
          const rate = adaptBytes / dt;
          chunkSize = tusChunkForRate(rate, partMaxChunk);
          hooks.onChunk?.(chunkSize);
          adaptBytes = 0;
          adaptSince = performance.now();
        }
      };
      let offset = resumeOffset;
      // A part that stops reporting progress must never leave the UI at 99.4%.
      // Final ack/finalize waits keep their own, longer idle timeout.
      const stallLimitMs = safe ? 60000 : 90000;
      stallTimer = setInterval(() => {
        if (signal.aborted || healthLost || offset >= partFile.size)
          return;
        if (performance.now() - lastPartActivity > stallLimitMs) {
          healthLost = true;
          try {
            partCtrl.abort();
          } catch {}
        }
      }, 5000);
      while (offset < partFile.size || inflight.size > 0) {
        if (signal.aborted)
          throw new Error("Upload cancelled");
        if (healthLost)
          throw new Error("TUS part session lost");
        // Safe mode trades pipelining for determinism: out-of-order chunks are
        // legal for TUS but a 409/discovery detour is exactly where a stalled
        // part can strand an otherwise complete upload.
        const windowSize = safe ? 1 : tusPipelineWindow(probeDone);
        while (inflight.size < windowSize && offset < partFile.size) {
          await hooks.beforeChunk?.();
          const at = offset;
          const chunkEnd = Math.min(at + chunkSize, partFile.size);
          const chunk = partFile.slice(at, chunkEnd);
          if (probeShared.done && !probeDone) {
            probeDone = true;
            useGzip = probeShared.use;
          }
          let wireSize = chunk.size;
          hooks.onDispatch?.(chunk.size);
          const bodyP = useGzip || !probeDone ? gzipBlob(chunk) : Promise.resolve(chunk);
          const p = bodyP.then((b) => {
            wireSize = b.size;
            return patchChunk(b, at, chunk.size);
          });
          inflight.set(at, { p, rawSize: chunk.size, wireSize });
          offset = chunkEnd;
        }
        const head = inflight.entries().next();
        if (head.done)
          break;
        const [headOffset, slot] = head.value;
        let r;
        try {
          r = await slot.p;
        } finally {
          inflight.delete(headOffset);
        }
        if (r.status === 204) {
          if (!probeDone) {
            probeDone = true;
            useGzip = slot.wireSize <= slot.rawSize * 0.9;
            probeShared.done = true;
            probeShared.use = useGzip;
            hooks.onGzip?.(useGzip);
          }
          noteAcked(slot.rawSize);
        } else if (r.status >= 200 && r.status < 300) {
          noteAcked(slot.rawSize);
          const pending = [...inflight.values()];
          inflight.clear();
          await Promise.allSettled(pending.map((s) => s.p));
          let data;
          try {
            data = JSON.parse(r.text);
          } catch {}
          hooks.onPartState?.({
            id: partTusId,
            offset: partFile.size,
            length: partFile.size,
            done: true
          });
          return { status: 200, data };
        } else {
          throw new Error(`TUS patch failed: ${r.status}`);
        }
      }
      if (healthLost)
        throw new Error("TUS part session lost");
      await reserveReady;
      const finalReserveId = getReserveId();
      const finalRes = await fetchWithRetry(uploadUrl, {
        method: "PATCH",
        headers: {
          "Content-Type": "application/offset+octet-stream",
          "Upload-Offset": String(offset),
          "Tus-Resumable": "1.0.0",
          ...finalReserveId ? { "X-Reserve-Id": finalReserveId } : {}
        },
        body: new Blob([]),
        signal
      }, 3, 1000, DIRECT_COMPLETE_TIMEOUT_MS);
      if (finalRes.ok) {
        const data = await finalRes.json();
        hooks.onPartState?.({
          id: partTusId,
          offset: partFile.size,
          length: partFile.size,
          done: true
        });
        return { status: 200, data };
      }
      if (finalRes.status === 404 && safe)
        throw new Error("TUS part session lost during finalize");
      return { status: finalRes.status };
    } finally {
      if (healthTimer)
        clearInterval(healthTimer);
      if (stallTimer)
        clearInterval(stallTimer);
      signal.removeEventListener("abort", relayCancel);
      partCtrl.abort();
      for (const s of inflight.values())
        s.p.catch(() => {});
    }
  };
  let lastError;
  const maxSessionTries = safe ? 5 : 3;
  // Each retry starts a fresh TUS session: a half-written session's offset cannot be trusted.
  for (let attemptNo = 0;attemptNo < maxSessionTries; attemptNo++) {
    try {
      return await runSession();
    } catch (err) {
      // Only the outer signal means the user cancelled. A health/stall watchdog
      // aborts the part-local controller and must still be retried.
      if (signal.aborted) {
        throw err;
      }
      lastError = err;
      console.warn(`TUS part ${partIndex} attempt ${attemptNo + 1} failed (${err?.message}); retrying with fresh session`);
      hooks.onReset();
      await new Promise((r) => setTimeout(r, 500 * 2 ** attemptNo + Math.random() * 250));
    }
  }
  throw lastError;
}

/**
 * A safe upload that fails before any bytes reach the storage host can be
 * blocked by the edge/CORS path while the same-origin upload path still
 * works. Retry once through the resumable path instead of parking the item
 * as "interrupted"; terminal responses (size/policy/auth) are not retried.
 */
function fallbackToTus(item, file, controls, options = {}) {
  if (!item.safeUpload || item.password || item.tusFallbackStarted)
    return false;
  const status = Number(options.status) || 0;
  if (options.nonRetryable || status === 401 || status === 403 || status === 413 || status === 422)
    return false;
  const abandonId = item.reserveCleanupId || "";
  const abandonToken = item.reserveCleanupToken || "";
  if (abandonId && abandonToken) {
    try {
      fetch(`/file/${encodeURIComponent(abandonId)}`, {
        method: "DELETE",
        headers: { "X-Delete-Token": abandonToken },
        keepalive: true
      }).catch(() => {});
    } catch {}
  }
  const next = {
    ...item,
    method: "tus",
    tusFallbackStarted: true,
    tusSessionId: "",
    tusOffset: 0,
    tusParts: undefined,
    numParts: undefined,
    progress: 0,
    reserveId: "",
    reserveUrl: "",
    reserveRawUrl: "",
    reserveDownloadUrl: "",
    reserveDeleteToken: "",
    reserveCleanupId: "",
    reserveCleanupToken: "",
    serverId: ""
  };
  try {
    controls?.update?.({
      id: item.id,
      method: "tus",
      state: "queued",
      progress: 0,
      errorCode: 0,
      errorMessage: "",
      tusFallbackStarted: true,
      reserveId: "",
      reserveUrl: "",
      reserveRawUrl: "",
      reserveDownloadUrl: "",
      reserveDeleteToken: "",
      reserveCleanupId: "",
      reserveCleanupToken: "",
      serverId: ""
    });
  } catch {}
  try {
    const handle = startTusUpload(next, file, controls);
    controls?.onHandle?.(handle);
    return true;
  } catch {
    return false;
  }
}

function startTusUpload(item, file, controls) {
  const { update } = controls;
  const controller = new AbortController;
  const signal = controller.signal;
  const run = (async () => {
    await ensureUploadSession();
    const sessionId = item.tusSessionId || generateId();
    const probeState = { done: false, use: false };
    let curGzip = null;
    const tier = detectNetTier();
    let hintBps = 0;
    try {
      const stored = Number(localStorage.getItem(LAST_SPEED_KEY));
      if (Number.isFinite(stored) && stored > 0)
        hintBps = stored;
      else {
        const conn = navigator.connection;
        if (conn?.downlink)
          hintBps = conn.downlink * 1e6 / 8;
      }
    } catch {}
    const fixedDefaults = !tweakEngineEnabled();
    const safe = !!item.safeUpload;
    const maxPartRuns = safe ? MAX_PART_RUNS + 3 : MAX_PART_RUNS;
    const partsSnapshot = item.tusParts && typeof item.tusParts === "object" ? { ...item.tusParts } : {};
    let lastPartsSave = 0;
    const savePart = (index, patch, force) => {
      const key = String(index);
      partsSnapshot[key] = { ...(partsSnapshot[key] || {}), ...patch };
      const now = Date.now();
      if (!force && now - lastPartsSave < 1500)
        return;
      lastPartsSave = now;
      update({ id: item.id, tusParts: { ...partsSnapshot } });
    };
    const wantedStreams = fixedDefaults ? PARALLEL_STREAMS : streamsForRate(hintBps || TIER_DEFAULT_BPS[tier]);
    const savedParts = Number.isInteger(item.numParts) && item.numParts > 0 ? item.numParts : 0;
    const numParts = savedParts
      ? Math.max(1, Math.min(TUS_MAX_PARTS, savedParts))
      : tusPartCount(file.size);
    let targetWorkers = Math.min(wantedStreams, numParts);
    const uploadStart = performance.now();
    const PROGRESS_LEAD_BYTES = 16 * 1024 * 1024;
    const resumeProgress = Math.max(0, Math.min(99.4, Number(item.progress) || 0));
    const progress = new LiveProgress((pct) => {
      update({ id: item.id, progress: Math.min(pct, 99.4) });
    }, { maxProjectAhead: 4 * 1024 * 1024 });
    progress.begin(file.size);
    const partSent = new Array(numParts).fill(0);
    const partAcked = new Array(numParts).fill(0);
    let learnedAcked = 0;
    const sum = (a) => a.reduce((x, y) => x + y, 0);
    const refreshTotal = () => {
      if (curGzip !== true)
        return;
      const ackedSum = sum(partAcked);
      const ratio = ackedSum > 0 ? sum(partSent) / ackedSum : 1;
      progress.setTotal(Math.min(file.size, Math.max(sum(partSent), Math.round(file.size * ratio))));
    };
    update({
      id: item.id,
      state: "uploading",
      progress: resumeProgress,
      tusSessionId: sessionId,
      numParts
    });
    let reserveId = item.reserveId || "";
    let reserveUrl = item.reserveUrl || "";
    let reserveRawUrl = item.reserveRawUrl || "";
    let reserveDownloadUrl = item.reserveDownloadUrl || "";
    let reserveDeleteToken = item.reserveDeleteToken || "";
    let reserveCleared = false;
    const clearReserve = async () => {
      if (!reserveId || reserveCleared)
        return;
      reserveCleared = true;
      reserveId = "";
      reserveUrl = "";
      reserveRawUrl = "";
      reserveDownloadUrl = "";
      reserveDeleteToken = "";
      update({
        id: item.id,
        reserveId: "",
        reserveUrl: "",
        reserveRawUrl: "",
        reserveDownloadUrl: "",
        reserveDeleteToken: "",
        serverId: ""
      });
    };
    let reserveReady = Promise.resolve();
    if (item.quickLink && !reserveId) {
      reserveReady = (async () => {
        try {
          const reserve = await reserveQuickLink(item, signal);
          if (reserve) {
            reserveId = reserve.id;
            reserveUrl = reserve.url;
            reserveRawUrl = reserve.rawUrl;
            reserveDownloadUrl = reserve.downloadUrl;
            reserveDeleteToken = reserve.deleteToken;
            if (reserveUrl)
              update({
                id: item.id,
                reserveId,
                reserveUrl,
                reserveRawUrl,
                reserveDownloadUrl,
                reserveDeleteToken,
                serverId: reserveId
              });
          }
        } catch {}
      })();
    }
    const getReserveId = () => reserveId;
    const getReserveToken = () => reserveDeleteToken;
    const partTusIds = new Set([
      ...(Array.isArray(item.tusIds) ? item.tusIds : []),
      item.tusId
    ].filter((id) => typeof id === "string" && id));
    const partControls = {
      ...controls,
      onTusCreate: (tusId, info) => {
        if (tusId)
          partTusIds.add(tusId);
        controls.onTusCreate?.(tusId, info);
      }
    };
    const results = new Array(numParts);
    let cursor = 0;
    const runCounts = new Array(numParts).fill(0);
    const retryQueue = [];
    let activeWorkers = 0;
    let saturated = false;
    let ticksSinceAdd = 99;
    let lastWindowRate = 0;
    let lastAckAt = performance.now();
    let windowBytes = 0;
    let workerError;
    let curChunk = 0;
    let respawnTimer = null;
    let inflightEst = 0;
    let rateNow = 0;
    const paceGate = async () => {
      const cap = Math.max(24 * 1024 * 1024, Math.min(96 * 1024 * 1024, rateNow * 6));
      const gateStart = performance.now();
      while (!signal.aborted && inflightEst > cap) {
        await new Promise((r) => setTimeout(r, 200));
        if (performance.now() - gateStart > 60000 && performance.now() - lastAckAt > 60000) {
          inflightEst = 0;
          break;
        }
      }
    };
    const runWorker = async () => {
      activeWorkers++;
      try {
        for (;; ) {
          if (signal.aborted)
            throw new Error("Upload cancelled");
          if (activeWorkers > Math.max(1, targetWorkers))
            return;
          const i = retryQueue.length > 0 ? retryQueue.shift() : cursor < numParts ? cursor++ : undefined;
          if (i === undefined)
            return;
          runCounts[i]++;
          try {
            results[i] = await uploadTusPart(item, file, sessionId, i, numParts, signal, {
              onWire: (bytes) => {
                partSent[i] += bytes;
                progress.set(Math.min(sum(partSent), sum(partAcked) + PROGRESS_LEAD_BYTES));
              },
              onAcked: (bytes) => {
                partAcked[i] += bytes;
                windowBytes += bytes;
                learnedAcked += bytes;
                lastAckAt = performance.now();
                inflightEst = Math.max(0, inflightEst - bytes);
                refreshTotal();
                progress.set(sum(partAcked));
              },
              onReset: () => {
                partSent[i] = 0;
                partAcked[i] = 0;
                // A fresh session starts this part at zero. Reflect the lost
                // bytes instead of leaving the row frozen at 99.4%.
                inflightEst = 0;
                refreshTotal();
                progress.set(sum(partAcked));
                update({ id: item.id, tusOffset: sum(partAcked) });
              },
              onChunk: (size) => {
                curChunk = size;
              },
              onGzip: (on) => {
                curGzip = on;
                refreshTotal();
              },
              beforeChunk: paceGate,
              onDispatch: (bytes) => {
                inflightEst += bytes;
              },
              onPartState: (patch) => {
                savePart(i, patch, true);
              },
              onPartOffset: (offset) => {
                savePart(i, { offset }, false);
              },
              rateHint: () => rateNow
            }, reserveReady, getReserveId, getReserveToken, clearReserve, partControls, tier, probeState, safe, hintBps).catch((err) => {
              if (signal.aborted)
                return { status: 0 };
              throw err;
            });
          } catch (err) {
            if (signal.aborted)
              return;
            if (err?.nonRetryable) {
              workerError ??= err;
              return;
            }
            if (runCounts[i] < maxPartRuns) {
              retryQueue.push(i);
              scheduleRespawn();
            } else {
              workerError ??= err;
            }
          }
        }
      } finally {
        activeWorkers--;
        releaseStream();
      }
    };
    const workerPromises = [];
    const emitTuner = () => update({
      id: item.id,
      dbg: {
        w: activeWorkers,
        t: targetWorkers,
        sat: saturated,
        r: lastWindowRate,
        c: Math.min(cursor, numParts),
        n: numParts,
        k: curChunk,
        g: curGzip
      }
    });
    const spawnWorker = () => {
      // `tryAcquireStream` enforces the global budget; the tuner probes again later.
      if (!tryAcquireStream())
        return false;
      workerPromises.push(runWorker().catch((err) => {
        workerError ??= err;
      }));
      emitTuner();
      return true;
    };
    const scheduleRespawn = () => {
      if (respawnTimer !== null || signal.aborted)
        return;
      respawnTimer = setTimeout(() => {
        respawnTimer = null;
        if (signal.aborted)
          return;
        if (cursor < numParts || retryQueue.length > 0)
          spawnWorker();
      }, 800 + Math.random() * 400);
    };
    const initialWorkers = fixedDefaults ? targetWorkers : Math.max(1, Math.min(targetWorkers, numParts, INITIAL_WORKERS));
    for (let k = 0;k < initialWorkers; k++)
      spawnWorker();
    const PROBE_EVERY_TICKS = 10;
    const SHRINK_TICKS = 3;
    const WARMUP_TICKS = 2;
    let probeTicks = 0;
    let shrinkTicks = 0;
    let preTrialRate = 0;
    let evaluatingTrial = false;
    let rateEwma = 0;
    let baselineRate = 0;
    const recentRates = [];
    // Add a worker every 10 steady ticks if throughput rises 5%; sustained drops back off.
    const tuner = setInterval(() => {
      const rate = windowBytes * 1000 / TUNER_INTERVAL_MS;
      windowBytes = 0;
      rateEwma = rateEwma ? rateEwma * 0.6 + rate * 0.4 : rate;
      rateNow = rateEwma;
      if (fixedDefaults || signal.aborted) {
        lastWindowRate = rateEwma;
        emitTuner();
        return;
      }
      recentRates.push(rate);
      if (recentRates.length > 3)
        recentRates.shift();
      if (baselineRate === 0 && rateEwma > 0)
        baselineRate = rateEwma;
      if (ticksSinceAdd < WARMUP_TICKS) {
        ticksSinceAdd++;
        lastWindowRate = rateEwma;
        emitTuner();
        return;
      }
      const maxConc = Math.min(PARALLEL_STREAMS, numParts);
      const workLeft = cursor < numParts || retryQueue.length > 0;
      const steadyMin = recentRates.length >= 3 ? Math.min(...recentRates) : rateEwma;
      if (evaluatingTrial) {
        evaluatingTrial = false;
        probeTicks = 0;
        if (rateEwma >= preTrialRate * 1.05) {
          saturated = false;
          baselineRate = rateEwma;
        } else {
          saturated = true;
          targetWorkers = Math.max(1, activeWorkers - 1);
        }
        lastWindowRate = rateEwma;
        ticksSinceAdd++;
        emitTuner();
        return;
      }
      if (workLeft && activeWorkers < maxConc && baselineRate > 0 && steadyMin >= baselineRate * 0.9) {
        shrinkTicks = 0;
        if (spawnWorker()) {
          saturated = false;
          targetWorkers = activeWorkers + 1;
          ticksSinceAdd = 0;
          baselineRate = rateEwma;
        } else {
          saturated = true;
          probeTicks = 0;
        }
      } else if (baselineRate > 0 && rateEwma < baselineRate * 0.7 && activeWorkers > 1) {
        saturated = true;
        if (++shrinkTicks >= SHRINK_TICKS) {
          shrinkTicks = 0;
          targetWorkers = activeWorkers - 1;
          baselineRate = rateEwma;
        }
      } else {
        shrinkTicks = 0;
        if (workLeft && activeWorkers < maxConc && baselineRate > 0 && ++probeTicks >= PROBE_EVERY_TICKS) {
          probeTicks = 0;
          preTrialRate = rateEwma;
          evaluatingTrial = true;
          if (spawnWorker()) {
            targetWorkers = activeWorkers + 1;
            ticksSinceAdd = 0;
          } else {
            evaluatingTrial = false;
          }
        }
      }
      lastWindowRate = rateEwma;
      ticksSinceAdd++;
      emitTuner();
    }, TUNER_INTERVAL_MS);
    for (;; ) {
      const batch = workerPromises.slice();
      await Promise.all(batch);
      if (workerPromises.length <= batch.length)
        break;
    }
    if (respawnTimer !== null) {
      clearTimeout(respawnTimer);
      respawnTimer = null;
    }
    clearInterval(tuner);
    progress.destroy();
    if (workerError && !signal.aborted)
      throw workerError;
    const settled = results.filter((r) => !!r);
    const elapsedSec = (performance.now() - uploadStart) / 1000;
    if (elapsedSec > 1 && learnedAcked > 0) {
      try {
        localStorage.setItem(LAST_SPEED_KEY, String(learnedAcked / elapsedSec));
      } catch {}
    }
    const findReadyPart = async (ids, timeoutMs) => {
      const list = [...new Set(ids)].filter(Boolean).slice(0, 24);
      if (!list.length)
        return null;
      const deadline = performance.now() + timeoutMs;
      while (!signal.aborted && performance.now() < deadline) {
        for (const id of list) {
          try {
            const res = await fetchWithTimeout(publicFileInfo(id), { signal }, 8000);
            if (res.ok) {
              const info = await res.json();
              if (info?.status === "ready" && info.url)
                return info;
            }
          } catch {}
          if (signal.aborted)
            return null;
        }
        await new Promise((r) => setTimeout(r, 1200));
      }
      return null;
    };
    let merged = settled.find((r) => r.status === 200 && r.data?.url);
    if (!merged && reserveId && !signal.aborted) {
      update({ id: item.id, state: "finalizing" });
      const info = await waitForReservedFile(reserveId, signal);
      if (info) {
        merged = {
          status: 200,
          data: {
            ...info,
            delete_token: reserveDeleteToken || info.delete_token || ""
          }
        };
      }
    }
    if (!merged && !signal.aborted) {
      update({ id: item.id, state: "finalizing" });
      const info = await findReadyPart(partTusIds, 8000);
      if (info) {
        merged = {
          status: 200,
          data: {
            ...info,
            delete_token: reserveDeleteToken || info.delete_token || ""
          }
        };
      }
    }
    if (merged && "data" in merged && merged.data) {
      const data = merged.data;
      if (reserveUrl && !data.url)
        data.url = reserveUrl;
      if (reserveRawUrl && !data.raw_url)
        data.raw_url = reserveRawUrl;
      if (reserveDownloadUrl && !data.download_url)
        data.download_url = reserveDownloadUrl;
      if (reserveDeleteToken && !data.delete_token)
        data.delete_token = reserveDeleteToken;
      update({ id: item.id, state: "finalizing" });
      update({
        id: item.id,
        serverId: data.id || reserveId || "",
        url: data.url,
        rawUrl: data.raw_url || "",
        downloadUrl: data.download_url || "",
        deleteToken: data.delete_token || "",
        expiresAt: data.expires_at ? Number(data.expires_at) : Math.round(Date.now() / 1000) + item.ttlHours * 3600,
        protected: !!data.protected,
        state: "done",
        progress: 100
      });
      return;
    }
    if (item.resumeAttempt) {
      update({
        id: item.id,
        state: "paused",
        pausedAt: Date.now(),
        errorCode: 0,
        errorMessage: ""
      });
      return;
    }
    update({
      id: item.id,
      errorCode: E.UPLOAD_FAILED,
      errorMessage: "Upload finished but the server did not confirm the merge (part statuses: " + [...new Set(settled.map((r) => r && r.status))].join(",") + "). Check your files before retrying.",
      state: "error"
    });
  })().catch((err) => {
    if (signal.aborted) {
      update({ id: item.id, state: "cancelled" });
      return;
    }
    if (item.resumeAttempt) {
      update({
        id: item.id,
        state: "paused",
        pausedAt: Date.now(),
        errorCode: 0,
        errorMessage: ""
      });
      return;
    }
    update({
      id: item.id,
      ...uploadFailure("tus", item, err, { status: err?.status, body: err?.body }),
      state: "error"
    });
  });
  return {
    abort: () => controller.abort()
  };
}

export { startTusUpload, fallbackToTus };

/** Public API for JuiceboxTusParts. */
export class JuiceboxTusParts {
  static startTusUpload = startTusUpload;
  static fallbackToTus = fallbackToTus;
}

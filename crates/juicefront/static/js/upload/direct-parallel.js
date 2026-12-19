import { JuiceboxUploadConfig } from "./upload-config.js"
const { DIRECT_PART_TARGET, DIRECT_MAX_PART_BYTES, DIRECT_MAX_PARTS, DIRECT_PART_TIMEOUT_MS, DIRECT_MAX_WORKERS, DIRECT_PART_SOFT_SECS, DIRECT_PART_HARD_SECS, DIRECT_PARALLEL_RESERVE_URL, DIRECT_PARALLEL_COMPLETE_URL, DIRECT_COMPLETE_TIMEOUT_MS, TUNER_INTERVAL_MS, lastUploadBps, detectNetTier, gzipEligible, isKnownCompressed } = JuiceboxUploadConfig;
import { JuiceboxUploadTweaks } from "./upload-tweaks.js"
const { tweakEngineEnabled } = JuiceboxUploadTweaks;
import { JuiceboxApi } from "../core/api.js"
const { publicFileInfo } = JuiceboxApi;
import { JuiceboxUploadErrors } from "./upload-errors.js"
const { parseServerError, classifyFailure, isTerminalUploadStatus, E } = JuiceboxUploadErrors;
import { JuiceboxCommon } from "./common.js"
const { LiveProgress, uploadFailure, gzipBlob } = JuiceboxCommon;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession, fetchWithTimeout, xhrSendBytes, directPartHealth } = JuiceboxHttp;
import { JuiceboxTusParts } from "./tus-parts.js"
const { fallbackToTus } = JuiceboxTusParts;

/** Gzip only when the runtime supports it and the content is compressible. */
function gzipUploadCandidate(filename, mimeType) {
  return typeof CompressionStream !== "undefined" &&
    gzipEligible(filename, mimeType) &&
    !isKnownCompressed(filename, mimeType);
}

/**
 * Raw octet-stream POST of an already-gzipped blob. Progress arrives in wire
 * bytes, so it is scaled by the compression ratio and reported in raw bytes:
 * callers can keep accounting in file offsets. `X-File-Encoding` tells the
 * server the body is gzip.
 */
function sendGzipBytes(uploadUrl, wireBlob, rawSize, ticket, onRawBytes, runState, xhrRef, timeoutMs = 0) {
  return new Promise((resolve, reject) => {
    const request = new XMLHttpRequest;
    xhrRef.current = request;
    request.open("POST", uploadUrl, true);
    request.setRequestHeader("Authorization", `Bearer ${ticket}`);
    request.setRequestHeader("Content-Type", "application/octet-stream");
    request.setRequestHeader("X-File-Encoding", "gzip");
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
        onRawBytes(Math.min(rawSize, Math.round(ev.loaded * rawSize / ev.total)));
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
    request.send(wireBlob);
  });
}

// Part sizing floors: a part must not be so large that one worker spends the
// whole XHR timeout on it on a slow link.
const DIRECT_PART_TARGET_FLOOR = 4 * 1024 * 1024;
const DIRECT_VERY_SLOW_PART_TARGET = 2 * 1024 * 1024;

/** Network Information API downlink (Mbps) in bytes/sec; zero when unavailable. */
function downlinkBps() {
  try {
    if (typeof navigator === "undefined")
      return 0;
    const downlink = navigator.connection?.downlink;
    return typeof downlink === "number" && downlink > 0 ? downlink * 1e6 / 8 : 0;
  } catch {
    return 0;
  }
}

/** Best-known link rate: learned speed, then downlink, then a tier fallback. */
function estimateLinkBps() {
  const known = lastUploadBps();
  if (known > 0)
    return known;
  const downlink = downlinkBps();
  if (downlink > 0)
    return downlink;
  return detectNetTier() === "cellular" ? 256 * 1024 : 512 * 1024;
}

/** Seconds for one part at `bytes` with `workers` sharing `bps`; Infinity if unknown. */
function projectedPartSecs(bytes, bps, workers) {
  if (!(bytes > 0) || !(bps > 0) || !(workers > 0))
    return Infinity;
  const secs = bytes / (bps / workers);
  return Number.isFinite(secs) ? secs : Infinity;
}

/** Splits the file into server-assigned parts sent by a growing and shrinking pool. Returns `{ abort }`. */
function startDirectParallelUpload(item, file, controls) {
  const { update } = controls;
  const runState = { cancelled: false };
  const liveXhrs = new Set;
  let uploadedBytes = 0;
  const run = (async () => {
    await ensureUploadSession();
    const estimatedBps = estimateLinkBps();
    // On a slow link, shrink the part so one worker's part stays inside the
    // soft limit (and far from the 100 s XHR timeout). At >= ~1 Mbps the
    // 8 MiB target already fits, so it is left alone; the MAX_PARTS cap still
    // raises the target for huge files.
    const targetFloor = estimatedBps < 512 * 1024 ? DIRECT_VERY_SLOW_PART_TARGET : DIRECT_PART_TARGET_FLOOR;
    const preferredTarget = Math.min(
      DIRECT_PART_TARGET,
      Math.max(targetFloor, Math.floor(estimatedBps * DIRECT_PART_SOFT_SECS))
    );
    const partTarget = Math.min(
      DIRECT_MAX_PART_BYTES,
      Math.max(preferredTarget, Math.ceil(file.size / DIRECT_MAX_PARTS))
    );
    const numParts = Math.max(2, Math.min(DIRECT_MAX_PARTS, Math.ceil(file.size / partTarget)));
    const reserveRes = await fetchWithTimeout(DIRECT_PARALLEL_RESERVE_URL, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        filename: item.filename,
        mime_type: item.mimeType || "application/octet-stream",
        file_size: file.size,
        ttl_hours: Number(item.ttlHours),
        num_parts: numParts,
        host: item.customHost || undefined
      })
    });
    if (runState.cancelled)
      throw new Error("Upload cancelled");
    if (!reserveRes.ok) {
      // A 413/422 is not a split problem: the server rejected the file or the
      // request. TUS enforces the same retention cap (and, on a custom host,
      // the same edge request limit), so falling back would just hide the real
      // error and leave the row stuck at 0%.
      let body = "";
      try { body = await reserveRes.text(); } catch {}
      let code;
      let msg;
      try {
        const parsed = parseServerError(body);
        code = parsed.code || undefined;
        msg = parsed.message || undefined;
      } catch {}
      const failure = classifyFailure({
        phase: "reserve-parallel",
        status: reserveRes.status,
        statusText: reserveRes.statusText,
        body,
        code,
        message: msg,
        item
      });
      code = failure.errorCode;
      msg = failure.errorMessage;
      update({ id: item.id, errorCode: code, errorMessage: msg, state: "error" });
      return;
    }
    const reserve = await reserveRes.json();
    const ticket = reserve.ticket || "";
    const fileId = reserve.file_id || "";
    const shareUrl = reserve.url || "";
    const shareRawUrl = reserve.raw_url || "";
    const shareDownloadUrl = reserve.download_url || "";
    const parts = Array.isArray(reserve.parts) ? reserve.parts : [];
    const step = parts.length ? Math.ceil(file.size / parts.length) : 0;
    let splitOk = ticket && fileId && parts.length >= 2;
    let splitSum = 0;
    for (let i = 0; i < parts.length && splitOk; i++) {
      const p = parts[i];
      const want = Math.min(step, file.size - i * step);
      if (!p || p.part_size !== want || !p.part_id || !p.ticket || !p.upload_url)
        splitOk = false;
      else
        splitSum += p.part_size;
    }
    if (!splitOk || splitSum !== file.size) {
      const failure = classifyFailure({
        phase: "reserve-parallel",
        code: E.RESERVE_FAILED,
        message: "The reservation response did not contain a valid set of upload parts.",
        item
      });
      update({ id: item.id, errorCode: failure.errorCode, errorMessage: failure.errorMessage, state: "error" });
      return;
    }
    update({
      id: item.id,
      reserveCleanupId: fileId,
      reserveCleanupToken: reserve.delete_token || "",
      reserveUrl: shareUrl || "",
      reserveRawUrl: shareRawUrl,
      reserveDownloadUrl: shareDownloadUrl,
      serverId: fileId
    });
    update({ id: item.id, state: "uploading", progress: 0 });
    const loaded = new Array(parts.length).fill(0);
    let sentTotal = 0;
    let windowBytes = 0;
    const progress = new LiveProgress((pct) => {
      update({ id: item.id, progress: Math.min(pct, 99.4) });
    });
    progress.begin(file.size);
    const report = () => {
      const total = loaded.reduce((a, b) => a + b, 0);
      if (total > sentTotal) {
        windowBytes += total - sentTotal;
        sentTotal = total;
        uploadedBytes = total;
      }
      progress.set(total);
    };
    const maxWorkers = Math.min(parts.length, DIRECT_MAX_WORKERS);
    const fixedDefaults = !tweakEngineEnabled();
    let initialWorkers = 1;
    for (let n = 1; n <= maxWorkers; n++) {
      if (projectedPartSecs(step, estimatedBps, n) <= DIRECT_PART_SOFT_SECS)
        initialWorkers = n;
    }
    let workerCap = fixedDefaults ? maxWorkers : Math.min(maxWorkers, initialWorkers);
    let slowMode = false;
    let slowSuccesses = 0;
    const putPart = async (index) => {
      const p = parts[index];
      const blob = file.slice(index * step, Math.min((index + 1) * step, file.size));
      // Compress once per part: every retry re-sends the same bytes, so retry
      // progress does not depend on a fresh (or failed) compression.
      let wire = null;
      if (gzipUploadCandidate(item.filename, item.mimeType)) {
        try {
          const gz = await gzipBlob(blob);
          // Gzip overhead can make tiny parts larger; keep the smaller body.
          if (gz.size < blob.size)
            wire = gz;
        } catch {}
      }
      const noteProgress = (n) => {
        loaded[index] = Math.max(loaded[index], n);
        report();
      };
      const maxTries = 5;
      for (let attemptNum = 0; attemptNum < maxTries; attemptNum++) {
        if (runState.cancelled)
          throw new Error("Upload cancelled");
        const xhrRef = {};
        liveXhrs.add(xhrRef);
        try {
          const st = wire
            ? await sendGzipBytes(p.upload_url, wire, blob.size, p.ticket, noteProgress, runState, xhrRef, DIRECT_PART_TIMEOUT_MS)
            : await xhrSendBytes(p.upload_url, blob, p.ticket, noteProgress, runState, xhrRef, DIRECT_PART_TIMEOUT_MS);
          if (st.ok) {
            loaded[index] = p.part_size;
            report();
            if (slowMode)
              slowSuccesses++;
            return;
          }
          const partError = new Error(`part ${index} failed: ${st.status}`);
          partError.status = st.status;
          if (isTerminalUploadStatus(st.status))
            partError.nonRetryable = true;
          throw partError;
        } catch (err) {
          if (runState.cancelled)
            throw err;
          if (err?.nonRetryable)
            throw err;
          if (err?.code === "PART_TIMEOUT") {
            slowMode = true;
            slowSuccesses = 0;
            workerCap = 1;
          }
          const health = await directPartHealth(p.upload_url, p.part_id, p.part_size);
          if (health) {
            loaded[index] = p.part_size;
            report();
            if (slowMode)
              slowSuccesses++;
            return;
          }
          if (attemptNum === maxTries - 1)
            throw err;
          await new Promise((r) => setTimeout(r, 500 * Math.pow(2, Math.min(attemptNum, 3))));
        } finally {
          liveXhrs.delete(xhrRef);
        }
      }
    };
    let next = 0;
    let activeWorkers = 0;
    let failure = null;
    let rateEwma = 0;
    let bestRate = 0;
    const crew = [];
    const emitDbg = () => update({
      id: item.id,
      dbg: {
        w: activeWorkers,
        t: workerCap,
        sat: workerCap >= maxWorkers,
        r: Math.round(rateEwma),
        c: Math.min(next, parts.length),
        n: parts.length,
        k: partTarget,
        g: false
      }
    });
    const runWorker = async () => {
      activeWorkers++;
      try {
        for (;;) {
          if (failure || runState.cancelled)
            return;
          if (activeWorkers > workerCap)
            return;
          if (next >= parts.length)
            return;
          const i = next++;
          try {
            await putPart(i);
          } catch (err) {
            failure ??= err;
            return;
          }
        }
      } finally {
        activeWorkers--;
      }
    };
    const spawnWorker = () => {
      if (failure || runState.cancelled || next >= parts.length || activeWorkers >= workerCap)
        return false;
      crew.push(runWorker());
      emitDbg();
      return true;
    };
    const tuner = setInterval(() => {
      const rate = windowBytes * 1000 / TUNER_INTERVAL_MS;
      windowBytes = 0;
      rateEwma = rateEwma ? rateEwma * 0.6 + rate * 0.4 : rate;
      const previousBest = bestRate;
      const healthyRate = previousBest === 0 || rateEwma >= previousBest * 0.95;
      if (rateEwma > bestRate)
        bestRate = rateEwma;
      const perWorkerEta = activeWorkers > 0 && rateEwma > 0
        ? step / (rateEwma / activeWorkers)
        : Infinity;
      if (fixedDefaults || failure || runState.cancelled) {
        emitDbg();
        return;
      }
      if (slowMode) {
        // Two clean parts after a timeout prove the lower rate is stable; allow
        // a second worker only while the projected part time still fits.
        if (slowSuccesses >= 2 && workerCap < Math.min(2, maxWorkers) &&
            projectedPartSecs(step, rateEwma, 2) <= DIRECT_PART_SOFT_SECS) {
          workerCap = 2;
          slowSuccesses = 0;
          spawnWorker();
        }
        emitDbg();
        return;
      }
      if (rateEwma > 0) {
        if (workerCap < maxWorkers && next < parts.length && healthyRate && perWorkerEta <= DIRECT_PART_SOFT_SECS) {
          workerCap += 1;
          spawnWorker();
        } else if (workerCap > 1 && (rateEwma < previousBest * 0.7 || perWorkerEta > DIRECT_PART_HARD_SECS)) {
          workerCap -= 1;
        }
      }
      emitDbg();
    }, TUNER_INTERVAL_MS);
    for (let w = 0; w < workerCap; w++)
      spawnWorker();
    for (;; ) {
      const batch = crew.slice();
      await Promise.all(batch);
      if (crew.length <= batch.length)
        break;
    }
    clearInterval(tuner);
    progress.destroy();
    if (failure && !runState.cancelled)
      throw failure;
    if (runState.cancelled)
      throw new Error("Upload cancelled");
    update({ id: item.id, state: "finalizing" });
    const partIds = parts.map((p) => p.part_id);
    let data = null;
    for (let a = 0; a < 3 && !data; a++) {
      try {
        const completeRes = await fetchWithTimeout(DIRECT_PARALLEL_COMPLETE_URL, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ file_id: fileId, ticket, part_ids: partIds })
        }, DIRECT_COMPLETE_TIMEOUT_MS);
        if (runState.cancelled)
          throw new Error("Upload cancelled");
        if (completeRes.ok) {
          data = await completeRes.json();
          break;
        }
        if (completeRes.status === 409) {
          const info = await publicFileInfo(fileId);
          if (info.ok) {
            data = await info.json();
            break;
          }
        }
        let body = "";
        try { body = await completeRes.text(); } catch {}
        let code;
        let msg;
        try {
          const parsed = parseServerError(body);
          code = parsed.code || undefined;
          msg = parsed.message || undefined;
        } catch {}
        const failure = classifyFailure({
          phase: "direct-parallel-complete",
          status: completeRes.status,
          statusText: completeRes.statusText,
          body,
          code,
          message: msg,
          item
        });
        code = failure.errorCode;
        msg = failure.errorMessage;
        update({ id: item.id, errorCode: code, errorMessage: msg, state: "error" });
        return;
      } catch (err) {
        if (runState.cancelled)
          throw err;
        if (a === 2)
          throw err;
        await new Promise((r) => setTimeout(r, 1500));
      }
    }
    if (!data) {
      try {
        if (typeof console !== "undefined" && console.error)
          console.error("upload failed", { phase: "direct-parallel-complete", item: item.id, err: "missing completion data" });
      } catch {}
      update({
        id: item.id,
        errorCode: E.UPLOAD_FAILED,
        errorMessage: "The upload finished but the server did not return file details. Check your files before retrying.",
        state: "error"
      });
      return;
    }
    update({
      id: item.id,
      serverId: data.id || fileId,
      url: data.url || shareUrl,
      rawUrl: data.raw_url || shareRawUrl,
      downloadUrl: data.download_url || shareDownloadUrl,
      deleteToken: data.delete_token || "",
      expiresAt: data.expires_at ? Number(data.expires_at) : Math.round(Date.now() / 1000) + item.ttlHours * 3600,
      protected: !!data.protected,
      state: "done",
      progress: 100
    });
  })().catch((err) => {
    const failure = uploadFailure("direct-parallel", item, err, { status: err?.status });
    if (!runState.cancelled && uploadedBytes === 0 && !err?.nonRetryable &&
        fallbackToTus(item, file, controls, { status: err?.status, nonRetryable: err?.nonRetryable }))
      return;
    update({
      id: item.id,
      state: runState.cancelled ? "cancelled" : "error",
      errorCode: runState.cancelled ? undefined : failure.errorCode,
      errorMessage: failure.errorMessage
    });
  });
  return {
    abort: () => {
      runState.cancelled = true;
      liveXhrs.forEach((r) => {
        try {
          r.current?.abort();
        } catch {}
      });
    }
  };
}

export { startDirectParallelUpload, gzipUploadCandidate, sendGzipBytes };

/** Public API for JuiceboxDirectParallel. */
export class JuiceboxDirectParallel {
  static startDirectParallelUpload = startDirectParallelUpload;
}

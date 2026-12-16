import { JuiceboxUploadConfig } from "./upload-config.js"
const { DIRECT_PART_TARGET, DIRECT_MAX_PART_BYTES, DIRECT_MAX_PARTS, DIRECT_PART_TIMEOUT_MS, DIRECT_MAX_WORKERS, DIRECT_PART_SOFT_SECS, DIRECT_PART_HARD_SECS, DIRECT_PARALLEL_RESERVE_URL, DIRECT_PARALLEL_COMPLETE_URL, DIRECT_COMPLETE_TIMEOUT_MS, TUNER_INTERVAL_MS, lastUploadBps, detectNetTier } = JuiceboxUploadConfig;
import { JuiceboxUploadTweaks } from "./upload-tweaks.js"
const { tweakEngineEnabled } = JuiceboxUploadTweaks;
import { JuiceboxApi } from "../core/api.js"
const { publicFileInfo } = JuiceboxApi;
import { JuiceboxUploadErrors } from "./upload-errors.js"
const { parseServerError, classifyFailure, E } = JuiceboxUploadErrors;
import { JuiceboxCommon } from "./common.js"
const { LiveProgress, uploadFailure } = JuiceboxCommon;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession, fetchWithTimeout, xhrSendBytes, directPartHealth } = JuiceboxHttp;
import { JuiceboxTusParts } from "./tus-parts.js"
const { fallbackToTus } = JuiceboxTusParts;

/** Splits the file into server-assigned parts sent by a growing and shrinking pool. Returns `{ abort }`. */
function startDirectParallelUpload(item, file, controls) {
  const { update } = controls;
  const runState = { cancelled: false };
  const safe = !!item.safeUpload;
  const liveXhrs = new Set;
  let uploadedBytes = 0;
  const run = (async () => {
    await ensureUploadSession();
    const partTarget = Math.min(
      DIRECT_MAX_PART_BYTES,
      Math.max(DIRECT_PART_TARGET, Math.ceil(file.size / DIRECT_MAX_PARTS))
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
    const knownBps = lastUploadBps();
    const fallbackBps = detectNetTier() === "cellular" ? 256 * 1024 : 512 * 1024;
    const estimatedBps = knownBps > 0 ? knownBps : fallbackBps;
    let initialWorkers = 1;
    for (let n = 1; n <= maxWorkers; n++) {
      if (step / (estimatedBps / n) <= DIRECT_PART_SOFT_SECS)
        initialWorkers = n;
    }
    let workerCap = fixedDefaults ? maxWorkers : Math.min(maxWorkers, initialWorkers);
    let slowMode = false;
    const putPart = async (index) => {
      const p = parts[index];
      const blob = file.slice(index * step, Math.min((index + 1) * step, file.size));
      const maxTries = safe ? 5 : 3;
      for (let attemptNum = 0; attemptNum < maxTries; attemptNum++) {
        if (runState.cancelled)
          throw new Error("Upload cancelled");
        const xhrRef = {};
        liveXhrs.add(xhrRef);
        try {
          const st = await xhrSendBytes(p.upload_url, blob, p.ticket, (n) => {
            loaded[index] = n;
            report();
          }, runState, xhrRef, DIRECT_PART_TIMEOUT_MS);
          if (st.ok || (safe && st.status === 409)) {
            loaded[index] = p.part_size;
            report();
            return;
          }
          throw new Error(`part ${index} failed: ${st.status}`);
        } catch (err) {
          if (runState.cancelled)
            throw err;
          if (err?.code === "PART_TIMEOUT") {
            slowMode = true;
            workerCap = 1;
          }
          const health = safe ? await directPartHealth(p.upload_url, p.part_id, p.part_size) : null;
          if (health) {
            loaded[index] = p.part_size;
            report();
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
      if (fixedDefaults || failure || runState.cancelled || slowMode) {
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
        if (safe && completeRes.status === 409) {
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
    const failure = uploadFailure("direct-parallel", item, err);
    if (!runState.cancelled && uploadedBytes === 0 && fallbackToTus(item, file, controls))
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

export { startDirectParallelUpload };

/** Public API for JuiceboxDirectParallel. */
export class JuiceboxDirectParallel {
  static startDirectParallelUpload = startDirectParallelUpload;
}

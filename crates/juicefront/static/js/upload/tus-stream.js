import { JuiceboxUploadConfig } from "./upload-config.js"
const { UPLOAD_URL, STREAM_START_CHUNK, STREAM_MIN_CHUNK, STREAM_MAX_CHUNK, STREAM_TARGET_SECS, REMOTE_STREAM_MAX_BYTES, DIRECT_COMPLETE_TIMEOUT_MS, lastUploadBps, gzipEligible, isKnownCompressed } = JuiceboxUploadConfig;
import { JuiceboxTus } from "./tus.js"
const { encodeTusMeta } = JuiceboxTus;
import { JuiceboxApi } from "../core/api.js"
const { publicFileInfo } = JuiceboxApi;
import { JuiceboxCommon } from "./common.js"
const { LiveProgress, uploadFailure, codedError, httpFailure, gzipBlob } = JuiceboxCommon;
import { JuiceboxUploadErrors } from "./upload-errors.js"
const { isResumableError, isTerminalUploadStatus } = JuiceboxUploadErrors;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession, fetchWithTimeout, reserveQuickLink, waitForReservedFile, createTusSession } = JuiceboxHttp;

// Consecutive PATCH failures tolerated before a stream upload gives up.
const STREAM_MAX_FAILURES = 5;
const STREAM_RETRY_DELAY_MS = 600;
// Match the edge's ~125 s proxy cutoff; a PATCH must never be the thing that
// waits for Cloudflare to kill the connection.
const STREAM_PATCH_TIMEOUT_MS = 110 * 1000;
// A chunk should never occupy the socket for longer than this at the measured
// rate, even if the size target says otherwise.
const STREAM_AIRTIME_SECS = 90;

function startTusStreamUpload(item, file, controls) {
  const { update } = controls;
  const controller = new AbortController;
  const signal = controller.signal;
  let tusId = item.tusId || "";

  (async () => {
    await ensureUploadSession();
    const resumeProgress = Math.max(0, Math.min(99.4, Number(item.progress) || 0));
    update({ id: item.id, state: "uploading", progress: resumeProgress });

    const probeOffset = async (url) => {
      try {
        const res = await fetchWithTimeout(url, {
          method: "GET",
          headers: { "Tus-Resumable": "1.0.0" },
          signal
        });
        if (!res.ok)
          return null;
        const off = Number(res.headers.get("Upload-Offset"));
        return Number.isFinite(off) ? Math.max(0, off) : null;
      } catch {
        return null;
      }
    };

    let reserveId = item.reserveId || "";
    let reserveUrl = item.reserveUrl || "";
    let reserveRawUrl = item.reserveRawUrl || "";
    let reserveDownloadUrl = item.reserveDownloadUrl || "";
    let reserveDeleteToken = item.reserveDeleteToken || "";
    if (item.quickLink && !reserveId) {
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
              reserveCleanupId: reserveId,
              reserveCleanupToken: reserveDeleteToken,
              serverId: reserveId
            });
        }
      } catch {}
    }

    const meta = {
      filename: item.filename,
      mimetype: item.mimeType || "application/octet-stream",
      ttl: String(item.ttlHours),
      file_size: String(file.size)
    };
    if (item.customHost)
      meta.host = item.customHost;
    if (item.uploadMode)
      meta.upload_mode = item.uploadMode;

    let uploadUrl = "";
    let offset = 0;
    let serverLost = false;
    const createStreamSession = async (withReserve) => {
      const createMeta = { ...meta };
      if (withReserve && reserveId) {
        createMeta.reserve_id = reserveId;
        if (reserveDeleteToken)
          createMeta.delete_token = reserveDeleteToken;
      }
      return createTusSession(`${UPLOAD_URL}/api/tus`, {
        method: "POST",
        headers: {
          "Upload-Length": String(file.size),
          "Upload-Metadata": encodeTusMeta(createMeta),
          "Tus-Resumable": "1.0.0"
        },
        signal
      });
    };
    const adoptSession = async (withReserve) => {
      let created = await createStreamSession(withReserve);
      if (!created.res?.ok && created.res?.status === 400 && reserveId) {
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
        created = await createStreamSession(false);
      }
      if (created.completing || created.alreadyExists)
        throw codedError("The upload session was rejected by the server. Please retry.", E.SESSION_REJECTED);
      if (!created.res?.ok) {
        const failedRes = created.res;
        const failedBody = failedRes ? await failedRes.text().catch(() => "") : "";
        throw httpFailure(failedRes?.status ?? 0, failedBody, E.TUS_CREATE_FAILED);
      }
      const location = created.res.headers.get("Location");
      if (!location)
        throw codedError("The server did not return a resumable upload location.", E.TUS_CREATE_FAILED);
      uploadUrl = `${UPLOAD_URL}${location}`;
      const idMatch = location.match(/\/api\/tus\/(.+)$/);
      if (idMatch) {
        tusId = idMatch[1];
        controls.onTusCreate?.(tusId, { kind: "stream" });
      }
    };
    if (item.tusId) {
      const candidate = `${UPLOAD_URL}/api/tus/${encodeURIComponent(item.tusId)}`;
      const existingOffset = await probeOffset(candidate);
      if (existingOffset !== null) {
        uploadUrl = candidate;
        tusId = item.tusId;
        offset = Math.min(existingOffset, file.size);
        controls.onTusCreate?.(tusId, { kind: "stream" });
      }
    }

    if (!uploadUrl)
      await adoptSession(!!reserveId);

    const progress = new LiveProgress((pct) => {
      update({ id: item.id, progress: Math.min(pct, 99.4) });
    });
    progress.begin(file.size);
    if (offset > 0)
      progress.set(offset);
    update({ id: item.id, tusOffset: offset });

    const headersFor = (offset) => ({
      "Content-Type": "application/offset+octet-stream",
      "Upload-Offset": String(offset),
      "Tus-Resumable": "1.0.0",
      ...reserveId ? { "X-Reserve-Id": reserveId } : {},
      ...reserveId && reserveDeleteToken ? { "X-Delete-Token": reserveDeleteToken } : {}
    });

    const discoverOffset = async () => {
      return probeOffset(uploadUrl);
    };

    const patch = (start, end, timeoutMs, body, gzipped) => new Promise((resolve, reject) => {
      const x = new XMLHttpRequest;
      x.open("PATCH", uploadUrl, true);
      const headers = headersFor(start);
      if (gzipped)
        headers["X-File-Encoding"] = "gzip";
      for (const name of Object.keys(headers))
        x.setRequestHeader(name, headers[name]);
      if (timeoutMs)
        x.timeout = timeoutMs;
      let last = 0;
      x.upload.onprogress = (ev) => {
        if (!ev.lengthComputable || ev.loaded <= last)
          return;
        last = ev.loaded;
        progress.set(Math.min(start + ev.loaded, file.size));
      };
      const onAbort = () => x.abort();
      signal.addEventListener("abort", onAbort, { once: true });
      const cleanup = () => signal.removeEventListener("abort", onAbort);
      x.onload = () => {
        cleanup();
        const offset = Number(x.getResponseHeader("Upload-Offset"));
        resolve({
          status: x.status,
          text: x.responseText || "",
          offset: Number.isFinite(offset) ? offset : 0
        });
      };
      x.onerror = () => {
        cleanup();
        reject(new Error("network"));
      };
      x.ontimeout = () => {
        cleanup();
        reject(new Error("timeout"));
      };
      x.onabort = () => {
        cleanup();
        reject(signal.aborted ? new Error("Upload cancelled") : new Error("aborted"));
      };
      x.send(body ?? file.slice(start, end));
    });

    let failures = 0;
    // Seed from the (decayed, downlink-capped) last-known speed so a slow link
    // does not start with a chunk that already outlives the PATCH timeout.
    const seedBps = lastUploadBps();
    let chunkSize = seedBps > 0
      ? Math.max(STREAM_MIN_CHUNK, Math.min(STREAM_START_CHUNK, Math.round(seedBps * STREAM_TARGET_SECS)))
      : STREAM_START_CHUNK;
    // Gzip is probed on the first chunk (shared logic with tus-parts): known
    // text starts compressed, known-compressed starts raw, everything else
    // follows the first ack. CompressionStream is not universal, so guard it.
    const gzipSupported = typeof CompressionStream !== "undefined";
    let probeDone = !gzipSupported || gzipEligible(item.filename, item.mimeType) || isKnownCompressed(item.filename, item.mimeType);
    let useGzip = gzipSupported && gzipEligible(item.filename, item.mimeType);
    let finished = false;
    const maxStreamFailures = STREAM_MAX_FAILURES * 2;
    const complete = (data) => {
      progress.destroy();
      const merged = { ...data };
      if (reserveUrl && !merged.url)
        merged.url = reserveUrl;
      if (reserveRawUrl && !merged.raw_url)
        merged.raw_url = reserveRawUrl;
      if (reserveDownloadUrl && !merged.download_url)
        merged.download_url = reserveDownloadUrl;
      if (reserveDeleteToken && !merged.delete_token)
        merged.delete_token = reserveDeleteToken;
      update({ id: item.id, state: "finalizing" });
      update({
        id: item.id,
        serverId: merged.id || reserveId || "",
        url: merged.url,
        rawUrl: merged.raw_url || "",
        downloadUrl: merged.download_url || "",
        deleteToken: merged.delete_token || "",
        expiresAt: merged.expires_at ? Number(merged.expires_at) : Math.round(Date.now() / 1000) + item.ttlHours * 3600,
        protected: !!merged.protected,
        state: "done",
        progress: 100
      });
    };
    const readyFile = async () => {
      for (const id of [reserveId, tusId]) {
        if (!id)
          continue;
        try {
          const res = await fetchWithTimeout(publicFileInfo(id), { signal });
          if (!res.ok)
            continue;
          const info = await res.json();
          if (info?.status === "ready" && info.url)
            return info;
        } catch {}
      }
      return null;
    };
    // Safe mode restarts a lost session; if the reserve file is already ready, nothing is left to send.
    const restartSession = async () => {
      const info = await readyFile();
      if (info) {
        complete({
          ...info,
          delete_token: reserveDeleteToken || info.delete_token || ""
        });
        finished = true;
        serverLost = false;
        offset = file.size;
        return;
      }
      uploadUrl = "";
      offset = 0;
      serverLost = false;
      failures = 0;
      progress.set(0);
      update({ id: item.id, progress: 0, tusOffset: 0, state: "uploading" });
      await adoptSession(!!reserveId);
    };

    while (offset < file.size || serverLost) {
      if (finished)
        break;
      if (signal.aborted)
        throw new Error("Upload cancelled");
      if (serverLost) {
        await restartSession();
        continue;
      }
      const end = Math.min(offset + chunkSize, file.size);
      const chunkStarted = performance.now();
      const chunk = file.slice(offset, end);
      const gzipped = gzipSupported && (useGzip || !probeDone);
      const body = gzipped ? await gzipBlob(chunk) : chunk;
      let r;
      try {
        r = await patch(offset, end, STREAM_PATCH_TIMEOUT_MS, body, gzipped);
      } catch (err) {
        if (signal.aborted)
          throw new Error("Upload cancelled");
        failures++;
        if (failures > maxStreamFailures)
          throw err;
        const next = await discoverOffset();
        if (next === null) {
          serverLost = true;
          continue;
        }
        offset = Math.min(next, file.size);
        progress.set(offset);
        await new Promise((res) => setTimeout(res, STREAM_RETRY_DELAY_MS * failures));
        continue;
      }

      if (r.status === 200) {
        let data;
        try {
          data = JSON.parse(r.text);
        } catch {
          throw codedError("The upload finished but the server response was unreadable.", E.JSON_PARSE_FAILED);
        }
        complete(data);
        return;
      }
      if (r.status === 204) {
        // Trust the larger of the reported and sent offset; proxies sometimes drop the header.
        const next = r.offset > offset ? r.offset : end;
        const sent = Math.max(0, next - offset);
        const secs = (performance.now() - chunkStarted) / 1000;
        offset = next;
        progress.set(offset);
        update({ id: item.id, tusOffset: offset });
        failures = 0;
        if (!probeDone) {
          probeDone = true;
          useGzip = body.size <= chunk.size * 0.9;
        }
        if (secs > 0.2 && sent > 0) {
          const rate = sent / secs;
          const target = Math.max(STREAM_MIN_CHUNK, Math.round(rate * STREAM_TARGET_SECS));
          const airtimeCap = Math.max(1, Math.round(rate * STREAM_AIRTIME_SECS));
          chunkSize = Math.min(STREAM_MAX_CHUNK, REMOTE_STREAM_MAX_BYTES, target, airtimeCap);
        }
        continue;
      }
      if (r.status === 409) {
        const next = await discoverOffset();
        if (next === null) {
          serverLost = true;
          continue;
        }
        offset = next;
        continue;
      }
      if (r.status === 404) {
        serverLost = true;
        continue;
      }
      if (r.status === 429) {
        failures++;
        if (failures > maxStreamFailures)
          throw codedError("The server is rate limiting this upload. Wait a moment and try again.", E.RATE_LIMITED);
        await new Promise((res) => setTimeout(res, 2000 * failures));
        continue;
      }
      if (isTerminalUploadStatus(r.status))
        throw httpFailure(r.status, r.text, E.TUS_PATCH_FAILED);
      const retryable = r.status === 400 || r.status === 408;
      if (!retryable)
        throw httpFailure(r.status, r.text, E.TUS_PATCH_FAILED);
      failures++;
      if (failures > maxStreamFailures)
        throw httpFailure(r.status, r.text, E.TUS_PATCH_FAILED);
      const next = await discoverOffset();
      if (next === null) {
        serverLost = true;
        continue;
      }
      if (next > offset) {
        offset = next;
        progress.set(offset);
      }
      await new Promise((res) => setTimeout(res, STREAM_RETRY_DELAY_MS * failures));
      continue;
    }

    if (finished)
      return;
    offset = (await discoverOffset()) ?? file.size;
    if (offset < file.size)
      throw codedError("The upload ended before all bytes were sent.", E.UPLOAD_FAILED);
    update({ id: item.id, state: "finalizing" });
    // Zero-length PATCH at the final offset asks the server to merge and complete.
    const fin = await patch(file.size, file.size, DIRECT_COMPLETE_TIMEOUT_MS);
    if (fin.status === 404) {
      const info = await waitForReservedFile(reserveId || tusId, signal, 60000);
      if (info) {
        complete({
          ...info,
          delete_token: reserveDeleteToken || info.delete_token || ""
        });
        return;
      }
      throw codedError("The upload finished but the server could not confirm the file.", E.TUS_COMPLETE_FAILED);
    }
    if (fin.status !== 200)
      throw httpFailure(fin.status, fin.text, E.TUS_COMPLETE_FAILED);
    let data;
    try {
      data = JSON.parse(fin.text);
    } catch {
      throw codedError("The upload finished but the server response was unreadable.", E.JSON_PARSE_FAILED);
    }
    complete(data);
  })().catch((err) => {
    if (signal.aborted) {
      update({ id: item.id, state: "cancelled" });
      return;
    }
    const failure = uploadFailure("tus-stream", item, err);
    // Only transient failures stay paused on a resume; auth and server-side
    // failures must surface directly instead of restarting from zero.
    if (item.resumeAttempt && isResumableError(failure.errorCode)) {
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
      ...failure,
      state: "error"
    });
  });

  return {
    abort: () => controller.abort()
  };
}

export { startTusStreamUpload };

/** Public API for JuiceboxTusStream. */
export class JuiceboxTusStream {
  static startTusStreamUpload = startTusStreamUpload;
}

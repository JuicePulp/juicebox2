import { JuiceboxUploadConfig } from "./upload-config.js"
const { UPLOAD_URL, STREAM_START_CHUNK, STREAM_MIN_CHUNK, STREAM_MAX_CHUNK, STREAM_TARGET_SECS, DIRECT_COMPLETE_TIMEOUT_MS } = JuiceboxUploadConfig;
import { JuiceboxTus } from "./tus.js"
const { encodeTusMeta } = JuiceboxTus;
import { JuiceboxApi } from "../core/api.js"
const { publicFileInfo } = JuiceboxApi;
import { JuiceboxCommon } from "./common.js"
const { LiveProgress, uploadFailure } = JuiceboxCommon;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession, fetchWithTimeout, reserveQuickLink, waitForReservedFile, createTusSession, tusHealth, healthOffset, SAFE_HEALTH_MS } = JuiceboxHttp;

// Consecutive PATCH failures tolerated before a stream upload gives up; safe mode doubles it.
const STREAM_MAX_FAILURES = 5;
const STREAM_RETRY_DELAY_MS = 600;
const STREAM_PATCH_TIMEOUT_MS = 2 * 60 * 1000;

function startTusStreamUpload(item, file, controls) {
  const { update } = controls;
  const controller = new AbortController;
  const signal = controller.signal;
  const safe = !!item.safeUpload;
  let tusId = item.tusId || "";
  let healthTimer = null;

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
        throw new Error("Upload session was rejected; please retry");
      if (!created.res?.ok)
        throw new Error(`TUS create failed: ${created.res?.status ?? "network"}`);
      const location = created.res.headers.get("Location");
      if (!location)
        throw new Error("No TUS location");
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
    if (safe) {
      healthTimer = setInterval(async () => {
        const health = await tusHealth(tusId, signal);
        if (!health)
          return;
        if (health.lost) {
          serverLost = true;
          return;
        }
        const hOff = healthOffset(health);
        if (hOff !== null)
          update({ id: item.id, tusOffset: hOff });
      }, SAFE_HEALTH_MS);
    }

    const headersFor = (offset) => ({
      "Content-Type": "application/offset+octet-stream",
      "Upload-Offset": String(offset),
      "Tus-Resumable": "1.0.0",
      ...reserveId ? { "X-Reserve-Id": reserveId } : {},
      ...reserveId && reserveDeleteToken ? { "X-Delete-Token": reserveDeleteToken } : {}
    });

    const discoverOffset = async () => {
      if (safe && tusId) {
        const health = await tusHealth(tusId, signal);
        if (health?.lost)
          return null;
        const fromHealth = healthOffset(health);
        if (fromHealth !== null)
          return fromHealth;
      }
      return probeOffset(uploadUrl);
    };

    const patch = (start, end, timeoutMs) => new Promise((resolve, reject) => {
      const x = new XMLHttpRequest;
      x.open("PATCH", uploadUrl, true);
      const headers = headersFor(start);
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
      x.send(file.slice(start, end));
    });

    let failures = 0;
    let chunkSize = STREAM_START_CHUNK;
    let finished = false;
    const maxStreamFailures = safe ? STREAM_MAX_FAILURES * 2 : STREAM_MAX_FAILURES;
    const complete = (data) => {
      if (healthTimer)
        clearInterval(healthTimer);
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
      if (safe && serverLost) {
        await restartSession();
        continue;
      }
      const end = Math.min(offset + chunkSize, file.size);
      const chunkStarted = performance.now();
      let r;
      try {
        r = await patch(offset, end, STREAM_PATCH_TIMEOUT_MS);
      } catch (err) {
        if (signal.aborted)
          throw new Error("Upload cancelled");
        failures++;
        if (failures > maxStreamFailures)
          throw err;
        const next = await discoverOffset();
        if (next === null) {
          if (safe) {
            serverLost = true;
            continue;
          }
          throw err;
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
          throw new Error("Upload finished but the server response was unreadable");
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
        if (secs > 0.2 && sent > 0) {
          const rate = sent / secs;
          chunkSize = Math.max(STREAM_MIN_CHUNK, Math.min(STREAM_MAX_CHUNK, Math.round(rate * STREAM_TARGET_SECS)));
        }
        continue;
      }
      if (r.status === 409) {
        const next = await discoverOffset();
        if (next === null) {
          if (safe) {
            serverLost = true;
            continue;
          }
          throw new Error("Upload session was lost");
        }
        offset = next;
        continue;
      }
      if (r.status === 404 && safe) {
        serverLost = true;
        continue;
      }
      if (r.status === 429) {
        failures++;
        if (failures > maxStreamFailures)
          throw new Error("Upload rate limited");
        await new Promise((res) => setTimeout(res, 2000 * failures));
        continue;
      }
      const retryable = r.status === 400 || r.status === 408 || r.status >= 500;
      if (!retryable)
        throw new Error(`Upload rejected: ${r.status}`);
      failures++;
      if (failures > maxStreamFailures)
        throw new Error(`Upload failed: ${r.status}`);
      const next = await discoverOffset();
      if (next === null) {
        if (safe) {
          serverLost = true;
          continue;
        }
        throw new Error("Upload session was lost");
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
      throw new Error("Upload incomplete");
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
      throw new Error("Upload finished but the file could not be confirmed");
    }
    if (fin.status !== 200)
      throw new Error(`Upload finished but finalize failed: ${fin.status}`);
    let data;
    try {
      data = JSON.parse(fin.text);
    } catch {
      throw new Error("Upload finished but the server response was unreadable");
    }
    complete(data);
  })().catch((err) => {
    if (healthTimer)
      clearInterval(healthTimer);
    if (signal.aborted) {
      update({ id: item.id, state: "cancelled" });
      return;
    }
    // A failed resume parks the item paused; `error` would drop it and lose the resume state.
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
      ...uploadFailure("tus-stream", item, err),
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

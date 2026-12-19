import { JuiceboxUploadConfig } from "./upload-config.js"
const { UPLOAD_URL, DIRECT_RESERVE_URL, DIRECT_COMPLETE_URL, DIRECT_COMPLETE_TIMEOUT_MS } = JuiceboxUploadConfig;
import { JuiceboxCompress } from "./compress.js"
const { compressFile } = JuiceboxCompress;
import { JuiceboxApi } from "../core/api.js"
const { publicFileInfo } = JuiceboxApi;
import { JuiceboxUploadErrors } from "./upload-errors.js"
const { parseServerError, classifyFailure, ERROR_TEXT, E } = JuiceboxUploadErrors;
import { JuiceboxCommon } from "./common.js"
const { LiveProgress, uploadFailure, gzipBlob } = JuiceboxCommon;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession, fetchWithTimeout, reserveQuickLink, waitForReservedFile, xhrSendBytes, directPartHealth } = JuiceboxHttp;
import { JuiceboxTusParts } from "./tus-parts.js"
const { fallbackToTus } = JuiceboxTusParts;
// Shared with the parallel path so both direct paths use one gzip wire format.
import { gzipUploadCandidate, sendGzipBytes } from "./direct-parallel.js"

function startDirectUpload(item, file, controls) {
  const { update } = controls;
  const runState = { cancelled: false };
  const waitCtrl = new AbortController;
  let xhr = null;
  const run = (async () => {
    await ensureUploadSession();
    let reserveId = item.reserveId || "";
    let reserveUrl = item.reserveUrl || "";
    let reserveRawUrl = item.reserveRawUrl || "";
    let reserveDownloadUrl = item.reserveDownloadUrl || "";
    let reserveDeleteToken = item.reserveDeleteToken || "";
    if (item.quickLink && !reserveId) {
      try {
        const reserve = await reserveQuickLink(item);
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
      if (runState.cancelled)
        throw new Error("Upload cancelled");
    }
    update({ id: item.id, state: "compressing" });
    const { file: uploadFile, isGzip } = await compressFile(file);
    if (runState.cancelled)
      throw new Error("Upload cancelled");
    update({ id: item.id, state: "uploading", progress: 0 });
    const fd = new FormData;
    fd.append("ttl_hours", String(item.ttlHours));
    if (item.customHost)
      fd.append("host", item.customHost);
    fd.append("upload_mode", item.uploadMode);
    if (reserveId)
      fd.append("reserve_id", reserveId);
    if (item.password)
      fd.append("password", item.password);
    fd.append("file", uploadFile);
    const progress = new LiveProgress((pct) => {
      update({ id: item.id, progress: Math.min(pct, 99.4) });
    });
    progress.begin(uploadFile.size);
    const sendOnce = () => new Promise((resolve) => {
      xhr = new XMLHttpRequest;
      xhr.open("POST", `${UPLOAD_URL}/upload`, true);
      if (isGzip)
        xhr.setRequestHeader("X-File-Encoding", "gzip");
      if (reserveId && reserveDeleteToken) {
        xhr.setRequestHeader("X-Delete-Token", reserveDeleteToken);
      }
      xhr.timeout = DIRECT_COMPLETE_TIMEOUT_MS;
      xhr.upload.onprogress = (ev) => {
        if (!ev.lengthComputable || !ev.total || ev.total <= 0)
          return;
        progress.set(ev.loaded);
      };
      xhr.onload = () => {
        resolve({ status: xhr.status, body: xhr.responseText || "" });
      };
      xhr.onerror = () => {
        resolve({ status: 0, network: true });
      };
      xhr.ontimeout = () => {
        resolve({ status: 0, timeout: true });
      };
      xhr.onabort = () => {
        resolve({ status: 0, aborted: true });
      };
      xhr.send(fd);
    });
    const maxAttempts = 3;
    let result = null;
    for (let attempt = 0; attempt < maxAttempts; attempt++) {
      if (runState.cancelled)
        break;
      if (attempt > 0) {
        update({ id: item.id, state: "uploading", progress: 0 });
        progress.begin(uploadFile.size);
        await new Promise((r) => setTimeout(r, 1000 * 2 ** (attempt - 1)));
        if (runState.cancelled)
          break;
        if (reserveId) {
          const info = await waitForReservedFile(reserveId, waitCtrl.signal, 12000);
          if (info) {
            result = { status: 200, body: JSON.stringify(info) };
            break;
          }
        }
      }
      result = await sendOnce();
      if (result.aborted || runState.cancelled)
        break;
      if (result.status >= 200 && result.status < 300)
        break;
      // Re-POSTing the whole body resets progress, so only retry a genuine
      // transport/timeout failure. 5xx and auth responses are terminal.
      const retryable = result.status === 0 || result.status === 408;
      if (!retryable || attempt === maxAttempts - 1)
        break;
    }
    progress.destroy();
    if (runState.cancelled || result?.aborted) {
      update({ id: item.id, state: "cancelled" });
      return;
    }
    if (result?.status === 409 && reserveId) {
      // A 409 after a retry usually means the earlier attempt landed; let the reservation decide.
      const info = await waitForReservedFile(reserveId, waitCtrl.signal, 12000);
      if (info)
        result = { status: 200, body: JSON.stringify(info) };
    }
    if (result && result.status >= 200 && result.status < 300) {
      let res = {};
      try {
        res = JSON.parse(result.body);
      } catch {}
      if (reserveUrl && !res.url)
        res.url = reserveUrl;
      if (reserveRawUrl && !res.raw_url)
        res.raw_url = reserveRawUrl;
      if (reserveDownloadUrl && !res.download_url)
        res.download_url = reserveDownloadUrl;
      if (reserveDeleteToken && !res.delete_token)
        res.delete_token = reserveDeleteToken;
      update({
        id: item.id,
        serverId: res.id || reserveId || "",
        url: res.url || "",
        rawUrl: res.raw_url || "",
        downloadUrl: res.download_url || "",
        deleteToken: res.delete_token || "",
        expiresAt: res.expires_at ? Number(res.expires_at) : Math.round(Date.now() / 1000) + item.ttlHours * 3600,
        protected: !!res.protected,
        state: "done",
        progress: 100
      });
      return;
    }
    let code;
    let msg;
    try {
      const parsed = parseServerError(result?.body);
      code = parsed.code || undefined;
      msg = parsed.message || undefined;
    } catch {}
    if (!code && result?.timeout) {
      code = E.UPLOAD_TIMEOUT;
      msg = msg || ERROR_TEXT[E.UPLOAD_TIMEOUT];
    } else if (!code && result?.aborted) {
      code = E.CLIENT_ABORTED;
      msg = msg || ERROR_TEXT[E.CLIENT_ABORTED];
    } else if (!code && (!result || result.status === 0)) {
      // Status 0 is a transport failure, never a generic "network error"
      // default. Only a genuinely interrupted connection earns NETWORK_ERROR (2001).
      code = result?.network && !msg ? E.NETWORK_ERROR : E.TRANSPORT_ERROR;
      msg = msg || ERROR_TEXT[code];
    } else if (!code && result.status >= 520 && result.status <= 524) {
      code = E.CLOUDFLARE_ERROR;
      msg = msg || ERROR_TEXT[E.CLOUDFLARE_ERROR];
    }
    const failure = classifyFailure({
      phase: "direct-xhr",
      status: result?.status,
      body: result?.body,
      code,
      message: msg,
      item
    });
    code = failure.errorCode;
    msg = failure.errorMessage;
    update({ id: item.id, errorCode: code, errorMessage: msg, state: "error" });
  })().catch((err) => {
    const failure = uploadFailure("direct-xhr", item, err);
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
      waitCtrl.abort();
      xhr?.abort();
    }
  };
}

/** Reserve, upload with a short-lived ticket, then complete; a 401/403 retries once with a fresh reservation. Returns `{ abort }`. */
function startDirectTicketUpload(item, file, controls) {
  const { update } = controls;
  const runState = { cancelled: false };
  const xhrRef = { current: null };
  let sentBytes = 0;
  // Compressed once and reused by every attempt: a retry must re-send the same
  // bytes, never a different encoding of the file.
  let gzipBody = null;
  let gzipChecked = false;
  const gzippedFile = async () => {
    if (gzipChecked)
      return gzipBody;
    gzipChecked = true;
    if (!gzipUploadCandidate(item.filename, item.mimeType))
      return null;
    try {
      const gz = await gzipBlob(file);
      if (gz.size < file.size)
        gzipBody = gz;
    } catch {}
    return gzipBody;
  };
  const run = (async () => {
    await ensureUploadSession();
    const attempt = async () => {
      const reserveRes = await fetchWithTimeout(DIRECT_RESERVE_URL, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          filename: item.filename,
          mime_type: item.mimeType || "application/octet-stream",
          file_size: file.size,
          ttl_hours: Number(item.ttlHours),
          host: item.customHost || undefined
        })
      });
      if (runState.cancelled)
        throw new Error("Upload cancelled");
      if (!reserveRes.ok) {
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
          phase: "reserve",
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
      const uploadUrl = reserve.upload_url || "";
      const fileId = reserve.file_id || "";
      const shareUrl = reserve.url || "";
      const shareRawUrl = reserve.raw_url || "";
      const shareDownloadUrl = reserve.download_url || "";
      if (!ticket || !uploadUrl || !fileId) {
        const failure = classifyFailure({
          phase: "reserve",
          code: E.RESERVE_FAILED,
          message: "The reservation response was missing a ticket, file id, or upload URL.",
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
      const progress = new LiveProgress((pct) => {
        update({ id: item.id, progress: Math.min(pct, 99.4) });
      });
      progress.begin(file.size);
      const wire = await gzippedFile();
      if (runState.cancelled)
        throw new Error("Upload cancelled");
      const noteBytes = (loaded) => {
        sentBytes = Math.max(sentBytes, loaded);
        progress.set(loaded);
      };
      let uploadStatus = null;
      const maxUploadTries = 3;
      for (let uploadTry = 0; uploadTry < maxUploadTries; uploadTry++) {
        try {
          uploadStatus = wire
            ? await sendGzipBytes(uploadUrl, wire, file.size, ticket, noteBytes, runState, xhrRef)
            : await xhrSendBytes(uploadUrl, file, ticket, noteBytes, runState, xhrRef);
          if (uploadStatus.ok)
            break;
          // A 5xx or auth response must surface immediately; retrying would
          // restart the same bytes from zero.
          const retryableStatus = uploadStatus.status === 408;
          if (!retryableStatus || uploadTry === maxUploadTries - 1)
            break;
          const health = await directPartHealth(uploadUrl, fileId, file.size);
          if (health) {
            uploadStatus = { status: 200, ok: true, body: JSON.stringify(health) };
            break;
          }
          progress.begin(file.size);
          await new Promise((r) => setTimeout(r, 1000 * 2 ** uploadTry));
        } catch (err) {
          if (runState.cancelled)
            throw err;
          if (uploadTry === maxUploadTries - 1) {
            progress.destroy();
            const failure = uploadFailure("direct-ticket-upload", item, err, { status: err?.status });
            if (sentBytes === 0 && !err?.nonRetryable &&
                fallbackToTus(item, file, controls, { status: err?.status, nonRetryable: err?.nonRetryable }))
              return;
            update({ id: item.id, ...failure, state: "error" });
            return;
          }
          const health = await directPartHealth(uploadUrl, fileId, file.size);
          if (health) {
            uploadStatus = { status: 200, ok: true, body: JSON.stringify(health) };
            break;
          }
          progress.begin(file.size);
          await new Promise((r) => setTimeout(r, 1000 * 2 ** uploadTry));
        }
      }
      progress.destroy();
      if (runState.cancelled)
        throw new Error("Upload cancelled");
      if (uploadStatus?.status === 409) {
        // A 409 can mean an earlier attempt actually landed; only trust it
        // once the storage host confirms the part exists at its full size.
        const health = await directPartHealth(uploadUrl, fileId, file.size);
        if (health)
          uploadStatus = { status: 200, ok: true, body: JSON.stringify(health) };
      }
      if (!uploadStatus.ok) {
        let code;
        let msg;
        try {
          const parsed = parseServerError(uploadStatus.body);
          code = parsed.code || undefined;
          msg = parsed.message || undefined;
        } catch {}
        const failure = classifyFailure({
          phase: "direct-ticket-upload",
          status: uploadStatus?.status,
          body: uploadStatus?.body,
          code,
          message: msg,
          item
        });
        code = failure.errorCode;
        msg = failure.errorMessage;
        if (sentBytes === 0 && fallbackToTus(item, file, controls, { status: uploadStatus?.status }))
          return;
        update({ id: item.id, errorCode: code, errorMessage: msg, state: "error" });
        return;
      }
      update({ id: item.id, state: "finalizing" });
      const completeRes = await fetchWithTimeout(DIRECT_COMPLETE_URL, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ file_id: fileId, ticket })
      });
      if (runState.cancelled)
        throw new Error("Upload cancelled");
      if (completeRes.status === 409) {
        const info = await publicFileInfo(fileId);
        if (info.ok) {
          const data = await info.json();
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
          return;
        }
      }
      if (!completeRes.ok) {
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
          phase: "direct-ticket-complete",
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
      }
      const data = await completeRes.json();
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
    };
    await attempt();
  })().catch((err) => {
    const failure = uploadFailure("direct-ticket", item, err, { status: err?.status });
    if (!runState.cancelled && sentBytes === 0 && !err?.nonRetryable &&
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
      xhrRef.current?.abort();
    }
  };
}

export { startDirectUpload, startDirectTicketUpload };

/** Public API for JuiceboxDirect. */
export class JuiceboxDirect {
  static startDirectUpload = startDirectUpload;
  static startDirectTicketUpload = startDirectTicketUpload;
}

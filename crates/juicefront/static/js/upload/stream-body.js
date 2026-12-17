// Streaming request bodies for the direct-upload POST. Browsers only accept a
// ReadableStream body with `duplex: "half"`, and only over HTTP/2+, so every
// use here is best-effort and falls back to XMLHttpRequest in http.js.

const SLICE_BYTES = 64 * 1024;

function abortError() {
  try {
    return new DOMException("The upload was aborted.", "AbortError");
  } catch {
    const err = new Error("The upload was aborted.");
    err.name = "AbortError";
    return err;
  }
}

/**
 * ReadableStream over `blob` that pulls fixed-size slices and reports the
 * cumulative bytes handed to the consumer. Aborting `signal` errors the stream
 * so the fetch body stops pulling.
 */
function blobToProgressStream(blob, onProgress, signal) {
  let offset = 0;
  let done = false;
  let onAbort = null;
  const finish = (controller, err) => {
    if (done)
      return;
    done = true;
    if (onAbort && signal)
      signal.removeEventListener("abort", onAbort);
    try {
      if (err)
        controller.error(err);
      else
        controller.close();
    } catch {}
  };
  return new ReadableStream({
    start(controller) {
      if (!signal)
        return;
      if (signal.aborted) {
        finish(controller, abortError());
        return;
      }
      onAbort = () => finish(controller, abortError());
      signal.addEventListener("abort", onAbort, { once: true });
    },
    async pull(controller) {
      if (done)
        return;
      if (signal?.aborted) {
        finish(controller, abortError());
        return;
      }
      if (offset >= blob.size) {
        finish(controller);
        return;
      }
      const end = Math.min(offset + SLICE_BYTES, blob.size);
      let buffer;
      try {
        buffer = await blob.slice(offset, end).arrayBuffer();
      } catch (err) {
        finish(controller, err);
        return;
      }
      // The signal may have fired while the slice was being read.
      if (done)
        return;
      if (signal?.aborted) {
        finish(controller, abortError());
        return;
      }
      offset = end;
      try {
        controller.enqueue(new Uint8Array(buffer));
      } catch {
        finish(controller);
        return;
      }
      try {
        onProgress?.(offset);
      } catch {}
    },
    cancel() {
      done = true;
      if (onAbort && signal)
        signal.removeEventListener("abort", onAbort);
    }
  });
}

let streamingRequestBody = null;

/**
 * True when this runtime accepts a ReadableStream request body with
 * `duplex: "half"`. HTTP/2 availability cannot be known here, so a fetch can
 * still fail later with a TypeError; sendBytesStreaming reports that as null.
 */
function supportsStreamingRequestBody(url) {
  if (streamingRequestBody !== null)
    return streamingRequestBody;
  try {
    if (typeof ReadableStream === "undefined" || typeof Request === "undefined" || typeof fetch === "undefined") {
      streamingRequestBody = false;
      return false;
    }
    // Construction alone rejects a stream body unless duplex: "half" is
    // understood; it sends nothing.
    new Request(url, { method: "POST", body: new ReadableStream(), duplex: "half" });
    streamingRequestBody = true;
  } catch {
    streamingRequestBody = false;
  }
  return streamingRequestBody;
}

/**
 * POSTs `blob` as a streamed request body, reporting progress per slice.
 * Resolves to `{ status, ok, body }` like xhrSendBytes, or `null` when
 * streaming is unsupported or the runtime refused it with a TypeError so the
 * caller can fall back to XHR exactly once. Abort errors propagate.
 */
async function sendBytesStreaming(url, { headers, blob, onProgress, signal } = {}) {
  if (!blob || !supportsStreamingRequestBody(url))
    return null;
  if (signal?.aborted)
    throw abortError();
  let res;
  try {
    res = await fetch(url, {
      method: "POST",
      headers,
      body: blobToProgressStream(blob, onProgress, signal),
      duplex: "half",
      signal
    });
  } catch (err) {
    // TypeError is the runtime refusing the streamed body (for example an
    // HTTP/1.1 connection) or a transport failure; either way XHR gets one try.
    if (err && err.name === "TypeError" && !signal?.aborted)
      return null;
    throw err;
  }
  let body = "";
  try {
    body = await res.text();
  } catch {}
  return { status: res.status, ok: res.ok, body };
}

export { blobToProgressStream, sendBytesStreaming, supportsStreamingRequestBody, SLICE_BYTES };

/** Public API for JuiceboxStreamBody. */
export class JuiceboxStreamBody {
  static blobToProgressStream = blobToProgressStream;
  static sendBytesStreaming = sendBytesStreaming;
  static supportsStreamingRequestBody = supportsStreamingRequestBody;
  static SLICE_BYTES = SLICE_BYTES;
}

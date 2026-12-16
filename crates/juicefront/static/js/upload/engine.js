import { JuiceboxUploadConfig } from "./upload-config.js"
const { TUS_THRESHOLD, DIRECT_PARALLEL_THRESHOLD, REMOTE_STREAM_MAX_BYTES, readUploadMode, uploadMethodFor, preferStream, lastUploadBps } = JuiceboxUploadConfig;;
import { JuiceboxUtil } from "../core/util.js"
const { announce } = JuiceboxUtil;;
import { JuiceboxDirect } from "./direct.js"
const { startDirectUpload, startDirectTicketUpload } = JuiceboxDirect;;
import { JuiceboxDirectParallel } from "./direct-parallel.js"
const { startDirectParallelUpload } = JuiceboxDirectParallel;;
import { JuiceboxTusParts } from "./tus-parts.js"
const { startTusUpload } = JuiceboxTusParts;;
import { JuiceboxTusStream } from "./tus-stream.js"
const { startTusStreamUpload } = JuiceboxTusStream;;
import { JuiceboxCommon } from "./common.js"
const { extractServerId, generateId } = JuiceboxCommon;;
import { JuiceboxHttp } from "./http.js"
const { ensureUploadSession } = JuiceboxHttp;;

/** Entry point for one upload; resume state on `item` wins over a fresh transport choice. Returns `{ abort }`. */
export function startUpload(item, file, controls) {
  // A selected storage host is behind Cloudflare; never stream a file large
  // enough to cross its ~100MB request-body limit in a single push. This has
  // to run before resume handling, or an already-started TUS session keeps
  // streaming into the same wall on every retry.
  if (item.customHost && file.size >= REMOTE_STREAM_MAX_BYTES) {
    item.method = "direct-parallel";
    updateMethod(controls, item, "direct-parallel");
    return startDirectParallelUpload(item, file, controls);
  }
  if (item.method === "direct-stream" && item.tusId)
    return startTusStreamUpload(item, file, controls);
  if (item.method === "tus" && item.tusSessionId)
    return startTusUpload(item, file, controls);
  if (item.password) {
    try {
      announce("Protected upload: using secure relay");
    } catch {}
    updateMethod(controls, item, "direct");
    return startDirectUpload(item, file, controls);
  }
  const mode = item.clientMode || readUploadMode();
  if (mode === "direct-prefer") {
    if (preferStream(mode, file.size, lastUploadBps())) {
      updateMethod(controls, item, "direct-stream");
      return startTusStreamUpload(item, file, controls);
    }
    if (file.size >= DIRECT_PARALLEL_THRESHOLD) {
      updateMethod(controls, item, "direct-parallel");
      return startDirectParallelUpload(item, file, controls);
    }
    updateMethod(controls, item, "direct");
    return startDirectTicketUpload(item, file, controls);
  }
  const label = uploadMethodFor(mode, file.size, 0);
  updateMethod(controls, item, label);
  return file.size > TUS_THRESHOLD ? startTusUpload(item, file, controls) : startDirectUpload(item, file, controls);
}

function updateMethod(controls, item, method) {
  try {
    controls?.update?.({ id: item.id, method });
  } catch {}
}

/** The public engine API. All transports are plain functions underneath. */
export class JuiceboxEngine {
  static start(item, file, controls) {
    return startUpload(item, file, controls);
  }
  static ensureUploadSession() {
    return ensureUploadSession();
  }
  static extractServerId(url) {
    return extractServerId(url);
  }
  static generateId() {
    return generateId();
  }
}

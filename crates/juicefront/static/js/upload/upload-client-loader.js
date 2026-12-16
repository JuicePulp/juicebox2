const version = (() => {
  try {
    return document.getElementById("server-config")?.getAttribute("data-version") || "";
  } catch {
    return "";
  }
})();

// Busts the ESM cache after a deploy; without it a tab keeps the old engine for its lifetime.
const client = await import(
  version
    ? `./upload-client.js?v=${encodeURIComponent(version)}`
    : "./upload-client.js"
);

export const getUploads = client.getUploads;
export const subscribe = client.subscribe;
export const wasRemoved = client.wasRemoved;
export const enqueueUpload = client.enqueueUpload;
export const connectUploads = client.connectUploads;
export const cancelUpload = client.cancelUpload;
export const removeUpload = client.removeUpload;
export const updateUpload = client.updateUpload;
export const findPausedUpload = client.findPausedUpload;
export const resumeUpload = client.resumeUpload;

/** Public API for JuiceboxUploadClientLoader. */
export class JuiceboxUploadClientLoader {
  static getUploads = getUploads;
  static subscribe = subscribe;
  static wasRemoved = wasRemoved;
  static enqueueUpload = enqueueUpload;
  static connectUploads = connectUploads;
  static cancelUpload = cancelUpload;
  static removeUpload = removeUpload;
  static updateUpload = updateUpload;
  static findPausedUpload = findPausedUpload;
  static resumeUpload = resumeUpload;
}

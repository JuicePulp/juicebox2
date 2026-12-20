const version = (() => {
  try {
    return document.getElementById("server-config")?.getAttribute("data-version") || "";
  } catch {
    return "";
  }
})();

let clientPromise = null;

/** Loads the upload client (and the engine behind it) on first use. */
export function loadUploadClient() {
  if (!clientPromise) {
    // Busts the ESM cache after a deploy; without the version a tab keeps the old engine for its lifetime.
    clientPromise = import(
      version
        ? `./upload-client.js?v=${encodeURIComponent(version)}`
        : "./upload-client.js"
    );
  }
  return clientPromise;
}

/** Public API for JuiceboxUploadClientLoader. */
export class JuiceboxUploadClientLoader {
  static load = loadUploadClient;
}

import { JuiceboxUploadStorage } from "../upload/upload-storage.js"
const { readStoredFiles } = JuiceboxUploadStorage;;
import { upsertLocalFile } from "../upload/upload-storage.js"
export { upsertLocalFile };;
const STORAGE_KEY = "juicebox_uploads";
const listeners = new Set;

export function onFileDeleted(listener) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
export function emitFileDeleted(fileId) {
  for (const listener of listeners) {
    try {
      listener(fileId);
    } catch {}
  }
}
export function removeLocalFile(fileId) {
  if (typeof localStorage === "undefined")
    return;
  try {
    const arr = readStoredFiles();
    const next = arr.filter((f) => f && f.id !== fileId);
    if (next.length !== arr.length) {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
    }
  } catch {}
}

/** Public API for JuiceboxFileEvents. */
export class JuiceboxFileEvents {
  static onFileDeleted = onFileDeleted;
  static emitFileDeleted = emitFileDeleted;
  static removeLocalFile = removeLocalFile;
  static upsertLocalFile = upsertLocalFile;
}

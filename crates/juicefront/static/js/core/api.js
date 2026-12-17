const enc = encodeURIComponent;

export const apiHealth = "/api/health";
export const apiPresence = "/api/presence";

export function publicFile(id) {
  return `/file/${enc(id)}`;
}

export function publicFileInfo(id) {
  return `/file/${enc(id)}/info`;
}

export function publicFileRename(id) {
  return `/file/${enc(id)}/rename`;
}

export function publicFileRenew(id) {
  return `/file/${enc(id)}/renew`;
}

export const apiFetch = "/api/fetch";

export const apiPreflight = "/api/preflight";
export const apiPreflightRegister = "/api/preflight/register";

export function apiFetchJob(jobId) {
  return `/api/fetch/${jobId}`;
}

export function apiPairDevice(deviceId) {
  return `/api/device/${enc(deviceId)}`;
}

export const apiPairGenerate = "/api/pair/generate";
export const apiPairDevices = "/api/device";

export function tusSession(id) {
  return `/api/tus/${id}`;
}

/** Public API for JuiceboxApi. */
export class JuiceboxApi {
  static publicFile = publicFile;
  static publicFileInfo = publicFileInfo;
  static publicFileRename = publicFileRename;
  static publicFileRenew = publicFileRenew;
  static apiFetchJob = apiFetchJob;
  static apiPairDevice = apiPairDevice;
  static tusSession = tusSession;
  static apiHealth = apiHealth;
  static apiPresence = apiPresence;
  static apiFetch = apiFetch;
  static apiPreflight = apiPreflight;
  static apiPreflightRegister = apiPreflightRegister;
  static apiPairGenerate = apiPairGenerate;
  static apiPairDevices = apiPairDevices;
}

import { JuiceboxUploadConfig } from "./upload-config.js"
const { PARALLEL_STREAMS } = JuiceboxUploadConfig;;
let inUse = 0;
export function tryAcquireStream() {
  if (inUse >= PARALLEL_STREAMS)
    return false;
  inUse++;
  return true;
}
export function releaseStream() {
  inUse = Math.max(0, inUse - 1);
}

/** Public API for JuiceboxStreamLimiter. */
export class JuiceboxStreamLimiter {
  static tryAcquireStream = tryAcquireStream;
  static releaseStream = releaseStream;
}

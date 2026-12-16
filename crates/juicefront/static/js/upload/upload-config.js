/** Empty means same-origin; the page and worker share this base. */
export const UPLOAD_URL = "";
const FALLBACK_MAX_FILE_SIZE = 524288000;
const FALLBACK_TTLS = [1, 6, 12, 24, 72, 168, 336, 720];
export function readMaxFileSizeMap() {
  if (typeof document === "undefined")
    return {};
  const el = document.getElementById("server-config");
  const raw = el?.getAttribute("data-max-file-size-by-ttl-hours");
  if (!raw)
    return {};
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
      return {};
    const out = {};
    for (const [key, value] of Object.entries(parsed)) {
      const hours = Number(key);
      if (Number.isFinite(hours) && typeof value === "number" && value > 0)
        out[String(hours)] = value;
    }
    return out;
  } catch {
    return {};
  }
}
/**
 * Combine two per-retention cap maps, keeping the stricter value for each TTL.
 * A storage host may be older and advertise no per-TTL map; that must never
 * loosen the backend's authoritative limits.
 */
export function mergeMaxFileSizeMaps(base, incoming) {
  const out = {};
  for (const source of [base, incoming]) {
    if (!source || typeof source !== "object" || Array.isArray(source))
      continue;
    for (const [key, value] of Object.entries(source)) {
      const hours = Number(key);
      const size = Number(value);
      if (!Number.isFinite(hours) || !Number.isFinite(size) || size <= 0)
        continue;
      const normalized = String(hours);
      const current = out[normalized];
      out[normalized] = Number.isFinite(current) && current > 0 ? Math.min(current, size) : size;
    }
  }
  return out;
}
/** Server cap in bytes for a retention choice; falls back to the global cap. */
export function readMaxFileSize(ttlHours) {
  if (typeof document === "undefined")
    return FALLBACK_MAX_FILE_SIZE;
  const el = document.getElementById("server-config");
  const val = el?.getAttribute("data-max-file-size-bytes");
  const fallback = val ? Number(val) : NaN;
  const globalMax = Number.isFinite(fallback) && fallback > 0 ? fallback : FALLBACK_MAX_FILE_SIZE;
  if (ttlHours == null)
    return globalMax;
  const map = readMaxFileSizeMap();
  return map[String(Number(ttlHours))] || globalMax;
}
/** Allowed TTL values in hours; the fallback list mirrors juicehost defaults for the worker. */
export function readAllowedTtlHours() {
  if (typeof document === "undefined")
    return FALLBACK_TTLS.slice();
  const el = document.getElementById("server-config");
  const val = el?.getAttribute("data-allowed-ttl-hours");
  if (!val)
    return FALLBACK_TTLS.slice();
  try {
    const arr = JSON.parse(val);
    if (Array.isArray(arr) && arr.length > 0)
      return arr;
  } catch {}
  return FALLBACK_TTLS.slice();
}
export function readDefaultTtlHours() {
  if (typeof document === "undefined")
    return 24;
  const el = document.getElementById("server-config");
  const val = el?.getAttribute("data-default-ttl-hours");
  const n = val ? Number(val) : NaN;
  return Number.isFinite(n) && n > 0 ? n : 24;
}
let uploadModeHint = "";
/** The worker has no DOM, so it receives the page's mode through this hint. */
export function setUploadModeHint(mode) {
  if (typeof mode === "string" && mode)
    uploadModeHint = mode;
}
export function readUploadMode() {
  if (uploadModeHint)
    return uploadModeHint;
  if (typeof document === "undefined")
    return "standard";
  return document.getElementById("server-config")?.getAttribute("data-upload-mode") || "standard";
}
/** `direct-prefer` returns only direct variants: stream for slow links, parallel for large files, ticket otherwise. */
export function uploadMethodFor(mode, size, lastBps, host) {
  // A custom storage host is reached through Cloudflare, which rejects request
  // bodies over ~100MB. Large uploads must use bounded parallel parts.
  if (host && size >= REMOTE_STREAM_MAX_BYTES)
    return "direct-parallel";
  if (mode === "direct-prefer") {
    if (preferStream(mode, size, lastBps))
      return "direct-stream";
    if (size >= DIRECT_PARALLEL_THRESHOLD)
      return "direct-parallel";
    return "direct";
  }
  return size > TUS_THRESHOLD ? "tus" : "direct";
}
export function preferStream(mode, size, lastBps) {
  if (mode !== "direct-prefer" || size < DIRECT_STREAM_THRESHOLD)
    return false;
  return !lastBps || lastBps < STREAM_PREFER_MAX_BPS;
}
export function readUploadPassword() {
  if (typeof document === "undefined")
    return "";
  const val = document.querySelector("[data-upload-password]")?.value || "";
  return val.trim();
}
export function readSafeUploadEnabled() {
  if (typeof localStorage === "undefined")
    return false;
  try {
    return localStorage.getItem("juicebox_safe_upload") === "true";
  } catch {
    return false;
  }
}
// Thresholds and chunk sizes in bytes; the `*_SECS` values are tuning targets, not timeouts.
export const TUS_THRESHOLD = 30 * 1024 * 1024;
/** Cloudflare caps proxied request bodies at ~100MB; keep remote streams below it. */
export const REMOTE_STREAM_MAX_BYTES = 96 * 1024 * 1024;
export const TUS_START_CHUNK = 4 * 1024 * 1024;
// Keep the floor small: a fixed 8 MiB minimum made each chunk take ~27s on a
// 300 kB/s link and prevented any adaptation to slow connections.
export const TUS_MIN_CHUNK = 256 * 1024;
export const TUS_MAX_CHUNK = 64 * 1024 * 1024;
export const TUS_TARGET_CHUNK_SECS = 3;
export const PARALLEL_STREAMS = 10;
// A 4 MiB part floor lets a 30 MiB file become several parts on slow links,
// so the worker pool has something to parallelize.
export const TUS_MIN_PART = 4 * 1024 * 1024;
export const TUS_MAX_PARTS = 32;
export const PIPELINE_WINDOW = 2;
export const LAST_SPEED_KEY = "juicebox_last_upload_bps";
export const TUNER_INTERVAL_MS = 1200;
export const INITIAL_WORKERS = 2;
export const MAX_PART_RUNS = 2;
export const DIRECT_COMPLETE_TIMEOUT_MS = 5 * 60 * 1000;
/** Last learned throughput in bytes/sec; zero when unknown. */
export function lastUploadBps() {
  try {
    const stored = Number(localStorage.getItem(LAST_SPEED_KEY));
    return Number.isFinite(stored) && stored > 0 ? stored : 0;
  } catch {
    return 0;
  }
}
export function streamsForRate(bytesPerSec) {
  const mbps = bytesPerSec * 8 / 1e6;
  if (mbps < 10)
    return 3;
  if (mbps < 40)
    return 5;
  if (mbps < 150)
    return 7;
  return PARALLEL_STREAMS;
}
/** Best-effort network class from the Network Information API; unknown counts as wifi. */
export function detectNetTier() {
  try {
    const c = navigator.connection;
    if (!c)
      return "wifi";
    if (c.saveData)
      return "cellular";
    if (c.effectiveType === "slow-2g" || c.effectiveType === "2g" || c.effectiveType === "3g")
      return "cellular";
    if (c.type === "cellular" || c.type === "wimax")
      return "cellular";
    if (c.type === "ethernet")
      return "ethernet";
    if (typeof c.downlink === "number" && c.downlink > 0 && c.downlink < 8)
      return "cellular";
    return "wifi";
  } catch {
    return "wifi";
  }
}
export const TIER_DEFAULT_BPS = {
  cellular: 1500 * 1024,
  wifi: 12 * 1024 * 1024,
  ethernet: 40 * 1024 * 1024
};
export const TIER_CHUNK = {
  cellular: { start: 1 * 1024 * 1024, max: 32 * 1024 * 1024 },
  wifi: { start: 4 * 1024 * 1024, max: 64 * 1024 * 1024 },
  ethernet: { start: 8 * 1024 * 1024, max: 64 * 1024 * 1024 }
};

/** Part count for a fresh TUS upload. Resume state overrides this in the engine. */
export function tusPartCount(size) {
  return Math.max(1, Math.min(TUS_MAX_PARTS, PARALLEL_STREAMS * 3, Math.floor(size / TUS_MIN_PART)));
}

/** Upper bound for a part's chunks: at least 4 chunks/part, capped by the tier. */
export function tusPartMaxChunk(tier, partSize) {
  const profile = TIER_CHUNK[tier] || TIER_CHUNK.wifi;
  return Math.max(TUS_MIN_CHUNK, Math.min(profile.max, Math.ceil(partSize / 4)));
}

/** Chunk size that targets ~TUS_TARGET_CHUNK_SECS of airtime at the given rate. */
export function tusChunkForRate(bytesPerSec, partMaxChunk) {
  const rate = Number.isFinite(bytesPerSec) && bytesPerSec > 0 ? bytesPerSec : 0;
  return Math.round(Math.min(partMaxChunk, Math.max(TUS_MIN_CHUNK, rate * TUS_TARGET_CHUNK_SECS)));
}

/** Seed the first chunk from measured/last-known speed, falling back to the tier. */
export function initialTusChunk(tier, hintBps, partMaxChunk) {
  const profile = TIER_CHUNK[tier] || TIER_CHUNK.wifi;
  const seedBps = hintBps > 0 ? hintBps : profile.start / TUS_TARGET_CHUNK_SECS;
  return tusChunkForRate(seedBps, partMaxChunk);
}

/** Pipeline after the gzip probe settles. Slow links need this most: they are
 * rate-limited rather than CPU-bound, and the old >4MB/s gate disabled it
 * exactly where overlapping the next chunk hides the most RTT. */
export function tusPipelineWindow(probeDone) {
  return probeDone ? Math.max(1, PIPELINE_WINDOW) : 1;
}
export const RESERVE_URL = `${UPLOAD_URL}/upload/reserve`;
export const DIRECT_RESERVE_URL = `${UPLOAD_URL}/upload/direct/reserve`;
export const DIRECT_COMPLETE_URL = `${UPLOAD_URL}/upload/direct/complete`;
export const DIRECT_PARALLEL_RESERVE_URL = `${UPLOAD_URL}/upload/direct/parallel/reserve`;
export const DIRECT_PARALLEL_COMPLETE_URL = `${UPLOAD_URL}/upload/direct/parallel/complete`;
export const DIRECT_PARALLEL_THRESHOLD = 16 * 1024 * 1024;
export const DIRECT_STREAM_THRESHOLD = 64 * 1024 * 1024;
export const STREAM_START_CHUNK = 4 * 1024 * 1024;
export const STREAM_MIN_CHUNK = 1024 * 1024;
export const STREAM_MAX_CHUNK = 16 * 1024 * 1024;
export const STREAM_TARGET_SECS = 8;
export const STREAM_PREFER_MAX_BPS = 25 * 1024 * 1024;
export const DIRECT_PART_TARGET = 8 * 1024 * 1024;
export const DIRECT_MAX_PART_BYTES = 96 * 1024 * 1024;
export const DIRECT_MAX_PARTS = 128;
/** Keep each part well below Cloudflare's 125 s proxied-request timeout. */
export const DIRECT_PART_TIMEOUT_MS = 100 * 1000;
/** Three 8 MiB parts in flight stays under the edge's timeout on slow links. */
export const DIRECT_MAX_WORKERS = 3;
/** A part's projected lifetime must stay below these when tuning concurrency. */
export const DIRECT_PART_SOFT_SECS = 70;
export const DIRECT_PART_HARD_SECS = 90;
export const TEXT_LIKE_RE = /\.(txt|json|csv|tsv|xml|html|css|js|ts|jsx|tsx|md|yaml|yml|toml|ini|conf|sh|bash|zsh|fish|py|rb|pl|php|java|c|h|cpp|hpp|rs|go|swift|kt|sql|log|diff|patch|srt|vtt|sub|cfg|env|gitignore|dockerignore|editorconfig|prettierrc|eslintrc|babelrc|Makefile|CMakeLists|Gemfile|Podfile|Dockerfile|svg|wasm|epub|tex|rst|graphql|proto)$/i;
const TEXT_MIME_RE = /^text\/|application\/(json|xml|javascript|x-yaml|yaml|svg\+xml|wasm)/i;
export function gzipEligible(filename, mimeType) {
  return TEXT_LIKE_RE.test(filename) || !!mimeType && TEXT_MIME_RE.test(mimeType);
}
const COMPRESSED_MIME_RE = /^(image|video|audio)\/|application\/(pdf|x-7z-compressed|zip|gzip|x-rar-compressed|x-tar|x-bzip2|x-compressed-tar|xz)$/i;
const COMPRESSED_EXT_RE = /\.(jpe?g|jfif|png|gif|webp|heic|heif|avif|bmp|tiff?|mp4|m4v|mkv|mov|webm|avi|wmv|flv|m4a|mp3|aac|oga|ogg|opus|wav|flac|zip|7z|rar|gz|bz2|xz|tgz|pdf|woff2?|ttf|otf|eot)$/i;
export function isKnownCompressed(filename, mimeType) {
  return !!mimeType && COMPRESSED_MIME_RE.test(mimeType) || !!filename && COMPRESSED_EXT_RE.test(filename);
}

/** Public API for JuiceboxUploadConfig. */
export class JuiceboxUploadConfig {
  static readMaxFileSize = readMaxFileSize;
  static readMaxFileSizeMap = readMaxFileSizeMap;
  static mergeMaxFileSizeMaps = mergeMaxFileSizeMaps;
  static readAllowedTtlHours = readAllowedTtlHours;
  static readDefaultTtlHours = readDefaultTtlHours;
  static setUploadModeHint = setUploadModeHint;
  static readUploadMode = readUploadMode;
  static uploadMethodFor = uploadMethodFor;
  static preferStream = preferStream;
  static readUploadPassword = readUploadPassword;
  static readSafeUploadEnabled = readSafeUploadEnabled;
  static lastUploadBps = lastUploadBps;
  static streamsForRate = streamsForRate;
  static detectNetTier = detectNetTier;
  static tusPartCount = tusPartCount;
  static tusPartMaxChunk = tusPartMaxChunk;
  static tusChunkForRate = tusChunkForRate;
  static initialTusChunk = initialTusChunk;
  static tusPipelineWindow = tusPipelineWindow;
  static gzipEligible = gzipEligible;
  static isKnownCompressed = isKnownCompressed;
  static UPLOAD_URL = UPLOAD_URL;
  static TUS_THRESHOLD = TUS_THRESHOLD;
  static REMOTE_STREAM_MAX_BYTES = REMOTE_STREAM_MAX_BYTES;
  static TUS_START_CHUNK = TUS_START_CHUNK;
  static TUS_MIN_CHUNK = TUS_MIN_CHUNK;
  static TUS_MAX_CHUNK = TUS_MAX_CHUNK;
  static TUS_TARGET_CHUNK_SECS = TUS_TARGET_CHUNK_SECS;
  static PARALLEL_STREAMS = PARALLEL_STREAMS;
  static TUS_MIN_PART = TUS_MIN_PART;
  static TUS_MAX_PARTS = TUS_MAX_PARTS;
  static PIPELINE_WINDOW = PIPELINE_WINDOW;
  static LAST_SPEED_KEY = LAST_SPEED_KEY;
  static TUNER_INTERVAL_MS = TUNER_INTERVAL_MS;
  static INITIAL_WORKERS = INITIAL_WORKERS;
  static MAX_PART_RUNS = MAX_PART_RUNS;
  static DIRECT_COMPLETE_TIMEOUT_MS = DIRECT_COMPLETE_TIMEOUT_MS;
  static TIER_DEFAULT_BPS = TIER_DEFAULT_BPS;
  static TIER_CHUNK = TIER_CHUNK;
  static RESERVE_URL = RESERVE_URL;
  static DIRECT_RESERVE_URL = DIRECT_RESERVE_URL;
  static DIRECT_COMPLETE_URL = DIRECT_COMPLETE_URL;
  static DIRECT_PARALLEL_RESERVE_URL = DIRECT_PARALLEL_RESERVE_URL;
  static DIRECT_PARALLEL_COMPLETE_URL = DIRECT_PARALLEL_COMPLETE_URL;
  static DIRECT_PARALLEL_THRESHOLD = DIRECT_PARALLEL_THRESHOLD;
  static DIRECT_STREAM_THRESHOLD = DIRECT_STREAM_THRESHOLD;
  static STREAM_START_CHUNK = STREAM_START_CHUNK;
  static STREAM_MIN_CHUNK = STREAM_MIN_CHUNK;
  static STREAM_MAX_CHUNK = STREAM_MAX_CHUNK;
  static STREAM_TARGET_SECS = STREAM_TARGET_SECS;
  static STREAM_PREFER_MAX_BPS = STREAM_PREFER_MAX_BPS;
  static DIRECT_PART_TARGET = DIRECT_PART_TARGET;
  static DIRECT_MAX_PART_BYTES = DIRECT_MAX_PART_BYTES;
  static DIRECT_MAX_PARTS = DIRECT_MAX_PARTS;
  static DIRECT_PART_TIMEOUT_MS = DIRECT_PART_TIMEOUT_MS;
  static DIRECT_MAX_WORKERS = DIRECT_MAX_WORKERS;
  static DIRECT_PART_SOFT_SECS = DIRECT_PART_SOFT_SECS;
  static DIRECT_PART_HARD_SECS = DIRECT_PART_HARD_SECS;
  static TEXT_LIKE_RE = TEXT_LIKE_RE;
}

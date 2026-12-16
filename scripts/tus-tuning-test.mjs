// Regression test for the slow-connection TUS tuning helpers.
// Run with: node scripts/tus-tuning-test.mjs
import assert from "node:assert/strict";

const cfg = await import(new URL("../crates/juicefront/static/js/upload/upload-config.js", import.meta.url));

// Old floor was 8 MiB: a 30 MiB file was one part and chunks never shrank.
assert.ok(cfg.tusPartCount(30 * 1024 * 1024) > 1, "30 MiB should now be several parts");
assert.equal(cfg.tusPartCount(30 * 1024 * 1024), 7);
assert.equal(cfg.tusPartCount(3 * 1024 * 1024), 1);
assert.ok(cfg.TUS_MIN_CHUNK <= 1024 * 1024, "chunk floor must be small");
assert.equal(cfg.TUS_MIN_PART, 4 * 1024 * 1024);

const partMax = cfg.tusPartMaxChunk("cellular", 4.3 * 1024 * 1024);
assert.ok(partMax < 2 * 1024 * 1024, "4 MiB part caps chunk around 1 MiB");

// Simulated 1 Mbps link (125 kB/s): initial chunk must be far below the old 8 MiB.
const seed = cfg.initialTusChunk("cellular", 125_000, partMax);
assert.ok(seed > 0 && seed < 1024 * 1024, `initial chunk ${seed} too large for slow link`);
assert.equal(seed, 375_000); // 125 kB/s * 3 s

// Measured 300 kB/s -> ~0.9 MiB chunk (~3 s airtime), not a forced 8 MiB.
const adapted = cfg.tusChunkForRate(300_000, partMax);
assert.equal(adapted, 900_000);
assert.ok(adapted < 8 * 1024 * 1024);

// Fast link (10 MB/s) adapts upward but respects the part cap.
assert.equal(cfg.tusChunkForRate(10 * 1024 * 1024, partMax), partMax);
assert.equal(cfg.tusChunkForRate(10 * 1024 * 1024, 64 * 1024 * 1024), 30 * 1024 * 1024);

// Pipelining is enabled after the probe on slow links too (old gate: >4 MB/s).
assert.equal(cfg.tusPipelineWindow(false), 1);
assert.equal(cfg.tusPipelineWindow(true), 2);

console.log("PASS: slow-link TUS tuning helpers");

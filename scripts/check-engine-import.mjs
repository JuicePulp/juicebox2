// Runtime check: the compatibility shim and the full module graph load in Node.
import assert from "node:assert/strict";

const mod = await import(new URL("../crates/juicefront/static/js/upload/engine.js", import.meta.url));
assert.equal(typeof mod.JuiceboxEngine, "function", "JuiceboxEngine must be a class");
for (const name of ["start", "ensureUploadSession", "extractServerId", "generateId"]) {
  assert.equal(typeof mod.JuiceboxEngine[name], "function", `JuiceboxEngine.${name} missing`);
}
assert.equal(mod.JuiceboxEngine.extractServerId("https://x/f/abc123.txt"), "abc123");
const id = mod.JuiceboxEngine.generateId();
assert.ok(typeof id === "string" && id.length > 0);
console.log("OK: JuiceboxEngine graph loads and public API works");

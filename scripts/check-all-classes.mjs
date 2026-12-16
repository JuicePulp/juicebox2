// Loads every first-party JS module with a minimal DOM stub and verifies its
// exported Juicebox<Component> class is present and has static members.
import fs from "node:fs";
import path from "node:path";

const mockEl = () => ({
  style: {}, innerHTML: "", textContent: "", dataset: {},
  classList: { toggle() {}, add() {}, remove() {}, contains: () => false },
  appendChild() {}, append() {}, remove() {}, setAttribute() {}, removeAttribute() {}, addEventListener() {},
  removeEventListener() {}, hasAttribute: () => false, getAttribute: () => null,
  closest: () => null, focus() {}, click() {}, insertAdjacentHTML() {},
  querySelector: () => mockEl(), querySelectorAll: () => [],
});
globalThis.document = {
  getElementById: () => mockEl(),
  querySelector: () => mockEl(),
  querySelectorAll: () => [],
  documentElement: { lang: "en", dataset: {}, hasAttribute: () => false, getAttribute: () => null, setAttribute() {}, removeAttribute() {}, classList: { toggle() {}, add() {}, remove() {} } },
  body: { appendChild() {}, append() {}, hasAttribute: () => false, getAttribute: () => null, setAttribute() {}, removeAttribute() {}, classList: { toggle() {}, add() {}, remove() {} } },
  createElement: () => mockEl(),
  addEventListener() {},
  readyState: "complete",
};
globalThis.window = { addEventListener() {}, location: { href: "http://localhost/" } };
Object.defineProperty(globalThis, "navigator", { value: { connection: null, userAgent: "" }, configurable: true });
globalThis.location = { href: "http://localhost/" };
globalThis.localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
globalThis.self = globalThis;
globalThis.MutationObserver = class { constructor() {} observe() {} disconnect() {} takeRecords() { return []; } };

const root = path.join(process.cwd(), "crates/juicefront/static/js");
const SPECIAL = {
  "engine.js": "JuiceboxEngine",
  "i18n.js": "JuiceboxI18n",
  "qr.js": "JuiceboxQr",
  "netdebug.js": "JuiceboxNetDebug",
  "tus.js": "JuiceboxTus",
};
const classNameFor = (file) => {
  if (SPECIAL[path.basename(file)]) return SPECIAL[path.basename(file)];
  const base = path.basename(file, ".js");
  if (SPECIAL[base]) return SPECIAL[base];
  return "Juicebox" + base.split("-").map((p) => p[0].toUpperCase() + p.slice(1)).join("");
};

const files = [];
const walk = (dir) => {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) {
      if (path.basename(dir) !== "vendor" || e.name !== "vendor") walk(p);
    } else if (e.name.endsWith(".js")) files.push(p);
  }
};
walk(root);

let failures = 0;
for (const file of files) {
  if (file.includes(`${path.sep}vendor${path.sep}`)) continue;
  const name = classNameFor(file);
  try {
    const mod = await import(pathToFileURL(file).href);
    if (typeof mod[name] !== "function") {
      console.error(`${path.relative(root, file)}: missing export ${name}`);
      failures++;
    } else if (Object.getOwnPropertyNames(mod[name]).length < 2) {
      console.error(`${path.relative(root, file)}: ${name} has no static members`);
      failures++;
    }
  } catch (err) {
    console.error(`${path.relative(root, file)}: load failed: ${err.message}`);
    failures++;
  }
}
console.log(failures ? `${failures} module(s) failed` : `OK: ${files.filter(f => !f.includes("vendor")).length} modules expose their Juicebox class`);
process.exit(failures ? 1 : 0);

function pathToFileURL(p) {
  return new URL(`file://${p}`);
}

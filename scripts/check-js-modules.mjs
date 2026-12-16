// Static check: every relative JS import resolves and every named import exists.
import fs from "node:fs";
import path from "node:path";

const root = path.join(process.cwd(), "crates/juicefront/static/js");
const files = [];
const walk = (dir) => {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p);
    else if (e.name.endsWith(".js")) files.push(p);
  }
};
walk(root);

const exportedNames = (src) => {
  const names = new Set();
  for (const m of src.matchAll(/export\s+(?:async\s+)?function\s+(\w+)/g)) names.add(m[1]);
  for (const m of src.matchAll(/export\s+(?:const|let|class)\s+(\w+)/g)) names.add(m[1]);
  for (const m of src.matchAll(/export\s*\{([^}]+)\}/g)) {
    for (const part of m[1].split(",")) {
      const bits = part.trim().split(/\s+as\s+/);
      const name = bits[bits.length - 1].trim();
      if (name) names.add(name);
    }
  }
  return names;
};

let errors = 0;
const cache = new Map();
const exportsOf = (file) => {
  if (!cache.has(file)) cache.set(file, exportedNames(fs.readFileSync(file, "utf8")));
  return cache.get(file);
};

for (const file of files) {
  const src = fs.readFileSync(file, "utf8");
  for (const m of src.matchAll(/(?:import|export)\s+([\s\S]*?)\s+from\s+["'](\.\.?\/[^"']+)["']/g)) {
    const spec = m[2];
    const target = path.resolve(path.dirname(file), spec);
    if (!fs.existsSync(target)) {
      console.error(`${path.relative(root, file)}: missing ${spec}`);
      errors++;
      continue;
    }
    const clause = m[1];
    const braces = clause.match(/\{([^}]*)\}/);
    if (!braces) continue;
    const available = exportsOf(target);
    for (const part of braces[1].split(",")) {
      const name = part.trim().split(/\s+as\s+/)[0].trim();
      if (name && !available.has(name)) {
        console.error(`${path.relative(root, file)}: ${spec} does not export ${name}`);
        errors++;
      }
    }
  }
  for (const m of src.matchAll(/await\s+import\(\s*["'](\.\.?\/[^"']+)["']\s*\)/g)) {
    const target = path.resolve(path.dirname(file), m[1]);
    if (!fs.existsSync(target)) {
      console.error(`${path.relative(root, file)}: missing dynamic import ${m[1]}`);
      errors++;
    }
  }
}

if (errors) {
  console.error(`${errors} module error(s)`);
  process.exit(1);
}
console.log(`OK: ${files.length} JS modules, all relative imports and named exports resolve`);

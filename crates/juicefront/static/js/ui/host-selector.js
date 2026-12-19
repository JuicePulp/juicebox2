import { JuiceboxUtil } from "../core/util.js"
const { readCookie, writeCookie, formatSize } = JuiceboxUtil;
import { JuiceboxUploadConfig } from "../upload/upload-config.js"
const { mergeMaxFileSizeMaps, readMaxFileSizeMap } = JuiceboxUploadConfig;
import { JuiceboxSounds } from "./sounds.js"
const { playSound } = JuiceboxSounds;
const PING_TIMEOUT_MS = 6000;
const PING_ROUNDS = 3;
const PING_MAX_CONSECUTIVE_FAILURES = 2;
function str(root, key, fallback) {
  return root.getAttribute(`data-str-${key}`) || fallback;
}
function readSavedHost() {
  try {
    const ls = localStorage.getItem("juicebox_host") || "";
    if (ls.trim())
      return ls.trim();
  } catch {}
  return readCookie("juicebox_host").trim();
}
// The cookie matters for SSR: the server picks the host before this script runs.
function saveHost(url) {
  try {
    localStorage.setItem("juicebox_host", url);
  } catch {}
  writeCookie("juicebox_host", url, 30 * 86400);
  const input = document.querySelector("[data-host-input]");
  if (input)
    input.value = url;
}
function syncConfigBits(cfg) {
  const serverCfg = document.getElementById("server-config");
  if (serverCfg) {
    if (typeof cfg.max_file_size_bytes === "number" && cfg.max_file_size_bytes > 0) {
      const currentGlobal = Number(serverCfg.getAttribute("data-max-file-size-bytes"));
      const nextGlobal = Number.isFinite(currentGlobal) && currentGlobal > 0
        ? Math.min(currentGlobal, cfg.max_file_size_bytes)
        : cfg.max_file_size_bytes;
      serverCfg.setAttribute("data-max-file-size-bytes", String(nextGlobal));
    }
    if (cfg.max_file_size_by_ttl_hours && typeof cfg.max_file_size_by_ttl_hours === "object") {
      const merged = mergeMaxFileSizeMaps(readMaxFileSizeMap(), cfg.max_file_size_by_ttl_hours);
      serverCfg.setAttribute("data-max-file-size-by-ttl-hours", JSON.stringify(merged));
    }
    if (Array.isArray(cfg.allowed_ttl_hours))
      serverCfg.setAttribute("data-allowed-ttl-hours", JSON.stringify(cfg.allowed_ttl_hours));
    if (typeof cfg.default_ttl_hours === "number")
      serverCfg.setAttribute("data-default-ttl-hours", String(cfg.default_ttl_hours));
    if (cfg.danger_level)
      serverCfg.setAttribute("data-danger-level", String(cfg.danger_level));
    if (typeof cfg.quick_link === "boolean")
      serverCfg.setAttribute("data-quick-link", String(cfg.quick_link));
  }
  if (cfg.danger_level) {
    try {
      localStorage.setItem("juicebox_danger_level", String(cfg.danger_level));
    } catch {}
  }
}
function versionOf(cfg) {
  return typeof cfg.version === "string" ? cfg.version.trim().replace(/^v/i, "") : "";
}
function addChip(parent, text, cls) {
  const b = document.createElement("span");
  b.className = cls;
  b.textContent = text;
  parent.appendChild(b);
  return b;
}
function layoutBadges(badges) {
  const chips = badges.querySelector("[data-hostsel-chips]");
  const more = badges.querySelector("[data-hostsel-more]");
  const menu = badges.querySelector("[data-hostsel-more-menu]");
  const label = badges.querySelector("[data-hostsel-more-label]");
  if (!chips || !more || !menu || !label)
    return;
  while (menu.firstChild)
    chips.appendChild(menu.firstChild);
  more.hidden = true;
  more.open = false;
  let guard = chips.children.length;
  while (guard-- > 0 && chips.children.length > 1 && chips.scrollWidth > chips.clientWidth + 1)
    menu.insertBefore(chips.lastChild, menu.firstChild);
  const n = menu.children.length;
  label.textContent = `+${n}`;
  more.hidden = n === 0;
}
export function initHostSelector() {
  const rootEl = document.getElementById("hst");
  if (!rootEl || rootEl.dataset.hostselInit === "1")
    return;
  const root = rootEl;
  root.dataset.hostselInit = "1";
  const rows = Array.from(root.querySelectorAll("[data-hostsel-row]")).map((row) => ({
    row,
    url: row.getAttribute("data-url") || "",
    name: row.getAttribute("data-name") || "",
    auto: row.hasAttribute("data-auto"),
    state: row.hasAttribute("data-auto") ? "online" : "unknown",
    latencyMs: null,
    cfg: null,
    storage: null
  }));
  const statusLine = root.querySelector("[data-hostsel-statusline]");
  const search = root.querySelector("[data-hostsel-search]");
  const onlineOnly = root.querySelector("[data-hostsel-online-only]");
  const sortSel = root.querySelector("[data-hostsel-sort]");
  const pingAllBtn = root.querySelector("[data-hostsel-ping-all]");
  const setStatusLine = (msg) => {
    if (statusLine)
      statusLine.textContent = msg;
  };
  function renderRow(s) {
    const dot = s.row.querySelector("[data-hostsel-dot]");
    const latency = s.row.querySelector("[data-hostsel-latency]");
    const status = s.row.querySelector("[data-hostsel-status]");
    const badges = s.row.querySelector("[data-hostsel-badges]");
    const pingBtn = s.row.querySelector("[data-hostsel-ping]");
    if (dot)
      dot.setAttribute("data-state", s.state);
    if (latency)
      latency.textContent = s.auto ? "" : s.latencyMs === null ? "-" : `${Math.round(s.latencyMs)} ms`;
    if (status)
      status.textContent = s.state === "online" ? str(root, "online", "Online") : s.state === "offline" ? str(root, "offline", "Offline") : s.state === "checking" ? str(root, "checking", "Pinging...") : "";
    if (badges) {
      badges.innerHTML = "";
      const chips = document.createElement("span");
      chips.className = "hostsel-chips";
      chips.setAttribute("data-hostsel-chips", "");
      const more = document.createElement("details");
      more.className = "hostsel-more";
      more.setAttribute("data-hostsel-more", "");
      more.hidden = true;
      const summary = document.createElement("summary");
      summary.setAttribute("data-hostsel-more-label", "");
      const menu = document.createElement("div");
      menu.className = "hostsel-more__menu";
      menu.setAttribute("data-hostsel-more-menu", "");
      more.appendChild(summary);
      more.appendChild(menu);
      badges.appendChild(chips);
      badges.appendChild(more);
      if (s.state === "online" && s.cfg) {
        const version = versionOf(s.cfg);
        if (version)
          addChip(chips, `v${version}`, "hostsel-badge");
        else
          addChip(chips, str(root, "version-unknown", "version unknown"), "hostsel-badge hostsel-badge--unknown");
      }
      layoutBadges(badges);
    }
    renderMeter(s);
    if (pingBtn) {
      pingBtn.disabled = s.state === "checking";
      const label = pingBtn.querySelector("[data-hostsel-ping-label]");
      if (label)
        label.textContent = s.state === "checking" ? str(root, "pinging", "...") : str(root, "ping", "Ping");
    }
  }
  // Fullness meter: the fill is the used share of the host's disk, so a full
  // bar means little storage left. The title spells out the free space.
  function renderMeter(s) {
    const meter = s.row.querySelector("[data-hostsel-meter]");
    if (!meter)
      return;
    const total = s.storage ? Number(s.storage.total_bytes) : NaN;
    const free = s.storage ? Number(s.storage.free_bytes) : NaN;
    if (s.state !== "online" || !Number.isFinite(total) || total <= 0 || !Number.isFinite(free)) {
      meter.hidden = true;
      return;
    }
    const freeRatio = Math.min(1, Math.max(0, free / total));
    const usedPct = Math.round((1 - freeRatio) * 100);
    const fill = meter.querySelector("[data-hostsel-meter-fill]");
    if (fill)
      fill.style.width = `${usedPct}%`;
    meter.hidden = false;
    const level = freeRatio <= 0.1 ? "full" : freeRatio <= 0.3 ? "warn" : "ok";
    if (level === "full" && meter.getAttribute("data-level") !== "full")
      playSound("warning", { emphasis: "subtle" });
    meter.setAttribute("data-level", level);
    meter.setAttribute("aria-valuenow", String(usedPct));
    const text = `${formatSize(free)} ${str(root, "free", "free")} / ${formatSize(total)}`;
    meter.setAttribute("aria-valuetext", text);
    meter.title = text;
  }
  function markSelected(url) {
    for (const s of rows) {
      const current = s.row.querySelector("[data-hostsel-current]");
      const useBtn = s.row.querySelector("[data-hostsel-use]");
      const active = s.url === url;
      s.row.toggleAttribute("data-selected", active);
      if (current)
        current.hidden = !active;
      if (useBtn) {
        useBtn.disabled = active;
        const label = useBtn.querySelector("[data-hostsel-use-label]");
        if (label)
          label.textContent = active ? str(root, "selected", "In use") : str(root, "select", "Use");
      }
    }
  }
function medianMs(samples) {
  if (samples.length === 0)
    return null;
  const sorted = [...samples].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}
async function fetchStorage(url) {
  try {
    const res = await fetch(`${url}/api/storage`, {
      signal: AbortSignal.timeout(PING_TIMEOUT_MS),
      headers: { Accept: "application/json" }
    });
    if (!res.ok)
      return null;
    const data = await res.json();
    return data !== null && typeof data === "object" && !Array.isArray(data) ? data : null;
  } catch {
    return null;
  }
}
async function pingOnce(s) {
  const t0 = performance.now();
  try {
    const res = await fetch(`${s.url}/api/config`, {
      signal: AbortSignal.timeout(PING_TIMEOUT_MS),
      headers: { Accept: "application/json" }
    });
    if (!res.ok)
      throw new Error(`status ${res.status}`);
    const cfg = await res.json();
    // `max_file_size_bytes` distinguishes a JuiceHost from any other 200 response.
    if (cfg === null || typeof cfg !== "object" || Array.isArray(cfg) || !("max_file_size_bytes" in cfg)) {
      throw new Error("not a JuiceHost node");
    }
    return { ms: performance.now() - t0, cfg };
  } catch {
    return null;
  }
}
  async function pingRow(s) {
    if (s.auto) {
      s.state = "online";
      renderRow(s);
      return;
    }
    if (s.state === "checking")
      return;
    // A browser blocks http pings from an https page, so report it as offline instead of hanging.
    if (s.url.startsWith("http://") && window.location.protocol === "https:") {
      s.state = "offline";
      s.latencyMs = null;
      renderRow(s);
      return;
    }
    s.state = "checking";
    renderRow(s);
    // Disk metrics are independent of latency; fill the meter when they land.
    fetchStorage(s.url).then((storage) => {
      s.storage = storage;
      renderRow(s);
    });
    const samples = [];
    let failures = 0;
    let cfg = null;
    for (let round = 0; round < PING_ROUNDS; round++) {
      const sample = await pingOnce(s);
      if (sample === null) {
        failures++;
        if (failures >= PING_MAX_CONSECUTIVE_FAILURES)
          break;
        continue;
      }
      failures = 0;
      cfg = sample.cfg;
      samples.push(sample.ms);
      s.latencyMs = medianMs(samples);
      renderRow(s);
    }
    if (samples.length === 0) {
      s.state = "offline";
      s.latencyMs = null;
      s.cfg = null;
      playSound("warning", { emphasis: "subtle" });
    } else {
      s.cfg = cfg;
      s.state = "online";
      s.latencyMs = medianMs(samples);
    }
    renderRow(s);
    if (pendingSelect === s) {
      pendingSelect = null;
      if (s.state === "online")
        selectRow(s);
    }
    applyFilters();
  }
  function pingAll() {
    if (typeof document !== "undefined" && document.hidden)
      return;
    setStatusLine(str(root, "checking", "Pinging..."));
    const manual = rows.filter((s) => !s.auto);
    Promise.allSettled(manual.map((s) => pingRow(s))).then(() => {
      const online = manual.filter((s) => s.state === "online").length;
      setStatusLine(`${online}/${manual.length} ${str(root, "online", "Online").toLowerCase()}`);
      // The ping results are in but nothing was chosen yet: ready to pick,
      // or a warning when every host is down.
      playSound(online > 0 ? "ready" : "warning", { emphasis: "subtle" });
    });
  }
  function applyFilters() {
    const q = (search?.value || "").trim().toLowerCase();
    const onlyOnline = !!onlineOnly?.checked;
    const mode = sortSel?.value || "latency";
    for (const section of root.querySelectorAll("[data-hostsel-section]")) {
      const list = section.querySelector("[data-hostsel-list]");
      const empty = section.querySelector("[data-hostsel-empty]");
      const sectionRows = rows.filter((s) => list?.contains(s.row));
      let visible = 0;
      for (const s of sectionRows) {
        const hay = `${s.name} ${s.url}`.toLowerCase();
        const ok = (!q || hay.includes(q)) && (!onlyOnline || s.state === "online");
        s.row.hidden = !ok;
        if (ok)
          visible++;
      }
      if (empty)
        empty.hidden = visible > 0;
      if (list) {
        const ordered = sectionRows.filter((s) => !s.row.hidden).sort((a, b) => {
          if (a.auto !== b.auto)
            return a.auto ? -1 : 1;
          if (mode === "name")
            return a.name.localeCompare(b.name);
          const al = a.latencyMs ?? Number.POSITIVE_INFINITY;
          const bl = b.latencyMs ?? Number.POSITIVE_INFINITY;
          return al - bl;
        });
        for (const s of ordered)
          list.appendChild(s.row);
      }
    }
  }
  function selectRow(s) {
    // An empty saved host means auto: the upload router or current origin decides.
    if (s.auto) {
      saveHost("");
      markSelected("");
      setStatusLine(str(root, "applied", "Host applied"));
      location.hash = "#cfg";
      return;
    }
    if (s.state !== "online" || !s.cfg)
      return;
    saveHost(s.url);
    syncConfigBits(s.cfg);
    window.dispatchEvent(new CustomEvent("juicehost-config-updated", { detail: s.cfg }));
    markSelected(s.url);
    setStatusLine(str(root, "applied", "Host applied"));
    location.hash = "#cfg";
  }
  let pendingSelect = null;
  function activateRow(s) {
    if (s.state === "online") {
      selectRow(s);
      return;
    }
    if (s.state === "offline") {
      playSound("warning", { emphasis: "subtle" });
      return;
    }
    pendingSelect = s;
    pingRow(s);
  }
  root.addEventListener("click", (e) => {
    const t = e.target;
    if (!t || (t.closest && t.closest("a, button, input, select, textarea, details")))
      return;
    const row = t.closest ? t.closest("[data-hostsel-row]") : null;
    if (!row)
      return;
    const s = rows.find((r) => r.row === row);
    if (s)
      activateRow(s);
  });
  root.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" && e.key !== " ")
      return;
    const target = e.target;
    const row = target && target.closest ? target.closest("[data-hostsel-row]") : null;
    if (!row || (target.closest && target.closest("details")))
      return;
    e.preventDefault();
    const s = rows.find((r) => r.row === row);
    if (s)
      activateRow(s);
  });
  search?.addEventListener("input", applyFilters);
  onlineOnly?.addEventListener("change", applyFilters);
  sortSel?.addEventListener("change", applyFilters);
  pingAllBtn?.addEventListener("click", pingAll);
  let resizeTimer = 0;
  const relayoutBadges = () => {
    for (const el of root.querySelectorAll("[data-hostsel-badges]"))
      layoutBadges(el);
  };
  window.addEventListener("resize", () => {
    window.clearTimeout(resizeTimer);
    resizeTimer = window.setTimeout(relayoutBadges, 150);
  });
  markSelected(readSavedHost());
  rows.forEach(renderRow);
  applyFilters();
  let pinged = false;
  const maybePing = () => {
    if (location.hash === "#hst") {
      relayoutBadges();
      if (!pinged) {
        pinged = true;
        pingAll();
      }
    }
  };
  window.addEventListener("hashchange", maybePing);
  document.addEventListener("DOMContentLoaded", () => {
    pinged = false;
    maybePing();
  });
  if (document.fonts && document.fonts.ready)
    document.fonts.ready.then(relayoutBadges);
  maybePing();
}
document.addEventListener("DOMContentLoaded", initHostSelector);
initHostSelector();

/** Public API for JuiceboxHostSelector. */
export class JuiceboxHostSelector {
  static initHostSelector = initHostSelector;
}

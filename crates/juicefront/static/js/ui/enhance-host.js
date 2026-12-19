import { JuiceboxUtil } from "../core/util.js"
const { formatMaxSize, readCookie, writeCookie } = JuiceboxUtil;
import { JuiceboxUploadConfig } from "../upload/upload-config.js"
const { mergeMaxFileSizeMaps, readMaxFileSizeMap } = JuiceboxUploadConfig;
import { JuiceboxPresence } from "./presence.js"
const { clearHostGlow, shouldGlowHost } = JuiceboxPresence;
import { JuiceboxSounds } from "./sounds.js"
const { setSoundEnabled, soundTheme, setSoundTheme, soundVolume, previewVolume } = JuiceboxSounds;
import { JuiceboxHaptics } from "./haptics.js"
const { hapticsEnabled, setHapticsEnabled } = JuiceboxHaptics;
import { JuiceboxDither } from "../upload/dither.js"
const { paintDitherOverlay, clearDitherOverlay, repaintDitherOverlay } = JuiceboxDither;

var MOTION_KEY = "juicebox_reduce_motion";
var SOUND_KEY = "juicebox_sound";

function readMotionReduced() {
  try {
    return localStorage.getItem(MOTION_KEY) === "1";
  } catch {
    return false;
  }
}

function applyMotionReduced(on) {
  try {
    localStorage.setItem(MOTION_KEY, on ? "1" : "0");
  } catch {}
  try {
    document.documentElement.toggleAttribute("data-motion-reduce", !!on);
  } catch {}
}

function readSoundEnabled() {
  try {
    return localStorage.getItem(SOUND_KEY) !== "0";
  } catch {
    return true;
  }
}
export function readSelectedHost() {
  const input = document.querySelector("[data-host-input]");
  if (input && input.value.trim())
    return input.value.trim();
  return "";
}
export function readQuickLinkEnabled() {
  return localStorage.getItem("juicebox_quick_link") === "true";
}
/** Server-enforced blocked-types level; `high` until config overrides it. */
export function readDangerLevel() {
  return localStorage.getItem("juicebox_danger_level") || "high";
}
export function initHostGlow() {
  const btn = document.querySelector("[data-host-btn]");
  if (!btn)
    return;
  const observer = new MutationObserver(() => {
    if (location.hash === "#cfg" || location.hash === "#hst") {
      clearHostGlow();
    }
  });
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["hash"] });
  btn.addEventListener("click", clearHostGlow);
  if (shouldGlowHost()) {
    import("./presence.js").then(({ isAppMode }) => {
      if (isAppMode()) {
        btn.classList.add("host-btn--glow");
      }
    });
  }
  window.addEventListener("juicebox-app-mode", (e) => {
    if (e.detail.connected && shouldGlowHost()) {
      btn.classList.add("host-btn--glow");
    } else {
      btn.classList.remove("host-btn--glow");
    }
  });
}
const BLOCKED_TYPES_I18N = {
  en: {
    none: "All file types allowed.",
    low: "Blocks executable files, installers, DLLs, and disk images.",
    medium: "Blocks executable files, installers, DLLs, disk images, shell scripts, batch files, and PowerShell scripts.",
    high: "Blocks executable files, installers, DLLs, disk images, shell scripts, batch files, PowerShell scripts, JavaScript, HTML/SVG, PHP, and Python files."
  },
  es: {
    none: "Todos los tipos de archivo están permitidos.",
    low: "Bloquea archivos ejecutables, instaladores, DLL e imágenes de disco.",
    medium: "Bloquea archivos ejecutables, instaladores, DLL, imágenes de disco, scripts de shell, scripts por lotes y scripts de PowerShell.",
    high: "Bloquea archivos ejecutables, instaladores, DLL, imágenes de disco, scripts de shell, scripts por lotes, scripts de PowerShell, JavaScript, HTML/SVG, PHP y Python."
  },
  fr: {
    none: "Tous les types de fichiers sont autorisés.",
    low: "Bloque les fichiers exécutables, les installateurs, les DLL et les images disque.",
    medium: "Bloque les fichiers exécutables, les installateurs, les DLL, les images disque, les scripts shell, les scripts batch et les scripts PowerShell.",
    high: "Bloque les fichiers exécutables, les installateurs, les DLL, les images disque, les scripts shell, les scripts batch, les scripts PowerShell, JavaScript, HTML/SVG, PHP et Python."
  },
  ru: {
    none: "Все типы файлов разрешены.",
    low: "Блокирует исполняемые файлы, установщики, DLL и образы дисков.",
    medium: "Блокирует исполняемые файлы, установщики, DLL, образы дисков, shell-скрипты, bat-файлы и PowerShell-скрипты.",
    high: "Блокирует исполняемые файлы, установщики, DLL, образы дисков, shell-скрипты, bat-файлы, PowerShell-скрипты, JavaScript, HTML/SVG, PHP и Python."
  },
  ja: {
    none: "すべてのファイル形式OK。",
    low: "実行ファイル、インストーラー、DLL、ディスクイメージをブロック。",
    medium: "実行ファイル、インストーラー、DLL、ディスクイメージ、シェルスクリプト、バッチファイル、PowerShellスクリプトをブロック。",
    high: "実行ファイル、インストーラー、DLL、ディスクイメージ、シェルスクリプト、バッチファイル、PowerShellスクリプト、JavaScript、HTML/SVG、PHP、Pythonファイルをブロック。"
  }
};
function updateDangerLevelDisplay(level, locale) {
  const el = document.querySelector("[data-blocked-types-text]");
  if (!el)
    return;
  const lang = locale && BLOCKED_TYPES_I18N[locale] ? locale : "en";
  const text = BLOCKED_TYPES_I18N[lang][level] || BLOCKED_TYPES_I18N[lang].high;
  el.textContent = text;
}
export function updateDropMaxSize(bytes) {
  const el = document.querySelector("[data-drop-max-template]");
  if (!el)
    return;
  const tpl = el.getAttribute("data-drop-max-template") || "Max upload size: {size}";
  const size = document.createElement("span");
  size.setAttribute("data-drop-max-size", "");
  size.textContent = formatMaxSize(bytes);
  const [before, after] = tpl.split("{size}");
  el.textContent = "";
  el.append(before ?? "", size, after ?? "");
}
const HOST_CHECK_FAILURES = {
  empty: "[X] Enter an address",
  invalid: "[X] Invalid address",
  scheme: "[X] Use http(s) only",
  mixed: "[X] HTTPS page, HTTP server",
  status: "[X] Server error",
  notjuicebox: "[X] Not a juicebox server",
  timeout: "[X] Timed out",
  blocked: "[X] Blocked by browser (CORS)",
  unreachable: "[X] Unreachable"
};
function parseHostUrl(host) {
  let raw = host.trim();
  if (!raw)
    return "empty";
  if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(raw))
    raw = `https://${raw}`;
  let url;
  try {
    url = new URL(raw);
  } catch {
    return "invalid";
  }
  if (url.protocol !== "http:" && url.protocol !== "https:")
    return "scheme";
  if (!url.hostname)
    return "invalid";
  return { base: url.origin, scheme: url.protocol };
}
/** Probes `<host>/api/config`; a `TypeError` is ambiguous, so a `no-cors` retry decides between `unreachable` and `blocked`. */
async function fetchHostConfig(host) {
  const parsed = parseHostUrl(host);
  if (typeof parsed === "string") {
    return { ok: false, reason: parsed };
  }
  // Browsers refuse http subresources from an https page before the request is even sent.
  if (parsed.scheme === "http:" && window.location.protocol === "https:") {
    return { ok: false, reason: "mixed" };
  }
  try {
    const res = await fetch(`${parsed.base}/api/config`, {
      method: "GET",
      signal: AbortSignal.timeout(5000)
    });
    if (!res.ok)
      return { ok: false, reason: "status" };
    const cfg = await res.json();
    if (cfg === null || typeof cfg !== "object" || Array.isArray(cfg)) {
      return { ok: false, reason: "notjuicebox" };
    }
    const record = cfg;
    if (!("max_file_size_bytes" in record) || !("default_ttl_hours" in record)) {
      return { ok: false, reason: "notjuicebox" };
    }
    return { ok: true, cfg: record };
  } catch (err) {
    if (err instanceof DOMException && (err.name === "AbortError" || err.name === "TimeoutError")) {
      return { ok: false, reason: "timeout" };
    }
    if (err instanceof TypeError) {
      const reachable = await fetch(`${parsed.base}/api/config`, {
        method: "GET",
        mode: "no-cors",
        signal: AbortSignal.timeout(5000)
      }).then(() => true).catch(() => false);
      return { ok: false, reason: reachable ? "blocked" : "unreachable" };
    }
    return { ok: false, reason: "unreachable" };
  }
}
export function enhanceHostSelector(locale) {
  const input = document.querySelector("[data-host-input]");
  const checkBtn = document.querySelector("[data-host-check]");
  const applyBtn = document.querySelector("[data-host-apply]");
  const status = document.querySelector("[data-host-status]");
  if (!input || !checkBtn || !applyBtn || !status)
    return;
  const saved = localStorage.getItem("juicebox_host") || readCookie("juicebox_host");
  if (saved)
    input.value = saved;
  const saveHost = () => {
    const val = input.value.trim();
    localStorage.setItem("juicebox_host", val);
    // Mirrored into a 30-day cookie so the choice travels with requests to the server.
    writeCookie("juicebox_host", val, 2592000);
  };
  input.addEventListener("change", saveHost);
  input.addEventListener("blur", saveHost);
  const quickLinkToggle = document.querySelector("[data-quick-link-toggle]");
  if (quickLinkToggle) {
    quickLinkToggle.checked = readQuickLinkEnabled();
    quickLinkToggle.addEventListener("change", () => {
      localStorage.setItem("juicebox_quick_link", quickLinkToggle.checked ? "true" : "false");
    });
  }
  const pwInput = document.querySelector("[data-upload-password]");
  const pwHint = document.querySelector("[data-upload-password-hint]");
  var syncPwState = null;
  // Stored in plaintext and restored on load so encrypted drop zones stay armed across reloads.
  if (pwInput) {
    try {
      const savedPw = localStorage.getItem("juicebox_upload_password") || "";
      if (savedPw && !pwInput.value) pwInput.value = savedPw;
    } catch {}
    syncPwState = function () {
      const has = !!((pwInput.value || "").trim());
      try {
        if (has) localStorage.setItem("juicebox_upload_password", pwInput.value.trim());
        else localStorage.removeItem("juicebox_upload_password");
      } catch {}
      if (pwHint) pwHint.hidden = !has;
      const indicators = document.querySelectorAll("[data-upload-password-indicator]");
      for (let i = 0; i < indicators.length; i++) indicators[i].hidden = !has;
      const zones = document.querySelectorAll("[data-drop-zone]");
      const locks = document.querySelectorAll("[data-upload-lock]");
      for (let i = 0; i < zones.length; i++) {
        zones[i].classList.toggle("is-encrypted", has);
        if (has) {
          paintDitherOverlay(zones[i]);
          if (!zones[i].dataset.ditherObserved) {
            zones[i].dataset.ditherObserved = "1";
            new ResizeObserver(() => {
              if (zones[i].classList.contains("is-encrypted")) repaintDitherOverlay(zones[i]);
            }).observe(zones[i]);
          }
        } else {
          clearDitherOverlay(zones[i]);
        }
      }
      for (let i = 0; i < locks.length; i++) locks[i].hidden = !has;
      const dropText = document.querySelector("[data-drop-text]");
      if (dropText) {
        const plain = dropText.getAttribute("data-drop-text");
        const enc = dropText.getAttribute("data-drop-text-encrypted");
        if (has && enc) dropText.textContent = enc;
        else if (!has && plain) dropText.textContent = plain;
      }
    };
    pwInput.addEventListener("input", syncPwState);
    syncPwState();
  }
  const soundToggle = document.querySelector("[data-sound-toggle]");
  const soundThemeSelect = document.querySelector("[data-sound-theme-select]");
  const soundVolumeInput = document.querySelector("[data-sound-volume]");
  const syncSoundControls = () => {
    const on = soundToggle ? soundToggle.checked : readSoundEnabled();
    if (soundThemeSelect) soundThemeSelect.disabled = !on;
    if (soundVolumeInput) soundVolumeInput.disabled = !on;
  };
  if (soundToggle) {
    soundToggle.checked = readSoundEnabled();
    soundToggle.addEventListener("change", () => {
      setSoundEnabled(soundToggle.checked);
      syncSoundControls();
    });
  }
  if (soundThemeSelect) {
    soundThemeSelect.value = soundTheme();
    soundThemeSelect.addEventListener("change", () => {
      setSoundTheme(soundThemeSelect.value);
    });
  }
  if (soundVolumeInput) {
    soundVolumeInput.value = String(Math.round(soundVolume() * 100));
    soundVolumeInput.addEventListener("input", () => {
      previewVolume(Number(soundVolumeInput.value) / 100);
    });
  }
  syncSoundControls();
  const hapticsToggle = document.querySelector("[data-haptics-toggle]");
  if (hapticsToggle) {
    hapticsToggle.checked = hapticsEnabled();
    hapticsToggle.addEventListener("change", () => {
      setHapticsEnabled(hapticsToggle.checked);
    });
  }
  const motionToggle = document.querySelector("[data-motion-toggle]");
  if (motionToggle) {
    motionToggle.checked = readMotionReduced();
    motionToggle.addEventListener("change", () => {
      applyMotionReduced(motionToggle.checked);
    });
  }
  const linkVariantsToggle = document.querySelector("[data-link-variants-toggle]");
  if (linkVariantsToggle) {
    try {
      linkVariantsToggle.checked = localStorage.getItem("juicebox_link_variants") !== "false";
    } catch {
      linkVariantsToggle.checked = true;
    }
    linkVariantsToggle.addEventListener("change", () => {
      try {
        localStorage.setItem("juicebox_link_variants", linkVariantsToggle.checked ? "true" : "false");
      } catch {}
      document.body.classList.toggle("hide-url-variants", !linkVariantsToggle.checked);
    });
  }
  updateDangerLevelDisplay(readDangerLevel(), locale);
  const serverCfg = document.getElementById("server-config");
  if (serverCfg) {
    const ql = serverCfg.getAttribute("data-quick-link");
    const dl = serverCfg.getAttribute("data-danger-level");
    if (ql === "false" && quickLinkToggle) {
      quickLinkToggle.disabled = true;
      quickLinkToggle.checked = false;
      localStorage.setItem("juicebox_quick_link", "false");
    } else if (ql === "true" && quickLinkToggle) {
      quickLinkToggle.disabled = false;
      if (localStorage.getItem("juicebox_quick_link") === null) {
        localStorage.setItem("juicebox_quick_link", "false");
      }
    }
    if (dl) {
      localStorage.setItem("juicebox_danger_level", dl);
      updateDangerLevelDisplay(dl, locale);
    }
  } else {
    fetch("/api/config", { signal: AbortSignal.timeout(5000) }).then((r) => r.json()).then((cfg) => {
      if (!cfg.quick_link && quickLinkToggle) {
        quickLinkToggle.disabled = true;
        quickLinkToggle.checked = false;
        localStorage.setItem("juicebox_quick_link", "false");
      }
      if (cfg.password_links === false) {
        var pwWrap = document.querySelector("[data-upload-password-wrap]");
        if (pwWrap) pwWrap.hidden = true;
      }
      if (cfg.danger_level) {
        localStorage.setItem("juicebox_danger_level", cfg.danger_level);
        updateDangerLevelDisplay(cfg.danger_level, locale);
      }
    }).catch(() => {
      if (quickLinkToggle) {
        quickLinkToggle.disabled = true;
      }
      updateDangerLevelDisplay(readDangerLevel(), locale);
    });
  }
  const applyConfig = (cfg) => {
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
    if (typeof cfg.max_file_size_bytes === "number") {
      const checked = document.querySelector('input[name="ttl_hours"]:checked');
      const hours = Number(checked ? checked.value : cfg.default_ttl_hours);
      const caps = readMaxFileSizeMap();
      const scaled = caps[String(hours)];
      const globalMax = Number(serverCfg?.getAttribute("data-max-file-size-bytes")) || cfg.max_file_size_bytes;
      updateDropMaxSize(typeof scaled === "number" ? scaled : globalMax);
    }
    if (cfg.danger_level) {
      const dl = String(cfg.danger_level);
      localStorage.setItem("juicebox_danger_level", dl);
      updateDangerLevelDisplay(dl, locale);
    }
    if (!cfg.quick_link && quickLinkToggle) {
      quickLinkToggle.disabled = true;
      quickLinkToggle.checked = false;
      localStorage.setItem("juicebox_quick_link", "false");
    } else if (cfg.quick_link && quickLinkToggle) {
      quickLinkToggle.disabled = false;
    }
    window.dispatchEvent(new CustomEvent("juicehost-config-updated", { detail: cfg }));
  };
  const validateHost = async () => {
    const host = input.value.trim();
    if (!host) {
      status.textContent = "No host entered - using default";
      return null;
    }
    status.textContent = "checking...";
    const result = await fetchHostConfig(host);
    if (result.ok) {
      status.textContent = "[O] Valid";
      status.style.color = "var(--green-500)";
      return result.cfg;
    }
    status.textContent = HOST_CHECK_FAILURES[result.reason] ?? "[X] unreachable";
    status.style.color = "";
    return null;
  };
  checkBtn.addEventListener("click", async () => {
    checkBtn.disabled = true;
    try {
      await validateHost();
    } finally {
      checkBtn.disabled = false;
    }
  });
  applyBtn.addEventListener("click", async () => {
    applyBtn.disabled = true;
    try {
      if (syncPwState) syncPwState();
      const cfg = await validateHost();
      if (!cfg)
        return;
      saveHost();
      applyConfig(cfg);
      status.textContent = "[O] Applied";
      status.style.color = "var(--green-500)";
    } finally {
      applyBtn.disabled = false;
    }
  });

  
  
  const doneBtn = document.querySelector("[data-host-done]");
  if (doneBtn) {
    doneBtn.addEventListener("click", async (e) => {
      e.preventDefault();
      if (syncPwState) syncPwState();
      const cfg = await validateHost();
      if (cfg) {
        saveHost();
        applyConfig(cfg);
      }
      // modals.js owns the close animation; fall back to a plain hash change.
      if (typeof window.JuiceboxCloseModal === "function") window.JuiceboxCloseModal();
      else window.location.hash = "!";
    });
  }

  
  
  let gateTimer = 0;
  const refreshApplyGate = async () => {
    const host = input.value.trim();
    if (!host) {
      applyBtn.disabled = true;
      return;
    }
    let ok = false;
    try {
      ok = (await fetchHostConfig(host)).ok;
    } catch {
      ok = false;
    }
    applyBtn.disabled = !ok;
  };
  input.addEventListener("input", () => {
    clearTimeout(gateTimer);
    applyBtn.disabled = true;
    gateTimer = setTimeout(refreshApplyGate, 450);
  });
  refreshApplyGate();
}

/** Public API for JuiceboxEnhanceHost. */
export class JuiceboxEnhanceHost {
  static readSelectedHost = readSelectedHost;
  static readQuickLinkEnabled = readQuickLinkEnabled;
  static readDangerLevel = readDangerLevel;
  static initHostGlow = initHostGlow;
  static updateDropMaxSize = updateDropMaxSize;
  static enhanceHostSelector = enhanceHostSelector;
}

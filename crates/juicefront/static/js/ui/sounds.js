import { bind, play, setEnabled, setTheme, themes } from "../vendor/cuelume/index.js";

var STORE_KEY = "juicebox_sound";
var THEME_KEY = "juicebox_sound_theme";
var lastBurst = Object.create(null);
// same sound within 600ms is dropped so bursts do not stack
var BURST_GAP_MS = 600;

function storedEnabled() {
  try {
    var raw = localStorage.getItem(STORE_KEY);
    if (raw === "0") return false;
  } catch {}
  return true;
}

export function soundEnabled() {
  return storedEnabled();
}

function applyEnabled(on) {
  try {
    setEnabled(on);
  } catch {}
  try {
    localStorage.setItem(STORE_KEY, on ? "1" : "0");
  } catch {}
  try {
    document.documentElement.toggleAttribute("data-sound-off", !on);
  } catch {}
}

function storedTheme() {
  try {
    var raw = localStorage.getItem(THEME_KEY);
    if (raw && themes.includes(raw)) return raw;
  } catch {}
  return "default";
}

function applyTheme(name) {
  try {
    setTheme(name);
  } catch {}
  try {
    localStorage.setItem(THEME_KEY, name);
  } catch {}
}

function sound(name, opts) {
  if (!storedEnabled()) return;
  try {
    var now = Date.now();
    if (now - (lastBurst[name] || 0) < BURST_GAP_MS) return;
    lastBurst[name] = now;
    play(name, opts);
  } catch {}
}

function toggle() {
  var next = !storedEnabled();
  applyEnabled(next);
  if (next) sound("toggle");
  return next;
}

try {
  document.addEventListener(
    "pointerdown",
    function warmup() {
      document.removeEventListener("pointerdown", warmup, true);
      if (!storedEnabled()) return;
      try {
        // iOS blocks audio until a gesture; play silence on the first one to unlock
        play("tap", { volume: 0 });
      } catch {}
    },
    true,
  );
} catch {}

try {
  if (typeof window !== "undefined" && !window.__juiceboxCuelumeBound) {
    window.__juiceboxCuelumeBound = true;
    bind();
  }
} catch {}
applyEnabled(storedEnabled());
applyTheme(storedTheme());

export function playSound(name, opts) {
  sound(name, opts);
}

export function setSoundEnabled(on) {
  applyEnabled(!!on);
  if (on) sound("toggle");
}

export function soundTheme() {
  return storedTheme();
}

export function setSoundTheme(name) {
  applyTheme(name);
  sound("toggle");
}

window.JuiceSounds = {
  play: sound,
  toggle: toggle,
  isEnabled: storedEnabled,
};

/** Public API for JuiceboxSounds. */
export class JuiceboxSounds {
  static soundEnabled = soundEnabled;
  static playSound = playSound;
  static setSoundEnabled = setSoundEnabled;
  static soundTheme = soundTheme;
  static setSoundTheme = setSoundTheme;
}

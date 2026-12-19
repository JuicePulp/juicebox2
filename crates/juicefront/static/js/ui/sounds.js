import { bind, play, setEnabled, setTheme, setVolume, themes } from "../vendor/cuelume/index.js";

var STORE_KEY = "juicebox_sound";
var THEME_KEY = "juicebox_sound_theme";
var VOLUME_KEY = "juicebox_sound_volume";
var DEFAULT_VOLUME = 0.7;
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

function storedVolume() {
  try {
    var raw = localStorage.getItem(VOLUME_KEY);
    if (raw !== null) {
      var value = Number(raw);
      if (Number.isFinite(value)) return Math.min(1, Math.max(0, value));
    }
  } catch {}
  return DEFAULT_VOLUME;
}

function applyVolume(value) {
  var clamped = Math.min(1, Math.max(0, Number(value) || 0));
  try {
    setVolume(clamped);
  } catch {}
  try {
    localStorage.setItem(VOLUME_KEY, String(clamped));
  } catch {}
}

/** One-shot cue without the burst gap; open/close feedback must always answer. */
export function playCue(name, opts) {
  try {
    play(name, opts);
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
applyVolume(storedVolume());

export function playSound(name, opts) {
  sound(name, opts);
}

export function setSoundEnabled(on) {
  // Play the cancel cue before muting so it is still audible.
  if (!on && storedEnabled()) {
    try {
      play("delete", { volume: 1 });
    } catch {}
  }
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

export function soundVolume() {
  return storedVolume();
}

export function setSoundVolume(value) {
  applyVolume(value);
}

/** Applies the volume and plays a short cue at it so the level is audible. */
export function previewVolume(value) {
  applyVolume(value);
  try {
    // The slider is a number changing, so it speaks with the count voice.
    play("count", { volume: 1, emphasis: "subtle" });
  } catch {}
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
  static soundVolume = soundVolume;
  static setSoundVolume = setSoundVolume;
  static previewVolume = previewVolume;
  static playCue = playCue;
}

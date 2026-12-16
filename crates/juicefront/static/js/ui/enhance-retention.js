import { JuiceboxUploadConfig } from "../upload/upload-config.js"
const { readAllowedTtlHours, readDefaultTtlHours } = JuiceboxUploadConfig;;
import { JuiceboxI18n } from "../core/i18n.js"
const { ttlLabel } = JuiceboxI18n;;
import { JuiceboxSounds } from "./sounds.js"
const { playSound } = JuiceboxSounds;;
const { soundEnabled } = JuiceboxSounds;;
import { play } from "../vendor/cuelume/index.js";
import { JuiceboxHaptics } from "./haptics.js"
const { haptic } = JuiceboxHaptics;;

function scrubTick(direction) {
  if (!soundEnabled()) return;
  try {
    play("select", { emphasis: "subtle", volume: 0.35, direction: direction });
  } catch {}
}

let lastRetentionBuzzAt = 0;
// Pointer moves arrive faster than the haptic engine can render; coalesce the buzzes.
const RETENTION_TICK_MIN_MS = 30;
function retentionTick() {
  const now = (typeof performance !== "undefined" && performance.now) ? performance.now() : Date.now();
  if (now - lastRetentionBuzzAt < RETENTION_TICK_MIN_MS) return;
  lastRetentionBuzzAt = now;
  haptic("tick");
}

// Hiding the scrollbar shifts the layout, so record its width in a CSS variable first.
function lockPageScroll() {
  try {
    const root = document.documentElement;
    const scrollbarWidth = window.innerWidth - root.clientWidth;
    if (scrollbarWidth > 0) {
      root.style.setProperty("--rtt-scrollbar-width", `${scrollbarWidth}px`);
      root.classList.add("rtt-scrollbar-compensate");
    }
    document.body.classList.add("rtt-scrolllock");
    root.classList.add("rtt-scrolllock");
  } catch {}
}

function unlockPageScroll() {
  try {
    document.body.classList.remove("rtt-scrolllock");
    const root = document.documentElement;
    root.classList.remove("rtt-scrolllock");
    root.classList.remove("rtt-scrollbar-compensate");
    root.style.removeProperty("--rtt-scrollbar-width");
  } catch {}
}

const TTL_STORAGE_KEY = "juicebox_ttl_hours";

function readStoredTtl() {
  try {
    return localStorage.getItem(TTL_STORAGE_KEY);
  } catch {
    return null;
  }
}

function storeTtl(hours) {
  try {
    localStorage.setItem(TTL_STORAGE_KEY, hours);
  } catch {}
}

function ttlTier(hours) {
  const h = Number(hours);
  if (!Number.isFinite(h)) return 1;
  if (h < 1) return 0;
  if (Number.isInteger(h / 24)) return 2;
  return 1;
}

/** Rebuilds the radio list, preferring the stored choice, then the server default, then the first allowed value. */
function buildOptions(fieldset, locale, allowed, def, stored) {
  fieldset.innerHTML = "";
  let prevTier = null;
  let checkedValue = null;
  if (stored !== null && allowed.some((h) => String(h) === stored)) {
    checkedValue = stored;
  } else if (allowed.includes(def)) {
    checkedValue = String(def);
  } else if (allowed.length > 0) {
    checkedValue = String(allowed[0]);
  }
  let tierEl = null;
  const ensureTier = () => {
    if (!tierEl) {
      tierEl = document.createElement("div");
      tierEl.className = "rtt-tier";
      fieldset.appendChild(tierEl);
    }
    return tierEl;
  };
  for (const hours of allowed) {
    const tier = ttlTier(hours);
    if (prevTier !== null && prevTier !== tier) {
      const divider = document.createElement("span");
      divider.className = "rtt-divider";
      divider.setAttribute("aria-hidden", "true");
      fieldset.appendChild(divider);
      tierEl = null;
    }
    prevTier = tier;
    const label = document.createElement("label");
    label.className = "rtt-option";
    label.setAttribute("data-no-buzz", "");
    const input = document.createElement("input");
    input.type = "radio";
    input.name = "ttl_hours";
    input.value = String(hours);
    input.checked = String(hours) === checkedValue;
    const span = document.createElement("span");
    span.textContent = ttlLabel(locale, hours);
    label.append(input, span);
    ensureTier().appendChild(label);
  }
  return Array.from(fieldset.querySelectorAll('input[type="radio"]'));
}

function domValues(fieldset) {
  return Array.from(fieldset.querySelectorAll('input[type="radio"]')).map((r) => r.value);
}

function sameValueSet(a, b) {
  if (a.length !== b.length) return false;
  const set = new Set(a);
  return b.every((v) => set.has(v));
}

function applyStoredCheck(fieldset, allowed, def, stored) {
  var want = null;
  if (stored !== null && allowed.some((h) => String(h) === stored)) {
    want = stored;
  } else if (allowed.includes(def)) {
    want = String(def);
  } else if (allowed.length > 0) {
    want = String(allowed[0]);
  }
  if (want === null) return;
  fieldset.querySelectorAll('input[type="radio"]').forEach(function (r) {
    r.checked = r.value === want;
  });
}

function resolveOptions(card, locale) {
  const fieldset = card.querySelector(".rtt-options");
  if (!fieldset) return null;
  const allowed = readAllowedTtlHours();
  const def = readDefaultTtlHours();
  if (allowed.length === 0) {
    return Array.from(fieldset.querySelectorAll('input[type="radio"]'));
  }
  const stored = readStoredTtl();
  if (sameValueSet(domValues(fieldset), allowed.map(String))) {
    applyStoredCheck(fieldset, allowed, def, stored);
    return Array.from(fieldset.querySelectorAll('input[type="radio"]'));
  }
  return buildOptions(fieldset, locale, allowed, def, stored);
}

function syncStored(card) {
  const stored = readStoredTtl();
  if (stored === null) return;
  const radios = Array.from(card.querySelectorAll('.rtt-options input[type="radio"]'));
  if (radios.some((r) => r.value === stored)) {
    radios.forEach((r) => (r.checked = r.value === stored));
  }
}

/** Splits a label like `"2d"` into number and unit so the readout can animate the plural `s` separately. */
function splitRetentionLabel(label) {
  const m = String(label || "").match(/^(\d+(?:\.\d+)?)(.*)$/);
  const num = m ? m[1] : "";
  const unit = m ? m[2].trim() : "";
  const hasS = unit.endsWith("s") && unit.length > 1;
  return {
    number: num,
    unit: unit,
    base: hasS ? unit.slice(0, -1) : unit,
    hasS: hasS,
  };
}

function prefersReducedMotion() {
  try {
    if (document.documentElement.hasAttribute("data-motion-reduce")) return true;
  } catch {}
  try {
    return !!(window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches);
  } catch {
    return false;
  }
}

function ensureValueWrap(labelGroup) {
  let wrap = labelGroup.querySelector(".rttvalue-container");
  if (!wrap) {
    wrap = document.createElement("div");
    wrap.className = "rttvalue-container";
    wrap.setAttribute("aria-hidden", "true");
    labelGroup.appendChild(wrap);
  }
  return wrap;
}

/** Enhances the fieldset; the returned handle's `destroy()` removes listeners and generated DOM so `rebuildRetention` avoids duplicates. */
export function enhanceRetention(card, locale = "en") {
  const toolbar = card.querySelector("[data-rttoolbar]");
  const fieldset = toolbar?.querySelector(".rtt-options");
  if (!toolbar || !fieldset) return;
  const radios = resolveOptions(card, locale);
  if (!radios || radios.length === 0) return;
  try {
    fieldset.querySelectorAll("label.rtt-option:not([data-no-buzz])").forEach((el) => el.setAttribute("data-no-buzz", ""));
  } catch {}
  const labelGroup = toolbar.querySelector(".rttlabel-group");
  const labels = radios.map((r) => (r.nextElementSibling && r.nextElementSibling.textContent || "").trim());
  const valueWrap = labelGroup ? ensureValueWrap(labelGroup) : null;
  let lastIndex = radios.findIndex((r) => r.checked);
  if (lastIndex < 0) lastIndex = 0;
  let cleanupTimer = 0;

  const setValue = (i, animate = true) => {
    if (!valueWrap) return;
    const nw = splitRetentionLabel(labels[i] || "");

    let wrapper = valueWrap.querySelector(".rttvalue-wrapper");
    if (!wrapper) {
      wrapper = document.createElement("div");
      wrapper.className = "rttvalue-wrapper";
      wrapper.innerHTML =
        '<span class="rttnumber"></span><span class="rttunit-base"></span>';
      wrapper.querySelector(".rttnumber").textContent = nw.number;
      wrapper.querySelector(".rttunit-base").textContent = nw.base;
      if (nw.hasS) {
        const s = document.createElement("span");
        s.className = "rttunit-s";
        s.textContent = "s";
        wrapper.appendChild(s);
      }
      valueWrap.appendChild(wrapper);
      lastIndex = i;
      return;
    }
    if (i === lastIndex) return;

    const isUp = i > lastIndex;
    const exitClass = isUp ? "animate-up-exit" : "animate-down-exit";
    const enterClass = isUp ? "animate-up-enter" : "animate-down-enter";
    const old = splitRetentionLabel(labels[lastIndex] || "");

    clearTimeout(cleanupTimer);
    wrapper.querySelectorAll("[data-exit-clone]").forEach((el) => el.remove());

    const numberEl = wrapper.querySelector(".rttnumber");
    const baseEl = wrapper.querySelector(".rttunit-base");
    let suffixEl = wrapper.querySelector(".rttunit-s");
    const baseChanged = old.base !== nw.base;
    const suffixChanges = old.hasS !== nw.hasS || old.base !== nw.base;

    if (!animate || prefersReducedMotion()) {
      clearTimeout(cleanupTimer);
      wrapper.querySelectorAll("[data-exit-clone]").forEach((el) => el.remove());
      numberEl.textContent = nw.number;
      numberEl.className = "rttnumber";
      baseEl.textContent = nw.base;
      baseEl.className = "rttunit-base";
      if (suffixChanges) {
        if (suffixEl) {
          suffixEl.remove();
          suffixEl = null;
        }
        if (nw.hasS) {
          const s = document.createElement("span");
          s.className = "rttunit-s";
          s.textContent = "s";
          wrapper.appendChild(s);
        }
      }
      lastIndex = i;
      return;
    }

    const wr = wrapper.getBoundingClientRect();
    const toRemove = [];
    const cloneExit = (el, cls) => {
      const rect = el.getBoundingClientRect();
      const exit = el.cloneNode(true);
      exit.removeAttribute("id");
      exit.dataset.exitClone = "";
      exit.style.position = "absolute";
      exit.style.left = (rect.left - wr.left) + "px";
      exit.style.top = (rect.top - wr.top) + "px";
      exit.style.width = rect.width + "px";
      exit.style.margin = "0";
      exit.style.pointerEvents = "none";
      exit.className = cls;
      wrapper.appendChild(exit);
      toRemove.push(exit);
    };

    cloneExit(numberEl, "rttnumber " + exitClass);
    if (baseChanged) cloneExit(baseEl, "rttunit-base " + exitClass);

    if (suffixChanges && suffixEl) {
      cloneExit(suffixEl, "rttunit-s " + exitClass);
      suffixEl.remove();
      suffixEl = null;
    }

    numberEl.textContent = nw.number;
    numberEl.className = "rttnumber";
    baseEl.textContent = nw.base;
    baseEl.className = "rttunit-base";
    if (suffixChanges && nw.hasS) {
      const s = document.createElement("span");
      s.className = "rttunit-s " + enterClass;
      s.textContent = "s";
      wrapper.appendChild(s);
      window.setTimeout(() => {
        s.className = "rttunit-s";
      }, 200);
    }
    requestAnimationFrame(() => {
      numberEl.classList.add(enterClass);
      if (baseChanged) baseEl.classList.add(enterClass);
    });
    cleanupTimer = window.setTimeout(() => {
      toRemove.forEach((el) => el.remove());
    }, 200);
    lastIndex = i;
  };
  setValue(lastIndex);

  const stabilizeValueWidth = () => {
    if (!valueWrap) return;
    const wrapper = valueWrap.querySelector(".rttvalue-wrapper");
    if (!wrapper) return;
    const numberEl = wrapper.querySelector(".rttnumber");
    const baseEl = wrapper.querySelector(".rttunit-base");
    if (!numberEl || !baseEl) return;
    const prevNumber = numberEl.textContent || "";
    const prevBase = baseEl.textContent || "";
    const liveS = wrapper.querySelector(".rttunit-s:not([data-exit-clone])");
    if (liveS) liveS.remove();
    let max = 0;
    for (const text of labels) {
      const part = splitRetentionLabel(text);
      numberEl.textContent = part.number;
      baseEl.textContent = part.base;
      let tmp = null;
      if (part.hasS) {
        tmp = document.createElement("span");
        tmp.className = "rttunit-s";
        tmp.textContent = "s";
        wrapper.appendChild(tmp);
      }
      max = Math.max(max, wrapper.offsetWidth);
      if (tmp) tmp.remove();
    }
    numberEl.textContent = prevNumber;
    baseEl.textContent = prevBase;
    const current = splitRetentionLabel(labels[lastIndex] || "");
    if (current.hasS && !wrapper.querySelector(".rttunit-s:not([data-exit-clone])")) {
      const s = document.createElement("span");
      s.className = "rttunit-s";
      s.textContent = "s";
      wrapper.appendChild(s);
    }
    valueWrap.style.minWidth = Math.ceil(max) + "px";
  };
  stabilizeValueWidth();
  try {
    if (document.fonts && document.fonts.ready) {
      document.fonts.ready.then(() => {
        stabilizeValueWidth();
      });
    }
  } catch {}

  let lastTicked = radios.find((r) => r.checked)?.value ?? null;
  const orderOf = (value) => radios.findIndex((r) => r.value === value);
  let lastDirection = "forward";
  const applyIndex = (i) => {
    const radio = radios[i];
    if (!radio || radio.checked) return;
    radio.checked = true;
    lastDirection = i >= orderOf(lastTicked) ? "forward" : "back";
    lastTicked = radio.value;
    storeTtl(radio.value);
    setValue(i);
    preview(i);
    scrubTick(lastDirection);
    retentionTick();
  };
  const onChange = (e) => {
    const target = e.target;
    if (target && target.name === "ttl_hours" && target.checked) {
      storeTtl(target.value);
      const direction = orderOf(target.value) >= orderOf(lastTicked) ? "forward" : "back";
      lastTicked = target.value;
      playSound("select", { emphasis: "subtle", direction });
      retentionTick();
      const i = radios.findIndex((r) => r.value === target.value);
      if (i >= 0) {
        setValue(i);
        preview(i);
      }
    }
  };
  fieldset.addEventListener("change", onChange);

  let drag = null;
  let endTimers = [];
  const labelOf = new Map(radios.map((r) => [r, r.closest("label")]));
  const optionFromPoint = (clientX, clientY) => {
    const el = document.elementFromPoint(clientX, clientY);
    const hit = el ? el.closest("label.rtt-option") : null;
    if (hit && fieldset.contains(hit)) {
      const at = radios.findIndex((r) => labelOf.get(r) === hit);
      if (at >= 0) return { index: at, label: hit };
    }
    let best = -1;
    let bestD = Infinity;
    for (let k = 0; k < radios.length; k++) {
      const lab = labelOf.get(radios[k]);
      if (!lab) continue;
      const rect = lab.getBoundingClientRect();
      const dx = clientX - (rect.left + rect.width / 2);
      const dy = clientY - (rect.top + rect.height / 2);
      const dist = dx * dx + dy * dy;
      if (dist < bestD) {
        bestD = dist;
        best = k;
      }
    }
    return { index: best, label: best >= 0 ? labelOf.get(radios[best]) : null };
  };
  let previewIndex = -1;
  const preview = (index) => {
    if (index === previewIndex) return;
    previewIndex = index;
    const radio = radios[index];
    if (radio) {
      setValue(index, false);
    } else {
      const checked = radios.findIndex((r) => r.checked);
      if (checked >= 0) setValue(checked, false);
    }
    card.dispatchEvent(new CustomEvent("juicebox-retention-preview", {
      bubbles: true,
      detail: { hours: radio ? Number(radio.value) : null },
    }));
  };
  const previewAtPoint = (clientX, clientY) => {
    const hit = optionFromPoint(clientX, clientY);
    if (hit.index >= 0) preview(hit.index);
  };
  const onPointerDown = (e) => {
    if (drag) return;
    if (e.pointerType === "mouse" && e.button !== 0) return;
    for (const t of endTimers) clearTimeout(t);
    endTimers = [];
    drag = { id: e.pointerId, startX: e.clientX, startY: e.clientY, moved: false, touch: e.pointerType !== "mouse" };
    if (drag.touch) {
      // Touch captures up front; the mouse waits for the movement threshold so clicks still work.
      try {
        fieldset.setPointerCapture(e.pointerId);
      } catch {}
    }
  };
  const ensureThumb = () => {
    let thumb = fieldset.querySelector(".rtt-dragthumb");
    if (!thumb) {
      thumb = document.createElement("div");
      thumb.className = "rtt-dragthumb";
      thumb.setAttribute("aria-hidden", "true");
      fieldset.appendChild(thumb);
    }
    return thumb;
  };
  const currentLabelText = () => {
    const checked = fieldset.querySelector('input[name="ttl_hours"]:checked');
    const label = checked ? checked.closest("label") : null;
    const span = label ? label.querySelector("span") : null;
    return (span && span.textContent || "").trim();
  };
  const moveThumbToSelection = (thumb) => {
    const checked = fieldset.querySelector('input[name="ttl_hours"]:checked');
    const label = checked ? checked.closest("label") : null;
    if (!label) return;
    const fieldRect = fieldset.getBoundingClientRect();
    const labelRect = label.getBoundingClientRect();
    thumb.style.left = (labelRect.left + labelRect.width / 2 - fieldRect.left) + "px";
    thumb.style.top = (labelRect.top + labelRect.height / 2 - fieldRect.top) + "px";
    thumb.style.maxWidth = "none";
    thumb.style.width = labelRect.width + "px";
    thumb.style.height = labelRect.height + "px";
    thumb.style.borderRadius = getComputedStyle(label).borderRadius;
  };
  const moveThumbFree = (clientX) => {
    const thumb = ensureThumb();
    const fieldRect = fieldset.getBoundingClientRect();
    const x = Math.min(Math.max(clientX, fieldRect.left), fieldRect.right);
    thumb.style.transition = "none";
    thumb.style.width = "";
    thumb.style.height = "";
    thumb.style.borderRadius = "";
    thumb.style.maxWidth = "";
    thumb.style.top = "";
    thumb.style.left = (x - fieldRect.left) + "px";
  };
  let lastPointer = null;
  const onPointerMove = (e) => {
    if (!drag) {
      lastPointer = { x: e.clientX, y: e.clientY };
      previewAtPoint(e.clientX, e.clientY);
      return;
    }
    if (e.pointerId !== drag.id) return;
    if (!drag.moved && Math.hypot(e.clientX - drag.startX, e.clientY - drag.startY) < 8) return;
    if (!drag.moved) {
      drag.moved = true;
      try {
        fieldset.setPointerCapture(e.pointerId);
      } catch {}
      lockPageScroll();
      fieldset.classList.add("rtt-dragging");
      const thumb = ensureThumb();
      thumb.textContent = currentLabelText();
      thumb.style.transition = "none";
      thumb.classList.add("on");
    }
    drag.moved = true;
    e.preventDefault();
    const hit = optionFromPoint(e.clientX, e.clientY);
    if (hit.index >= 0) applyIndex(hit.index);
    const thumb = ensureThumb();
    thumb.textContent = currentLabelText();
    if (drag.touch) {
      moveThumbToSelection(thumb);
    } else {
      moveThumbFree(e.clientX);
    }
  };
  const endDrag = (e) => {
    if (!drag || e.pointerId !== drag.id) return;
    const wasDrag = drag.moved;
    drag = null;
    unlockPageScroll();
    fieldset.classList.remove("rtt-dragging");
    const thumb = fieldset.querySelector(".rtt-dragthumb");
    if (thumb && wasDrag) {
      thumb.style.transition = "left 0.18s ease-out, top 0.18s ease-out, width 0.18s ease-out, height 0.18s ease-out, border-radius 0.18s ease-out, opacity 0.15s ease-out";
      moveThumbToSelection(thumb);
      endTimers.push(window.setTimeout(() => {
        thumb.style.transition = "opacity 0.15s ease-out";
        thumb.classList.remove("on");
      }, 190));
      endTimers.push(window.setTimeout(() => {
        thumb.remove();
      }, 380));
    } else if (thumb) {
      thumb.remove();
    }
    if (wasDrag) {
      playSound("select", { emphasis: "subtle", direction: lastDirection });
      haptic("tap");
    }
  };
  const blockTouchMove = (e) => {
    if (drag && drag.moved) e.preventDefault();
  };
  const onPointerLeave = () => {
    lastPointer = null;
    if (!drag) preview(-1);
  };
  const onFocusIn = (e) => {
    const target = e.target;
    if (!target || target.name !== "ttl_hours") return;
    const i = radios.indexOf(target);
    if (i >= 0) preview(i);
  };
  const onFocusOut = () => {
    if (drag) return;
    window.setTimeout(() => {
      if (!fieldset.contains(document.activeElement)) preview(-1);
    }, 0);
  };
  let scrollFrame = 0;
  const onScroll = () => {
    if (drag) return;
    cancelAnimationFrame(scrollFrame);
    scrollFrame = requestAnimationFrame(() => {
      const rect = fieldset.getBoundingClientRect();
      previewAtPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
    });
  };
  const onWheel = (e) => {
    if (fieldset.scrollWidth <= fieldset.clientWidth || Math.abs(e.deltaY) <= Math.abs(e.deltaX)) return;
    e.preventDefault();
    fieldset.scrollLeft += e.deltaY;
    lastPointer = { x: e.clientX, y: e.clientY };
    previewAtPoint(e.clientX, e.clientY);
  };
  let windowScrollFrame = 0;
  const onWindowScroll = () => {
    if (drag || !lastPointer) return;
    cancelAnimationFrame(windowScrollFrame);
    windowScrollFrame = requestAnimationFrame(() => {
      if (!lastPointer) return;
      const el = document.elementFromPoint(lastPointer.x, lastPointer.y);
      if (!el || !fieldset.contains(el)) {
        preview(-1);
        return;
      }
      previewAtPoint(lastPointer.x, lastPointer.y);
    });
  };
  fieldset.addEventListener("pointerdown", onPointerDown);
  fieldset.addEventListener("pointermove", onPointerMove);
  fieldset.addEventListener("pointerleave", onPointerLeave);
  fieldset.addEventListener("pointerup", endDrag);
  fieldset.addEventListener("pointercancel", endDrag);
  fieldset.addEventListener("touchmove", blockTouchMove, { passive: false });
  fieldset.addEventListener("focusin", onFocusIn);
  fieldset.addEventListener("focusout", onFocusOut);
  fieldset.addEventListener("scroll", onScroll, { passive: true });
  fieldset.addEventListener("wheel", onWheel, { passive: false });
  window.addEventListener("scroll", onWindowScroll, { passive: true });
  return {
    destroy() {
      fieldset.removeEventListener("change", onChange);
      fieldset.removeEventListener("pointerdown", onPointerDown);
      fieldset.removeEventListener("pointermove", onPointerMove);
      fieldset.removeEventListener("pointerleave", onPointerLeave);
      fieldset.removeEventListener("pointerup", endDrag);
      fieldset.removeEventListener("pointercancel", endDrag);
      fieldset.removeEventListener("touchmove", blockTouchMove);
      fieldset.removeEventListener("focusin", onFocusIn);
      fieldset.removeEventListener("focusout", onFocusOut);
      fieldset.removeEventListener("scroll", onScroll);
      fieldset.removeEventListener("wheel", onWheel);
      window.removeEventListener("scroll", onWindowScroll);
      cancelAnimationFrame(scrollFrame);
      cancelAnimationFrame(windowScrollFrame);
      unlockPageScroll();
      drag = null;
      fieldset.classList.remove("rtt-dragging");
      clearTimeout(cleanupTimer);
      if (valueWrap) {
        valueWrap.querySelectorAll("[data-exit-clone]").forEach((el) => el.remove());
        valueWrap.remove();
      }
    },
  };
}

export function rebuildRetention(card, locale = "en", destroyFn) {
  if (destroyFn) destroyFn();
  const fieldset = card.querySelector(".rtt-options");
  if (fieldset) {
    const allowed = readAllowedTtlHours();
    const def = readDefaultTtlHours();
    if (allowed.length > 0) {
      const stored = readStoredTtl();
      buildOptions(fieldset, locale, allowed, def, stored);
    } else {
      syncStored(card);
    }
  } else {
    syncStored(card);
  }
  return enhanceRetention(card, locale);
}

/** Public API for JuiceboxEnhanceRetention. */
export class JuiceboxEnhanceRetention {
  static enhanceRetention = enhanceRetention;
  static rebuildRetention = rebuildRetention;
}

import { JuiceboxUtil } from "../core/util.js"
const { announce } = JuiceboxUtil;
import { JuiceboxApi } from "../core/api.js"
const { publicFile } = JuiceboxApi;
import { JuiceboxI18n } from "../core/i18n.js"
const { t } = JuiceboxI18n;
import { JuiceboxSounds } from "./sounds.js"
const { playSound } = JuiceboxSounds;
import { JuiceboxUploadErrors } from "../upload/upload-errors.js"
const { formatError } = JuiceboxUploadErrors;

var iconCache = null;
var iconCounter = 0;

function iconStore() {
  if (!iconCache) {
    try {
      iconCache = JSON.parse(document.getElementById("jb-icons").textContent || "{}");
    } catch {
      iconCache = {};
    }
  }
  return iconCache;
}

/** Inlines an SVG from the `#jb-icons` sprite; ids get a per-call suffix so copies cannot share gradients. */
export function iconHTML(name, size, className) {
  var raw = iconStore()[name] || "";
  if (!raw) return "";
  var uid = "j" + iconCounter++;
  var cls = className ? ' class="' + className + '"' : "";
  return raw
    .replace("<svg", '<svg width="' + size + '" height="' + size + '"' + cls + ' style="display:block;shape-rendering:crispEdges"')
    .replace(/id="([^"]+)"/g, 'id="$1-' + uid + '"')
    .replace(/url\(#([^)]+)\)/g, "url(#$1-" + uid + ")");
}

export function iconForMime(mime) {
  mime = mime || "";
  if (mime.indexOf("image/") === 0) return "image";
  if (mime.indexOf("video/") === 0) return "video";
  if (mime.indexOf("audio/") === 0) return "audio-waveform";
  if (/spreadsheet|csv|excel/.test(mime)) return "presentation";
  if (/archive|zip|gzip|rar|7z|tar|bzip|xz|compress|zstd/.test(mime)) return "archive";
  if (/wordprocessingml|presentationml/.test(mime)) return "file-text";
  if (/json|xml|javascript|ecmascript|typescript|html|css/.test(mime)) return "code";
  return "file-text";
}

export function extIcon(name) {
  if (/\.(png|jpg|jpeg|gif|webp|svg|avif|bmp|ico)$/i.test(name)) return "image";
  if (/\.(mp4|webm|avi|mov|mkv)$/i.test(name)) return "video";
  if (/\.(mp3|wav|ogg|flac|aac)$/i.test(name)) return "audio-waveform";
  if (/\.(xlsx?|csv)$/i.test(name)) return "presentation";
  if (/\.(zip|gz|tar|rar|7z|bz2|xz|zst)$/i.test(name)) return "archive";
  if (/\.(json|xml|js|ts|html|css)$/i.test(name)) return "code";
  return "file-text";
}

/**
 * Display an upload failure with its specific message AND INTEGER code visible.
 * `locale` is ignored on purpose: the shared taxonomy is always specific and
 * the numeric code is appended by `formatError` as `message [1234]`, so nothing
 * collapses into a generic "network error". formatError accepts numbers, digit
 * strings and legacy names, so callers may pass any of those.
 */
export function vanityMsg(locale, errorCode, rawMessage) {
  return formatError(errorCode, rawMessage);
}

export function copyBarStrings(locale) {
  return {
    title: t(locale, "upload.copy_bar_title"),
    aria: t(locale, "upload.copy_bar_aria"),
    copied: t(locale, "upload.copy_bar_copied"),
    announceMsg: t(locale, "upload.copy_bar_announce"),
  };
}

export function urlVariantLabels(locale) {
  return {
    group: t(locale, "files.url_variants"),
    preview: t(locale, "files.url_preview"),
    raw: t(locale, "files.url_raw"),
    download: t(locale, "files.url_download"),
  };
}

export function urlVariantsEnabled() {
  try {
    return localStorage.getItem("juicebox_link_variants") !== "false";
  } catch {
    return true;
  }
}

export function applyUrlVariantsVisibility() {
  if (typeof document === "undefined") return;
  document.body.classList.toggle("hide-url-variants", !urlVariantsEnabled());
}

export function makeUrlVariantToggle(variants, labels) {
  if (!variants || !variants.raw) return null;
  labels = labels || {};
  var group = document.createElement("div");
  group.className = "url-variants";
  group.setAttribute("data-url-variants", "");
  group.setAttribute("role", "group");
  if (labels.group) group.setAttribute("aria-label", labels.group);
  var defs = [
    ["preview", variants.preview, labels.preview],
    ["raw", variants.raw, labels.raw],
    ["download", variants.download, labels.download],
  ];
  for (var i = 0; i < defs.length; i++) {
    (function (key, url, label) {
      var btn = document.createElement("button");
      btn.type = "button";
      btn.className = "url-variant" + (key === "preview" ? " is-active" : "");
      btn.setAttribute("data-variant", key);
      btn.setAttribute("data-url", url || "");
      btn.textContent = label || key;
      group.appendChild(btn);
    })(defs[i][0], defs[i][1], defs[i][2]);
  }
  return group;
}

function switchUrlVariant(btn) {
  var group = btn.closest("[data-url-variants]");
  if (!group) return;
  var buttons = group.querySelectorAll(".url-variant");
  var previousIndex = -1;
  var nextIndex = -1;
  for (var i = 0; i < buttons.length; i++) {
    if (buttons[i].classList.contains("is-active")) previousIndex = i;
    if (buttons[i] === btn) nextIndex = i;
    buttons[i].classList.toggle("is-active", buttons[i] === btn);
  }
  var direction =
    previousIndex >= 0 && nextIndex >= 0 && previousIndex !== nextIndex
      ? nextIndex > previousIndex
        ? "forward"
        : "back"
      : undefined;
  playSound("select", { emphasis: "subtle", direction: direction });
  var url = btn.getAttribute("data-url") || "";
  if (!url) return;
  var scope = btn.closest(".copy-bar-wrapper") || group.parentElement;
  applyVariantUrl(scope, url);
}

export function applyVariantUrl(scope, url) {
  if (!scope || !url) return;
  var links = scope.querySelectorAll(".file-card-link");
  for (var j = 0; j < links.length; j++) {
    links[j].setAttribute("href", url);
    var text = links[j].querySelector(".file-card-link-text");
    if (text) text.textContent = url;
  }
  var bars = scope.querySelectorAll(".copy-bar__url");
  for (var k = 0; k < bars.length; k++) bars[k].textContent = url;
  var qrs = scope.querySelectorAll(".copy-bar-qr");
  for (var m = 0; m < qrs.length; m++) qrs[m].setAttribute("data-qr-url", url);
}

export function updateUrlVariants(group, variants) {
  if (!group || !variants) return group;
  var buttons = group.querySelectorAll(".url-variant[data-variant]");
  for (var i = 0; i < buttons.length; i++) {
    var key = buttons[i].getAttribute("data-variant");
    var url = variants[key];
    if (url) buttons[i].setAttribute("data-url", url);
  }
  var active = group.querySelector(".url-variant.is-active");
  var url = (active && active.getAttribute("data-url")) || variants.preview || "";
  if (url) applyVariantUrl(group.parentElement, url);
  return group;
}

/** Idempotent: updates an existing sibling group instead of adding a second one. */
export function attachUrlVariantsAfter(anchor, variants, labels) {
  if (!anchor || !anchor.parentElement || !variants) return null;
  var existing = anchor.parentElement.querySelector(":scope > [data-url-variants]");
  if (existing) return updateUrlVariants(existing, variants);
  if (!variants.raw) return null;
  var toggle = makeUrlVariantToggle(variants, labels || {});
  if (!toggle) return null;
  anchor.after(toggle);
  return toggle;
}

if (typeof document !== "undefined") {
  applyUrlVariantsVisibility();
  document.addEventListener("click", function (e) {
    var target = e.target instanceof Element ? e.target.closest(".url-variant") : null;
    if (target && target.getAttribute("data-url") !== null) switchUrlVariant(target);
  });
}

/** A rejected clipboard write is dropped silently: no fallback path and no error UI. */
export function makeCopyBar(url, strings) {
  strings = strings || {};
  var btn = document.createElement("button");
  btn.type = "button";
  btn.className = "copy-bar";
  btn.title = strings.title || "Click to copy link";
  btn.setAttribute("aria-label", strings.aria || "Copy link to clipboard");
  btn.innerHTML =
    '<div class="copy-bar__text-wrapper"><span class="copy-bar__copied-text">' +
    (strings.copied || "Copied!") +
    '</span><span class="copy-bar__url"></span></div>' +
    iconHTML("copy", 24, "copy-bar__copy-icon");
  var urlEl = btn.querySelector(".copy-bar__url");
  if (urlEl) urlEl.textContent = url;
  btn.addEventListener("click", function () {
    // Feedback is immediate and does not await the clipboard: the promise can
    // stay pending (permission prompts) or reject on insecure origins.
    btn.classList.add("copy-bar--copied");
    announce(strings.announceMsg || "Link copied to clipboard");
    playSound("success", { emphasis: "subtle" });
    setTimeout(function () {
      btn.classList.remove("copy-bar--copied");
    }, 2000);
    var currentUrl = (urlEl && urlEl.textContent.trim()) || url;
    var warn = function () {
      playSound("warning", { emphasis: "subtle" });
    };
    try {
      navigator.clipboard.writeText(currentUrl).then(null, warn);
    } catch {
      warn();
    }
  });
  return btn;
}

var confirmTimers = new WeakMap();

/** `immediate` or shift-click deletes without confirming; otherwise the first click arms the button for 10 seconds. */
export function createDeleteButton(opts) {
  var btn = document.createElement("button");
  btn.type = "button";
  btn.className = "delete-btn";
  btn.setAttribute("aria-label", "Delete file");
  btn.innerHTML = iconHTML("trash", 24);

  btn.addEventListener("click", function (e) {
    if (opts.immediate || e.shiftKey || btn.dataset.confirming) {
      var headers = {};
      if (opts.deleteToken) headers["X-Delete-Token"] = opts.deleteToken;
      btn.disabled = true;
      fetch(publicFile(opts.fileId), {
        method: "DELETE",
        headers: headers,
      })
        .then(function (res) {
          // 404 means the file is already gone, which is the desired end state.
          if (res.ok || res.status === 404) {
            var item = btn.closest(".file-item, .file-card");
            if (item && opts.onDeleted) opts.onDeleted(item);
            announce("File deleted");
            playSound("close");
            return;
          }
          throw new Error("delete failed with status " + res.status);
        })
        .catch(function (err) {
          btn.disabled = false;
          btn.dataset.confirming = "";
          console.error("Failed to delete file:", err);
          announce("Failed to delete file");
        });
    } else {
      btn.dataset.confirming = "true";
      var clr = setTimeout(function () {
        btn.dataset.confirming = "";
      }, 10000);
      confirmTimers.set(btn, clr);
    }
  });

  return btn;
}

/** Public API for JuiceboxCopy. */
export class JuiceboxCopy {
  static iconHTML = iconHTML;
  static iconForMime = iconForMime;
  static extIcon = extIcon;
  static vanityMsg = vanityMsg;
  static copyBarStrings = copyBarStrings;
  static urlVariantLabels = urlVariantLabels;
  static urlVariantsEnabled = urlVariantsEnabled;
  static applyUrlVariantsVisibility = applyUrlVariantsVisibility;
  static makeUrlVariantToggle = makeUrlVariantToggle;
  static applyVariantUrl = applyVariantUrl;
  static updateUrlVariants = updateUrlVariants;
  static attachUrlVariantsAfter = attachUrlVariantsAfter;
  static makeCopyBar = makeCopyBar;
  static createDeleteButton = createDeleteButton;
}

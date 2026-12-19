import { JuiceboxUtil } from "../core/util.js"
const { announce, esc, formatSize } = JuiceboxUtil;
import { JuiceboxSounds } from "./sounds.js"
const { playSound } = JuiceboxSounds;
import { JuiceboxCopy } from "./copy.js"
const { iconHTML, makeUrlVariantToggle, urlVariantLabels, applyVariantUrl } = JuiceboxCopy;
import { JuiceboxApi } from "../core/api.js"
const { publicFile, publicFileRename, publicFileRenew } = JuiceboxApi;
import { JuiceboxQr } from "./qr.js"
const { openQrModal } = JuiceboxQr;
import { JuiceboxFileEvents } from "./file-events.js"
const { onFileDeleted, emitFileDeleted, removeLocalFile } = JuiceboxFileEvents;
import { JuiceboxI18n } from "../core/i18n.js"
const { t } = JuiceboxI18n;
import { modalClose } from "./modal-anim.js"

function loc() {
  return document.documentElement.lang || "en";
}

function readDefaultHost() {
  try {
    return document.getElementById("server-config")?.getAttribute("data-public-base-url") || "";
  } catch {
    return "";
  }
}

function customIdEnabled() {
  try {
    return document.getElementById("server-config")?.getAttribute("data-custom-id") !== "false";
  } catch {
    return true;
  }
}

function stripHost(host) {
  return String(host || "").replace(/^https?:\/\//, "").replace(/\/$/, "");
}

function isDefaultHost(host, def) {
  if (!host) return true;
  const s = stripHost(host);
  if (s === "localhost:6402" || s === "127.0.0.1:6402" || s === "localhost:6400" || s === "127.0.0.1:6400") return true;
  if (def) return s === stripHost(def);
  return false;
}

function qrLabelsFor(locale) {
  return {
    title: t(locale, "files.qr_title"),
    hint: t(locale, "files.qr_hint"),
    copy: t(locale, "files.qr_copy"),
    copied: t(locale, "files.qr_copied"),
    download: t(locale, "files.qr_download"),
    close: t(locale, "modal.close"),
  };
}

function makeQrButton(url, locale) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "copy-bar-qr";
  btn.title = t(locale, "files.qr");
  btn.setAttribute("aria-label", t(locale, "files.qr_aria"));
  btn.setAttribute("data-qr-url", url);
  btn.innerHTML = "<span>" + iconHTML("qr-code", 24, "copy-bar-qr__icon") + "</span>";
  btn.addEventListener("click", () => {
    openQrModal(btn.getAttribute("data-qr-url") || url, qrLabelsFor(locale));
  });
  return btn;
}

/** Percent of TTL remaining, 0 to 100. Both arguments are epoch seconds. */
function pctRemaining(expiresAt, uploadedAt) {
  const total = (expiresAt - uploadedAt) * 1000;
  if (total <= 0) return 0;
  return Math.max(0, Math.min(100, ((expiresAt * 1000 - Date.now()) / total) * 100));
}

function remainingLabel(expiresAt, locale) {
  if (!expiresAt || !Number.isFinite(expiresAt)) return "???";
  const left = expiresAt * 1000 - Date.now();
  if (left <= 0) return t(locale, "files.expired");
  const secs = Math.floor(left / 1000);
  const mins = Math.floor(secs / 60);
  const hours = Math.floor(mins / 60);
  const days = Math.floor(hours / 24);
  if (mins < 1) return t(locale, "files.expires", { time: secs + "s" });
  if (mins < 60) return t(locale, "files.expires", { time: mins + "m" });
  if (hours < 24) return t(locale, "files.expires", { time: hours + "h" });
  return t(locale, "files.expires", { time: days + "d" });
}

/** Accepts both API shapes: legacy camelCase rows use millisecond epochs; values above `1e11` are ms. */
function normalizeFile(f) {
  let expires_at = f.expires_at;
  if (expires_at == null) {
    const old = f.expiresAt;
    expires_at = old ? (old > 1e11 ? Math.floor(old / 1000) : old) : 0;
  }
  let uploaded_at = f.uploaded_at;
  if (uploaded_at == null) {
    const old = f.uploadedAt;
    uploaded_at = old ? (old > 1e11 ? Math.floor(old / 1000) : old) : 0;
  }
  return {
    id: f.id,
    filename: f.filename ?? f.name ?? "",
    mime_type: f.mime_type ?? "",
    size_bytes: f.size_bytes ?? f.size ?? 0,
    uploaded_at,
    expires_at,
    url: f.url ?? "",
    raw_url: f.raw_url ?? "",
    download_url: f.download_url ?? "",
    delete_token: f.delete_token ?? "",
    storage_host: f.storage_host ?? "",
    status: f.status ?? "",
  };
}

function updateLocalFile(oldId, file) {
  try {
    const raw = localStorage.getItem("juicebox_uploads");
    if (!raw) return;
    const stored = JSON.parse(raw);
    if (!Array.isArray(stored)) return;
    let changed = false;
    for (const entry of stored) {
      if (!entry || entry.id !== oldId) continue;
      entry.id = file.id;
      entry.filename = file.filename;
      entry.url = file.url;
      entry.raw_url = file.raw_url;
      entry.download_url = file.download_url;
      changed = true;
    }
    if (changed) localStorage.setItem("juicebox_uploads", JSON.stringify(stored));
  } catch {}
}

function getLocalFiles() {
  try {
    const raw = localStorage.getItem("juicebox_uploads");
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        const files = parsed.map(normalizeFile);
        const seen = new Set();
        const seenTokens = new Set();
        const deduped = [];
        for (let i = files.length - 1; i >= 0; i--) {
          const f = files[i];
          if (f.id) {
            if (seen.has(f.id)) continue;
            seen.add(f.id);
          }
          if (f.delete_token) {
            if (seenTokens.has(f.delete_token)) continue;
            seenTokens.add(f.delete_token);
          }
          deduped.push(f);
        }
        deduped.reverse();
        if (deduped.length !== parsed.length) {
          try {
            localStorage.setItem("juicebox_uploads", JSON.stringify(deduped));
          } catch {}
        }
        return deduped;
      }
    }
  } catch {}
  return [];
}

function trashIconHtml() {
  return iconHTML("trash", 24);
}

function editIconHtml() {
  return iconHTML("edit", 24);
}

function extractIdFromUrl(url, fallbackId) {
  if (!url) return fallbackId || "";
  try {
    const segment = new URL(url).pathname.split("/").pop() || "";
    const dot = segment.lastIndexOf(".");
    return (dot > 0 ? segment.slice(0, dot) : segment) || fallbackId || "";
  } catch {
    const segment = url.split("/").pop() || "";
    const dot = segment.lastIndexOf(".");
    return (dot > 0 ? segment.slice(0, dot) : segment) || fallbackId || "";
  }
}

function swapUrlId(url, oldId, newId) {
  if (!url || !oldId || !newId || oldId === newId) return url || "";
  try {
    const parsed = new URL(url);
    const parts = parsed.pathname.split("/");
    const last = parts[parts.length - 1] || "";
    const dot = last.lastIndexOf(".");
    const stem = dot > 0 ? last.slice(0, dot) : last;
    if (stem !== oldId) return url;
    parts[parts.length - 1] = newId + (dot > 0 ? last.slice(dot) : "");
    parsed.pathname = parts.join("/");
    return parsed.toString();
  } catch {
    return url;
  }
}

function renameModalHtml(f, locale) {
  const currentId = extractIdFromUrl(f.url, f.id || "");
  return (
    '<div id="rn-' + esc(f.id) + '" class="mdloverlay mdl-target rn-modal" role="dialog" aria-modal="true" aria-labelledby="rn-title-' + esc(f.id) + '">' +
    '<a href="#!" data-cuelume-close data-cuelume-emphasis="subtle" class="mdl-target__backdrop" aria-label="' + esc(t(locale, "modal.close")) + '"></a>' +
    '<div class="mdlcontent"><div class="mdlheader"><h2 id="rn-title-' + esc(f.id) + '" class="mdltitle">' + esc(t(locale, "files.rename")) + '</h2>' +
    '<a href="#!" data-cuelume-close data-cuelume-emphasis="subtle" class="mdlclose" aria-label="' + esc(t(locale, "modal.close")) + '">x</a></div>' +
    '<form class="rn-form" method="POST" action="' + esc(publicFileRename(f.id)) + '"><div class="mdlbody">' +
    '<input type="hidden" name="token" value="' + esc(f.delete_token) + '">' +
    '<div class="form-field"><label class="form-label" for="rn-filename-' + esc(f.id) + '">' + esc(t(locale, "files.filename_label")) + '</label>' +
    '<input id="rn-filename-' + esc(f.id) + '" name="filename" class="form-input rn-filename" value="' + esc(f.filename || "") + '" maxlength="255" autocomplete="off" spellcheck="false"></div>' +
    '<div class="form-field"><label class="form-label" for="rn-input-' + esc(f.id) + '">' + esc(t(locale, "files.rename_placeholder")) + '</label>' +
    '<div class="rn-input-group"><span class="rn-input-prefix">/v/</span>' +
    '<input id="rn-input-' + esc(f.id) + '" name="custom_id" class="form-input rn-input" value="' + esc(currentId) + '" maxlength="32" minlength="3" pattern="[-A-Za-z0-9_]+" autocomplete="off" spellcheck="false"></div></div>' +
    '<p class="rn-error" hidden></p></div>' +
    '<div class="mdlfooter rn-actions"><a href="#!" data-cuelume-close data-cuelume-emphasis="subtle" class="mdlbtn mdlbtn--secondary">' + esc(t(locale, "files.rename_cancel")) + '</a>' +
    '<button type="submit" class="mdlbtn mdlbtn--primary">' + esc(t(locale, "files.rename_save")) + '</button></div>' +
    "</form></div></div>"
  );
}

function makeCopyBar(url, locale) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "copy-bar";
  btn.title = t(locale, "upload.copy_bar_title");
  btn.setAttribute("aria-label", t(locale, "upload.copy_bar_aria"));
  const wrap = document.createElement("div");
  wrap.className = "copy-bar__text-wrapper";
  const copied = document.createElement("span");
  copied.className = "copy-bar__copied-text";
  copied.textContent = t(locale, "upload.copy_bar_copied");
  const urlEl = document.createElement("span");
  urlEl.className = "copy-bar__url";
  urlEl.textContent = url;
  wrap.append(copied, urlEl);
  btn.append(wrap);
  btn.addEventListener("click", () => {
    // Confirmation is unconditional and never waits on the clipboard, which can
    // hang on a permission prompt: an insecure origin or denied permission
    // still shows "copied", but warns instead of the success cue.
    const currentUrl = urlEl.textContent.trim() || url;
    btn.classList.add("copy-bar--copied");
    setTimeout(() => btn.classList.remove("copy-bar--copied"), 2000);
    announce(t(locale, "upload.copy_bar_announce"));
    playSound("success", { emphasis: "subtle" });
    const warn = () => playSound("warning", { emphasis: "subtle" });
    try {
      navigator.clipboard.writeText(currentUrl).then(null, warn);
    } catch {
      warn();
    }
  });
  return btn;
}

function updateEmptyState(card) {
  const grid = card.querySelector("[data-files-grid]");
  const empty = card.querySelector("[data-files-empty]");
  if (!grid) return;
  const hasCards = grid.querySelectorAll(".file-card").length > 0;
  if (empty) empty.hidden = hasCards;
  grid.hidden = !hasCards;
}

function flipRemove(el, card) {
  const container = el.parentElement;
  if (!container) {
    el.remove();
    updateEmptyState(card);
    return;
  }
  const siblings = Array.from(container.querySelectorAll(".file-card:not(.exiting)"));
  // FLIP: sibling rects must be captured before the card leaves the layout.
  const first = siblings.map((s) => s.getBoundingClientRect());
  el.remove();
  requestAnimationFrame(() => {
    const last = siblings.map((s) => s.getBoundingClientRect());
    siblings.forEach((s, i) => {
      const dx = first[i].left - last[i].left;
      const dy = first[i].top - last[i].top;
      if (dx === 0 && dy === 0) return;
      s.style.transition = "none";
      s.style.transform = "translate(" + dx + "px, " + dy + "px)";
      requestAnimationFrame(() => {
        s.style.transition = "transform 0.25s cubic-bezier(0.4, 0, 0.2, 1)";
        s.style.transform = "";
        s.addEventListener("transitionend", () => { s.style.transition = ""; }, { once: true });
      });
    });
    updateEmptyState(card);
  });
}

function makeDeleteBtn(card, el, f, locale, existing) {
  const btn = existing || document.createElement("button");
  if (!existing) {
    btn.type = "button";
    btn.className = "file-action-btn file-action-btn--danger";
    btn.innerHTML = trashIconHtml() + '<span class="confirm-text"></span>';
  }
  if (btn.dataset.wired) return btn;
  btn.dataset.wired = "1";
  btn.title = t(locale, "files.delete");
  btn.setAttribute("aria-label", t(locale, "files.delete") + " file");
  if (!btn.querySelector(".confirm-text")) {
    const span = document.createElement("span");
    span.className = "confirm-text";
    btn.append(span);
  }
  const activate = async (e) => {
    if (e) e.preventDefault();
    if (e.shiftKey) {
      btn.dataset.confirming = "true";
      btn.classList.add("confirming");
      playSound("attention", { emphasis: "subtle" });
    } else if (!btn.dataset.confirming) {
      btn.dataset.confirming = "true";
      btn.classList.add("confirming");
      const textSpan = btn.querySelector(".confirm-text");
      if (textSpan) textSpan.textContent = t(locale, "files.confirm");
      announce(t(locale, "files.confirm_sr"));
      playSound("attention", { emphasis: "subtle" });
      return;
    }
    try {
      btn.innerHTML = '<img src="/static/assets/loading.webp" alt="" class="spinner-icon" width="18" height="18"><span class="confirm-text"></span>';
      btn.classList.add("spinning");
      const headers = f.delete_token ? { "X-Delete-Token": f.delete_token } : {};
      const res = await fetch(publicFile(f.id), { method: "DELETE", headers });
      // A 404 means the file was already removed; finish the UI either way.
      if (!res.ok && res.status !== 404) throw new Error("delete failed");
      removeLocalFile(f.id);
      el.classList.add("exiting");
      emitFileDeleted(f.id);
      announce(t(locale, "sr.file_deleted"));
      playSound("close");
      setTimeout(() => flipRemove(el, card), 300);
    } catch {
      btn.dataset.confirming = "";
      btn.classList.remove("confirming", "spinning");
      btn.innerHTML = trashIconHtml() + '<span class="confirm-text"></span>';
      alert(t(locale, "files.delete_error"));
    }
  };
  btn.addEventListener("click", activate);
  const form = btn.closest("form");
  if (form && !form.dataset.wired) {
    form.dataset.wired = "1";
    form.addEventListener("submit", activate);
  }
  return btn;
}

function wireRenameModal(card, modal, f, locale) {
  if (modal.dataset.wired) return;
  modal.dataset.wired = "1";
  const form = modal.querySelector(".rn-form");
  const input = modal.querySelector(".rn-input");
  const nameInput = modal.querySelector(".rn-filename");
  let errorEl = modal.querySelector(".rn-error");
  if (!form || !input) return;
  if (!errorEl) {
    errorEl = document.createElement("p");
    errorEl.className = "rn-error";
    errorEl.hidden = true;
    input.closest(".form-field")?.append(errorEl);
  }
  const close = () => {
    modalClose(modal, () => {
      modal.remove();
      if (location.hash.startsWith("#rn-")) history.replaceState(null, "", location.pathname + location.search);
    });
  };
  modal.querySelector(".mdlbtn--secondary")?.addEventListener("click", (e) => { e.preventDefault(); close(); });
  modal.querySelector(".mdlclose")?.addEventListener("click", (e) => { e.preventDefault(); close(); });
  modal.querySelector(".mdl-target__backdrop")?.addEventListener("click", (e) => { e.preventDefault(); close(); });
  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    errorEl.hidden = true;
    const customId = input.value.trim();
    const filename = nameInput ? nameInput.value.trim() : "";
    try {
      const res = await fetch(publicFileRenew(f.id), {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Delete-Token": f.delete_token },
        body: JSON.stringify({ custom_id: customId, filename: filename }),
      });
      if (!res.ok) {
        const data = await res.json().catch(() => ({}));
        errorEl.textContent = data.message || t(locale, "files.rename_invalid");
        errorEl.hidden = false;
        return;
      }
      const data = await res.json();
      const host = card.querySelector('[data-file-id="' + CSS.escape(f.id) + '"]');
      const oldId = f.id;
      const oldRawUrl = f.raw_url || host?.getAttribute("data-raw-url") || "";
      const oldDownloadUrl = f.download_url || host?.getAttribute("data-download-url") || "";
      f.id = data.id;
      f.url = data.url;
      f.raw_url = data.raw_url || swapUrlId(oldRawUrl, oldId, data.id);
      f.download_url = data.download_url || swapUrlId(oldDownloadUrl, oldId, data.id);
      if (data.filename) f.filename = data.filename;
      updateLocalFile(oldId, f);
      if (host) {
        host.setAttribute("data-file-id", data.id);
        host.setAttribute("data-url", data.url);
        host.setAttribute("data-raw-url", f.raw_url);
        host.setAttribute("data-download-url", f.download_url);
        if (data.filename) {
          host.setAttribute("data-filename", f.filename);
          const nameEl = host.querySelector(".file-card-name");
          if (nameEl) {
            nameEl.textContent = f.filename;
            nameEl.title = f.filename;
          }
        }
        const group = host.querySelector("[data-url-variants]");
        if (group) {
          const setVariantUrl = (variant, value) => {
            const b = group.querySelector('[data-variant="' + variant + '"]');
            if (b) b.setAttribute("data-url", value);
          };
          setVariantUrl("preview", data.url);
          setVariantUrl("raw", f.raw_url);
          setVariantUrl("download", f.download_url);
          const active = group.querySelector(".url-variant.is-active");
          applyVariantUrl(host, (active && active.getAttribute("data-url")) || data.url);
        } else {
          const urlEl = host.querySelector(".copy-bar .copy-bar__url");
          if (urlEl) urlEl.textContent = data.url;
          const qrBtn = host.querySelector(".copy-bar-qr");
          if (qrBtn) qrBtn.setAttribute("data-qr-url", data.url);
          const wrapper = host.querySelector(".copy-bar-wrapper");
          if (wrapper && f.raw_url) {
            const toggle = makeUrlVariantToggle(
              { preview: data.url, raw: f.raw_url, download: f.download_url },
              urlVariantLabels(locale),
            );
            if (toggle) wrapper.after(toggle);
          }
        }
        const link = host.querySelector(".copy-bar__text-wrapper")?.closest(".copy-bar");
        if (link) link.setAttribute("aria-label", t(locale, "upload.copy_bar_aria"));
        const editLink = host.querySelector(".copy-bar-edit");
        if (editLink) editLink.href = "#rn-" + data.id;
      }
      close();
      announce(t(locale, "files.rename_success"));
      playSound("success", { emphasis: "subtle" });
    } catch {
      errorEl.textContent = t(locale, "files.rename_invalid");
      errorEl.hidden = false;
      playSound("error", { emphasis: "subtle" });
    }
  });
}

function showRenameModal(card, f, locale) {
  let modal = document.getElementById("rn-" + f.id);
  if (!modal) {
    const host = card.querySelector('[data-file-id="' + CSS.escape(f.id) + '"]');
    if (!host) return;
    const wrap = document.createElement("div");
    wrap.innerHTML = renameModalHtml(f, locale);
    modal = wrap.firstElementChild;
    document.body.appendChild(modal);
    if (modal) wireRenameModal(card, modal, f, locale);
  }
  location.hash = "#rn-" + f.id;
}

function enhanceCard(card, el, f, locale) {
  if (el.querySelector(".copy-bar")) return;
  const headerEl = el.querySelector(".file-card-header");
  const storageHost = el.getAttribute("data-storage-host") || f.storage_host || "";
  if (storageHost && !isDefaultHost(storageHost, readDefaultHost()) && headerEl && !headerEl.querySelector(".storage-host-tag")) {
    const tag = document.createElement("span");
    tag.className = "storage-host-tag";
    tag.textContent = t(locale, "files.stored_on", { host: stripHost(storageHost) });
    headerEl.append(tag);
  }
  const status = f.status || el.getAttribute("data-status") || "";
  if ((status === "peer" || status === "peer_offline") && headerEl && !headerEl.querySelector(".peer-status-tag")) {
    const offline = status === "peer_offline";
    const label = offline ? "On your device (offline)" : "On your device";
    const badge = document.createElement("span");
    badge.className = "storage-host-tag peer-status-tag" + (offline ? " storage-host-tag--peer-offline" : "");
    badge.textContent = label;
    badge.title = offline ? "Peer offline" : label;
    badge.setAttribute("aria-label", badge.title);
    headerEl.append(badge);
  }
  if (f.protected && headerEl && !headerEl.querySelector(".storage-host-tag--locked")) {
    const lock = document.createElement("span");
    lock.className = "storage-host-tag storage-host-tag--locked";
    lock.title = t(locale, "files.protected");
    lock.setAttribute("aria-label", t(locale, "files.protected"));
    lock.innerHTML = iconHTML("key", 16);
    headerEl.append(lock);
  }
  const linkEl = el.querySelector(".file-card-link");
  const wrapper = el.querySelector(".copy-bar-wrapper");
  const copyBar = makeCopyBar(f.url || el.getAttribute("data-url") || "", locale);
  if (wrapper) {
    const existingLink = wrapper.querySelector(".file-card-link");
    if (existingLink) existingLink.replaceWith(copyBar);
    else wrapper.prepend(copyBar);
  } else if (linkEl) {
    const w = document.createElement("div");
    w.className = "copy-bar-wrapper";
    linkEl.replaceWith(w);
    w.append(copyBar);
  } else if (f.url || el.getAttribute("data-url")) {
    const w = document.createElement("div");
    w.className = "copy-bar-wrapper";
    w.append(copyBar);
    headerEl?.after(w);
  }
  const qrUrl = f.url || el.getAttribute("data-url") || "";
  const rawUrl = f.raw_url || el.getAttribute("data-raw-url") || "";
  const dlUrl = f.download_url || el.getAttribute("data-download-url") || "";
  const qrWrap = el.querySelector(".copy-bar-wrapper");
  if (qrWrap && qrUrl) {
    let qrBtn = qrWrap.querySelector(".copy-bar-qr");
    if (!qrBtn) {
      qrBtn = makeQrButton(qrUrl, locale);
      const editEl = qrWrap.querySelector(".copy-bar-edit");
      if (editEl) editEl.before(qrBtn);
      else qrWrap.append(qrBtn);
    } else {
      qrBtn.setAttribute("data-qr-url", qrUrl);
      if (!qrBtn.dataset.wired) {
        qrBtn.dataset.wired = "1";
        qrBtn.addEventListener("click", () => {
          openQrModal(qrBtn.getAttribute("data-qr-url") || qrUrl, qrLabelsFor(locale));
        });
      }
    }
  }
  if (qrWrap && qrUrl && rawUrl && !el.querySelector("[data-url-variants]")) {
    const toggle = makeUrlVariantToggle(
      { preview: qrUrl, raw: rawUrl, download: dlUrl },
      urlVariantLabels(locale),
    );
    if (toggle) qrWrap.after(toggle);
  }
  if (customIdEnabled() && f.delete_token) {
    const w = el.querySelector(".copy-bar-wrapper");
    if (w && !w.querySelector(".copy-bar-edit")) {
      const a = document.createElement("a");
      a.href = "#rn-" + f.id;
      a.className = "copy-bar-edit";
      a.title = t(locale, "files.rename");
      a.setAttribute("aria-label", t(locale, "files.rename_aria"));
      a.innerHTML = "<span>" + editIconHtml() + "</span>";
      w.append(a);
    }
    const editBtn = w?.querySelector(".copy-bar-edit");
    if (editBtn && !editBtn.dataset.wired) {
      editBtn.dataset.wired = "1";
      editBtn.addEventListener("click", (e) => { e.preventDefault(); showRenameModal(card, f, locale); });
    }
    if (!el.querySelector("#rn-" + CSS.escape(f.id)) && !document.getElementById("rn-" + f.id)) {
      const wrap = document.createElement("div");
      wrap.innerHTML = renameModalHtml(f, locale);
      const fresh = wrap.firstElementChild;
      if (fresh) {
        document.body.appendChild(fresh);
        wireRenameModal(card, fresh, f, locale);
      }
    } else {
      const modal = document.getElementById("rn-" + f.id);
      if (modal) wireRenameModal(card, modal, f, locale);
    }
  }
  const existingBtn = el.querySelector(".file-action-btn--danger");
  if (existingBtn) makeDeleteBtn(card, el, f, locale, existingBtn);
  else {
    const fresh = makeDeleteBtn(card, el, f, locale);
    el.querySelector(".file-card-buttons")?.append(fresh);
  }
  const ttlLabel = el.querySelector(".file-card-ttl-label");
  const ttlEl = el.querySelector(".file-card-ttl");
  const fill = el.querySelector(".file-card-ttl-fill");
  const ttl = remainingLabel(f.expires_at, locale);
  if (ttlLabel) ttlLabel.textContent = ttl;
  if (fill) fill.style.width = pctRemaining(f.expires_at, f.uploaded_at || f.expires_at - 86400).toFixed(0) + "%";
  if (ttlEl) ttlEl.classList.toggle("expired", ttl === t(locale, "files.expired"));
}

function tickTtl(card, locale) {
  const grid = card.querySelector("[data-files-grid]");
  if (!grid || grid.hidden) return;
  grid.querySelectorAll(".file-card").forEach((el) => {
    const expires = Number(el.getAttribute("data-expires"));
    const uploaded = Number(el.getAttribute("data-uploaded")) || expires - 86400;
    if (!expires) return;
    const label = remainingLabel(expires, locale);
    const labelEl = el.querySelector(".file-card-ttl-label");
    const fill = el.querySelector(".file-card-ttl-fill");
    const ttlEl = el.querySelector(".file-card-ttl");
    if (labelEl) labelEl.textContent = label;
    if (fill) fill.style.width = pctRemaining(expires, uploaded).toFixed(0) + "%";
    if (ttlEl) ttlEl.classList.toggle("expired", label === t(locale, "files.expired"));
  });
}

function updateOffline(card) {
  const banner = card.querySelector("[data-files-offline]");
  if (banner) banner.hidden = !document.documentElement.hasAttribute("data-backend-offline");
}

function applyQuota(card, snap) {
  const el = card.querySelector("[data-files-quota]");
  if (!el || !snap) return;
  const limit = Math.max(0, Number(snap.limit_bytes) || 0);
  if (limit <= 0) return;
  const used = Math.max(0, Number(snap.used_bytes) || 0);
  const remaining = snap.remaining_bytes != null
    ? Math.max(0, Number(snap.remaining_bytes) || 0)
    : Math.max(0, limit - used);
  el.setAttribute("data-quota-used", String(used));
  el.setAttribute("data-quota-limit", String(limit));
  el.setAttribute("data-quota-remaining", String(remaining));
  const remEl = el.querySelector("[data-quota-remaining-text]");
  if (remEl) remEl.textContent = formatSize(remaining);
  const limEl = el.querySelector("[data-quota-limit-text]");
  if (limEl) limEl.textContent = formatSize(limit);
  const pct = Math.max(0, Math.min(100, (remaining / limit) * 100));
  const previousPct = Number(el.getAttribute("data-quota-pct"));
  el.setAttribute("data-quota-pct", pct.toFixed(1));
  // Below a tenth of the quota is "done, but needs a look"; warn only when
  // an update actually crosses into that zone.
  if (Number.isFinite(previousPct) && previousPct >= 10 && pct < 10)
    playSound("warning", { emphasis: "subtle" });
  const fill = el.querySelector("[data-quota-fill]");
  if (fill) fill.style.width = pct.toFixed(1) + "%";
  const bar = el.querySelector("[data-quota-bar]");
  if (bar) {
    bar.setAttribute("aria-valuemax", String(limit));
    bar.setAttribute("aria-valuenow", String(remaining));
  }
}

async function refreshQuota(card) {
  if (!card.querySelector("[data-files-quota]")) return;
  try {
    const res = await fetch("/api/quota", { headers: { accept: "application/json" }, cache: "no-store" });
    if (!res.ok) return;
    applyQuota(card, await res.json());
  } catch {}
}

function initQuota(card) {
  if (!card.querySelector("[data-files-quota]")) return;
  window.addEventListener("juicebox-quota", (e) => applyQuota(card, e.detail));
  refreshQuota(card);
}

// Keyup is lost when focus leaves the window, so `blur` clears the held state too.
const shiftState = { held: false, attached: false };
function attachShift(card) {
  if (shiftState.attached) return;
  shiftState.attached = true;
  const sync = () => card.classList.toggle("shift-delete", shiftState.held);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Shift" && !shiftState.held) { shiftState.held = true; sync(); }
  });
  document.addEventListener("keyup", (e) => {
    if (e.key === "Shift") { shiftState.held = false; sync(); }
  });
  window.addEventListener("blur", () => { shiftState.held = false; sync(); });
}

export function initFilesCard() {
  const card = document.querySelector("[data-files-card]");
  if (!card || card.hasAttribute("data-enhanced")) return;
  card.setAttribute("data-enhanced", "");
  try {
    const url = new URL(location.href);
    if (url.searchParams.has("deleted") || url.searchParams.has("renamed")) {
      url.searchParams.delete("deleted");
      url.searchParams.delete("renamed");
      const qs = url.searchParams.toString();
      history.replaceState(null, "", url.pathname + (qs ? "?" + qs : "") + url.hash);
    }
  } catch {}
  const locale = loc();
  const grid = card.querySelector("[data-files-grid]");
  if (!grid) return;
  const localFiles = getLocalFiles();
  grid.querySelectorAll(".file-card").forEach((el) => {
    const id = el.getAttribute("data-file-id");
    if (!id) return;
    const match = localFiles.find((m) => m.id === id);
    const data = match || {
      id,
      delete_token: el.getAttribute("data-delete-token") || "",
      filename: el.getAttribute("data-filename") || "",
      size_bytes: Number(el.getAttribute("data-size")) || 0,
      uploaded_at: Number(el.getAttribute("data-uploaded")) || 0,
      expires_at: Number(el.getAttribute("data-expires")) || 0,
      url: el.getAttribute("data-url") || "",
      storage_host: el.getAttribute("data-storage-host") || "",
      status: el.getAttribute("data-status") || "",
    };
    enhanceCard(card, el, data, locale);
  });
  updateEmptyState(card);
  updateOffline(card);
  initQuota(card);
  backfillMissing(card, locale);
  tickTtl(card, locale);
  setInterval(() => {
    if (document.hidden) return;
    tickTtl(card, locale);
  }, 30000);
  attachShift(card);
  onFileDeleted((fileId) => {
    const el = grid.querySelector('[data-file-id="' + CSS.escape(fileId) + '"]');
    // A card already exiting is removed by flipRemove once its squish finishes.
    if (el && !el.classList.contains("exiting")) {
      el.remove();
      updateEmptyState(card);
    }
    refreshQuota(card);
  });
  window.addEventListener("juicebox-app-mode", () => {});
}

/** Fetches cards for uploads only in `localStorage`, in one batched request capped at 500 pairs. */
async function backfillMissing(card, locale) {
  const grid = card.querySelector("[data-files-grid]");
  if (!grid) return;
  const seen = new Set();
  grid.querySelectorAll(".file-card").forEach((el) => {
    const id = el.getAttribute("data-file-id");
    if (id) seen.add(id);
  });
  const missing = getLocalFiles().filter((f) => f.id && !seen.has(f.id) && f.delete_token);
  if (!missing.length) return;
  let payload = null;
  try {
    const res = await fetch("/files/rows", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        pairs: missing.slice(0, 500).map((f) => ({ id: f.id, token: f.delete_token })),
        locale,
      }),
    });
    if (!res.ok) return;
    payload = await res.json();
  } catch { return; }
  if (!payload || (!payload.cards && !payload.modals)) return;
  const tpl = document.createElement("template");
  tpl.innerHTML = (payload.cards || "").trim();
  const nodes = Array.from(tpl.content.querySelectorAll(".file-card"));
  if (!nodes.length) return;
  if (payload.modals && payload.modals.trim()) {
    const mwrap = document.createElement("div");
    mwrap.innerHTML = payload.modals;
    card.appendChild(mwrap);
  }
  const all = Array.from(grid.querySelectorAll(".file-card")).concat(nodes);
  all.sort((a, b) => (Number(b.getAttribute("data-uploaded")) || 0) - (Number(a.getAttribute("data-uploaded")) || 0));
  grid.hidden = false;
  while (grid.firstChild) grid.removeChild(grid.firstChild);
  let i = 0;
  // Rebuild in 40-card frames: appending a whole large library at once blocks the main thread.
  const step = () => {
    const frag = document.createDocumentFragment();
    for (let n = 0; n < 40 && i < all.length; n++, i++) frag.appendChild(all[i]);
    grid.appendChild(frag);
    if (i < all.length) {
      requestAnimationFrame(step);
      return;
    }
    nodes.forEach((el) => {
      const data = {
        id: el.getAttribute("data-file-id") || "",
        delete_token: el.getAttribute("data-delete-token") || "",
        filename: el.getAttribute("data-filename") || "",
        size_bytes: Number(el.getAttribute("data-size")) || 0,
        uploaded_at: Number(el.getAttribute("data-uploaded")) || 0,
        expires_at: Number(el.getAttribute("data-expires")) || 0,
        url: el.getAttribute("data-url") || "",
        storage_host: el.getAttribute("data-storage-host") || "",
        status: el.getAttribute("data-status") || "",
      };
      enhanceCard(card, el, data, locale);
    });
    updateEmptyState(card);
  };
  step();
}

function maybeInit() {
  if (document.querySelector("[data-files-card]")) initFilesCard();
}

if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", maybeInit);
else maybeInit();

/** Public API for JuiceboxFiles. */
export class JuiceboxFiles {
  static initFilesCard = initFilesCard;
}

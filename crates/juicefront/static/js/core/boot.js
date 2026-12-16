document.documentElement.classList.remove("no-js");
document.documentElement.classList.add("js");

(function () {
  function armUploadFallback() {
    if (!document.getElementById("upload-card")) return;
    var root = document.documentElement;
    function showFallback() {
      if (!root.hasAttribute("data-upload-ready"))
        root.setAttribute("data-upload-fallback", "");
    }
    var supportsModules = false;
    try {
      supportsModules = "noModule" in HTMLScriptElement.prototype;
    } catch {}
    if (!supportsModules)
      showFallback();
    else
      // the module bundle sets data-upload-ready; assume it failed if it has not after 2s
      setTimeout(showFallback, 2000);
  }
  if (document.readyState === "loading")
    document.addEventListener("DOMContentLoaded", armUploadFallback);
  else
    armUploadFallback();
})();

try {
  if (localStorage.getItem("juicebox_reduce_motion") === "1") {
    document.documentElement.setAttribute("data-motion-reduce", "");
  }
} catch {}

(function () {
  if (!document.documentElement || document.documentElement.dataset.live !== "1") return;
  if (typeof EventSource === "undefined") return;
  var KEY = "juicefront_boot_id";
  var COUNT_KEY = "juicefront_reloads";
  function seen() {
    try {
      return sessionStorage.getItem(KEY);
    } catch {
      return null;
    }
  }
  function store(id) {
    try {
      sessionStorage.setItem(KEY, id);
    } catch {}
  }
  function reloads() {
    try {
      var raw = sessionStorage.getItem(COUNT_KEY);
      if (!raw) return [];
      var list = JSON.parse(raw);
      if (!Array.isArray(list)) return [];
      var now = Date.now();
      return list.filter(function (t) {
        return now - t < 60000;
      });
    } catch {
      return [];
    }
  }
  function noteReload() {
    try {
      var list = reloads();
      list.push(Date.now());
      sessionStorage.setItem(COUNT_KEY, JSON.stringify(list));
    } catch {}
  }
  // cap reloads at 5 per minute so a dev-server crash loop cannot spin the tab
  function scheduleReconnect() {
    if (reloads().length >= 5) return;
    var delay = retryMs;
    retryMs = Math.min(retryMs * 2, 10000);
    setTimeout(connect, delay);
  }
  var retryMs = 250;
  function connect() {
    if (reloads().length >= 5) return;
    var src;
    try {
      src = new EventSource("/__live");
    } catch {
      scheduleReconnect();
      return;
    }
    src.addEventListener("boot", function (e) {
      var id = (e.data || "").trim();
      if (!id) return;
      retryMs = 250;
      var prev = seen();
      store(id);
      if (prev && prev !== id) {
        noteReload();
        location.reload();
      }
    });
    src.onerror = function () {
      try {
        src.close();
      } catch {}
      scheduleReconnect();
    };
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", connect);
  } else {
    connect();
  }
})();

/** Public API for JuiceboxBoot. */
export class JuiceboxBoot {

}

// Shared open/close animation for every modal, whether it is a :target modal
// from the templates or one built in JS.
export const MODAL_CLOSE_MS = 200;

function motionReduced() {
  try {
    return (
      document.documentElement.hasAttribute("data-motion-reduce") ||
      window.matchMedia("(prefers-reduced-motion: reduce)").matches
    );
  } catch {
    return false;
  }
}

function contentOf(overlay) {
  return overlay ? overlay.querySelector(".mdlcontent") : null;
}

// A pending close must not hide a modal that was reopened in the meantime.
const closeTokens = new WeakMap();

function nextToken(overlay) {
  const token = (closeTokens.get(overlay) || 0) + 1;
  closeTokens.set(overlay, token);
  return token;
}

/** Clears any leftover closing state and reveals the modal. */
export function modalOpen(overlay) {
  if (!overlay) return;
  nextToken(overlay);
  overlay.classList.remove("closing");
  const content = contentOf(overlay);
  if (content) content.classList.remove("closing");
  overlay.hidden = false;
}

/** Plays the close animation, then calls `done` once (immediately with reduced motion). */
export function modalClose(overlay, done) {
  if (!overlay || overlay.classList.contains("closing")) return;
  const token = nextToken(overlay);
  overlay.classList.add("closing");
  const content = contentOf(overlay);
  if (content) content.classList.add("closing");
  let finished = false;
  const finish = () => {
    if (finished) return;
    finished = true;
    if (closeTokens.get(overlay) !== token) return;
    overlay.classList.remove("closing");
    if (content) content.classList.remove("closing");
    if (typeof done === "function") done();
  };
  if (motionReduced()) {
    finish();
    return;
  }
  setTimeout(finish, MODAL_CLOSE_MS);
}

/** Public API for JuiceboxModalAnim. */
export class JuiceboxModalAnim {
  static open = modalOpen;
  static close = modalClose;
  static CLOSE_MS = MODAL_CLOSE_MS;
}

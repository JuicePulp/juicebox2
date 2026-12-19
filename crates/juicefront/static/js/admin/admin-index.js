import { JuiceboxUtil } from "../core/util.js"
const { esc } = JuiceboxUtil;
    async function init() {
        const statusEl = document.getElementById("admin-status");
        if (!statusEl) return;

        try {
            const res = await fetch("/api/admin/check");
            if (!res.ok) throw new Error("not authenticated");

            const data = await res.json();

            let versionInfo = "";
            try {
                const cfgRes = await fetch("/api/config");
                if (cfgRes.ok) {
                    const cfg = await cfgRes.json();
                    if (cfg.version) {
                        versionInfo = "<p>Version: v" + esc(cfg.version) + "</p>";
                    }
                }
            } catch {}

            statusEl.innerHTML =
                "" +
                "<p>Logged in as: <strong>" +
                esc(data.username) +
                "</strong></p>" +
                (versionInfo ? "<br />" + versionInfo : "") +
                "<hr><br />" +
                '<div class="admin-options">' +
                '<p><a href="/admin/files">View uploaded files</a></p>' +
                '<p><a href="/admin/reports">View reports</a></p>' +
                '<p><a href="/admin/feedback">View feedback</a></p>' +
                '<p><a href="/admin/announcement">Site announcement</a></p>' +
                '<p><a href="/admin/bans">Manage banned IPs</a></p>' +
                '<p><a href="/admin/hosters">Manage host nodes &amp; known hosters</a></p>' +
                '<p><a href="/admin/api-keys">Manage host API keys</a></p>' +
                "</div>" +
                "<br /><hr><br />" +
                '<p><a href="/">Back to upload</a> - <a href="/admin/logout" id="logout-link">Logout</a></p>';
            const logoutEl = document.getElementById("logout-link");
            if (logoutEl) {
                logoutEl.addEventListener("click", (e) => {
                    e.preventDefault();
                    // Full navigation, not fetch: the endpoint redirects and clears the session cookie.
                    location.href = "/api/admin/logout";
                });
            }
        } catch {
            statusEl.innerHTML =
                '<p>Authentication failed. <a href="/admin/login">Go to login</a></p>';
        }
    }

    init();

/** Public API for JuiceboxAdminIndex. */
export class JuiceboxAdminIndex {

}

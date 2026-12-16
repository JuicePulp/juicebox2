import { JuiceboxUtil } from "../core/util.js"
const { esc } = JuiceboxUtil;

function formatTime(sec) {
    if (!sec) return "-";
    return new Date(sec * 1000).toLocaleString();
}

function renderRows(keys) {
    var html = "";
    for (var i = 0; i < keys.length; i++) {
        var k = keys[i];
        var status = k.enabled ? "active" : "revoked";
        var action = k.enabled
            ? '<a href="#" data-revoke-link data-key-id="' + k.id + '" data-key-label="' + esc(k.label) + '">Revoke</a>'
            : "-";
        html +=
            "<tr>" +
            "<td>" + esc(k.label) + "</td>" +
            "<td><code>" + esc(k.key_prefix) + "&hellip;</code></td>" +
            "<td>" + status + "</td>" +
            "<td>" + esc(k.created_by || "-") + "</td>" +
            "<td nowrap>" + formatTime(k.created_at) + "</td>" +
            "<td nowrap>" + formatTime(k.revoked_at) + "</td>" +
            "<td>" + esc(k.revoked_by || "-") + "</td>" +
            "<td nowrap>" + action + "</td>" +
            "</tr>";
    }
    return html;
}

function renderTable(keys) {
    var listEl = document.getElementById("api-keys-list");
    var statusEl = document.getElementById("api-keys-status");
    if (!listEl) return;
    if (!keys.length) {
        listEl.innerHTML = "<p>No API keys yet.</p>";
        if (statusEl) statusEl.textContent = "";
        return;
    }
    var active = 0;
    for (var i = 0; i < keys.length; i++) if (keys[i].enabled) active++;
    listEl.innerHTML =
        '<div class="table-wrap"><table>' +
        "<thead><tr>" +
        "<th>Label</th><th>Prefix</th><th>Status</th><th>Created By</th>" +
        "<th>Created At</th><th>Revoked At</th><th>Revoked By</th><th>Actions</th>" +
        "</tr></thead><tbody>" +
        renderRows(keys) +
        "</tbody></table></div>";
    if (statusEl) {
        statusEl.textContent = keys.length + " key" + (keys.length !== 1 ? "s" : "") + ", " + active + " active";
    }
}

async function loadKeys() {
    var listEl = document.getElementById("api-keys-list");
    try {
        var res = await fetch("/api/admin/api-keys");
        if (!res.ok) {
            if (res.status === 401) {
                listEl.innerHTML = '<p>Not authenticated. <a href="/admin/login">Login</a></p>';
            } else {
                listEl.innerHTML = "<p>Error: " + res.status + "</p>";
            }
            return;
        }
        var data = await res.json();
        renderTable(data.items || []);
    } catch (e) {
        listEl.innerHTML = "<p>Failed to load API keys.</p>";
    }
}

async function revokeKey(id) {
    var res = await fetch("/api/admin/api-keys/" + encodeURIComponent(id), {
        method: "DELETE",
    });
    if (!res.ok) {
        alert("Failed to revoke key (" + res.status + ")");
        return;
    }
    await loadKeys();
}

function init() {
    var listEl = document.getElementById("api-keys-list");
    if (!listEl) return;

    listEl.addEventListener("click", function (e) {
        var link = e.target.closest("[data-revoke-link]");
        if (!link) return;
        e.preventDefault();
        var id = link.getAttribute("data-key-id");
        var label = link.getAttribute("data-key-label") || id;
        if (!confirm('Revoke API key "' + label + '"? Hosts using it lose access within 30 seconds.')) return;
        revokeKey(id);
    });

    var refreshBtn = document.getElementById("refresh-btn");
    if (refreshBtn) refreshBtn.addEventListener("click", loadKeys);

    var form = document.getElementById("create-key-form");
    if (form) {
        form.addEventListener("submit", async function (e) {
            e.preventDefault();
            var labelEl = document.getElementById("key-label");
            var statusEl = document.getElementById("create-key-status");
            var label = labelEl.value.trim();
            if (!label) {
                statusEl.textContent = "Label is required.";
                return;
            }
            statusEl.textContent = "Creating...";
            try {
                var res = await fetch("/api/admin/api-keys", {
                    method: "POST",
                    headers: { "content-type": "application/json" },
                    body: JSON.stringify({ label: label }),
                });
                if (!res.ok) {
                    statusEl.textContent = "Failed to create key (" + res.status + ").";
                    return;
                }
                var data = await res.json();
                statusEl.textContent = "Created.";
                labelEl.value = "";
                var box = document.getElementById("new-key-box");
                var valueEl = document.getElementById("new-key-value");
                if (box && valueEl) {
                    valueEl.textContent = data.key;
                    box.hidden = false;
                }
                await loadKeys();
            } catch (err) {
                statusEl.textContent = "Failed to create key.";
            }
        });
    }

    loadKeys();
}

init();

/** Public API for JuiceboxAdminApiKeys. */
export class JuiceboxAdminApiKeys {

}

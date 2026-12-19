import { JuiceboxUtil } from "../core/util.js"
const { esc } = JuiceboxUtil;
    var PAGE = 50;
    var allHosters = [];
    var displayedCount = 0;
    var currentTotal = 0;
    var allNodes = [];

    function attr(value) {
        return esc(value).replace(/"/g, "&quot;").replace(/'/g, "&#39;");
    }

    function nodeStatus(message) {
        var el = document.getElementById("host-nodes-status");
        if (el) el.textContent = message || "";
    }

    function resetNodeForm() {
        document.getElementById("hn-id").value = "";
        document.getElementById("hn-name").value = "";
        document.getElementById("hn-url").value = "";
        document.getElementById("hn-region").value = "";
        document.getElementById("hn-kind").value = "storage";
        document.getElementById("hn-official").value = "1";
        document.getElementById("hn-api-key").value = "";
        document.getElementById("hn-enabled").checked = true;
        document.getElementById("hn-save").textContent = "Add node";
        document.getElementById("hn-cancel").hidden = true;
    }

    function fillNodeForm(node) {
        document.getElementById("hn-id").value = String(node.id);
        document.getElementById("hn-name").value = node.name;
        document.getElementById("hn-url").value = node.url;
        document.getElementById("hn-region").value = node.region || "";
        document.getElementById("hn-kind").value = node.kind === "router" ? "router" : "storage";
        document.getElementById("hn-official").value = node.official ? "1" : "0";
        document.getElementById("hn-api-key").value = "";
        document.getElementById("hn-api-key").placeholder = node.has_api_key
            ? "API key configured (leave blank to keep)"
            : "Remote host API key (optional)";
        document.getElementById("hn-enabled").checked = !!node.enabled;
        document.getElementById("hn-save").textContent = "Save node";
        document.getElementById("hn-cancel").hidden = false;
        document.getElementById("hn-name").focus();
    }

    function renderNodes() {
        var listEl = document.getElementById("host-nodes-list");
        if (!listEl) return;
        if (!allNodes.length) {
            listEl.innerHTML = "<p>No host nodes configured. The picker falls back to the built-in defaults.</p>";
            nodeStatus("");
            return;
        }
        var html = '<div class="table-wrap"><table>' +
            "<thead><tr>" +
            "<th>Name</th><th>URL</th><th>Region</th><th>Kind</th><th>Visibility</th><th>API Key</th><th>Enabled</th><th>Actions</th>" +
            "</tr></thead><tbody>";
        for (var i = 0; i < allNodes.length; i++) {
            var n = allNodes[i];
            html +=
                "<tr>" +
                "<td>" + esc(n.name) + "</td>" +
                "<td>" + esc(n.url) + "</td>" +
                "<td>" + esc(n.region || "-") + "</td>" +
                "<td>" + esc(n.kind) + "</td>" +
                "<td>" + (n.official ? "Official" : "Community") + "</td>" +
                "<td>" + (n.has_api_key ? "configured" : "-") + "</td>" +
                "<td>" + (n.enabled ? "yes" : "no") + "</td>" +
                '<td nowrap><a href="#" data-node-edit="' + attr(n.id) + '">Edit</a>' +
                ' | <a href="#" data-node-toggle="' + attr(n.id) + '">' +
                (n.enabled ? "Disable" : "Enable") + "</a>" +
                ' | <a href="#" data-node-delete="' + attr(n.id) + '">Delete</a></td>' +
                "</tr>";
        }
        listEl.innerHTML = html + "</tbody></table></div>";
        nodeStatus(allNodes.length + " host node" + (allNodes.length !== 1 ? "s" : ""));
    }

    function findNode(id) {
        for (var i = 0; i < allNodes.length; i++) {
            if (String(allNodes[i].id) === String(id)) return allNodes[i];
        }
        return null;
    }

    /** Drops juicefront's node-list cache so picker changes appear immediately. */
    async function refreshHostCache() {
        try {
            await fetch("/admin/host-nodes/refresh", { method: "POST" });
        } catch (e) {}
    }

    async function loadHostNodes() {
        var listEl = document.getElementById("host-nodes-list");
        if (!listEl) return;
        try {
            var res = await fetch("/api/admin/host-nodes");
            if (!res.ok) {
                listEl.innerHTML = res.status === 401
                    ? '<p>Not authenticated. <a href="/admin/login">Login</a></p>'
                    : "<p>Error: " + res.status + "</p>";
                return;
            }
            var data = await res.json();
            allNodes = data.items || [];
            renderNodes();
        } catch (e) {
            listEl.innerHTML = "<p>Failed to load host nodes.</p>";
        }
    }

    async function saveHostNode(event) {
        event.preventDefault();
        var id = document.getElementById("hn-id").value;
        var payload = {
            name: document.getElementById("hn-name").value.trim(),
            url: document.getElementById("hn-url").value.trim(),
            region: document.getElementById("hn-region").value.trim(),
            kind: document.getElementById("hn-kind").value,
            official: document.getElementById("hn-official").value === "1",
            enabled: document.getElementById("hn-enabled").checked,
        };
        var apiKey = document.getElementById("hn-api-key").value.trim();
        if (apiKey) payload.api_key = apiKey;
        if (!payload.name || !payload.url) {
            nodeStatus("Name and URL are required.");
            return;
        }
        nodeStatus("Saving...");
        try {
            var res = await fetch(id ? "/api/admin/host-nodes/" + encodeURIComponent(id) : "/api/admin/host-nodes", {
                method: id ? "PUT" : "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify(payload),
            });
            if (res.ok) {
                resetNodeForm();
                await refreshHostCache();
                await loadHostNodes();
                nodeStatus(id ? "Node updated. Changes are live." : "Node added. Changes are live.");
            } else {
                var body = await res.text();
                nodeStatus("Save failed: " + (body || res.status));
            }
        } catch (e) {
            nodeStatus("Save failed: " + e.message);
        }
    }

    async function toggleHostNode(id) {
        var node = findNode(id);
        if (!node) return;
        var payload = {
            name: node.name,
            url: node.url,
            region: node.region || "",
            kind: node.kind,
            official: !!node.official,
            enabled: !node.enabled,
        };
        try {
            var res = await fetch("/api/admin/host-nodes/" + encodeURIComponent(id), {
                method: "PUT",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify(payload),
            });
            if (res.ok) {
                await refreshHostCache();
                await loadHostNodes();
                nodeStatus(payload.enabled ? "Node enabled." : "Node disabled.");
            } else {
                var body = await res.text();
                alert("Update failed: " + (body || res.status));
            }
        } catch (e) {
            alert("Update failed: " + e.message);
        }
    }

    async function deleteHostNode(id) {
        var node = findNode(id);
        if (!node) return;
        if (!confirm("Delete host node " + node.name + " (" + node.url + ")?")) return;
        try {
            var res = await fetch("/api/admin/host-nodes/" + encodeURIComponent(id), { method: "DELETE" });
            if (res.status === 204 || res.ok) {
                await refreshHostCache();
                await loadHostNodes();
                nodeStatus("Node deleted.");
            } else {
                var body = await res.text();
                alert("Delete failed: " + (body || res.status));
            }
        } catch (e) {
            alert("Delete failed: " + e.message);
        }
    }

    function formatTime(sec) {
        if (!sec) return "-";
        return new Date(sec * 1000).toLocaleString();
    }

    function buildParams() {
        var q = document.getElementById("search-input").value.trim();
        var sort = document.getElementById("sort-select").value;
        var dir = document.getElementById("dir-select").value;
        return { q: q, sort: sort, dir: dir, offset: 0, limit: PAGE };
    }

    function renderRows(hosters) {
        var html = "";
        for (var i = 0; i < hosters.length; i++) {
            var h = hosters[i];
            var action = h.banned
                ? '<a href="#" data-unban-link data-hoster="' + esc(h.host) + '">Unban</a>'
                : '<a href="#" data-ban-link data-hoster="' + esc(h.host) + '">Ban</a>';
            html +=
                '<tr data-hoster="' + esc(h.host) + '">' +
                "<td>" + esc(h.host) + "</td>" +
                "<td nowrap>" + formatTime(h.first_seen_at) + "</td>" +
                "<td nowrap>" + formatTime(h.last_seen_at) + "</td>" +
                "<td>" + esc(h.last_status || "???") + "</td>" +
                "<td>" + esc(h.last_error || "") + "</td>" +
                "<td>" + (h.banned ? "yes" : "no") + "</td>" +
                "<td>" + esc(h.banned_reason || "") + "</td>" +
                "<td>" + esc(h.banned_by || "") + "</td>" +
                "<td nowrap>" + formatTime(h.banned_at) + "</td>" +
                "<td nowrap>" + action + "</td>" +
                "</tr>";
        }
        return html;
    }

    function updateStatus() {
        var statusEl = document.getElementById("hosters-status");
        if (!statusEl) return;
        if (currentTotal > allHosters.length) {
            statusEl.textContent = "Showing " + Math.min(displayedCount, allHosters.length) + " of " + allHosters.length + " matched (total: " + currentTotal + ")";
        } else {
            statusEl.textContent = allHosters.length + " known hoster" + (allHosters.length !== 1 ? "s" : "");
        }
    }

    function renderTable() {
        var listEl = document.getElementById("hosters-list");
        if (!listEl) return;
        var toShow = allHosters.slice(0, displayedCount);
        if (!toShow.length && !allHosters.length) {
            listEl.innerHTML = "<p>No known hosters.</p>";
            document.getElementById("hosters-status").textContent = "";
            return;
        }
        var html = '<div class="table-wrap"><table>' +
            '<thead><tr>' +
            '<th>Host</th><th>First Seen</th><th>Last Seen</th><th>Status</th><th>Error</th>' +
            '<th>Banned</th><th>Ban Reason</th><th>Banned By</th><th>Banned At</th><th>Actions</th>' +
            "</tr></thead><tbody>" +
            renderRows(toShow) +
            "</tbody></table></div>";
        if (displayedCount < allHosters.length) {
            html += '<div style="text-align:center;margin:0.75rem 0">' +
                '<button class="btn btn-primary" id="load-more-btn">Load More (' +
                displayedCount + " / " + allHosters.length + ")</button></div>";
        }
        listEl.innerHTML = html;
        var loadMoreBtn = document.getElementById("load-more-btn");
        if (loadMoreBtn) {
            loadMoreBtn.addEventListener("click", function () {
                displayedCount = Math.min(displayedCount + PAGE, allHosters.length);
                renderTable();
                updateStatus();
            });
        }
        updateStatus();
    }

    async function fetchData(params) {
        var listEl = document.getElementById("hosters-list");
        var qs = "q=" + encodeURIComponent(params.q) +
            "&sort=" + encodeURIComponent(params.sort) +
            "&dir=" + encodeURIComponent(params.dir) +
            "&offset=" + params.offset +
            "&limit=" + params.limit;
        try {
            var res = await fetch("/api/admin/hosters?" + qs);
            if (!res.ok) {
                if (res.status === 401) {
                    listEl.innerHTML = '<p>Not authenticated. <a href="/admin/login">Login</a></p>';
                } else {
                    listEl.innerHTML = "<p>Error: " + res.status + "</p>";
                }
                return null;
            }
            return await res.json();
        } catch (e) {
            listEl.innerHTML = "<p>Failed to load hosters.</p>";
            return null;
        }
    }

    async function doSearch() {
        var params = buildParams();
        allHosters = [];
        displayedCount = 0;
        currentTotal = 0;
        renderTable();
        document.getElementById("hosters-list").innerHTML = "<p>Loading...</p>";

        var result = await fetchData(params);
        if (!result) return;
        allHosters = result.items || [];
        currentTotal = result.total || allHosters.length;
        displayedCount = Math.min(PAGE, allHosters.length);
        renderTable();
    }

    function findHoster(host) {
        for (var i = 0; i < allHosters.length; i++) {
            if (allHosters[i].host === host) return allHosters[i];
        }
        return null;
    }

    /** Bans the host; an empty reason still bans, cancelling the prompt aborts. */
    async function banHoster(host) {
        var reason = prompt("Ban " + host + "?\nReason (optional):", "");
        if (reason === null) return;
        try {
            var res = await fetch("/api/admin/hosters/" + encodeURIComponent(host) + "/ban", {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify({ reason: reason }),
            });
            if (res.status === 201 || res.ok) {
                var h = findHoster(host);
                if (h) {
                    // Patched in place; `banned_by` stays blank until a reload.
                    h.banned = true;
                    h.banned_reason = reason;
                    h.banned_at = Math.floor(Date.now() / 1000);
                }
                renderTable();
                updateStatus();
            } else {
                var body = await res.text();
                alert("Ban failed: " + (body || res.status));
            }
        } catch (e) {
            alert("Ban failed: " + e.message);
        }
    }

    async function unbanHoster(host) {
        if (!confirm("Unban " + host + "?")) return;
        try {
            var res = await fetch("/api/admin/hosters/" + encodeURIComponent(host) + "/ban", { method: "DELETE" });
            if (res.status === 204 || res.ok) {
                var h = findHoster(host);
                if (h) {
                    h.banned = false;
                    h.banned_reason = "";
                    h.banned_at = null;
                }
                renderTable();
                updateStatus();
            } else {
                var body = await res.text();
                alert("Unban failed: " + (body || res.status));
            }
        } catch (e) {
            alert("Unban failed: " + e.message);
        }
    }

    async function init() {
        var listEl = document.getElementById("hosters-list");
        if (!listEl) return;

        var nodeList = document.getElementById("host-nodes-list");
        if (nodeList) {
            nodeList.addEventListener("click", function (e) {
                var editLink = e.target.closest("[data-node-edit]");
                if (editLink) {
                    e.preventDefault();
                    var node = findNode(editLink.getAttribute("data-node-edit"));
                    if (node) fillNodeForm(node);
                    return;
                }
                var toggleLink = e.target.closest("[data-node-toggle]");
                if (toggleLink) {
                    e.preventDefault();
                    toggleHostNode(toggleLink.getAttribute("data-node-toggle"));
                    return;
                }
                var deleteLink = e.target.closest("[data-node-delete]");
                if (deleteLink) {
                    e.preventDefault();
                    deleteHostNode(deleteLink.getAttribute("data-node-delete"));
                }
            });
            document.getElementById("host-node-form").addEventListener("submit", saveHostNode);
            document.getElementById("hn-cancel").addEventListener("click", resetNodeForm);
        }

        listEl.addEventListener("click", function (e) {
            var banLink = e.target.closest("[data-ban-link]");
            if (banLink) {
                e.preventDefault();
                var host = banLink.getAttribute("data-hoster");
                if (host) banHoster(host);
                return;
            }
            var unbanLink = e.target.closest("[data-unban-link]");
            if (unbanLink) {
                e.preventDefault();
                var host2 = unbanLink.getAttribute("data-hoster");
                if (host2) unbanHoster(host2);
            }
        });

        document.getElementById("search-btn").addEventListener("click", doSearch);
        document.getElementById("search-input").addEventListener("keydown", function (e) {
            if (e.key === "Enter") doSearch();
        });
        document.getElementById("sort-select").addEventListener("change", doSearch);
        document.getElementById("dir-select").addEventListener("change", doSearch);

        await doSearch();
        await loadHostNodes();
    }

    init();

/** Public API for JuiceboxAdminHosters. */
export class JuiceboxAdminHosters {

}

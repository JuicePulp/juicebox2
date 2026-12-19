use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Extension, Path, State},
    http::{HeaderMap, Method, header},
    response::{IntoResponse, Response},
};
use juiceutils::{
    size::{SizeStyle, format_size},
    text::{escape_html, truncate_chars},
    web::{NO_STORE, prevent_file_caching},
};

use super::{
    audio_embed::{self, AudioEmbedInfo},
    common::backend_request,
    shell::{BackendFileMeta, ShellMode, protected_shell_response},
    stats::{ViewerIp, report_file_hit},
    zip_index::{self, Resolved},
};
use crate::{
    error::{frozen_html, not_found_html_for},
    state::AppState,
    storage,
    storage::valid_component as is_valid_id,
};

// Only the head of a text file is loaded for the inline preview.
const TEXT_PREVIEW_MAX_BYTES: u64 = 262_144;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewKind {
    Video,
    Audio,
    Image,
    Pdf,
    Text,
    Zip,
    Download,
}

fn preview_kind(mime: &str) -> PreviewKind {
    let base = mime.split(';').next().unwrap_or("").trim();
    if base.starts_with("video/") {
        PreviewKind::Video
    } else if base.starts_with("audio/") {
        PreviewKind::Audio
    } else if base.starts_with("image/") {
        PreviewKind::Image
    } else if base == "application/pdf" {
        PreviewKind::Pdf
    } else if base == "application/zip"
        || base == "application/x-7z-compressed"
        || base == "application/x-tar"
        || base == "application/gzip"
    {
        PreviewKind::Zip
    } else if base.starts_with("text/")
        || base.ends_with("+json")
        || base.ends_with("+xml")
        || matches!(
            base,
            "application/json"
                | "application/javascript"
                | "application/x-javascript"
                | "application/xml"
        )
    {
        PreviewKind::Text
    } else {
        PreviewKind::Download
    }
}

const PREVIEW_TEMPLATE: &str = include_str!("../templates/preview.html");
const PREVIEW_APP_JS: &str = include_str!("../templates/preview_app.js");
const ZIP_APP_JS: &str = include_str!("../templates/zip_app.js");
const LIVE_UPLOAD_JS: &str = include_str!("../templates/live_upload.js");
const LOGO_DATA_URI: &str = include_str!("../templates/logo_b64.txt");
const TITLE_FONT_DATA_URI: &str = include_str!("../templates/title_b64.txt");

const BOT_UA_TOKENS: &[&str] = &[
    "curl",
    "wget",
    "computercraft",
    "cc-tweaked",
    "craftos",
    "opencomputers",
    "lua-http",
    "luasocket",
    "lua-socket",
    "httpie",
    "aria2",
    "axel",
    "python-urllib",
    "python-requests",
    "httpx",
    "aiohttp",
    "go-http-client",
    "okhttp",
    "reqwest",
    "hyper",
    "libwww-perl",
    "scrapy",
    "node-fetch",
    "node/",
    "undici",
    "bun/",
    "deno/",
    "got",
    "axios",
    "httpclient",
    "java/",
    "java-http-client",
    "postmanruntime",
    "insomnia",
    "restclient",
    "http.rb",
    "perl",
    "ruby",
    "php",
    "powershell",
    "discordbot",
    "telegram",
    "twitterbot",
    "facebookexternalhit",
    "facebookcatalog",
    "slackbot",
    "linkedinbot",
    "whatsapp",
    "skypeuripreview",
    "mastodon",
    "misskey",
    "pleroma",
    "pixelfed",
    "matrix",
    "signal",
    "line",
    "kakao",
    "viber",
    "pinterest",
    "redditbot",
    "tumblr",
    "bitlybot",
    "embedly",
    "iframely",
    "microlink",
    "outbrain",
    "quora",
    "mj12bot",
    "ahrefsbot",
    "semrushbot",
    "dotbot",
    "coccoc",
    "petalbot",
    "bytespider",
    "gptbot",
    "claudebot",
    "ccbot",
    "anthropic-ai",
    "perplexitybot",
    "applebot",
    "bingbot",
    "googlebot",
    "adsbot",
    "mediapartners-google",
    "slurp",
    "duckduckbot",
    "bravebot",
    "mojeek",
    "yandex",
    "baidu",
    "sogou",
    "exabot",
    "facebot",
    "ia_archiver",
    "bot",
    "crawl",
    "spider",
    "scrape",
    "archiver",
];

const BROWSER_UA_TOKENS: &[&str] = &[
    "mozilla",
    "applewebkit",
    "gecko/",
    "trident/",
    "presto/",
    "edg/",
    "opr/",
];

fn looks_like_browser(ua: &str) -> bool {
    BROWSER_UA_TOKENS.iter().any(|token| ua.contains(token))
}

fn is_discordbot(headers: &HeaderMap) -> bool {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .contains("discordbot")
}

/// Best-effort absolute origin from proxy headers, defaulting to https; a
/// spoofed host only affects this response.
fn request_base_url(headers: &HeaderMap) -> Option<String> {
    let host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .or_else(|| headers.get(header::HOST).and_then(|v| v.to_str().ok()))?;
    let host = host.split(',').next()?.trim().trim_end_matches('/');
    if host.is_empty() {
        return None;
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "http" || s == "https")
        .unwrap_or_else(|| "https".to_owned());
    Some(format!("{proto}://{host}"))
}

fn absolute_for(base: Option<&str>, path: &str) -> String {
    match base {
        Some(b) => format!("{}{path}", b.trim_end_matches('/')),
        None => path.to_string(),
    }
}

/// Canonical host for embed art when a page URL cannot be parsed.
const EMBED_ART_FALLBACK_ORIGIN: &str = "https://f.juicey.dev";

/// Origin-relative so custom hosts keep their own domain in the embed.
fn embed_art_url(abs_page: &str, art: &str) -> String {
    let origin = url::Url::parse(abs_page)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .filter(|o| o != "null")
        .unwrap_or_else(|| EMBED_ART_FALLBACK_ORIGIN.to_owned());
    format!("{origin}/embed/{art}?v=20261219a")
}

/// True when the request wants raw bytes rather than HTML. `sec-fetch-mode:
/// navigate` counts as a browser; otherwise UA tokens win, then `Accept`, with
/// a missing `Accept` falling back to the UA.
pub(crate) fn is_bot(headers: &HeaderMap) -> bool {
    if headers
        .get("sec-fetch-mode")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("navigate"))
    {
        return false;
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if BOT_UA_TOKENS.iter().any(|token| ua.contains(token)) {
        return true;
    }
    match headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        Some(accept) if !accept.is_empty() => !accept.contains("text/html"),
        _ => !looks_like_browser(&ua),
    }
}

#[derive(Debug, Clone, Copy)]
struct UploadInfo {
    total: u64,
    uploaded: u64,
    complete: bool,
}

struct PreviewPage {
    kind: PreviewKind,
    title: String,
    filename: String,
    display_name: String,
    author: Option<String>,
    size_label: String,
    /// Raw byte size; Discord's media fetch budget is what the embed gates on.
    size: u64,
    raw_url: String,
    download_url: String,
    page_url: String,
    file_id: String,
    mime: String,
    extension: String,

    zip_html: Option<String>,

    text_head: Option<(String, u64, String)>,

    uploading: Option<UploadInfo>,
}

fn canonical_url_name(id: &str, extension: &str) -> String {
    if extension.is_empty() {
        id.to_string()
    } else {
        format!("{id}.{extension}")
    }
}

fn resolved_display_name(meta: Option<&BackendFileMeta>, filename: &str) -> String {
    meta.and_then(BackendFileMeta::display_name).map_or_else(
        || {
            if filename.trim().is_empty() {
                "file".to_string()
            } else {
                filename.to_string()
            }
        },
        |name| truncate_chars(name, 120),
    )
}

fn embed_gallery_supported(kind: PreviewKind, extension: &str) -> bool {
    let ext = extension.to_ascii_lowercase();
    match kind {
        PreviewKind::Image => matches!(
            ext.as_str(),
            "png" | "gif" | "jpg" | "jpeg" | "webp" | "avif"
        ),
        PreviewKind::Video => matches!(ext.as_str(), "mp4" | "webm" | "mov"),
        _ => false,
    }
}

fn kind_label(kind: PreviewKind) -> &'static str {
    match kind {
        PreviewKind::Video => "Video file",
        PreviewKind::Audio => "Audio file",
        PreviewKind::Image => "Image file",
        PreviewKind::Pdf => "PDF file",
        PreviewKind::Text => "Text file",
        PreviewKind::Zip => "Archive",
        PreviewKind::Download => "File",
    }
}

/// Builds a Discord Components V2 payload; component type numbers follow
/// Discord's schema.
fn component_embed_payload(
    page: &PreviewPage,
    abs_raw: &str,
    abs_page: &str,
    abs_download: &str,
    audio_video_url: Option<&str>,
) -> serde_json::Value {
    let name = truncate_chars(&page.display_name, 80);
    let meta = truncate_chars(
        &format!("{} - {}", kind_label(page.kind), page.size_label),
        160,
    );
    let heading = format!("## [{name}]({abs_page})\n{meta}");
    let mut container: Vec<serde_json::Value> = Vec::new();
    container.push(serde_json::json!({
        "type": 10,
        "content": heading,
    }));

    if page.kind == PreviewKind::Text
        && let Some(snippet) = page
            .text_head
            .as_ref()
            .map(|t| t.2.as_str())
            .filter(|s| !s.trim().is_empty())
    {
        container.push(serde_json::json!({
            "type": 10,
            "content": format!("```\n{}\n```", truncate_chars(snippet, 1000)),
        }));
    }
    if let Some(media_url) =
        embed_gallery_url(page, abs_raw, abs_page).filter(|url| media_url_usable(url))
    {
        let mut item = serde_json::json!({ "media": { "url": media_url } });
        if let Some(author) = page.author.as_deref() {
            item["description"] = serde_json::Value::String(truncate_chars(author, 80));
        }
        container.push(serde_json::json!({
            "type": 12,
            "items": [item],
        }));
    } else if page.kind == PreviewKind::Audio
        && let Some(url) = audio_video_url.filter(|url| media_url_usable(url))
    {
        let mut item = serde_json::json!({ "media": { "url": url } });
        if let Some(author) = page.author.as_deref() {
            item["description"] = serde_json::Value::String(truncate_chars(author, 80));
        }
        container.push(serde_json::json!({
            "type": 12,
            "items": [item],
        }));
        container.push(serde_json::json!({
            "type": 10,
            "content": "Audio preview, or download it here.",
        }));
    } else {
        let hint = match page.kind {
            PreviewKind::Audio => "Press play to listen, or download it here.",
            PreviewKind::Pdf => "Press the open button to read more, or download it here.",
            PreviewKind::Text => "Press the open button to see more, or download it here.",
            PreviewKind::Zip => "Open the archive to browse what is inside, or download it here.",
            _ => "Press the open button to see more, or download it here.",
        };
        container.push(serde_json::json!({
            "type": 10,
            "content": hint,
        }));
    }
    if abs_page.len() <= 512 && abs_download.len() <= 512 {
        container.push(serde_json::json!({
            "type": 1,
            "components": [
                { "type": 2, "style": 5, "url": abs_page, "label": "Open" },
                { "type": 2, "style": 5, "url": abs_download, "label": "Download" },
            ],
        }));
    }
    serde_json::json!({
        "component": {
            "type": 17,
            "accent_color": 5793266,
            "components": container,
        }
    })
}

// `<`, `>` and `&` are escaped so the JSON cannot terminate the surrounding
// script element.
fn json_script_payload(value: &serde_json::Value) -> String {
    serde_json::to_string(value)
        .unwrap_or_default()
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}

/// Discord rejects a component-embed payload above 3000 bytes (escaped JSON
/// counts at full length), and media item URLs above 2048 characters.
const COMPONENT_EMBED_MAX_BYTES: usize = 3000;
const MEDIA_URL_MAX_CHARS: usize = 2048;

fn media_url_usable(url: &str) -> bool {
    !url.is_empty() && url.chars().count() <= MEDIA_URL_MAX_CHARS
}

/// Keeps the media gallery and buttons when the full payload is over budget:
/// the image is the point of the embed, so text is what gets trimmed.
fn compact_component_embed(
    page: &PreviewPage,
    abs_raw: &str,
    abs_page: &str,
    abs_download: &str,
    audio_video_url: Option<&str>,
    with_buttons: bool,
) -> serde_json::Value {
    let name = truncate_chars(&page.display_name, 40);
    let meta = truncate_chars(
        &format!("{} - {}", kind_label(page.kind), page.size_label),
        60,
    );
    let mut container = vec![serde_json::json!({
        "type": 10,
        "content": format!("## [{name}]({abs_page})\n{meta}"),
    })];
    let media_url = if matches!(page.kind, PreviewKind::Image | PreviewKind::Video) {
        embed_gallery_url(page, abs_raw, abs_page)
    } else if page.kind == PreviewKind::Audio {
        audio_video_url.map(str::to_owned)
    } else {
        None
    };
    if let Some(url) = media_url.filter(|url| media_url_usable(url)) {
        let mut item = serde_json::json!({ "media": { "url": url } });
        if let Some(author) = page.author.as_deref() {
            item["description"] = serde_json::Value::String(truncate_chars(author, 80));
        }
        container.push(serde_json::json!({ "type": 12, "items": [item] }));
    }
    if with_buttons && abs_page.len() <= 512 && abs_download.len() <= 512 {
        container.push(serde_json::json!({
            "type": 1,
            "components": [
                { "type": 2, "style": 5, "url": abs_page, "label": "Open" },
                { "type": 2, "style": 5, "url": abs_download, "label": "Download" },
            ],
        }));
    }
    serde_json::json!({
        "component": {
            "type": 17,
            "accent_color": 5793266,
            "components": container,
        }
    })
}

/// Wraps the embed in its script tag, degrading to a compact heading above 3000
/// bytes.
fn component_embed_script(
    page: &PreviewPage,
    abs_raw: &str,
    abs_page: &str,
    abs_download: &str,
    audio_video_url: Option<&str>,
) -> String {
    let mut payload =
        component_embed_payload(page, abs_raw, abs_page, abs_download, audio_video_url);
    let mut serialized = json_script_payload(&payload);
    if serialized.len() > COMPONENT_EMBED_MAX_BYTES {
        // Over budget: keep the media gallery and buttons, trim the text.
        payload =
            compact_component_embed(page, abs_raw, abs_page, abs_download, audio_video_url, true);
        serialized = json_script_payload(&payload);
    }
    if serialized.len() > COMPONENT_EMBED_MAX_BYTES {
        // Still over: buttons cost more than the image is worth losing.
        payload = compact_component_embed(
            page,
            abs_raw,
            abs_page,
            abs_download,
            audio_video_url,
            false,
        );
        serialized = json_script_payload(&payload);
    }
    if serialized.len() > COMPONENT_EMBED_MAX_BYTES {
        let name = truncate_chars(&page.display_name, 40);
        let meta = truncate_chars(&format!("{} - {}", page.mime, page.size_label), 80);
        payload = serde_json::json!({
            "component": {
                "type": 17,
                "components": [{ "type": 10, "content": format!("## [{name}]({abs_page})\n{meta}") }],
            }
        });
        serialized = json_script_payload(&payload);
    }
    if serialized.is_empty() {
        return String::new();
    }
    format!(
        "<script id=\"discord:component-embed\" type=\"application/json\">\n{serialized}\n</script>"
    )
}

/// Discord's commonly documented 200 MB media limit. Files at or below it
/// embed directly; anything larger keeps the embed shell and shows the
/// "too large" fallback art instead of dropping the media block.
const DISCORD_MEDIA_EMBED_MAX_BYTES: u64 = 200 * 1024 * 1024;

fn media_embeddable(page: &PreviewPage) -> bool {
    page.size <= DISCORD_MEDIA_EMBED_MAX_BYTES
}

/// Direct media for embeddable gallery files, or the oversized fallback art so
/// large images/videos still produce a visible embed.
fn embed_gallery_url(page: &PreviewPage, abs_raw: &str, abs_page: &str) -> Option<String> {
    if !matches!(page.kind, PreviewKind::Image | PreviewKind::Video) {
        return None;
    }
    if media_embeddable(page) {
        embed_gallery_supported(page.kind, &page.extension).then(|| abs_raw.to_owned())
    } else {
        Some(embed_art_url(abs_page, "too-large.png"))
    }
}

struct AudioEmbedUrls {
    video: String,
    poster: String,
    width: u32,
    height: u32,
}

fn og_tags(
    page: &PreviewPage,
    abs_raw: &str,
    abs_page: &str,
    audio_urls: Option<&AudioEmbedUrls>,
) -> String {
    use std::fmt::Write as _;
    let description = format!("{} - {}", page.mime, page.size_label);
    let mut tags = format!(
        "<meta property=\"og:title\" content=\"{title}\">\n<meta property=\"og:description\" content=\"{desc}\">\n<meta property=\"og:url\" content=\"{url}\">\n<meta property=\"og:type\" content=\"website\">",
        title = escape_html(&page.display_name),
        desc = escape_html(&description),
        url = escape_html(abs_page),
    );
    match page.kind {
        PreviewKind::Video if media_embeddable(page) => {
            let _ = write!(
                tags,
                "\n<meta property=\"og:video\" content=\"{url}\">\n<meta property=\"og:video:type\" content=\"{mime}\">",
                url = escape_html(abs_raw),
                mime = escape_html(&page.mime),
            );
        }
        PreviewKind::Audio => {
            if let Some(urls) = audio_urls {
                let _ = write!(
                    tags,
                    "\n<meta property=\"og:video\" content=\"{url}\">\n<meta property=\"og:video:secure_url\" content=\"{url}\">\n<meta property=\"og:video:type\" content=\"video/mp4\">\n<meta property=\"og:video:width\" content=\"{width}\">\n<meta property=\"og:video:height\" content=\"{height}\">\n<meta property=\"og:image\" content=\"{poster}\">",
                    url = escape_html(&urls.video),
                    width = urls.width,
                    height = urls.height,
                    poster = escape_html(&urls.poster),
                );
            } else {
                let _ = write!(
                    tags,
                    "\n<meta property=\"og:audio\" content=\"{url}\">\n<meta property=\"og:audio:type\" content=\"{mime}\">",
                    url = escape_html(abs_raw),
                    mime = escape_html(&page.mime),
                );
            }
        }
        PreviewKind::Image if media_embeddable(page) => {
            let _ = write!(
                tags,
                "\n<meta property=\"og:image\" content=\"{url}\">",
                url = escape_html(abs_raw),
            );
        }
        PreviewKind::Image | PreviewKind::Video => {
            let _ = write!(
                tags,
                "\n<meta property=\"og:image\" content=\"{url}\">",
                url = escape_html(&embed_art_url(abs_page, "too-large.png")),
            );
        }
        _ => {}
    }
    let card = match page.kind {
        PreviewKind::Image | PreviewKind::Video => "summary_large_image",
        PreviewKind::Audio if audio_urls.is_some() => "player",
        _ => "summary",
    };
    let _ = write!(tags, "\n<meta name=\"twitter:card\" content=\"{card}\">");
    tags
}

fn text_head_from_bytes(bytes: &[u8]) -> Option<(String, u64, String)> {
    if bytes.is_empty() {
        return None;
    }
    let valid = match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(e) => e.valid_up_to(),
    };
    if valid == 0 {
        return None;
    }
    let raw = String::from_utf8_lossy(&bytes[..valid]);
    let snippet: String = raw.chars().take(800).collect();
    // Fence markers are neutralized so the snippet cannot escape its code block.
    Some((
        escape_html(&raw),
        valid as u64,
        snippet.replace("```", "'''"),
    ))
}

async fn load_text_head(
    storage: &Arc<dyn storage::StorageBackend>,
    id: &str,
    size: u64,
) -> Option<(String, u64, String)> {
    let end = size.min(TEXT_PREVIEW_MAX_BYTES);
    if end == 0 {
        return None;
    }
    let bytes =
        super::zip_list::read_range_capped(storage, id, 0, end - 1, TEXT_PREVIEW_MAX_BYTES).await?;
    text_head_from_bytes(&bytes)
}

/// Builds a one-shot client pinned to the public addresses of `url`'s host.
///
/// `storage_host` originates from an uploader-controlled field, so a plain
/// fetch would allow DNS rebinding into internal services even with redirects
/// disabled. Re-resolve, re-check, and pin the exact addresses at fetch time.
async fn validated_preview_client(url: &str) -> Option<(String, reqwest::Client)> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if parsed.username() != "" || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?;
    if juiceutils::host::is_blocked_host(host) {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    let literal = host.parse::<std::net::IpAddr>().ok();
    let addrs: Vec<std::net::SocketAddr> = if let Some(ip) = literal {
        vec![std::net::SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host, port)).await.ok()?.collect()
    };
    if addrs.is_empty()
        || !addrs
            .iter()
            .all(|socket| juiceutils::host::is_public_ip(socket.ip()))
    {
        return None;
    }
    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    if literal.is_none() {
        builder = builder.resolve_to_addrs(host, &addrs);
    }
    let client = builder.build().ok()?;
    Some((parsed.to_string(), client))
}

async fn load_remote_text_head(
    _state: &AppState,
    location: &super::route::RemoteLocation,
    id: &str,
    size: u64,
) -> Option<(String, u64, String)> {
    let end = if size == 0 {
        TEXT_PREVIEW_MAX_BYTES
    } else {
        size.min(TEXT_PREVIEW_MAX_BYTES)
    };
    let url = if let Some(r2_url) = location.r2_url.as_deref() {
        if !super::route::is_http_url(r2_url) {
            return None;
        }
        r2_url.to_owned()
    } else {
        let storage_host = location.storage_host.as_deref()?;
        if !super::route::is_http_url(storage_host) {
            return None;
        }
        format!("{}/f/{}", storage_host.trim_end_matches('/'), id)
    };
    let (url, client) = validated_preview_client(&url).await?;
    let response = client
        .get(url)
        .header(header::RANGE, format!("bytes=0-{}", end.saturating_sub(1)))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() && response.status() != reqwest::StatusCode::PARTIAL_CONTENT
    {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    let capped = &bytes[..bytes.len().min(end as usize)];
    text_head_from_bytes(capped)
}

async fn backend_uploading_meta(state: &AppState, id: &str) -> Option<(String, u64)> {
    let backend_url = state.backend_url.as_ref()?;
    let status_url = juiceproto::config::file_status_url(backend_url, id);
    let resp = backend_request(state, status_url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.json::<serde_json::Value>().await.ok()?;
    if body.get("status").and_then(|s| s.as_str()) != Some("uploading") {
        return None;
    }
    let filename = body
        .get("filename")
        .and_then(|s| s.as_str())
        .unwrap_or("upload")
        .to_string();
    let total = body
        .get("size_bytes")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
        .max(0) as u64;
    Some((filename, total))
}

fn download_hero(page: &PreviewPage) -> String {
    let upload_note = page.uploading.map_or_else(String::new, |_| {
        "<p class=\"dl-upload-note\">This file is currently uploading! I can't show you a preview of the file while it happens for good measures.</p>".to_string()
    });
    format!(
        "<div class=\"dl-hero\"><div class=\"dl-icon\" aria-hidden=\"true\">{}</div><p class=\"dl-name\">{name}</p><p class=\"dl-meta\">{mime} - {size}</p>{upload_note}<a class=\"dl-btn\" href=\"{dl}\">Download</a></div>",
        juiceutils::icons::DOWNLOAD_ART,
        name = escape_html(&page.filename),
        mime = escape_html(&page.mime),
        size = escape_html(&page.size_label),
        upload_note = upload_note,
        dl = escape_html(&page.download_url),
    )
}

fn zip_listing_html(
    archive_id: &str,
    download_url: &str,
    entries: &[super::zip_list::ZipEntry],
    locked: bool,
) -> String {
    if entries.is_empty() && locked {
        return format!(
            "<div class=\"dl-hero\"><div class=\"dl-icon\" aria-hidden=\"true\">{}</div><a class=\"dl-btn\" href=\"{}\">Download</a></div>",
            juiceutils::icons::DOWNLOAD_ART,
            escape_html(download_url),
        );
    }
    const SHOWN: usize = 500;
    let mut rows = String::with_capacity(entries.len().min(SHOWN) * 96);
    for entry in entries.iter().take(SHOWN) {
        let size = if entry.is_dir {
            String::from("-")
        } else {
            entry
                .size
                .map_or_else(|| String::from("?"), |size| format_size(size, SizeStyle::Fixed1))
        };
        let modified = entry.modified.as_deref().unwrap_or("-");
        let cls = if entry.is_dir { "zip-dir" } else { "zip-file" };
        let kind_attr = if entry.is_dir {
            "dir"
        } else {
            match entry
                .name
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "ico" | "svg" => "image",
                _ => "file",
            }
        };
        let dir_attr = if entry.is_dir { "1" } else { "0" };
        rows.push_str(&format!(
            "<tr class=\"{cls}\" data-path=\"{}\" data-dir=\"{dir_attr}\" data-kind=\"{kind_attr}\"><td class=\"zip-ico\">{}</td><td class=\"zip-name\">{}</td><td class=\"zip-size\">{}</td><td class=\"zip-mod\">{}</td></tr>",
            escape_html(&entry.name),
            juiceutils::icons::file_icon(&entry.name, entry.is_dir),
            escape_html(&entry.name),
            escape_html(&size),
            escape_html(modified),
        ));
    }
    let more = entries.len().saturating_sub(SHOWN);
    let more_html = if more > 0 {
        format!("<p class=\"zip-more\">+{more} more files</p>")
    } else {
        String::new()
    };
    let total: u64 = entries
        .iter()
        .filter(|e| !e.is_dir)
        .filter_map(|e| e.size)
        .sum();
    format!(
        "<div class=\"zip-list\" id=\"zipBrowser\"><nav class=\"zip-crumbs\" id=\"zipCrumbs\"></nav><p class=\"zip-head\">{} files - {}</p><div class=\"zip-scroll\"><table class=\"zip-table\" id=\"zipTable\" data-archive=\"{}\"><thead><tr><th></th><th>Name</th><th>Size</th><th>Modified</th></tr></thead><tbody>{}</tbody></table></div>{}<div class=\"zip-lightbox\" id=\"zipLightbox\" hidden><img id=\"zipLightboxImg\" alt=\"\"><p class=\"zip-lightbox-err\" id=\"zipLightboxErr\" hidden></p><button type=\"button\" class=\"zip-lightbox-close\" data-close=\"1\">Close</button></div><a class=\"dl-btn\" href=\"{}\">Download archive</a></div>",
        entries.len(),
        format_size(total, SizeStyle::Fixed1),
        escape_html(archive_id),
        rows,
        more_html,
        escape_html(download_url),
    )
}

fn author_attr(page: &PreviewPage, attr: &str) -> String {
    page.author.as_deref().map_or_else(String::new, |author| {
        format!(" {attr}=\"{}\"", escape_html(author))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayerKind {
    Video,
    Audio,
    Image,
    Flash,
}

const TRACKER_EXTENSIONS: &[&str] = &[
    "mod", "xm", "s3m", "it", "mptm", "mtm", "stm", "med", "669", "far", "okt", "ult", "mo3",
    "amf", "dsm", "dbm", "umx", "mt2", "psm", "j2b", "gdm", "imf", "stx", "ptm", "sfx", "wow",
];

fn is_tracker_extension(extension: &str) -> bool {
    TRACKER_EXTENSIONS.contains(&extension)
}

fn is_midi_extension(extension: &str) -> bool {
    matches!(extension, "mid" | "midi" | "rmi" | "kar")
}

/// Which previews move to `JuicePlayer` instead of the native stage elements.
fn player_kind(page: &PreviewPage) -> Option<PlayerKind> {
    let extension = page.extension.to_ascii_lowercase();
    if extension == "swf" {
        return Some(PlayerKind::Flash);
    }
    if is_midi_extension(&extension) || is_tracker_extension(&extension) {
        return Some(PlayerKind::Audio);
    }
    match page.kind {
        PreviewKind::Video => Some(PlayerKind::Video),
        PreviewKind::Audio => Some(PlayerKind::Audio),
        PreviewKind::Image => matches!(extension.as_str(), "gif" | "apng" | "webp" | "avif")
            .then_some(PlayerKind::Image),
        _ => None,
    }
}

fn needs_file_load(page: &PreviewPage) -> bool {
    let extension = page.extension.to_ascii_lowercase();
    is_midi_extension(&extension) || is_tracker_extension(&extension)
}

/// The native element to swap in when `JuicePlayer` cannot start. MIDI, tracker
/// modules and Flash have no native browser player, so they keep their player
/// error panel instead of silently turning into a broken media element.
fn native_fallback_kind(page: &PreviewPage) -> &'static str {
    let extension = page.extension.to_ascii_lowercase();
    match player_kind(page) {
        Some(PlayerKind::Video) => "video",
        Some(PlayerKind::Image) => "image",
        Some(PlayerKind::Audio)
            if is_midi_extension(&extension) || is_tracker_extension(&extension) =>
        {
            "none"
        }
        Some(PlayerKind::Audio) => "audio",
        Some(PlayerKind::Flash) | None => "none",
    }
}

fn player_noscript_html(page: &PreviewPage, raw: &str) -> String {
    let fallback = match native_fallback_kind(page) {
        "video" => format!(
            "<video id=\"media\" controls playsinline preload=\"metadata\" src=\"{raw}\"{label}></video>",
            label = author_attr(page, "aria-label"),
        ),
        "audio" => format!(
            "<div class=\"audio-hero\" aria-hidden=\"true\">{}</div><audio id=\"media\" controls preload=\"metadata\" src=\"{raw}\"></audio>",
            juiceutils::icons::AUDIO,
        ),
        "image" => format!(
            "<img id=\"media\" src=\"{raw}\"{label} loading=\"eager\">",
            label = author_attr(page, "alt"),
        ),
        _ => format!(
            "<p class=\"fallback-note\"><a href=\"{raw}\">Open the file</a> (this format needs JavaScript).</p>",
        ),
    };
    // Without JavaScript the custom element never upgrades, so hide it and
    // render the browser's own player directly.
    format!(
        "<noscript><style>juice-player#media{{display:none!important}}</style>{fallback}</noscript>",
    )
}

fn player_stage_html(page: &PreviewPage) -> String {
    let raw = escape_html(&page.raw_url);
    let fallback_kind = native_fallback_kind(page);
    let fallback_label = page.author.as_deref().map_or(String::new(), |author| {
        format!(" data-fallback-label=\"{}\"", escape_html(author))
    });
    let fallback_noscript = player_noscript_html(page, &raw);
    // MIDI and tracker modules are pattern programs, not audio streams: the
    // player must fetch the bytes and hand them to loadFile() so it can run
    // FluidSynth / libopenmpt. A remote src goes straight to the HTML or
    // codek decoder, which cannot open either format.
    let (src_attr, data_attr) = if needs_file_load(page) {
        (
            String::new(),
            format!(
                " data-src=\"{raw}\" data-filename=\"{}\"",
                escape_html(&page.filename)
            ),
        )
    } else {
        (format!(" src=\"{raw}\""), String::new())
    };
    format!(
        "<juice-player id=\"media\" class=\"juice-player\"{src_attr}{data_attr} data-fallback-kind=\"{fallback_kind}\" data-fallback-src=\"{raw}\"{fallback_label} worker-url=\"/api/player/decoder.worker.js?v=20261219a\" soundfont-url=\"/api/player/gm.sf2\" ruffle-url=\"/api/player/ruffle/ruffle.js\" hide-empty{label}></juice-player>{fallback_noscript}",
        label = author_attr(page, "aria-label"),
    )
}

fn player_script_html(page: &PreviewPage) -> String {
    if player_kind(page).is_none() {
        return String::new();
    }
    // The fallback is deliberately a classic inline script: it must register
    // before the module starts fetching so a network, parse or custom-element
    // failure always ends in the browser's own player rather than a blank box.
    let mut html = String::from(
        r"<script>
(function () {
  var player = document.querySelector('juice-player#media');
  if (!player) return;
  var kind = player.getAttribute('data-fallback-kind') || '';
  var src = player.getAttribute('data-fallback-src') || '';
  var label = player.getAttribute('data-fallback-label') || '';
  var nativeMounted = false;
  function note(message) {
    var stage = document.getElementById('stage');
    if (!stage || stage.querySelector('[data-player-fallback]')) return;
    var p = document.createElement('p');
    p.className = 'fallback-note';
    p.setAttribute('data-player-fallback', '1');
    p.textContent = message + ' ';
    var a = document.createElement('a');
    a.href = src;
    a.textContent = 'Open the raw file';
    p.appendChild(a);
    stage.appendChild(p);
  }
  function mountNative() {
    if (nativeMounted || !kind || kind === 'none' || !src) return false;
    if (document.getElementById('media') !== player) return false;
    var el;
    if (kind === 'video') {
      el = document.createElement('video');
      el.controls = true;
      el.playsInline = true;
      el.preload = 'metadata';
    } else if (kind === 'audio') {
      el = document.createElement('audio');
      el.controls = true;
      el.preload = 'metadata';
    } else if (kind === 'image') {
      el = document.createElement('img');
      el.loading = 'eager';
    } else {
      return false;
    }
    nativeMounted = true;
    el.id = 'media';
    el.src = src;
    if (kind === 'image') el.alt = label;
    else if (label) el.setAttribute('aria-label', label);
    el.addEventListener('error', function () {
      note('The native player could not play this file.');
    });
    player.replaceWith(el);
    return true;
  }
  window.__juiceHostFallback = mountNative;
  player.addEventListener('error', function (event) {
    var detail = event && event.detail;
    if (detail && detail.fatal === false) return;
    // Decode failures are not player-load failures. Keep the custom element so
    // it can render its own error panel instead of swapping in a native <video>
    // that will fail on the same bytes and look like JavaScript never loaded.
    var code = detail && detail.code;
    if (code === 'video-error' || code === 'decode-error') return;
    mountNative();
  });
  setTimeout(function () {
    var defined = window.customElements && customElements.get('juice-player');
    if (!defined || !player.shadowRoot) mountNative();
  }, 12000);
})();
</script>",
    );
    html.push_str(
        "<script type=\"module\" src=\"/api/player/index.js?v=20261219a\" onerror=\"window.__juiceHostFallback&&window.__juiceHostFallback()\"></script><script nomodule>window.__juiceHostFallback&&window.__juiceHostFallback()</script>",
    );
    if needs_file_load(page) {
        // Some uploads named .mid are actually WAV renders. Sniff the RIFF
        // header and let the ordinary audio path play those; only real SMF
        // data goes through parseMidi/FluidSynth.
        html.push_str(
            r#"<script type="module">
(async () => {
  const p = document.querySelector('juice-player#media[data-src]');
  if (!p) return;
  try {
    const res = await fetch(p.dataset.src);
    if (!res.ok) throw new Error('Could not load the file (' + res.status + ')');
    const blob = await res.blob();
    let name = p.dataset.filename || 'file';
    const head = new Uint8Array(await blob.slice(0, 12).arrayBuffer());
    const wav = head[0] === 0x52 && head[1] === 0x49 && head[2] === 0x46 &&
      head[3] === 0x46 && head[8] === 0x57 && head[9] === 0x41 &&
      head[10] === 0x56 && head[11] === 0x45;
    if (wav) name = name.replace(/\.[^.\/]+$/, '') + '.wav';
    await p.loadFile(new File([blob], name, { type: wav ? 'audio/wav' : (blob.type || '') }));
  } catch (e) {
    const stage = p.parentElement;
    if (stage) {
      const note = document.createElement('p');
      note.className = 'fallback-note';
      note.textContent = String((e && e.message) || e);
      stage.appendChild(note);
    }
  }
})();
</script>"#,
        );
    }
    html
}

fn stage_html(page: &PreviewPage) -> String {
    if player_kind(page).is_some() {
        return player_stage_html(page);
    }
    let raw = escape_html(&page.raw_url);
    match page.kind {
        PreviewKind::Video => format!(
            "<video id=\"media\" controls playsinline preload=\"metadata\" src=\"{raw}\"{label}></video>",
            label = author_attr(page, "aria-label"),
        ),
        PreviewKind::Audio => format!(
            "<div class=\"audio-hero\" aria-hidden=\"true\">{}</div><audio id=\"media\" controls preload=\"metadata\" src=\"{raw}\"></audio>",
            juiceutils::icons::AUDIO,
        ),
        PreviewKind::Image => format!(
            "<img id=\"media\" src=\"{raw}\"{label} loading=\"eager\">",
            label = author_attr(page, "alt"),
        ),
        PreviewKind::Pdf => format!(
            "<iframe id=\"media\" class=\"pdf-frame\" src=\"{raw}\"{label}></iframe><noscript><p class=\"fallback-note\"><a href=\"{raw}\">Open the PDF</a></p></noscript>",
            label = author_attr(page, "title"),
        ),
        PreviewKind::Text => {
            let (content, loaded, _) = page
                .text_head
                .clone()
                .unwrap_or_else(|| (String::from("Loading preview..."), 0, String::new()));
            let uploading_attr = if page.uploading.is_some() {
                " data-uploading=\"1\""
            } else {
                ""
            };
            format!(
                "<pre id=\"textview\" class=\"text-view\" data-raw=\"{raw}\" data-loaded=\"{loaded}\"{uploading_attr} aria-live=\"polite\">{content}</pre><noscript><p class=\"fallback-note\"><a href=\"{raw}\">Open the raw file</a> (text preview needs JavaScript).</p></noscript>",
            )
        }
        PreviewKind::Download => download_hero(page),
        PreviewKind::Zip => page.zip_html.clone().unwrap_or_else(|| download_hero(page)),
    }
}

/// Fills `preview.html`; every dynamic value is escaped before substitution.
fn render_preview(
    page: &PreviewPage,
    headers: &HeaderMap,
    audio_embed: Option<&AudioEmbedInfo>,
) -> String {
    let notice = format!(
        " Juicebox preview page for {} - this HTML is a preview, NOT the raw file. Raw bytes: {}. Bots are redirected to the raw file. ",
        page.filename, page.raw_url,
    );
    let base = request_base_url(headers);
    let abs_raw = absolute_for(base.as_deref(), &page.raw_url);
    let abs_page = absolute_for(base.as_deref(), &page.page_url);
    let abs_download = absolute_for(base.as_deref(), &page.download_url);
    let audio_urls = audio_embed.and_then(|info| {
        // Crawlers need absolute media URLs, so embeds are skipped without a request
        // origin.
        let base = base.as_deref()?;
        Some(AudioEmbedUrls {
            video: absolute_for(Some(base), &info.video_path),
            poster: absolute_for(Some(base), &info.poster_path),
            width: info.width,
            height: info.height,
        })
    });
    let (upload_hidden, upload_label, upload_width) = page.uploading.map_or_else(
        || ("hidden".to_string(), String::new(), "0".to_string()),
        |upload| {
            let percent = upload
                .uploaded
                .saturating_mul(100)
                .checked_div(upload.total)
                .unwrap_or(0);
            let label = if upload.complete {
                "Finalizing upload".to_string()
            } else {
                format!("Uploading {percent}%")
            };
            (String::new(), label, percent.min(100).to_string())
        },
    );
    PREVIEW_TEMPLATE
        .replace("__CURL_NOTICE__", &escape_html(&notice))
        .replace("__HEAD_META__", juiceutils::web::HEAD_META.trim_end())
        .replace(
            "__FONT_FACE__",
            &juiceutils::web::font_face_css(TITLE_FONT_DATA_URI.trim()),
        )
        .replace("__BASE_CSS__", juiceutils::web::BASE_CSS.trim_end())
        .replace("__BRAND_CSS__", juiceutils::web::BRAND_CSS.trim_end())
        .replace(
            "__BRAND__",
            &juiceutils::web::brand_html(LOGO_DATA_URI.trim()),
        )
        .replace("__PREVIEW_CSS__", juiceutils::web::PREVIEW_CSS.trim_end())
        .replace(
            "__APP_JS__",
            if page.kind == PreviewKind::Text {
                PREVIEW_APP_JS.trim_end()
            } else if page.kind == PreviewKind::Zip && !page.file_id.is_empty() {
                ZIP_APP_JS.trim_end()
            } else {
                ""
            },
        )
        .replace("__TITLE__", &escape_html(&page.title))
        .replace("__TEXT_MAX__", &TEXT_PREVIEW_MAX_BYTES.to_string())
        .replace(
            "__OG_TAGS__",
            &og_tags(page, &abs_raw, &abs_page, audio_urls.as_ref()),
        )
        .replace(
            "__DISCORD_EMBED__",
            &component_embed_script(
                page,
                &abs_raw,
                &abs_page,
                &abs_download,
                audio_urls.as_ref().map(|urls| urls.video.as_str()),
            ),
        )
        .replace("__FILENAME__", &escape_html(&page.filename))
        .replace("__SIZE__", &escape_html(&page.size_label))
        .replace("__RAW_URL__", &escape_html(&page.raw_url))
        .replace("__DOWNLOAD_URL__", &escape_html(&page.download_url))
        .replace("__STAGE__", &stage_html(page))
        .replace("__PLAYER_SCRIPT__", &player_script_html(page))
        .replace("__UPLOAD_HIDDEN__", &upload_hidden)
        .replace("__UPLOAD_LABEL__", &escape_html(&upload_label))
        .replace("__UPLOAD_WIDTH__", &upload_width)
        .replace("__FILE_ID__", &escape_html(&page.file_id))
        .replace(
            "__LIVE_JS__",
            if page.file_id.is_empty() {
                ""
            } else {
                LIVE_UPLOAD_JS.trim_end()
            },
        )
}

fn zip_folder_listing_html(
    index: &zip_index::ZipIndex,
    folder: &str,
    download_url: &str,
) -> String {
    let (dirs, files) = index.children(folder);
    let archive = escape_html(&index.archive_name);
    let mut crumbs = format!("<a href=\"/v/{archive}\">root</a>");
    let mut acc = String::new();
    for segment in folder.split('/').filter(|s| !s.is_empty()) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(segment);
        crumbs.push_str(&format!(
            " / <a href=\"/v/{archive}/z/{}/\">{}</a>",
            zip_index::encode_entry_path(&acc),
            escape_html(segment)
        ));
    }
    let parent = if folder.is_empty() {
        String::new()
    } else {
        let parent_path = folder.rsplit_once('/').map_or("", |(parent, _)| parent);
        let href = if parent_path.is_empty() {
            format!("/v/{archive}")
        } else {
            format!(
                "/v/{archive}/z/{}/",
                zip_index::encode_entry_path(parent_path)
            )
        };
        format!("<a class=\"zip-up\" href=\"{href}\">..</a> ")
    };

    const SHOWN: usize = 500;
    let available = dirs.len() + files.len();
    let mut rows = String::new();
    let mut shown = 0usize;
    for dir in dirs.iter().take(SHOWN) {
        let path = if folder.is_empty() {
            dir.clone()
        } else {
            format!("{folder}/{dir}")
        };
        let href = format!("/v/{archive}/z/{}/", zip_index::encode_entry_path(&path));
        rows.push_str(&format!(
            "<tr class=\"zip-dir\"><td class=\"zip-ico\">{}</td><td class=\"zip-name\"><a href=\"{href}\">{}</a></td><td class=\"zip-size\">-</td><td class=\"zip-mod\">-</td></tr>",
            juiceutils::icons::file_icon(dir, true),
            escape_html(dir),
        ));
        shown += 1;
    }
    for entry in files.iter().take(SHOWN.saturating_sub(shown)) {
        let (preview, _, _, _) = zip_index::entry_urls(index, entry);
        let size = entry
            .entry
            .size
            .map_or_else(|| "?".to_string(), |size| format_size(size, SizeStyle::Fixed1));
        rows.push_str(&format!(
            "<tr class=\"zip-file\" data-path=\"{}\" data-dir=\"0\"><td class=\"zip-idx\">{}</td><td class=\"zip-ico\">{}</td><td class=\"zip-name\"><a href=\"{}\">{}</a></td><td class=\"zip-size\">{}</td><td class=\"zip-mod\">{}</td></tr>",
            escape_html(&entry.entry.name),
            entry.index,
            juiceutils::icons::file_icon(&entry.basename, false),
            escape_html(&preview),
            escape_html(&entry.basename),
            escape_html(&size),
            escape_html(entry.entry.modified.as_deref().unwrap_or("-")),
        ));
        shown += 1;
    }
    let total = index.total_size();
    let more = available;
    let more_html = if more > shown {
        format!("<p class=\"zip-more\">+{} more files</p>", more - shown)
    } else {
        String::new()
    };
    format!(
        "<div class=\"zip-list\"><nav class=\"zip-crumbs\">{parent}{crumbs}</nav><p class=\"zip-head\">{} files - {}</p><div class=\"zip-scroll\"><table class=\"zip-table\" data-static=\"1\"><thead><tr><th>#</th><th></th><th>Name</th><th>Size</th><th>Modified</th></tr></thead><tbody>{rows}</tbody></table></div>{more_html}<a class=\"dl-btn\" href=\"{}\">Download archive</a></div>",
        index.files.len(),
        format_size(total, SizeStyle::Fixed1),
        escape_html(download_url),
    )
}

fn zip_ambiguous_html(index: &zip_index::ZipIndex, entries: &[zip_index::IndexedEntry]) -> String {
    let mut links = String::new();
    for entry in entries {
        let (preview, _, _, _) = zip_index::entry_urls(index, entry);
        links.push_str(&format!(
            "<li><a href=\"{}\">{}</a></li>",
            escape_html(&preview),
            escape_html(&entry.entry.name)
        ));
    }
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Multiple matches - Juicebox²</title><style>body{{font-family:system-ui,sans-serif;max-width:52rem;margin:3rem auto;padding:0 1rem}}li{{margin:.4rem 0}}</style></head><body><h1>Multiple files match</h1><p>Choose the file you meant:</p><ul>{links}</ul></body></html>"
    )
}

fn zip_rate_limited(delay: u64) -> Response<Body> {
    use axum::http::header;
    Response::builder()
        .status(axum::http::StatusCode::TOO_MANY_REQUESTS)
        .header(header::RETRY_AFTER, delay.to_string())
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, NO_STORE)
        .body(Body::from(
            "<!DOCTYPE html><html><body><h1>Too many ZIP requests</h1><p>Slow down and try again.</p></body></html>",
        ))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn zip_entry_preview(
    state: Arc<AppState>,
    headers: HeaderMap,
    method: Method,
    id: &str,
    selector: &str,
    viewer_ip: Option<String>,
) -> Result<Response<Body>, crate::error::JuicehostError> {
    use crate::error::JuicehostError;

    let meta = state
        .storage
        .stat(id)
        .await
        .map_err(|_| JuicehostError::NotFound)?;
    if !meta.extension.eq_ignore_ascii_case("zip") {
        return Err(JuicehostError::NotFound);
    }
    match super::shell::gate_decision(&state, id, ShellMode::View, None, false).await {
        super::shell::GateDecision::Respond(_) | super::shell::GateDecision::Ciphertext => {
            return Err(JuicehostError::Forbidden);
        }
        super::shell::GateDecision::HotServe { .. }
        | super::shell::GateDecision::ServeLocal { .. } => {}
    }

    let index = zip_index::load_index(&state, id, &meta)
        .await
        .ok_or(JuicehostError::NotFound)?;
    let resolved = zip_index::resolve(&index, selector);
    if let Resolved::File(entry) = &resolved
        && is_bot(&headers)
        && !is_discordbot(&headers)
    {
        return super::zip_entry::zip_entry_bytes(
            &state,
            &headers,
            method,
            id,
            &entry.entry.name,
            false,
            viewer_ip,
        )
        .await;
    }
    if let Some(delay) = state.zip_rate_limiter.check(viewer_ip.as_deref()) {
        return Ok(zip_rate_limited(delay));
    }

    match resolved {
        Resolved::Root | Resolved::Dir(_) => {
            let folder = match &resolved {
                Resolved::Dir(folder) => folder.clone(),
                _ => String::new(),
            };
            let encoded = zip_index::encode_entry_path(&folder);
            let page_url = if folder.is_empty() {
                format!("/v/{}", index.archive_name)
            } else {
                format!("/v/{}/z/{encoded}/", index.archive_name)
            };
            let raw_url = format!("/f/{}", index.archive_name);
            let download_url = format!("/d/{}", index.archive_name);
            let zip_html = Some(zip_folder_listing_html(&index, &folder, &download_url));
            let page = PreviewPage {
                kind: PreviewKind::Zip,
                title: format!("{} - Juicebox²", index.archive_name),
                filename: index.archive_name.clone(),
                display_name: if folder.is_empty() {
                    index.archive_name.clone()
                } else {
                    format!("{} / {folder}", index.archive_name)
                },
                author: None,
                size_label: format!(
                    "{} files - {}",
                    index.files.len(),
                    format_size(index.total_size(), SizeStyle::Fixed1)
                ),
                size: index.total_size(),
                raw_url,
                download_url,
                page_url,
                file_id: String::new(),
                mime: "application/zip".to_string(),
                extension: "zip".to_string(),
                zip_html,
                text_head: None,
                uploading: None,
            };
            Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, NO_STORE)
                .body(Body::from(render_preview(&page, &headers, None)))
                .map_err(|_| JuicehostError::Internal)
        }
        Resolved::File(entry) => {
            let (preview_url, raw_url, download_url, _) = zip_index::entry_urls(&index, &entry);
            let extension = entry
                .entry
                .name
                .rsplit_once('.')
                .map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase());
            let mime = storage::guess_mime(&extension);
            let kind = preview_kind(&mime);
            let text_head = if kind == PreviewKind::Text {
                super::zip_entry::read_entry_head(&state, id, &meta, &entry, TEXT_PREVIEW_MAX_BYTES)
                    .await
                    .map(|(head, size, enc)| (escape_html(&head), size, enc))
            } else {
                None
            };
            let page = PreviewPage {
                kind,
                title: format!("{} - Juicebox²", entry.basename),
                filename: entry.basename.clone(),
                display_name: entry.entry.name.clone(),
                author: None,
                size_label: entry
                    .entry
                    .size
                    .map_or_else(|| "?".to_string(), |size| format_size(size, SizeStyle::Fixed1)),
                size: entry.entry.size.unwrap_or(0),
                raw_url,
                download_url,
                page_url: preview_url,
                file_id: String::new(),
                mime,
                extension,
                zip_html: None,
                text_head,
                uploading: None,
            };
            Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, NO_STORE)
                .body(Body::from(render_preview(&page, &headers, None)))
                .map_err(|_| JuicehostError::Internal)
        }
        Resolved::Ambiguous(entries) => Response::builder()
            .status(axum::http::StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CACHE_CONTROL, NO_STORE)
            .body(Body::from(zip_ambiguous_html(&index, &entries)))
            .map_err(|_| JuicehostError::Internal),
        Resolved::NotFound => Err(JuicehostError::NotFound),
    }
}

#[tracing::instrument(skip_all)]

pub async fn preview_file_wildcard(
    State(state): State<Arc<AppState>>,
    Extension(viewer): Extension<ViewerIp>,
    method: Method,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Result<Response<Body>, crate::error::JuicehostError> {
    use crate::error::JuicehostError;

    if let Some((archive, selector)) = zip_index::parse_zip_selector(&path)
        && let Some((id, _)) = zip_index::archive_id_from_url_path(&archive)
    {
        return zip_entry_preview(state, headers, method, &id, &selector, viewer.0).await;
    }

    let (id, ext) = match path.rsplit_once('.') {
        Some((id, ext)) if !id.is_empty() && !ext.is_empty() => (id.to_string(), ext.to_string()),
        _ => (path.clone(), String::new()),
    };
    if !is_valid_id(&id) {
        return Err(JuicehostError::BadRequest);
    }
    preview_file_inner(state, headers, method, &id, &ext, &path, viewer.0).await
}

/// Text preview for a remote-only file; only Discord's crawler gets HTML, other
/// bots get raw bytes.
async fn remote_text_preview(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    method: &Method,
    id: &str,
    ext: &str,
    page_path: &str,
    viewer_ip: Option<&str>,
    location: &super::route::RemoteLocation,
) -> Result<Option<Response<Body>>, crate::error::JuicehostError> {
    use crate::error::JuicehostError;

    if location.status != "ready" {
        return Ok(None);
    }
    if is_bot(headers) && !is_discordbot(headers) {
        return Ok(None);
    }

    let extension = location
        .filename
        .as_deref()
        .map(storage::extract_extension)
        .map(str::to_ascii_lowercase)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ext.to_ascii_lowercase());
    let mime = location
        .mime_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(|| storage::guess_mime(&extension), ToOwned::to_owned);
    if preview_kind(&mime) != PreviewKind::Text {
        return Ok(None);
    }

    let size = location.size_bytes.unwrap_or(0);
    let filename = canonical_url_name(id, &extension);
    let raw_url = format!("/f/{filename}");
    let download_url = format!("/d/{filename}");
    let page_url = format!("/v/{filename}");

    let abs_self = request_base_url(headers)
        .map(|base| absolute_for(Some(base.as_str()), &format!("/v/{page_path}")));
    let (shelled, backend_meta) =
        protected_shell_response(state, id, ShellMode::Preview, abs_self.as_deref()).await;
    if let Some(shelled) = shelled {
        return Ok(Some(shelled));
    }

    let display_name = resolved_display_name(backend_meta.as_ref(), &filename);
    let author = backend_meta.as_ref().and_then(|meta| meta.author.clone());
    let text_head = load_remote_text_head(state, location, id, size).await;
    let page = PreviewPage {
        kind: PreviewKind::Text,
        title: format!("{display_name} - Juicebox²"),
        filename,
        display_name,
        author,
        size_label: format_size(size, SizeStyle::Fixed1),
        size,
        raw_url,
        download_url,
        page_url,
        file_id: id.to_string(),
        mime,
        extension,
        zip_html: None,
        text_head,
        uploading: None,
    };
    let response = Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, NO_STORE)
        .body(Body::from(render_preview(&page, headers, None)))
        .map_err(|_| JuicehostError::Internal)?;
    if *method == Method::GET
        && let Some(ip) = viewer_ip
    {
        report_file_hit(state, id, "view", ip, "preview");
    }
    Ok(Some(response))
}

async fn preview_file_inner(
    state: Arc<AppState>,
    headers: HeaderMap,
    method: Method,
    id: &str,
    ext: &str,
    page_path: &str,
    viewer_ip: Option<String>,
) -> Result<Response<Body>, crate::error::JuicehostError> {
    use crate::error::JuicehostError;

    let meta = match state.storage.stat(id).await {
        Ok(meta) => meta,
        Err(crate::error::StorageError::Frozen) => {
            let (status, html) = frozen_html();
            return Response::builder()
                .status(status)
                .header(header::CACHE_CONTROL, NO_STORE)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .body(Body::from(html.0))
                .map_err(|_| JuicehostError::Internal);
        }
        Err(crate::error::StorageError::NotFound) => {
            if let Some(location) = super::route::backend_location(&state, id).await {
                if let Some(response) = remote_text_preview(
                    &state,
                    &headers,
                    &method,
                    id,
                    ext,
                    page_path,
                    viewer_ip.as_deref(),
                    &location,
                )
                .await?
                {
                    return Ok(response);
                }
                if let Some(response) =
                    super::route::remote_redirect_with(&headers, "v", page_path, &location)
                {
                    return Ok(response);
                }
            }
            let live = state.live_uploads.progress(id);
            let backend = if live.is_none() {
                backend_uploading_meta(&state, id).await
            } else {
                None
            };
            if live.is_none() && backend.is_none() {
                return Ok(prevent_file_caching(
                    not_found_html_for(
                        headers
                            .get(header::USER_AGENT)
                            .and_then(|v| v.to_str().ok()),
                    )
                    .into_response(),
                ));
            }

            let (mut filename, mut mime, total, uploaded, complete) = if let Some(progress) = live {
                (
                    progress.filename,
                    progress.mime,
                    progress.total_size,
                    progress.uploaded,
                    progress.complete,
                )
            } else {
                let (name, size) = backend.unwrap_or_default();
                (name, String::new(), size, 0, false)
            };
            if filename.trim().is_empty() {
                filename = "upload".to_string();
            }
            let extension = if ext.is_empty() {
                storage::extract_extension(&filename).to_ascii_lowercase()
            } else {
                ext.to_ascii_lowercase()
            };
            if mime.trim().is_empty() {
                mime = storage::guess_mime(&extension);
            }
            let canonical = canonical_url_name(id, &extension);
            let raw_url = format!("/f/{canonical}");
            let download_url = format!("/d/{canonical}");
            let page_url = format!("/v/{canonical}");

            if is_bot(&headers) && !is_discordbot(&headers) {
                let mut response = super::serve::serve_file_inner(
                    Arc::clone(&state),
                    headers.clone(),
                    method.clone(),
                    id.to_string(),
                    false,
                    viewer_ip.clone(),
                    &canonical,
                )
                .await?;
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static(NO_STORE),
                );
                response.headers_mut().insert(
                    axum::http::HeaderName::from_static("cdn-cache-control"),
                    axum::http::HeaderValue::from_static(NO_STORE),
                );
                return Ok(response);
            }

            let detected = preview_kind(&mime);
            let kind = if detected == PreviewKind::Text {
                PreviewKind::Text
            } else {
                PreviewKind::Download
            };
            let page = PreviewPage {
                kind,
                title: format!("{} - Juicebox²", truncate_chars(&filename, 120)),
                filename: filename.clone(),
                display_name: truncate_chars(&filename, 120),
                author: None,
                size_label: if total == 0 {
                    "uploading".to_string()
                } else {
                    format_size(total, SizeStyle::Fixed1)
                },
                size: total,
                raw_url,
                download_url,
                page_url,
                file_id: id.to_string(),
                mime,
                extension,
                zip_html: None,
                text_head: None,
                uploading: Some(UploadInfo {
                    total,
                    uploaded,
                    complete,
                }),
            };
            let response = Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, NO_STORE)
                .body(Body::from(render_preview(&page, &headers, None)))
                .map_err(|_| JuicehostError::Internal)?;
            if method == Method::GET
                && (!is_bot(&headers) || is_discordbot(&headers))
                && let Some(ip) = viewer_ip.as_deref()
            {
                report_file_hit(&state, id, "view", ip, "preview");
            }
            return Ok(response);
        }
        Err(_) => return Err(JuicehostError::Internal),
    };

    let extension = if meta.extension.is_empty() {
        ext.to_ascii_lowercase()
    } else {
        meta.extension.to_ascii_lowercase()
    };
    let filename = canonical_url_name(id, &extension);
    let raw_url = format!("/f/{filename}");

    if is_bot(&headers) && !is_discordbot(&headers) {
        let mut response = super::serve::serve_file_inner(
            Arc::clone(&state),
            headers.clone(),
            method.clone(),
            id.to_string(),
            false,
            viewer_ip.clone(),
            &filename,
        )
        .await?;
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static(NO_STORE),
        );
        response.headers_mut().insert(
            axum::http::HeaderName::from_static("cdn-cache-control"),
            axum::http::HeaderValue::from_static(NO_STORE),
        );
        return Ok(response);
    }

    let abs_self = request_base_url(&headers)
        .map(|base| absolute_for(Some(base.as_str()), &format!("/v/{page_path}")));
    let (shelled, backend_meta) =
        protected_shell_response(&state, id, ShellMode::Preview, abs_self.as_deref()).await;
    if let Some(shelled) = shelled {
        return Ok(shelled);
    }

    let display_name = resolved_display_name(backend_meta.as_ref(), &filename);
    let author = backend_meta.as_ref().and_then(|meta| meta.author.clone());
    let page_url = format!("/v/{filename}");
    let download_url = format!("/d/{filename}");
    let mime = storage::guess_mime(&extension);
    let title = format!("{display_name} - Juicebox²");
    let kind = preview_kind(&mime);
    let audio_embed = if kind == PreviewKind::Audio && is_discordbot(&headers) {
        audio_embed::prepare_for_discord(
            &state,
            id,
            &meta,
            &display_name,
            author.as_deref(),
            backend_meta
                .as_ref()
                .and_then(|meta| meta.filename.as_deref()),
        )
        .await
    } else {
        None
    };

    let zip_is_indexed = kind == PreviewKind::Zip && meta.extension.eq_ignore_ascii_case("zip");
    let zip_html = if zip_is_indexed {
        zip_index::load_index(&state, id, &meta)
            .await
            .map(|index| zip_folder_listing_html(&index, "", &download_url))
    } else if kind == PreviewKind::Zip {
        super::zip_list::load_archive_entries(&state.storage, id, &filename, meta.size)
            .await
            .map(|listing| zip_listing_html(id, &download_url, &listing.entries, listing.locked))
    } else {
        None
    };
    let text_head = if kind == PreviewKind::Text {
        load_text_head(&state.storage, id, meta.size).await
    } else {
        None
    };
    let page = PreviewPage {
        kind,
        title,
        filename,
        display_name,
        author,
        size_label: format_size(meta.size, SizeStyle::Fixed1),
        size: meta.size,
        raw_url,
        download_url,
        page_url,
        file_id: if zip_is_indexed {
            String::new()
        } else {
            id.to_string()
        },
        mime,
        extension,
        zip_html,
        text_head,
        uploading: None,
    };
    let response = Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, NO_STORE)
        .body(Body::from(render_preview(
            &page,
            &headers,
            audio_embed.as_ref(),
        )))
        .map_err(|_| JuicehostError::Internal)?;

    if method == Method::GET
        && (!is_bot(&headers) || is_discordbot(&headers))
        && let Some(ip) = viewer_ip.as_deref()
    {
        report_file_hit(&state, id, "view", ip, "preview");
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_craft_is_treated_as_non_browser() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            "computercraft/1.109.2".parse().expect("ua"),
        );
        assert!(is_bot(&headers));

        headers.insert(
            header::USER_AGENT,
            "CraftOS-PC/2.8.0 (Windows)".parse().expect("ua"),
        );
        assert!(is_bot(&headers));

        headers.insert(
            header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/130.0"
                .parse()
                .expect("ua"),
        );
        headers.insert(
            header::ACCEPT,
            "text/html,application/xhtml+xml".parse().expect("accept"),
        );
        assert!(!is_bot(&headers));
    }

    #[test]
    fn missing_or_empty_accept_defaults_to_raw_for_non_browsers() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            "some-lua-client/1.0".parse().expect("ua"),
        );
        assert!(is_bot(&headers));

        headers.insert(header::ACCEPT, "".parse().expect("accept"));
        assert!(is_bot(&headers));

        headers.insert(
            header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0 Safari/537.36"
                .parse()
                .expect("ua"),
        );
        headers.remove(header::ACCEPT);
        assert!(!is_bot(&headers));
    }

    #[test]
    fn known_clients_win_over_text_html_accept() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            "text/html,application/xhtml+xml".parse().expect("accept"),
        );
        for ua in [
            "curl/8.5.0",
            "OpenComputers/1.8",
            "LuaSocket/3.1",
            "python-httpx/0.27",
            "Java/17.0.2",
            "PostmanRuntime/7.39",
            "node/20.0",
        ] {
            headers.insert(header::USER_AGENT, ua.parse().expect("ua"));
            assert!(is_bot(&headers), "{ua} should be treated as a bot");
        }
    }

    #[test]
    fn kind_by_mime() {
        assert_eq!(preview_kind("video/mp4"), PreviewKind::Video);
        assert_eq!(preview_kind("video/webm; codecs=vp9"), PreviewKind::Video);
        assert_eq!(preview_kind("audio/mpeg"), PreviewKind::Audio);
        assert_eq!(preview_kind("audio/wav"), PreviewKind::Audio);
        assert_eq!(preview_kind("image/png"), PreviewKind::Image);
        assert_eq!(preview_kind("image/svg+xml"), PreviewKind::Image);
        assert_eq!(preview_kind("application/pdf"), PreviewKind::Pdf);
        assert_eq!(preview_kind("text/plain; charset=utf-8"), PreviewKind::Text);
        assert_eq!(preview_kind("application/json"), PreviewKind::Text);
        assert_eq!(preview_kind("application/javascript"), PreviewKind::Text);
        assert_eq!(preview_kind("application/ld+json"), PreviewKind::Text);
        assert_eq!(preview_kind("application/zip"), PreviewKind::Zip);
        assert_eq!(
            preview_kind("application/x-7z-compressed"),
            PreviewKind::Zip
        );
        assert_eq!(preview_kind("application/x-tar"), PreviewKind::Zip);
        assert_eq!(preview_kind("application/gzip"), PreviewKind::Zip);
        assert_eq!(
            preview_kind("application/octet-stream"),
            PreviewKind::Download
        );
    }

    #[test]
    fn player_extensions() {
        assert!(is_tracker_extension("mod"));
        assert!(is_tracker_extension("xm"));
        assert!(is_tracker_extension("mptm"));
        assert!(is_midi_extension("mid"));
        assert!(is_midi_extension("midi"));
        assert!(!is_tracker_extension("mp3"));
        assert!(!is_midi_extension("mp4"));
    }

    #[test]
    fn sizes_are_human() {
        assert_eq!(format_size(0, SizeStyle::Fixed1), "0 B");
        assert_eq!(format_size(512, SizeStyle::Fixed1), "512 B");
        assert_eq!(format_size(2048, SizeStyle::Fixed1), "2.0 KB");
        assert_eq!(
            format_size(5 * 1024 * 1024, SizeStyle::Fixed1),
            "5.0 MB"
        );
    }

    #[test]
    fn stage_has_no_card_chrome() {
        let page = PreviewPage {
            kind: PreviewKind::Video,
            title: "My Clip.mp4 - Juicebox²".into(),
            filename: "a.mp4".into(),
            display_name: "My Clip.mp4".into(),
            author: Some("jawed".into()),
            size_label: "1.0 MB".into(),
            size: 1024 * 1024,
            raw_url: "/f/a.mp4".into(),
            download_url: "/d/a.mp4".into(),
            page_url: "/v/a.mp4".into(),
            file_id: "a".into(),
            mime: "video/mp4".into(),
            extension: "mp4".into(),
            zip_html: None,
            text_head: None,
            uploading: None,
        };
        let html = render_preview(&page, &HeaderMap::new(), None);
        assert!(html.contains("<juice-player"));
        assert!(html.contains("/api/player/index.js"));
        assert!(html.contains("data-fallback-kind=\"video\""));
        assert!(html.contains("data-fallback-src=\"/f/a.mp4\""));
        assert!(html.contains("__juiceHostFallback"));
        assert!(
            html.contains("<noscript><style>juice-player#media{display:none!important}</style>")
        );
        assert!(html.contains("<video id=\"media\" controls playsinline"));
        assert!(html.contains("/f/a.mp4"));
        assert!(!html.contains("preview-card"));
        assert!(html.contains("discord:component-embed"));
        assert!(html.contains("twitter:card"));
        assert!(html.contains("## [My Clip.mp4]"));
        assert!(html.contains("\"description\":\"jawed\""));
        assert!(html.contains("aria-label=\"jawed\""));
    }

    #[test]
    fn missing_author_omits_alt_and_description() {
        let page = PreviewPage {
            kind: PreviewKind::Video,
            title: "a.mp4 - Juicebox²".into(),
            filename: "a.mp4".into(),
            display_name: "a.mp4".into(),
            author: None,
            size_label: "1.0 MB".into(),
            size: 1024 * 1024,
            raw_url: "/f/a.mp4".into(),
            download_url: "/d/a.mp4".into(),
            page_url: "/v/a.mp4".into(),
            file_id: "a".into(),
            mime: "video/mp4".into(),
            extension: "mp4".into(),
            zip_html: None,
            text_head: None,
            uploading: None,
        };
        let html = render_preview(&page, &HeaderMap::new(), None);
        assert!(html.contains("<juice-player"));
        // The player fallback script mentions aria-label, but no author label
        // attribute should be emitted when the file has no author.
        assert!(!html.contains("aria-label=\""));
        assert!(!html.contains("\"description\":"));
    }

    #[test]
    fn audio_with_generated_video_uses_video_metadata() {
        let page = PreviewPage {
            kind: PreviewKind::Audio,
            title: "Song.mp3 - Juicebox²".into(),
            filename: "a.mp3".into(),
            display_name: "Song.mp3".into(),
            author: Some("artist".into()),
            size_label: "4.0 MB".into(),
            size: 4 * 1024 * 1024,
            raw_url: "/f/a.mp3".into(),
            download_url: "/d/a.mp3".into(),
            page_url: "/v/a.mp3".into(),
            file_id: "a".into(),
            mime: "audio/mpeg".into(),
            extension: "mp3".into(),
            zip_html: None,
            text_head: None,
            uploading: None,
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "f.juicey.dev".parse().expect("host"));
        headers.insert("x-forwarded-proto", "https".parse().expect("proto"));
        let embed = AudioEmbedInfo {
            video_path: "/e/a.mp4".into(),
            poster_path: "/e/a.jpg".into(),
            width: 640,
            height: 360,
        };
        let html = render_preview(&page, &headers, Some(&embed));
        assert!(html.contains("og:video\" content=\"https://f.juicey.dev/e/a.mp4\""));
        assert!(html.contains("og:video:type\" content=\"video/mp4\""));
        assert!(html.contains("og:image\" content=\"https://f.juicey.dev/e/a.jpg\""));
        assert!(html.contains("twitter:card\" content=\"player\""));
        assert!(!html.contains("og:audio"));
        assert!(html.contains("\"type\":12"));
        assert!(html.contains("\"media\":{\"url\":\"https://f.juicey.dev/e/a.mp4\"}"));
    }

    #[test]
    fn text_preview_cannot_break_out_of_component_script() {
        let page = PreviewPage {
            kind: PreviewKind::Text,
            title: "page.html - Juicebox²".into(),
            filename: "a.html".into(),
            display_name: "page.html".into(),
            author: None,
            size_label: "42 B".into(),
            size: 42,
            raw_url: "/f/a.html".into(),
            download_url: "/d/a.html".into(),
            page_url: "/v/a.html".into(),
            file_id: "a".into(),
            mime: "text/html".into(),
            extension: "html".into(),
            zip_html: None,
            text_head: Some((
                "&lt;script&gt;alert(1)&lt;/script&gt;".into(),
                42,
                "</script><script>alert(1)</script>".into(),
            )),
            uploading: None,
        };
        let html = render_preview(&page, &HeaderMap::new(), None);

        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

        let marker = "discord:component-embed";
        let marker_at = html.find(marker).expect("component payload");
        let body_start = html[marker_at..].find('>').expect("script open tag") + marker_at + 1;
        let body_end = html[body_start..]
            .find("</script>")
            .expect("script close tag")
            + body_start;
        let body = html[body_start..body_end].trim();
        let parsed: serde_json::Value =
            serde_json::from_str(body).expect("component payload stays valid JSON");
        assert!(parsed.to_string().contains("</script>"));
    }

    #[test]
    fn component_embed_keeps_media_when_over_budget() {
        let long_raw = format!("https://f.juicey.dev/f/{}", "a".repeat(1900));
        let page = PreviewPage {
            kind: PreviewKind::Image,
            title: "Big Image - Juicebox²".into(),
            filename: "big.png".into(),
            display_name: "Big Image.png".into(),
            author: Some("someone".into()),
            size_label: "4.0 MB".into(),
            size: 4 * 1024 * 1024,
            raw_url: "/f/big.png".into(),
            download_url: format!("/d/{}", "b".repeat(480)),
            page_url: format!("/v/{}", "c".repeat(480)),
            file_id: "big".into(),
            mime: "image/png".into(),
            extension: "png".into(),
            zip_html: None,
            text_head: None,
            uploading: None,
        };
        let abs_page = format!("https://f.juicey.dev{}", page.page_url);
        let abs_download = format!("https://f.juicey.dev{}", page.download_url);
        let script = component_embed_script(&page, &long_raw, &abs_page, &abs_download, None);
        let body_start = script.find('>').expect("script open tag") + 1;
        let body_end = script.find("</script>").expect("script close tag");
        let body = script[body_start..body_end].trim();
        let parsed: serde_json::Value =
            serde_json::from_str(body).expect("component payload stays valid JSON");
        assert!(
            body.len() <= COMPONENT_EMBED_MAX_BYTES,
            "payload {} bytes",
            body.len()
        );
        assert!(
            parsed.to_string().contains(&long_raw),
            "over-budget payload must keep the media gallery image"
        );
    }

    #[test]
    fn media_embed_limit_is_200_mb_and_oversized_uses_fallback_art() {
        assert_eq!(DISCORD_MEDIA_EMBED_MAX_BYTES, 200 * 1024 * 1024);

        let page = |kind: PreviewKind, extension: &str, mime: &str, size: u64| PreviewPage {
            kind,
            title: format!("sample.{extension} - Juicebox²"),
            filename: format!("sample.{extension}"),
            display_name: format!("sample.{extension}"),
            author: None,
            size_label: format_size(size, SizeStyle::Fixed1),
            size,
            raw_url: format!("/f/sample.{extension}"),
            download_url: format!("/d/sample.{extension}"),
            page_url: format!("/v/sample.{extension}"),
            file_id: "sample".into(),
            mime: mime.into(),
            extension: extension.into(),
            zip_html: None,
            text_head: None,
            uploading: None,
        };
        let image = |size| page(PreviewKind::Image, "png", "image/png", size);
        let video = |size| page(PreviewKind::Video, "mp4", "video/mp4", size);

        let img_raw = "https://f.juicey.dev/f/sample.png";
        let img_page = "https://f.juicey.dev/v/sample.png";
        let img_download = "https://f.juicey.dev/d/sample.png";
        let fallback = "https://f.juicey.dev/embed/too-large.png?v=20261219a";

        // 20 MB used to be treated as oversized; it must embed directly now.
        for size in [20 * 1024 * 1024, DISCORD_MEDIA_EMBED_MAX_BYTES] {
            let image = image(size);
            let tags = og_tags(&image, img_raw, img_page, None);
            assert!(
                tags.contains(&format!("og:image\" content=\"{img_raw}")),
                "{tags}"
            );
            assert!(!tags.contains("too-large.png"), "{tags}");
            assert!(tags.contains("summary_large_image"), "{tags}");
            let payload = component_embed_payload(&image, img_raw, img_page, img_download, None);
            let json = payload.to_string();
            assert!(
                json.contains(&format!("\"media\":{{\"url\":\"{img_raw}\"")),
                "{json}"
            );
            assert!(!json.contains("too-large.png"), "{json}");
        }

        let big = image(DISCORD_MEDIA_EMBED_MAX_BYTES + 1);
        let big_tags = og_tags(&big, img_raw, img_page, None);
        assert!(big_tags.contains("og:image"), "{big_tags}");
        assert!(
            big_tags.contains(&format!("content=\"{fallback}\"")),
            "{big_tags}"
        );
        assert!(big_tags.contains("summary_large_image"));
        assert!(big_tags.contains("og:title") && big_tags.contains("og:description"));
        let big_payload = component_embed_payload(&big, img_raw, img_page, img_download, None);
        let big_json = big_payload.to_string();
        assert!(big_json.contains("\"type\":12"), "{big_json}");
        assert!(big_json.contains(fallback), "{big_json}");
        assert!(
            !big_json.contains(&format!("\"media\":{{\"url\":\"{img_raw}\"")),
            "oversized media must not be embedded directly: {big_json}"
        );
        let script = component_embed_script(&big, img_raw, img_page, img_download, None);
        assert!(script.contains(fallback), "{script}");

        let vid_raw = "https://f.juicey.dev/f/sample.mp4";
        let vid_page = "https://f.juicey.dev/v/sample.mp4";
        let vid_download = "https://f.juicey.dev/d/sample.mp4";
        let vid_fallback = "https://f.juicey.dev/embed/too-large.png?v=20261219a";

        let cap_video = video(DISCORD_MEDIA_EMBED_MAX_BYTES);
        let cap_tags = og_tags(&cap_video, vid_raw, vid_page, None);
        assert!(
            cap_tags.contains(&format!("og:video\" content=\"{vid_raw}")),
            "{cap_tags}"
        );
        assert!(!cap_tags.contains("too-large.png"), "{cap_tags}");
        let cap_payload =
            component_embed_payload(&cap_video, vid_raw, vid_page, vid_download, None);
        assert!(cap_payload.to_string().contains(vid_raw));
        assert!(!cap_payload.to_string().contains("too-large.png"));

        let big_video = video(DISCORD_MEDIA_EMBED_MAX_BYTES + 1);
        let big_video_tags = og_tags(&big_video, vid_raw, vid_page, None);
        assert!(!big_video_tags.contains("og:video"), "{big_video_tags}");
        assert!(big_video_tags.contains("og:image"), "{big_video_tags}");
        assert!(
            big_video_tags.contains(&format!("content=\"{vid_fallback}\"")),
            "{big_video_tags}"
        );
        assert!(big_video_tags.contains("summary_large_image"));
        let big_video_payload =
            component_embed_payload(&big_video, vid_raw, vid_page, vid_download, None);
        let big_video_json = big_video_payload.to_string();
        assert!(big_video_json.contains(vid_fallback), "{big_video_json}");
        assert!(
            !big_video_json.contains(&format!("\"media\":{{\"url\":\"{vid_raw}\"")),
            "oversized video must not be embedded directly: {big_video_json}"
        );
    }

    #[test]
    fn canonical_url_name_always_starts_with_id() {
        assert_eq!(canonical_url_name("sd6Q83tz", "mp4"), "sd6Q83tz.mp4");
        assert_eq!(canonical_url_name("abc123", ""), "abc123");
    }

    #[test]
    fn display_name_prefers_title_then_filename_then_canonical() {
        let meta = BackendFileMeta {
            filename: Some("Me at the zoo-jNQXAC9IVRw.mp4".into()),
            title: Some("Me at the zoo".into()),
            author: Some("jawed".into()),
        };
        assert_eq!(
            resolved_display_name(Some(&meta), "X8yBKzsg.mp4"),
            "Me at the zoo"
        );

        let meta = BackendFileMeta {
            filename: Some("My Clip.mp4".into()),
            ..BackendFileMeta::default()
        };
        assert_eq!(
            resolved_display_name(Some(&meta), "abc123.mp4"),
            "My Clip.mp4"
        );

        let meta = BackendFileMeta::default();
        assert_eq!(
            resolved_display_name(Some(&meta), "abc123.mp4"),
            "abc123.mp4"
        );
        assert_eq!(resolved_display_name(None, "abc123.mp4"), "abc123.mp4");
        assert_eq!(resolved_display_name(None, ""), "file");
    }

    #[tokio::test]
    async fn preview_client_rejects_private_and_loopback_targets() {
        for url in [
            "http://127.0.0.1/latest/meta-data/",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/internal",
            "http://[::1]/internal",
            "http://metadata.google.internal/computeMetadata/v1/",
            "file:///etc/passwd",
        ] {
            assert!(
                validated_preview_client(url).await.is_none(),
                "must not fetch internal target: {url}"
            );
        }
    }

    #[tokio::test]
    async fn preview_client_accepts_a_public_target() {
        // A public IP literal needs no DNS, keeping this test hermetic.
        assert!(
            validated_preview_client("https://1.1.1.1/f/abc123.txt")
                .await
                .is_some()
        );
    }
}

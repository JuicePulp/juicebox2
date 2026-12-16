use std::sync::Arc;

use axum::{
    Form,
    extract::{Extension, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Redirect, Response},
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{db, error::AppError, notify, state::AppState, utils::ClientIp};

const COOKIE_NAME: &str = "jb_files";
const COOKIE_MAX_AGE: i64 = 2_592_000;

/// Oldest entries are evicted first to keep the cookie under header limits.
pub const MAX_FILE_COOKIE_ENTRIES: usize = 25;

#[derive(Deserialize, ToSchema)]
pub struct ReportRequest {
    #[serde(default)]
    pub file_url: String,

    #[serde(default)]
    pub reason: String,

    #[serde(default)]
    pub details: String,

    #[serde(default)]
    pub email: String,

    #[serde(default)]
    pub password: String,
}

#[utoipa::path(
    post,
    path = "/api/report",
    request_body(content_type = "application/x-www-form-urlencoded", content = inline(ReportRequest), description = "Report form fields"),
    responses(
        (status = 303, description = "Redirects to /report?submitted=1"),
    ),
    tag = "General",
)]
/// Reporter IP is encrypted and a keyed hash is kept for bans; notifications
/// are fire-and-forget.
pub async fn report_submit_handler(
    State(state): State<Arc<AppState>>,
    Extension(client_ip): Extension<ClientIp>,
    Form(form): Form<ReportRequest>,
) -> Result<Redirect, AppError> {
    let file_url = form.file_url.trim();
    if file_url.is_empty()
        || file_url.len() > crate::constants::MAX_REPORT_FILE_URL_LEN
        || form.reason.trim().is_empty()
        || form.reason.trim().len() > crate::constants::MAX_REPORT_REASON_LEN
        || form.details.len() > crate::constants::MAX_REPORT_DETAILS_LEN
    {
        return Err(AppError::InvalidMultipart);
    }
    // Reports are rendered as links in the admin UI. Reject non-http(s)
    // schemes here as defense in depth against `javascript:` URLs.
    if !url::Url::parse(file_url).is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https")) {
        return Err(AppError::BadRequest(
            "file_url must be an http(s) URL".into(),
        ));
    }

    let reporter_ip = Some(client_ip.0.to_string());
    let encrypted_ip = reporter_ip
        .as_ref()
        .and_then(|ip| crate::utils::encrypt_ip(ip, &state.config.ip_encryption_key));
    let hashed_ip = reporter_ip
        .as_ref()
        .map(|ip| crate::utils::hash_ip_for_ban(ip, &state.config.ip_pepper));

    let file_url_owned = file_url.to_string();
    let reason_owned = form.reason.trim().to_string();
    let details_owned = form.details.clone();
    let ip_clone = encrypted_ip.clone();
    let email_val = if form.email.trim().is_empty() {
        None
    } else {
        if form.email.trim().len() > crate::constants::MAX_FEEDBACK_EMAIL_LEN {
            return Err(AppError::BadRequest("email is too long".into()));
        }
        Some(form.email.trim().to_string())
    };
    let email_clone = email_val.clone();
    let password_val = if form.password.trim().is_empty() {
        None
    } else {
        if form.password.len() > crate::config::PASSWORD_MAX_LEN {
            return Err(AppError::BadRequest("password is too long".into()));
        }
        Some(form.password.trim().to_string())
    };

    let report_id = state
        .db_call("insert_report", move |conn| {
            db::insert_report(
                conn,
                &file_url_owned,
                &reason_owned,
                &details_owned,
                ip_clone.as_deref(),
                email_clone.as_deref(),
                password_val.as_deref(),
            )
        })
        .await?;

    let url_len = file_url.len();
    let reason_len = form.reason.trim().len();
    let report_ip = hashed_ip
        .as_ref()
        .map(|h| crate::utils::truncate_hash(h))
        .unwrap_or("unknown");
    tracing::info!("report #{report_id}: url_len={url_len} reason_len={reason_len} ip={report_ip}");

    notify::dispatch_report_notifications(
        &state,
        &state.config,
        file_url,
        form.reason.trim(),
        &form.details,
        hashed_ip.as_deref(),
    );

    if let Some(ref email) = email_val {
        notify::send_reporter_confirmation(
            &state,
            &state.config,
            email,
            file_url,
            form.reason.trim(),
        );
    }

    Ok(Redirect::to("/report?submitted=1"))
}

#[derive(Deserialize, ToSchema)]
pub struct FeedbackRequest {
    #[serde(default)]
    pub message: String,

    #[serde(default)]
    pub email: String,
}

#[utoipa::path(
    post,
    path = "/api/feedback",
    request_body(content_type = "application/x-www-form-urlencoded", content = inline(FeedbackRequest), description = "Feedback form fields"),
    responses(
        (status = 303, description = "Redirect to feedback page with submitted flag"),
    ),
    tag = "General",
)]
pub async fn feedback_submit_handler(
    State(state): State<Arc<AppState>>,
    Extension(client_ip): Extension<ClientIp>,
    Form(form): Form<FeedbackRequest>,
) -> Result<Redirect, AppError> {
    let message = form.message.trim();
    if message.is_empty() || message.len() > crate::constants::MAX_FEEDBACK_MESSAGE_LEN {
        return Err(AppError::InvalidMultipart);
    }

    let reporter_ip = Some(client_ip.0.to_string());
    let encrypted_ip = reporter_ip
        .as_ref()
        .and_then(|ip| crate::utils::encrypt_ip(ip, &state.config.ip_encryption_key));
    let hashed_ip = reporter_ip
        .as_ref()
        .map(|ip| crate::utils::hash_ip_for_ban(ip, &state.config.ip_pepper));
    let message_owned = message.to_string();
    let email_val = if form.email.trim().is_empty() {
        None
    } else {
        if form.email.trim().len() > crate::constants::MAX_FEEDBACK_EMAIL_LEN {
            return Err(AppError::BadRequest("email is too long".into()));
        }
        Some(form.email.trim().to_string())
    };
    let ip_clone = encrypted_ip.clone();
    let email_clone = email_val.clone();

    let feedback_id = state
        .db_call("insert_feedback", move |conn| {
            db::insert_feedback(
                conn,
                &message_owned,
                email_clone.as_deref(),
                ip_clone.as_deref(),
            )
        })
        .await?;

    let message_len = message.len();
    let email_len = email_val.as_ref().map_or(0, String::len);
    let feedback_ip = hashed_ip
        .as_ref()
        .map(|h| crate::utils::truncate_hash(h))
        .unwrap_or("unknown");
    tracing::info!(
        "feedback #{feedback_id}: len={message_len} email_len={email_len} ip={feedback_ip}"
    );

    Ok(Redirect::to("/feedback?submitted=1"))
}

/// The token is unused; the handler authorizes by session ownership.
#[derive(Deserialize)]
pub struct DeleteRequest {
    #[serde(default)]
    pub token: String,
}

/// The base64 cookie is not encrypted.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileCookieEntry {
    pub id: String,

    pub token: String,
}

/// Returns empty on a missing or malformed cookie; it never fails the request.
fn parse_file_cookie(header: &HeaderValue) -> Vec<FileCookieEntry> {
    let cookie_str = header.to_str().unwrap_or("");
    for part in cookie_str.split(';') {
        let part = part.trim();
        if let Some(val) = part.strip_prefix("jb_files=")
            && let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(val)
            && let Ok(arr) = serde_json::from_slice::<Vec<FileCookieEntry>>(&bytes)
        {
            return arr;
        }
    }
    Vec::new()
}

#[must_use]
pub(crate) fn build_file_cookie_value(existing: &HeaderMap, new_entry: &FileCookieEntry) -> String {
    let mut entries = existing
        .get(header::COOKIE)
        .map(parse_file_cookie)
        .unwrap_or_default();

    entries.retain(|e| e.id != new_entry.id);
    entries.push(new_entry.clone());
    if entries.len() > MAX_FILE_COOKIE_ENTRIES {
        entries.drain(..entries.len() - MAX_FILE_COOKIE_ENTRIES);
    }

    let json = serde_json::to_string(&entries).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.as_bytes())
}

#[must_use]
pub fn file_cookie_header(existing: &HeaderMap, new_entry: &FileCookieEntry) -> HeaderValue {
    let val = build_file_cookie_value(existing, new_entry);
    cookie_header_value(&val, existing)
}

/// `Secure` unless the request is plain HTTP on localhost.
fn cookie_header_value(val: &str, existing: &HeaderMap) -> HeaderValue {
    let is_localhost = existing
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|h| {
            h.starts_with("localhost") || h.starts_with("127.0.0.1") || h.starts_with("[::1]")
        });
    let is_https = existing
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p == "https");
    let secure = !(is_localhost && !is_https);

    HeaderValue::from_str(&crate::cookies::header(
        COOKIE_NAME,
        val,
        COOKIE_MAX_AGE,
        false,
        secure,
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("jb_files=; Path=/; Max-Age=0"))
}

/// Replaces the old id's entry so the cookie never points at a retired id.
#[must_use]
pub fn rename_file_cookie_header(
    existing: &HeaderMap,
    old_id: &str,
    new_id: &str,
    token: &str,
) -> HeaderValue {
    let mut entries = existing
        .get(header::COOKIE)
        .map(parse_file_cookie)
        .unwrap_or_default();

    entries.retain(|e| e.id != old_id && e.id != new_id);
    entries.push(FileCookieEntry {
        id: new_id.to_string(),
        token: token.to_string(),
    });
    if entries.len() > MAX_FILE_COOKIE_ENTRIES {
        entries.drain(..entries.len() - MAX_FILE_COOKIE_ENTRIES);
    }

    let json = serde_json::to_string(&entries).unwrap_or_default();
    let val = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.as_bytes());
    cookie_header_value(&val, existing)
}

#[must_use]
pub fn remove_file_cookie_header(existing: &HeaderMap, id: &str) -> HeaderValue {
    let mut entries = existing
        .get(header::COOKIE)
        .map(parse_file_cookie)
        .unwrap_or_default();

    entries.retain(|e| e.id != id);

    let json = serde_json::to_string(&entries).unwrap_or_default();
    let val = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.as_bytes());
    cookie_header_value(&val, existing)
}

#[expect(
    clippy::too_many_arguments,
    reason = "pipeline fns thread established context (state, ids, tokens); bundling params churns callers for no behavior gain"
)]
#[must_use]
pub fn upload_redirect(
    headers: &HeaderMap,
    public_url: &str,
    raw_url: &str,
    download_url: &str,
    filename: &str,
    delete_token: &str,
    file_id: &str,
    mime_type: &str,
    size_bytes: i64,
    uploaded_at: i64,
    expires_at: i64,
) -> Response {
    let payload = serde_json::json!({
        "id": file_id,
        "url": public_url,
        "raw_url": raw_url,
        "download_url": download_url,
        "filename": filename,
        "mime_type": mime_type,
        "size_bytes": size_bytes,
        "uploaded_at": uploaded_at,
        "expires_at": expires_at,
    });
    let location = format!(
        "/?uploaded={}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes())
    );
    let mut response = Redirect::to(&location).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        file_cookie_header(
            headers,
            &FileCookieEntry {
                id: file_id.to_string(),
                token: delete_token.to_string(),
            },
        ),
    );
    response
}

/// A missing `Accept` counts as not HTML.
#[must_use]
pub fn wants_html(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/html"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_cookie_value(value: &str) -> Vec<FileCookieEntry> {
        let header = HeaderValue::from_str(&format!("jb_files={value}")).unwrap();
        parse_file_cookie(&header)
    }

    #[test]
    fn wants_html_with_text_html() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("text/html"));
        assert!(wants_html(&headers));
    }

    #[test]
    fn wants_html_with_json() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        assert!(!wants_html(&headers));
    }

    #[test]
    fn wants_html_mixed() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/json, text/html"),
        );
        assert!(wants_html(&headers));
    }

    #[test]
    fn wants_html_missing() {
        let headers = HeaderMap::new();
        assert!(!wants_html(&headers));
    }

    #[test]
    fn cookie_roundtrip_single_entry() {
        let entry = FileCookieEntry {
            id: "abc123".into(),
            token: "tok456".into(),
        };
        let value = build_file_cookie_value(&HeaderMap::new(), &entry);
        let entries = read_cookie_value(&value);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "abc123");
        assert_eq!(entries[0].token, "tok456");
    }

    #[test]
    fn cookie_dedup_by_id() {
        let mut headers = HeaderMap::new();
        let entry1 = FileCookieEntry {
            id: "abc".into(),
            token: "old".into(),
        };
        let val1 = build_file_cookie_value(&headers, &entry1);
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("jb_files={val1}")).unwrap(),
        );

        let entry2 = FileCookieEntry {
            id: "abc".into(),
            token: "new".into(),
        };
        let val2 = build_file_cookie_value(&headers, &entry2);
        let entries = read_cookie_value(&val2);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].token, "new");
    }

    #[test]
    fn file_cookie_header_format() {
        let entry = FileCookieEntry {
            id: "test".into(),
            token: "tok".into(),
        };
        let headers = HeaderMap::new();
        let hdr = file_cookie_header(&headers, &entry);
        let s = hdr.to_str().unwrap();
        assert!(s.starts_with("jb_files="));
        assert!(s.contains("Path=/"));
        assert!(s.contains("SameSite=Strict"));
    }

    #[test]
    fn file_cookie_header_secure_when_x_forwarded_proto_https() {
        let entry = FileCookieEntry {
            id: "test".into(),
            token: "tok".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        let hdr = file_cookie_header(&headers, &entry);
        let s = hdr.to_str().unwrap();
        assert!(s.contains("Secure"));
    }

    #[test]
    fn parse_file_cookie_empty() {
        let hdr = HeaderValue::from_static("other=value");
        let entries = parse_file_cookie(&hdr);
        assert!(entries.is_empty());
    }

    #[test]
    fn cookie_entries_capped_to_newest() {
        let mut headers = HeaderMap::new();
        let mut val = String::new();
        for i in 0..(MAX_FILE_COOKIE_ENTRIES + 10) {
            let entry = FileCookieEntry {
                id: format!("id{i:03}"),
                token: "tok".into(),
            };
            val = build_file_cookie_value(&headers, &entry);
            headers.insert(
                header::COOKIE,
                HeaderValue::from_str(&format!("jb_files={val}")).unwrap(),
            );
        }
        let entries = read_cookie_value(&val);
        assert_eq!(entries.len(), MAX_FILE_COOKIE_ENTRIES);
        assert_eq!(entries.first().unwrap().id, "id010");
        assert_eq!(
            entries.last().unwrap().id,
            format!("id{:03}", MAX_FILE_COOKIE_ENTRIES + 9)
        );
    }

    #[test]
    fn remove_file_cookie_entry() {
        let mut headers = HeaderMap::new();
        for id in ["aaa", "bbb"] {
            let entry = FileCookieEntry {
                id: id.into(),
                token: "tok".into(),
            };
            let val = build_file_cookie_value(&headers, &entry);
            headers.insert(
                header::COOKIE,
                HeaderValue::from_str(&format!("jb_files={val}")).unwrap(),
            );
        }
        let hdr = remove_file_cookie_header(&headers, "aaa");
        let entries = parse_file_cookie(&hdr);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "bbb");
    }
}

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

/// The `error` code is public API.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("file not found")]
    NotFound,
    #[error("file has expired")]
    Gone,
    #[error("{0}")]
    Forbidden(String),

    #[error("{0}")]
    Conflict(String),

    #[error("gzip decompression failed")]
    GzipDecodeFailed,

    #[error("missing or invalid Upload-Length header")]
    TusMissingLength,

    #[error("missing or invalid Upload-Offset header")]
    TusMissingOffset,

    #[error("upload offset does not match server state")]
    TusOffsetMismatch,

    #[error("TUS upload session not found")]
    TusSessionNotFound,

    #[error("file exceeds the maximum allowed size")]
    PayloadTooLarge,
    #[error("{0}")]
    QuotaExceeded(String),
    #[error("too many uploads")]
    RateLimited,

    #[error("{0}")]
    RangeNotSatisfiable(String),

    #[error("{0}")]
    TooManyRequests(String),

    #[error("{0}")]
    BlockedFileType(String),

    #[error("{0}")]
    JuicehostUnreachable(String),

    #[error("{0}")]
    JuicehostRejected(String),

    #[error("{0}")]
    InsufficientStorage(String),
    #[error("filesystem error: {0}")]
    FilesystemError(#[from] std::io::Error),
    #[error("database error: {0}")]
    DatabaseError(rusqlite::Error),

    #[error("{0}")]
    DbPoolError(String),

    #[error("{0}")]
    TaskPanicked(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("invalid multipart data")]
    InvalidMultipart,
    #[error("{0}")]
    Internal(String),
    #[error("{0}")]
    ServiceUnavailable(String),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, error_code, message) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "FILE_NOT_FOUND", "File not found"),
            Self::Gone => (StatusCode::GONE, "FILE_EXPIRED", "File has expired"),
            Self::Forbidden(ref msg) => (StatusCode::FORBIDDEN, "FORBIDDEN", msg.as_str()),
            Self::Conflict(ref msg) => (StatusCode::CONFLICT, "CONFLICT", msg.as_str()),

            Self::GzipDecodeFailed => (
                StatusCode::BAD_REQUEST,
                "GZIP_DECODE_FAILED",
                "Gzip decompression failed, the data may be corrupt or not actually gzip-compressed",
            ),

            Self::TusMissingLength => (
                StatusCode::BAD_REQUEST,
                "TUS_MISSING_LENGTH",
                "Missing or invalid Upload-Length header",
            ),
            Self::TusMissingOffset => (
                StatusCode::BAD_REQUEST,
                "TUS_MISSING_OFFSET",
                "Missing or invalid Upload-Offset header",
            ),
            Self::TusOffsetMismatch => (
                StatusCode::CONFLICT,
                "TUS_OFFSET_MISMATCH",
                "Upload offset does not match server state",
            ),
            Self::TusSessionNotFound => (
                StatusCode::NOT_FOUND,
                "TUS_SESSION_NOT_FOUND",
                "TUS upload session not found... it may have expired or been cancelled",
            ),
            Self::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "FILE_TOO_LARGE",
                "File exceeds the maximum allowed size",
            ),
            Self::QuotaExceeded(ref msg) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "QUOTA_EXCEEDED",
                msg.as_str(),
            ),
            Self::RateLimited => (
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "Too many uploads!!! please wait before trying again",
            ),
            Self::RangeNotSatisfiable(ref msg) => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                "RANGE_NOT_SATISFIABLE",
                msg.as_str(),
            ),
            Self::TooManyRequests(ref msg) => (
                StatusCode::TOO_MANY_REQUESTS,
                "ACCOUNT_LOCKED",
                msg.as_str(),
            ),
            Self::BlockedFileType(ref reason) => (
                StatusCode::BAD_REQUEST,
                "BLOCKED_FILE_TYPE",
                reason.as_str(),
            ),

            Self::JuicehostUnreachable(_) => (
                StatusCode::BAD_GATEWAY,
                "STORAGE_UNREACHABLE",
                "File storage backend is unreachable",
            ),
            Self::JuicehostRejected(_) => (
                StatusCode::BAD_GATEWAY,
                "STORAGE_REJECTED",
                "File storage backend rejected the upload",
            ),
            Self::InsufficientStorage(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "INSUFFICIENT_STORAGE",
                "This instance is out of storage! Try again later.",
            ),
            Self::FilesystemError(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "DISK_ERROR",
                "A server disk error occurred",
            ),
            Self::DatabaseError(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "DATABASE_ERROR",
                "A database error occurred",
            ),
            Self::DbPoolError(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "DB_POOL_ERROR",
                "The server is temporarily unable to process uploads - please try again",
            ),
            Self::TaskPanicked(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "TASK_PANICKED",
                "An internal processing task failed unexpectedly",
            ),
            Self::BadRequest(ref msg) => (StatusCode::BAD_REQUEST, "BAD_REQUEST", msg.as_str()),
            Self::Unauthorized(ref msg) => (StatusCode::UNAUTHORIZED, "UNAUTHORIZED", msg.as_str()),
            Self::InvalidMultipart => (
                StatusCode::BAD_REQUEST,
                "INVALID_MULTIPART",
                "Invalid multipart data",
            ),
            // Internal detail is never echoed to the client; `log_error` records it.
            Self::Internal(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL_ERROR",
                "An internal error occurred",
            ),
            Self::ServiceUnavailable(ref msg) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                msg.as_str(),
            ),
        };

        // Every server error is logged exactly once here at the response
        // boundary; upstream detail stays out of the client-facing JSON.
        if status.is_server_error() {
            self.log_error();
        }

        let mut response = (
            status,
            Json(json!({
                "error": error_code,
                "message": message,
            })),
        )
            .into_response();
        if status == StatusCode::SERVICE_UNAVAILABLE
            && !response.headers().contains_key(header::RETRY_AFTER)
        {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

impl AppError {
    /// Logs operational detail; client-facing errors stay silent.
    pub fn log_error(&self) {
        match self {
            Self::JuicehostUnreachable(e) => tracing::error!("juicehost unreachable: {e}"),
            Self::JuicehostRejected(e) => tracing::error!("juicehost rejected upload: {e}"),
            Self::InsufficientStorage(e) => tracing::warn!("juicehost out of storage: {e}"),
            Self::FilesystemError(e) => tracing::error!("filesystem error: {e}"),
            Self::DatabaseError(e) => tracing::error!("database error: {e}"),
            Self::DbPoolError(e) => tracing::error!("database pool error: {e}"),
            Self::TaskPanicked(e) => tracing::error!("background task panicked: {e}"),
            Self::Internal(e) => tracing::error!("internal error: {e}"),
            Self::ServiceUnavailable(e) => tracing::error!("service unavailable: {e}"),
            _ => {}
        }
    }

    #[must_use]
    pub fn from_juicehost_error(e: String) -> Self {
        if e.contains("error trying to connect")
            || e.contains("dns error")
            || e.contains("connection refused")
            || e.contains("error sending request")
            || e.contains("QUIC handshake failed")
            || e.contains("QUIC connect error")
        {
            Self::JuicehostUnreachable(e)
        } else if e.contains("[INSUFFICIENT_STORAGE]") || e.contains("(status=507)") {
            Self::InsufficientStorage(e)
        } else {
            Self::JuicehostRejected(e)
        }
    }

    /// Classifies a storage concat failure, preserving its HTTP status so the
    /// browser can retry transient storage failures. Detail is kept for the
    /// `log_error` call made by `into_response`.
    #[must_use]
    pub fn from_concat_error(e: String) -> Self {
        if e.contains("status=503") || e.contains("status=502") || e.contains("status=504") {
            Self::DbPoolError(format!("storage concat temporarily unavailable: {e}"))
        } else if e.contains("status=409") {
            Self::Conflict(format!("storage concat conflict: {e}"))
        } else if e.contains("status=507") || e.contains("[INSUFFICIENT_STORAGE]") {
            Self::InsufficientStorage(e)
        } else if e.contains("error trying to connect")
            || e.contains("dns error")
            || e.contains("connection refused")
            || e.contains("error sending request")
            || e.contains("timed out")
            || e.contains("QUIC handshake failed")
            || e.contains("QUIC connect error")
        {
            Self::JuicehostUnreachable(e)
        } else {
            Self::JuicehostRejected(e)
        }
    }
}

/// Transient SQLite contention is retryable by the client; other database
/// failures stay a plain 500.
impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        if is_retryable_db_error(&err) {
            Self::DbPoolError(err.to_string())
        } else {
            Self::DatabaseError(err)
        }
    }
}

pub(crate) fn is_retryable_db_error(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _)
            if e.code == rusqlite::ErrorCode::DatabaseBusy
                || e.code == rusqlite::ErrorCode::DatabaseLocked
    )
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Response, StatusCode},
        response::IntoResponse,
    };

    use super::*;

    fn status_for(error: AppError) -> StatusCode {
        let resp: Response<Body> = error.into_response();
        resp.status()
    }

    async fn body_for(error: AppError) -> serde_json::Value {
        let resp: Response<Body> = error.into_response();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn not_found_returns_404() {
        assert_eq!(status_for(AppError::NotFound), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn gone_returns_410() {
        assert_eq!(status_for(AppError::Gone), StatusCode::GONE);
    }

    #[tokio::test]
    async fn forbidden_returns_403() {
        assert_eq!(
            status_for(AppError::Forbidden("test".into())),
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn forbidden_body() {
        let body = body_for(AppError::Forbidden("nope".into())).await;
        assert_eq!(body["error"], "FORBIDDEN");
        assert_eq!(body["message"], "nope");
    }

    #[tokio::test]
    async fn payload_too_large_returns_413() {
        assert_eq!(
            status_for(AppError::PayloadTooLarge),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn rate_limited_returns_429() {
        assert_eq!(
            status_for(AppError::RateLimited),
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn tus_missing_length_returns_400() {
        assert_eq!(
            status_for(AppError::TusMissingLength),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn tus_offset_mismatch_returns_409() {
        assert_eq!(
            status_for(AppError::TusOffsetMismatch),
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn tus_session_not_found_returns_404() {
        assert_eq!(
            status_for(AppError::TusSessionNotFound),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn juicehost_unreachable_returns_502() {
        assert_eq!(
            status_for(AppError::JuicehostUnreachable("conn refused".into())),
            StatusCode::BAD_GATEWAY
        );
    }

    #[tokio::test]
    async fn juicehost_rejected_returns_502() {
        assert_eq!(
            status_for(AppError::JuicehostRejected("500".into())),
            StatusCode::BAD_GATEWAY
        );
    }

    #[tokio::test]
    async fn insufficient_storage_returns_503() {
        assert_eq!(
            status_for(AppError::InsufficientStorage("full".into())),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn filesystem_error_returns_500() {
        let err = std::io::Error::other("disk");
        assert_eq!(
            status_for(AppError::FilesystemError(err)),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[tokio::test]
    async fn database_error_returns_500() {
        let err = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some("test".into()),
        );
        assert_eq!(
            status_for(AppError::DatabaseError(err)),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn busy_and_locked_map_to_retryable_503() {
        for code in [rusqlite::ffi::SQLITE_BUSY, rusqlite::ffi::SQLITE_LOCKED] {
            let err = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
            assert!(is_retryable_db_error(&err));
            let app: AppError = err.into();
            assert!(matches!(app, AppError::DbPoolError(_)));
            let resp: Response<Body> = app.into_response();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(resp.headers()[header::RETRY_AFTER], "1");
        }
    }

    #[test]
    fn concat_errors_keep_their_status() {
        assert!(matches!(
            AppError::from_concat_error("juicehost concat failed: status=503 body=".into()),
            AppError::DbPoolError(_)
        ));
        assert!(matches!(
            AppError::from_concat_error("juicehost concat failed: status=409 body=".into()),
            AppError::Conflict(_)
        ));
        assert!(matches!(
            AppError::from_concat_error("juicehost concat failed: status=507 body=".into()),
            AppError::InsufficientStorage(_)
        ));
        assert!(matches!(
            AppError::from_concat_error(
                "juicehost concat request failed: error sending request".into()
            ),
            AppError::JuicehostUnreachable(_)
        ));
    }

    #[tokio::test]
    async fn bad_request_returns_400() {
        assert_eq!(
            status_for(AppError::BadRequest("bad".into())),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn unauthorized_returns_401() {
        assert_eq!(
            status_for(AppError::Unauthorized("no".into())),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn internal_returns_500() {
        assert_eq!(
            status_for(AppError::Internal("oops".into())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[tokio::test]
    async fn internal_body_is_generic() {
        let body = body_for(AppError::Internal("secret details".into())).await;
        assert_eq!(body["error"], "INTERNAL_ERROR");
        assert_eq!(body["message"], "An internal error occurred");
    }

    #[tokio::test]
    async fn invalid_multipart_body_is_generic() {
        let body = body_for(AppError::InvalidMultipart).await;
        assert_eq!(body["error"], "INVALID_MULTIPART");
        assert_eq!(body["message"], "Invalid multipart data");
    }

    #[test]
    fn extract_error_message_with_prefix() {
        let msg =
            juiceproto::error::service_error_message("[STORAGE_FULL] disk is full (status=507)");
        assert_eq!(msg, "disk is full");
    }

    #[test]
    fn extract_error_message_without_prefix() {
        let msg = juiceproto::error::service_error_message("plain error");
        assert_eq!(msg, "plain error");
    }

    #[test]
    fn extract_error_message_empty() {
        let msg = juiceproto::error::service_error_message("");
        assert_eq!(msg, "");
    }

    #[test]
    fn from_juicehost_error_connection_refused() {
        let err = AppError::from_juicehost_error("connection refused".into());
        assert!(matches!(err, AppError::JuicehostUnreachable(_)));
    }

    #[test]
    fn from_juicehost_error_dns() {
        let err = AppError::from_juicehost_error("dns error: failed".into());
        assert!(matches!(err, AppError::JuicehostUnreachable(_)));
    }

    #[test]
    fn from_juicehost_error_insufficient_storage() {
        let err = AppError::from_juicehost_error("[INSUFFICIENT_STORAGE] full".into());
        assert!(matches!(err, AppError::InsufficientStorage(_)));
    }

    #[test]
    fn from_juicehost_error_status_507() {
        let err = AppError::from_juicehost_error("something (status=507)".into());
        assert!(matches!(err, AppError::InsufficientStorage(_)));
    }

    #[test]
    fn from_juicehost_error_generic() {
        let err = AppError::from_juicehost_error("random error".into());
        assert!(matches!(err, AppError::JuicehostRejected(_)));
    }

    #[test]
    fn from_juicehost_error_quic_handshake() {
        let err = AppError::from_juicehost_error("QUIC handshake failed".into());
        assert!(matches!(err, AppError::JuicehostUnreachable(_)));
    }

    #[test]
    fn from_juicehost_error_io_conversion() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        let app_err: AppError = io_err.into();
        assert!(matches!(app_err, AppError::FilesystemError(_)));
    }
}

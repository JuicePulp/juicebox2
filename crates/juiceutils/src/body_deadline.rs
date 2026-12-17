//! Request-body deadline helpers shared by the HTTP services.
//!
//! Bodies are guarded against stalls, not against being slow-but-alive: a
//! client that keeps sending gets at least `declared / min_rate_bps` seconds
//! (up to `max_total`) to finish. The inactivity window is what aborts a dead
//! connection.

use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use futures::StreamExt;
use tokio::time::Instant;

/// Slower than this is treated as a stalled client, not a slow one: the total
/// deadline is stretched to fit the declared body at this rate.
pub const MIN_SUPPORTED_RATE_BPS: u64 = 2 * 1024;

/// Upper bound for the size-derived part of the total deadline.
pub const MAX_TOTAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Default inactivity window: a body that sends nothing for this long is
/// aborted.
pub const DEFAULT_INACTIVITY: Duration = Duration::from_secs(60);

/// Default flat total deadline. It is a floor: a known body size stretches it.
pub const DEFAULT_BASE_TOTAL: Duration = Duration::from_secs(600);

/// Knobs for [`deadline_body`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestDeadlineSettings {
    /// Abort when no chunk arrives for this long.
    pub inactivity: Duration,
    /// Minimum total deadline, regardless of declared size.
    pub base_total: Duration,
    /// Assumed minimum supported body rate in bytes per second.
    pub min_rate_bps: u64,
    /// Cap on the size-derived part of the total deadline.
    pub max_total: Duration,
}

impl RequestDeadlineSettings {
    /// Backend defaults: 60 s inactivity, 600 s base total, 2 KiB/s minimum
    /// rate, 24 h cap.
    pub const DEFAULT: Self = Self {
        inactivity: DEFAULT_INACTIVITY,
        base_total: DEFAULT_BASE_TOTAL,
        min_rate_bps: MIN_SUPPORTED_RATE_BPS,
        max_total: MAX_TOTAL,
    };

    /// The configured total is a floor. A known body size stretches it so even
    /// a very slow link can finish, capped at [`Self::max_total`]; the
    /// inactivity window remains the real stall guard.
    #[must_use]
    pub fn total_for(&self, declared_bytes: Option<u64>) -> Duration {
        let needed = declared_bytes
            .filter(|bytes| *bytes > 0)
            .map(|bytes| Duration::from_secs(bytes.div_ceil(self.min_rate_bps)))
            .unwrap_or_default()
            .min(self.max_total);
        self.base_total.max(needed)
    }
}

impl Default for RequestDeadlineSettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

fn deadline_stream(
    data_stream: BodyDataStream,
    settings: RequestDeadlineSettings,
    declared_bytes: Option<u64>,
) -> Body {
    let total = settings.total_for(declared_bytes);
    let deadline = Instant::now() + total;
    let stream = futures::stream::unfold(Some(data_stream), move |state| async move {
        let mut stream = state?;
        let wait = settings
            .inactivity
            .min(deadline.saturating_duration_since(Instant::now()));
        if wait.is_zero() {
            return Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "request body total deadline exceeded",
                )),
                None,
            ));
        }
        match tokio::time::timeout(wait, stream.next()).await {
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), Some(stream))),
            Ok(Some(Err(error))) => Some((Err(std::io::Error::other(error)), None)),
            Ok(None) => None,
            Err(_) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "request body inactivity deadline exceeded",
                )),
                None,
            )),
        }
    })
    .fuse();
    Body::from_stream(stream)
}

/// Wraps `body` with the stall and total deadlines, using `declared_bytes`
/// (for example a parsed `Content-Length`) to size the total deadline.
#[must_use]
pub fn deadline_body(
    body: Body,
    settings: RequestDeadlineSettings,
    declared_bytes: Option<u64>,
) -> Body {
    deadline_stream(body.into_data_stream(), settings, declared_bytes)
}

/// Like [`deadline_body`], but reads the declared size from the body's size
/// hint. `BodyDataStream::size_hint` forwards the HTTP body size hint, so an
/// exact `Content-Length` is available without naming `http-body` here.
#[must_use]
pub fn deadline_body_inferred(body: Body, settings: RequestDeadlineSettings) -> Body {
    let data_stream = body.into_data_stream();
    let (lower, upper) = futures::Stream::size_hint(&data_stream);
    let declared = (upper == Some(lower) && lower > 0).then_some(lower as u64);
    deadline_stream(data_stream, settings, declared)
}

/// Recognises the `TimedOut` markers emitted by [`deadline_body`] through the
/// `axum::Error`/`multer::Error` wrapping layers, so a stalled body becomes a
/// retryable 408 instead of a permanent 400.
#[must_use]
pub fn body_is_timeout(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(err) = current {
        if err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut)
        {
            return true;
        }
        current = std::error::Error::source(err);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_body_size_keeps_the_base_total() {
        let settings = RequestDeadlineSettings::DEFAULT;
        assert_eq!(settings.total_for(None), settings.base_total);
        assert_eq!(settings.total_for(Some(0)), settings.base_total);
    }

    #[test]
    fn slow_but_alive_body_gets_a_size_derived_total() {
        let settings = RequestDeadlineSettings::DEFAULT;
        // 96 MiB at the minimum supported rate (~2 KiB/s) needs ~13.6 h, far
        // past the flat 600 s.
        let mib96 = 96 * 1024 * 1024;
        let total = settings.total_for(Some(mib96));
        assert_eq!(total, Duration::from_secs(mib96 / 2048));
        assert!(total > Duration::from_secs(2 * 60 * 60));
    }

    #[test]
    fn size_derived_total_is_capped() {
        let settings = RequestDeadlineSettings::DEFAULT;
        assert_eq!(settings.total_for(Some(u64::MAX)), MAX_TOTAL);
        // A configured total above the cap is never reduced.
        let generous = RequestDeadlineSettings {
            base_total: Duration::from_secs(48 * 60 * 60),
            ..settings
        };
        assert_eq!(generous.total_for(Some(u64::MAX)), generous.base_total);
    }

    #[test]
    fn timeout_markers_are_recognised_through_wrappers() {
        #[derive(Debug)]
        struct Wrapper(std::io::Error);

        impl std::fmt::Display for Wrapper {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }

        impl std::error::Error for Wrapper {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }

        let timeout = std::io::Error::new(std::io::ErrorKind::TimedOut, "stalled");
        assert!(body_is_timeout(&timeout));
        assert!(body_is_timeout(&Wrapper(timeout)));
        assert!(!body_is_timeout(&std::io::Error::other("broken pipe")));
    }
}

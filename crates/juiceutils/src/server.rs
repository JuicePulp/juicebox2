use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Request, Response},
};
use bytes::{Buf, Bytes};
use h3_quinn::Connection as H3Connection;
use http_body_util::{BodyExt, channel::Channel};
use quinn::Endpoint;
use quinn_proto::{VarInt, crypto::rustls::QuicServerConfig};
use rcgen::generate_simple_self_signed;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::sync::{Notify, Semaphore};
use tower::Service;

/// Throwaway certificate for local development.
#[must_use]
pub fn generate_self_signed_cert() -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let certified_key =
        generate_simple_self_signed(vec!["juicebox.local".into()]).expect("rcgen self-sign failed");
    let cert_der = certified_key.cert.der().clone();
    let key_der = PrivateKeyDer::try_from(certified_key.signing_key.serialize_der())
        .expect("rcgen key is valid PKCS#8");
    (cert_der, key_der)
}

/// First run generates and saves a self-signed pair; the key is written 0600.
pub fn get_or_generate_cert(
    cert_path: &std::path::Path,
) -> Result<(CertificateDer<'static>, PrivateKeyDer<'static>), String> {
    if let Ok(der_bytes) = std::fs::read(cert_path)
        && let Ok(key_bytes) = std::fs::read(cert_path.with_extension("key"))
    {
        let cert_der = CertificateDer::from(der_bytes);
        let key_path = cert_path.with_extension("key");
        let key_der = PrivateKeyDer::try_from(key_bytes).map_err(|_| {
            format!(
                "failed to parse saved QUIC private key at {}",
                key_path.display()
            )
        })?;
        tracing::info!("loaded QUIC cert from {}", cert_path.display());
        return Ok((cert_der, key_der));
    }

    let certified_key = generate_simple_self_signed(vec!["juicebox.local".into()])
        .map_err(|e| format!("rcgen self-sign failed: {e}"))?;
    let cert_der = certified_key.cert.der().clone();
    let key_der_bytes = certified_key.signing_key.serialize_der();
    let key_der = PrivateKeyDer::try_from(key_der_bytes.clone())
        .map_err(|_| "failed to create PrivateKeyDer from generated key".to_string())?;
    if let Some(parent) = cert_path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!("failed to create cert directory {}: {e}", parent.display());
    }
    if let Err(e) = std::fs::write(cert_path, cert_der.as_ref()) {
        tracing::warn!("failed to save cert to {}: {e}", cert_path.display());
    }
    if let Err(e) = write_private_key(&cert_path.with_extension("key"), &key_der_bytes) {
        tracing::warn!(
            "failed to save cert key to {}: {e}",
            cert_path.with_extension("key").display()
        );
    }
    tracing::info!("generated and saved QUIC cert to {}", cert_path.display());
    Ok((cert_der, key_der))
}

fn write_private_key(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(path)?, bytes)
}

/// DER form, for client pinning.
pub fn load_cert_for_pinning(
    cert_path: &std::path::Path,
) -> Result<CertificateDer<'static>, String> {
    let der_bytes = std::fs::read(cert_path)
        .map_err(|e| format!("failed to read QUIC cert at {}: {}", cert_path.display(), e))?;
    Ok(CertificateDer::from(der_bytes))
}

#[derive(Debug, Clone)]
pub struct QuicServerLimits {
    pub max_connections: usize,

    pub max_requests: usize,

    pub handshake_timeout: Duration,

    pub idle_timeout: Duration,

    pub request_timeout: Duration,
}

impl Default for QuicServerLimits {
    fn default() -> Self {
        Self {
            max_connections: 256,
            max_requests: 256,
            handshake_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(120),
            request_timeout: Duration::from_secs(600),
        }
    }
}

/// QUIC transport flow-control knobs for the HTTP/3 listener.
///
/// Kept separate from [`QuicServerLimits`] so existing struct literals keep
/// compiling; pass a customized value with
/// [`start_quic_server_with_limits_and_transport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuicTransportLimits {
    /// Parallel bidirectional (request/response) streams per connection.
    pub max_concurrent_bidi_streams: u32,

    /// Unidirectional streams per connection (control and QPACK).
    pub max_concurrent_uni_streams: u32,

    /// Receive window for a single stream.
    pub stream_receive_window: u32,

    /// Receive window for the whole connection.
    pub receive_window: u32,

    /// Send window for the whole connection.
    pub send_window: u64,
}

impl Default for QuicTransportLimits {
    fn default() -> Self {
        Self {
            max_concurrent_bidi_streams: 64,
            max_concurrent_uni_streams: 16,
            stream_receive_window: 16 * 1024 * 1024,
            receive_window: 64 * 1024 * 1024,
            send_window: 16 * 1024 * 1024,
        }
    }
}

impl QuicTransportLimits {
    /// Zero means "use the default"; streams are capped at
    /// [`MAX_CONCURRENT_STREAMS`] and windows at [`MAX_TRANSPORT_WINDOW`].
    #[must_use]
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        Self {
            max_concurrent_bidi_streams: sanitize_streams(
                self.max_concurrent_bidi_streams,
                defaults.max_concurrent_bidi_streams,
            ),
            max_concurrent_uni_streams: sanitize_streams(
                self.max_concurrent_uni_streams,
                defaults.max_concurrent_uni_streams,
            ),
            stream_receive_window: sanitize_window(
                self.stream_receive_window,
                defaults.stream_receive_window,
            ),
            receive_window: sanitize_window(self.receive_window, defaults.receive_window),
            send_window: sanitize_window_u64(self.send_window, defaults.send_window),
        }
    }
}

/// Upper bound for concurrent streams per connection.
pub const MAX_CONCURRENT_STREAMS: u32 = 1024;

/// Upper bound for flow-control windows (1 GiB still fits in a QUIC varint).
pub const MAX_TRANSPORT_WINDOW: u32 = 1024 * 1024 * 1024;

fn sanitize_streams(value: u32, default: u32) -> u32 {
    if value == 0 {
        default
    } else {
        value.min(MAX_CONCURRENT_STREAMS)
    }
}

fn sanitize_window(value: u32, default: u32) -> u32 {
    if value == 0 {
        default
    } else {
        value.min(MAX_TRANSPORT_WINDOW)
    }
}

fn sanitize_window_u64(value: u64, default: u64) -> u64 {
    if value == 0 {
        default
    } else {
        value.min(u64::from(MAX_TRANSPORT_WINDOW))
    }
}

fn apply_transport_limits(transport: &mut quinn::TransportConfig, limits: QuicTransportLimits) {
    let limits = limits.sanitized();
    transport.max_concurrent_bidi_streams(limits.max_concurrent_bidi_streams.into());
    transport.max_concurrent_uni_streams(limits.max_concurrent_uni_streams.into());
    transport.stream_receive_window(VarInt::from_u32(limits.stream_receive_window));
    transport.receive_window(VarInt::from_u32(limits.receive_window));
    transport.send_window(limits.send_window);
}

/// Starts QUIC with default limits.
///
/// # Errors
///
/// Returns a description when the QUIC server cannot be started.
pub async fn start_quic_server(
    router: axum::Router,
    addr: std::net::SocketAddr,
    shutdown: Arc<Notify>,
    service_name: &str,
    cert_path: Option<std::path::PathBuf>,
) -> Result<(), String> {
    start_quic_server_with_limits(
        router,
        addr,
        shutdown,
        service_name,
        cert_path,
        QuicServerLimits::default(),
    )
    .await
}

/// Certificate and endpoint problems are returned instead of panicking.
///
/// # Errors
///
/// Returns a description when the certificate, TLS config or UDP endpoint
/// cannot be created.
pub async fn start_quic_server_with_limits(
    router: axum::Router,
    addr: std::net::SocketAddr,
    shutdown: Arc<Notify>,
    service_name: &str,
    cert_path: Option<std::path::PathBuf>,
    limits: QuicServerLimits,
) -> Result<(), String> {
    start_quic_server_with_limits_and_transport(
        router,
        addr,
        shutdown,
        service_name,
        cert_path,
        limits,
        QuicTransportLimits::default(),
    )
    .await
}

/// Like [`start_quic_server_with_limits`], with explicit QUIC flow-control
/// limits (raise the windows for high-RTT, multi-part uploads).
///
/// # Errors
///
/// Returns a description when the certificate, TLS config or UDP endpoint
/// cannot be created.
pub async fn start_quic_server_with_limits_and_transport(
    router: axum::Router,
    addr: std::net::SocketAddr,
    shutdown: Arc<Notify>,
    service_name: &str,
    cert_path: Option<std::path::PathBuf>,
    limits: QuicServerLimits,
    transport_limits: QuicTransportLimits,
) -> Result<(), String> {
    let (cert_der, key_der) = match cert_path.as_deref() {
        Some(path) => match get_or_generate_cert(path) {
            Ok(pair) => pair,
            Err(e) => {
                return Err(format!(
                    "QUIC certificate unavailable at {}: {e}",
                    path.display()
                ));
            }
        },
        None => generate_self_signed_cert(),
    };

    let tls_config = {
        static INSTALL_CRYPTO_PROVIDER: std::sync::OnceLock<Result<(), String>> =
            std::sync::OnceLock::new();
        let installed = INSTALL_CRYPTO_PROVIDER.get_or_init(|| {
            rustls::crypto::aws_lc_rs::default_provider()
                .install_default()
                .map_err(|_| "a default crypto provider is already installed".to_owned())
        });
        if let Err(error) = installed {
            return Err(error.as_str().to_owned());
        }
        let mut tls = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("invalid TLS versions: {e}"))?
        .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .map_err(|e| format!("invalid QUIC cert/key pair: {e}"))?;
        tls.alpn_protocols = vec![b"h3".to_vec()];
        tls
    };

    let quic_server_config = QuicServerConfig::try_from(Arc::new(tls_config))
        .map_err(|e| format!("invalid QUIC server config: {e}"))?;

    let mut transport = quinn::TransportConfig::default();
    apply_transport_limits(&mut transport, transport_limits);
    transport.max_idle_timeout(Some(
        limits
            .idle_timeout
            .try_into()
            .map_err(|_| "QUIC idle timeout out of range".to_owned())?,
    ));

    let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_server_config));
    server_config.transport_config(Arc::new(transport));

    let socket =
        std::net::UdpSocket::bind(addr).map_err(|e| format!("bind QUIC UDP socket {addr}: {e}"))?;
    socket
        .set_nonblocking(true)
        .map_err(|e| format!("set QUIC socket nonblocking: {e}"))?;
    let endpoint = Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(server_config),
        socket,
        Arc::new(quinn::TokioRuntime),
    )
    .map_err(|e| format!("create QUIC endpoint from a bound socket: {e}"))?;

    tracing::info!("{service_name} QUIC listening on udp://{addr}");

    let quic_shutdown = shutdown.clone();
    tokio::select! {
        biased;
        () = quic_shutdown.notified() => {
            tracing::info!("{service_name} QUIC shutting down...");
            endpoint.close(VarInt::from_u32(0), b"server shutdown");
            let _ = tokio::time::timeout(Duration::from_secs(5), endpoint.wait_idle()).await;
        }
        () = run_quic_server(&endpoint, router, limits) => {
            endpoint.wait_idle().await;
        }
    }
    Ok(())
}

// Unvalidated addresses get a cheap Retry; past the limit, connections are
// refused.
async fn run_quic_server(endpoint: &Endpoint, router: axum::Router, limits: QuicServerLimits) {
    let connection_limit = Arc::new(Semaphore::new(limits.max_connections));
    let request_limit = Arc::new(Semaphore::new(limits.max_requests));
    loop {
        let Some(incoming) = endpoint.accept().await else {
            break;
        };
        if !incoming.remote_address_validated() && incoming.may_retry() {
            if let Err(error) = incoming.retry() {
                tracing::debug!("QUIC Retry failed: {error}");
            }
            continue;
        }
        let Ok(permit) = Arc::clone(&connection_limit).try_acquire_owned() else {
            incoming.refuse();
            continue;
        };

        let router = router.clone();
        let request_limit = Arc::clone(&request_limit);
        let limits = limits.clone();
        tokio::spawn(async move {
            let remote_addr = incoming.remote_address();
            let conn = match tokio::time::timeout(limits.handshake_timeout, incoming).await {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => {
                    tracing::warn!("QUIC connection handshake failed: {e}");
                    return;
                }
                Err(_) => {
                    tracing::warn!("QUIC connection handshake timed out");
                    return;
                }
            };

            if let Err(e) = handle_h3_conn(
                H3Connection::new(conn),
                router,
                remote_addr,
                request_limit,
                limits,
            )
            .await
            {
                tracing::debug!("QUIC connection closed: {e}");
            }
            drop(permit);
        });
    }
}

async fn handle_h3_conn(
    conn: H3Connection,
    router: axum::Router,
    remote_addr: std::net::SocketAddr,
    request_limit: Arc<Semaphore>,
    limits: QuicServerLimits,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut builder = h3::server::builder();
    builder.max_field_section_size(32 * 1024);
    let mut h3_conn = builder.build(conn).await?;

    loop {
        let resolver = match h3_conn.accept().await {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e) => {
                tracing::debug!("h3 accept error: {e}");
                break;
            }
        };

        let mut router = router.clone();
        let Ok(permit) = Arc::clone(&request_limit).try_acquire_owned() else {
            continue;
        };
        let request_timeout = limits.request_timeout;
        let body_read_timeout = limits.idle_timeout;
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + request_timeout;
            let (req, stream) =
                match tokio::time::timeout_at(deadline, resolver.resolve_request()).await {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => {
                        tracing::debug!("h3 resolve_request error: {e}");
                        return;
                    }
                    Err(_) => return,
                };

            if header_bytes(&req) > 32 * 1024 {
                tracing::warn!("rejected oversized H3 request headers");
                return;
            }
            match tokio::time::timeout_at(
                deadline,
                proxy_axum(
                    &mut router,
                    req,
                    stream,
                    remote_addr,
                    request_timeout,
                    body_read_timeout,
                ),
            )
            .await
            {
                Err(_) => tracing::debug!("H3 request deadline exceeded"),
                Ok(Err(e)) => tracing::debug!("h3->axum proxy error: {e}"),
                Ok(Ok(())) => {}
            }
            drop(permit);
        });
    }

    Ok(())
}

// Requests stream into the Axum router so large uploads work over H3.
async fn proxy_axum(
    router: &mut axum::Router,
    req: Request<()>,
    stream: h3::server::RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>,
    remote_addr: std::net::SocketAddr,
    request_timeout: Duration,
    body_read_timeout: Duration,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let uri = req.uri().clone();
    let method = req.method().clone();
    let headers = req.headers().clone();
    let method_str = method.to_string();
    let uri_str = uri.to_string();

    let (mut send_stream, mut recv_stream) = stream.split();
    let (mut body_tx, body) = Channel::<Bytes, std::io::Error>::new(4);
    let body_method = method_str.clone();
    let body_uri = uri_str.clone();
    let request_body_task = tokio::spawn(async move {
        loop {
            let chunk = match tokio::time::timeout(
                request_timeout.min(body_read_timeout),
                recv_stream.recv_data(),
            )
            .await
            {
                Err(_) => {
                    tracing::warn!(
                        "H3 request body idle timeout after {:?}: {body_method} {body_uri}",
                        body_read_timeout
                    );
                    body_tx.abort(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "timeout reading H3 request body",
                    ));
                    return;
                }
                Ok(Err(error)) => {
                    body_tx.abort(std::io::Error::other(error));
                    return;
                }
                Ok(Ok(chunk)) => chunk,
            };
            let Some(mut chunk) = chunk else {
                return;
            };
            let bytes = chunk.copy_to_bytes(chunk.remaining());
            if body_tx.send_data(bytes).await.is_err() {
                return;
            }
        }
    });

    let mut axum_req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::new(body))
        .expect("method and uri came from a valid request");
    *axum_req.headers_mut() = headers;
    axum_req
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(remote_addr));

    let response = Service::call(router, axum_req).await?;
    request_body_task.abort();

    let status = response.status();
    let resp_headers = response.headers().clone();
    let mut resp_body = response.into_body();

    if !status.is_success() {
        tracing::warn!("proxy_axum: {method_str} {uri_str} -> {status}");
    }

    let mut builder = Response::builder().status(status);
    for (k, v) in &resp_headers {
        builder = builder.header(k, v);
    }
    send_stream
        .send_response(builder.body(()).expect("status-only response builds"))
        .await?;
    while let Some(frame) = resp_body.frame().await {
        let frame = frame?;
        if let Some(data) = frame.data_ref() {
            send_stream.send_data(data.clone()).await?;
        } else if let Some(trailers) = frame.trailers_ref() {
            send_stream.send_trailers(trailers.clone()).await?;
        }
    }
    send_stream.finish().await?;

    Ok(())
}

fn header_bytes(req: &Request<()>) -> usize {
    req.method().as_str().len()
        + req.uri().to_string().len()
        + req
            .headers()
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_idle_timeout_supports_slow_upload_chunks() {
        assert!(QuicServerLimits::default().idle_timeout >= Duration::from_secs(120));
    }

    #[test]
    fn transport_defaults_are_raised_for_high_rtt_uploads() {
        let limits = QuicTransportLimits::default();
        assert!(limits.max_concurrent_bidi_streams >= 64);
        assert!(limits.stream_receive_window >= 16 * 1024 * 1024);
        assert!(limits.receive_window >= 64 * 1024 * 1024);
        assert!(limits.send_window >= 16 * 1024 * 1024);
    }

    #[test]
    fn transport_zero_values_fall_back_to_defaults() {
        let sanitized = QuicTransportLimits {
            max_concurrent_bidi_streams: 0,
            max_concurrent_uni_streams: 0,
            stream_receive_window: 0,
            receive_window: 0,
            send_window: 0,
        }
        .sanitized();
        assert_eq!(sanitized, QuicTransportLimits::default());
    }

    #[test]
    fn transport_values_are_clamped() {
        let sanitized = QuicTransportLimits {
            max_concurrent_bidi_streams: u32::MAX,
            max_concurrent_uni_streams: u32::MAX,
            stream_receive_window: u32::MAX,
            receive_window: u32::MAX,
            send_window: u64::MAX,
        }
        .sanitized();
        assert_eq!(
            sanitized.max_concurrent_bidi_streams,
            MAX_CONCURRENT_STREAMS
        );
        assert_eq!(sanitized.max_concurrent_uni_streams, MAX_CONCURRENT_STREAMS);
        assert_eq!(sanitized.stream_receive_window, MAX_TRANSPORT_WINDOW);
        assert_eq!(sanitized.receive_window, MAX_TRANSPORT_WINDOW);
        assert_eq!(sanitized.send_window, u64::from(MAX_TRANSPORT_WINDOW));
    }

    #[test]
    fn generated_cert_has_non_empty_der() {
        let (cert, key) = generate_self_signed_cert();
        assert!(!cert.as_ref().is_empty());
        let key_bytes: &[u8] = match &key {
            rustls_pki_types::PrivateKeyDer::Pkcs8(k) => k.secret_pkcs8_der(),
            rustls_pki_types::PrivateKeyDer::Sec1(k) => k.secret_sec1_der(),
            _ => panic!("unexpected key type"),
        };
        assert!(!key_bytes.is_empty());
    }

    #[test]
    fn cert_roundtrip_saves_and_reloads_same_cert() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("quic.der");
        let (cert_a, key_a) = get_or_generate_cert(&cert_path).unwrap();
        assert!(!cert_a.as_ref().is_empty());
        let key_bytes: &[u8] = match &key_a {
            rustls_pki_types::PrivateKeyDer::Pkcs8(k) => k.secret_pkcs8_der(),
            rustls_pki_types::PrivateKeyDer::Sec1(k) => k.secret_sec1_der(),
            _ => panic!("unexpected key type"),
        };
        assert!(!key_bytes.is_empty());
        assert!(cert_path.exists());
        let (cert_b, _) = get_or_generate_cert(&cert_path).unwrap();
        assert_eq!(cert_a.as_ref(), cert_b.as_ref());
        let loaded = load_cert_for_pinning(&cert_path).unwrap();
        assert_eq!(loaded.as_ref(), cert_a.as_ref());
    }

    #[test]
    fn corrupt_private_key_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("quic.der");
        std::fs::write(&cert_path, b"not a certificate").unwrap();
        std::fs::write(cert_path.with_extension("key"), b"not a private key").unwrap();
        assert!(get_or_generate_cert(&cert_path).is_err());
    }

    #[test]
    fn load_missing_cert_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.der");
        assert!(load_cert_for_pinning(&missing).is_err());
    }
}

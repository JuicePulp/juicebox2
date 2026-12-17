use std::sync::Arc;

use async_compression::tokio::bufread::GzipDecoder;
use bytes::Bytes;
use futures::StreamExt as _;
use tokio::{
    io::{AsyncReadExt, BufReader},
    sync::mpsc,
};
use tokio_util::io::StreamReader;

use crate::{error::AppError, state::AppState};

/// Wire encoding of a raw request body, selected by `X-File-Encoding`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyEncoding {
    Identity,
    Gzip,
}

impl BodyEncoding {
    /// `gzip` is the only encoding this service produces; anything else is
    /// treated as an uncompressed body, matching the multipart path.
    #[must_use]
    pub fn from_headers(headers: &axum::http::HeaderMap) -> Self {
        match headers
            .get(juiceproto::headers::FILE_ENCODING)
            .and_then(|value| value.to_str().ok())
        {
            Some("gzip") => Self::Gzip,
            _ => Self::Identity,
        }
    }
}

type PushChannels = (
    mpsc::Sender<Result<Bytes, String>>,
    tokio::task::JoinHandle<Result<(), String>>,
);

/// The push reports errors through the join handle, so backpressure surfaces as
/// a send error.
pub fn spawn_upload_push(
    state: &Arc<AppState>,
    file_id: &str,
    filename: &str,
    mime_type: &str,
    host: Option<&str>,
    capability: &str,
    live_total: Option<u64>,
) -> PushChannels {
    let (tx, rx) =
        mpsc::channel::<Result<Bytes, String>>(crate::constants::STREAM_CHANNEL_CAPACITY);

    let state_push = Arc::clone(state);
    let push_id = file_id.to_string();
    let push_filename = filename.to_string();
    let push_mime = mime_type.to_string();
    let push_host = host.map(str::to_owned);
    let push_capability = capability.to_string();

    let push_handle = tokio::spawn(async move {
        crate::storage_client::push_file_streaming(
            &state_push,
            &push_id,
            &push_filename,
            &push_mime,
            rx,
            push_host,
            Some(&push_capability),
            live_total,
        )
        .await
    });
    (tx, push_handle)
}

#[expect(clippy::too_many_arguments, reason = "pipeline context threading")]
pub async fn stream_upload_to_juicehost(
    mut field: axum::extract::multipart::Field<'_>,
    state: &Arc<AppState>,
    file_id: &str,
    filename: &str,
    mime_type: &str,
    host: Option<&str>,
    max_size: i64,
    capability: &str,
    live_total: Option<u64>,
) -> Result<(i64, u64, std::time::Duration, std::time::Duration), AppError> {
    let (tx, push_handle) = spawn_upload_push(
        state, file_id, filename, mime_type, host, capability, live_total,
    );

    let read_start = std::time::Instant::now();
    let mut total_bytes: i64 = 0;
    let mut chunk_count: u64 = 0;
    let mut push_backpressure: std::time::Duration = std::time::Duration::default();

    let first_chunk = field
        .chunk()
        .await
        .map_err(|e| {
            tracing::warn!("stream upload chunk read error: {:?}", e);
            AppError::InvalidMultipart
        })?
        .unwrap_or_default();

    if !first_chunk.is_empty() {
        let level = state
            .jh_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or(crate::file_validation::ProtectionLevel::High, |c| {
                c.danger_level
            });
        if let Some(err) = crate::file_validation::blocked_file_error(
            crate::file_validation::validate_file(filename, &first_chunk, level),
        ) {
            return Err(err);
        }
    }

    total_bytes += first_chunk.len() as i64;
    if total_bytes > max_size {
        return Err(AppError::PayloadTooLarge);
    }
    chunk_count += 1;
    let send_start = std::time::Instant::now();
    if tx.send(Ok(first_chunk)).await.is_err() {
        return Err(AppError::TaskPanicked(
            "streaming push task panicked".into(),
        ));
    }
    push_backpressure += send_start.elapsed();

    while let Some(chunk) = field.chunk().await.map_err(|e| {
        tracing::warn!("stream upload chunk read error: {:?}", e);
        AppError::InvalidMultipart
    })? {
        total_bytes += chunk.len() as i64;
        if total_bytes > max_size {
            return Err(AppError::PayloadTooLarge);
        }
        chunk_count += 1;
        let send_start = std::time::Instant::now();
        if tx.send(Ok(chunk)).await.is_err() {
            break;
        }
        push_backpressure += send_start.elapsed();
    }
    drop(tx);
    let read_time = read_start.elapsed();

    let stream_start = std::time::Instant::now();
    push_handle
        .await
        .map_err(|_| AppError::TaskPanicked("streaming push task panicked".into()))?
        .map_err(AppError::from_juicehost_error)?;
    let push_wait = stream_start.elapsed();

    let read_bps = if read_time.as_secs_f64() > 0.0 {
        total_bytes as f64 / read_time.as_secs_f64()
    } else {
        0.0
    };
    tracing::debug!(
        "upload stream: id={} bytes={} chunks={} read={:?} ({:.2} MB/s) \
         backpressure={:?} push_wait={:?}",
        file_id,
        total_bytes,
        chunk_count,
        read_time,
        read_bps / crate::constants::BYTES_PER_MIB,
        push_backpressure,
        push_wait,
    );

    Ok((total_bytes, chunk_count, push_backpressure, push_wait))
}

/// Counts the wire bytes read from `stream` and yields one error once
/// `wire_cap` is exceeded, so a decoder never sees more input than allowed.
fn capped_wire_stream<S>(
    stream: S,
    wire_cap: i64,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>>
where
    S: futures::Stream<Item = Result<Bytes, std::io::Error>>,
{
    futures::stream::unfold(
        (Box::pin(stream), 0_i64),
        move |(mut stream, mut total)| async move {
            let item = stream.next().await?;
            match item {
                Ok(chunk) => {
                    total = total.saturating_add(chunk.len() as i64);
                    if total > wire_cap {
                        Some((
                            Err(std::io::Error::other("wire size limit exceeded")),
                            (stream, total),
                        ))
                    } else {
                        Some((Ok(chunk), (stream, total)))
                    }
                }
                Err(err) => Some((Err(err), (stream, total))),
            }
        },
    )
}

/// Forwards an uncompressed body, validating the sniffed prefix and stopping
/// at `cap` bytes. Mirrors the gzip path so both share one size accounting.
async fn pipe_identity_to_sender<S>(
    stream: S,
    tx: &mpsc::Sender<Result<Bytes, String>>,
    filename: &str,
    danger: crate::file_validation::ProtectionLevel,
    cap: i64,
) -> Result<i64, AppError>
where
    S: futures::Stream<Item = Result<Bytes, std::io::Error>>,
{
    let mut stream = Box::pin(stream);
    let mut sniff: Vec<u8> = Vec::new();
    let mut validated = false;
    let mut forwarded_any = false;
    let mut total: i64 = 0;
    while let Some(frame) = stream.next().await {
        let chunk = frame.map_err(|_| AppError::BadRequest("upload body stream error".into()))?;
        total = total.saturating_add(chunk.len() as i64);
        if total > cap {
            return Err(AppError::PayloadTooLarge);
        }
        if !validated {
            sniff.extend_from_slice(&chunk);
            if sniff.len() < crate::constants::FILE_SNIFF_PREFIX_LEN {
                continue;
            }
            validate_decoded_prefix(&sniff, filename, danger)?;
            if tx
                .send(Ok(Bytes::from(std::mem::take(&mut sniff))))
                .await
                .is_err()
            {
                return Err(AppError::TaskPanicked(
                    "streaming push task panicked".into(),
                ));
            }
            forwarded_any = true;
            validated = true;
        } else if tx.send(Ok(chunk)).await.is_err() {
            if forwarded_any {
                break;
            }
            return Err(AppError::TaskPanicked(
                "streaming push task panicked".into(),
            ));
        } else {
            forwarded_any = true;
        }
    }
    if !validated {
        validate_decoded_prefix(&sniff, filename, danger)?;
        if !sniff.is_empty() {
            tx.send(Ok(Bytes::from(sniff)))
                .await
                .map_err(|_| AppError::TaskPanicked("streaming push task panicked".into()))?;
        }
    }
    Ok(total)
}

/// Streams a request body into the push channel. `wire_cap` bounds what is
/// read from the client and `decoded_cap` bounds what storage receives, so a
/// gzip bomb is rejected before it can fill the channel. The first
/// `FILE_SNIFF_PREFIX_LEN` decoded bytes are validated like the multipart
/// paths. Returns the decoded byte count.
pub async fn pipe_body_to_sender<S>(
    stream: S,
    tx: &mpsc::Sender<Result<Bytes, String>>,
    filename: &str,
    danger: crate::file_validation::ProtectionLevel,
    encoding: BodyEncoding,
    wire_cap: i64,
    decoded_cap: i64,
) -> Result<i64, AppError>
where
    S: futures::Stream<Item = Result<Bytes, std::io::Error>>,
{
    match encoding {
        BodyEncoding::Gzip => {
            let wire = capped_wire_stream(stream, wire_cap);
            pipe_gunzip_to_sender(wire, tx, filename, danger, decoded_cap).await
        }
        BodyEncoding::Identity => {
            let cap = wire_cap.min(decoded_cap);
            pipe_identity_to_sender(stream, tx, filename, danger, cap).await
        }
    }
}

/// Caps the decoded size (zip-bomb defence); the first `FILE_SNIFF_PREFIX_LEN`
/// bytes are validated.
pub async fn pipe_gunzip_to_sender<S>(
    stream: S,
    tx: &mpsc::Sender<Result<Bytes, String>>,
    filename: &str,
    danger: crate::file_validation::ProtectionLevel,
    max_size: i64,
) -> Result<i64, AppError>
where
    S: futures::Stream<Item = Result<Bytes, std::io::Error>>,
{
    let decoder = GzipDecoder::new(BufReader::new(StreamReader::new(Box::pin(stream))));

    tokio::pin!(decoder);
    let mut buf = vec![0_u8; crate::constants::GZIP_READ_BUFFER_SIZE];
    let mut sniff: Vec<u8> = Vec::new();
    let mut validated = false;
    let mut forwarded_any = false;
    let mut decoded_total: i64 = 0;
    loop {
        let n = decoder
            .read(&mut buf)
            .await
            .map_err(|_| AppError::GzipDecodeFailed)?;
        if n == 0 {
            break;
        }
        decoded_total += n as i64;
        if decoded_total > max_size {
            return Err(AppError::PayloadTooLarge);
        }
        if !validated {
            sniff.extend_from_slice(&buf[..n]);
            if sniff.len() < crate::constants::FILE_SNIFF_PREFIX_LEN {
                continue;
            }
            validate_decoded_prefix(&sniff, filename, danger)?;
            if tx
                .send(Ok(Bytes::from(std::mem::take(&mut sniff))))
                .await
                .is_err()
            {
                return Err(AppError::TaskPanicked(
                    "streaming push task panicked".into(),
                ));
            }
            forwarded_any = true;
            validated = true;
        } else if tx
            .send(Ok(Bytes::copy_from_slice(&buf[..n])))
            .await
            .is_err()
        {
            if forwarded_any {
                break;
            }
            return Err(AppError::TaskPanicked(
                "streaming push task panicked".into(),
            ));
        } else {
            forwarded_any = true;
        }
    }
    if !validated {
        validate_decoded_prefix(&sniff, filename, danger)?;
        if !sniff.is_empty() {
            tx.send(Ok(Bytes::from(sniff)))
                .await
                .map_err(|_| AppError::TaskPanicked("streaming push task panicked".into()))?;
        }
    }
    Ok(decoded_total)
}

fn validate_decoded_prefix(
    data: &[u8],
    filename: &str,
    danger: crate::file_validation::ProtectionLevel,
) -> Result<(), AppError> {
    if let Some(err) = crate::file_validation::blocked_file_error(
        crate::file_validation::validate_file(filename, data, danger),
    ) {
        return Err(err);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "pipeline fns thread established context (state, ids, tokens); bundling params churns callers for no behavior gain"
)]
pub async fn stream_gzip_upload_to_juicehost(
    field: axum::extract::multipart::Field<'_>,
    state: &Arc<AppState>,
    file_id: &str,
    filename: &str,
    mime_type: &str,
    host: Option<&str>,
    max_size: i64,
    capability: &str,
    danger: crate::file_validation::ProtectionLevel,
    live_total: Option<u64>,
) -> Result<(i64, std::time::Duration, std::time::Duration), AppError> {
    let (tx, push_handle) = spawn_upload_push(
        state, file_id, filename, mime_type, host, capability, live_total,
    );

    let read_start = std::time::Instant::now();

    let chunk_stream = multipart_chunk_stream(field, max_size);

    let decode_result =
        pipe_gunzip_to_sender(Box::pin(chunk_stream), &tx, filename, danger, max_size).await;
    drop(tx);
    let read_time = read_start.elapsed();
    let total_bytes = decode_result?;

    let stream_start = std::time::Instant::now();
    push_handle
        .await
        .map_err(|_| AppError::TaskPanicked("streaming push task panicked".into()))?
        .map_err(AppError::from_juicehost_error)?;
    let push_wait = stream_start.elapsed();

    tracing::debug!(
        "upload stream (gzip): id={} bytes={} read={:?} push_wait={:?}",
        file_id,
        total_bytes,
        read_time,
        push_wait,
    );

    Ok((total_bytes, read_time, push_wait))
}

/// Raw-body variant: the whole request body is the file (no multipart
/// framing). `X-File-Encoding: gzip` is decoded on the fly while `max_size`
/// bounds the decoded bytes, so the declared part or file size stays the only
/// size the caller has to account for. Used by the ticket-authorized direct
/// part endpoints. Returns the decoded byte count.
#[expect(
    clippy::too_many_arguments,
    reason = "pipeline fns thread established context (state, ids, tokens); bundling params churns callers for no behavior gain"
)]
pub async fn stream_raw_upload_to_juicehost(
    body: axum::body::Body,
    headers: &axum::http::HeaderMap,
    state: &Arc<AppState>,
    file_id: &str,
    filename: &str,
    mime_type: &str,
    host: Option<&str>,
    max_size: i64,
    capability: &str,
    live_total: Option<u64>,
) -> Result<i64, AppError> {
    let encoding = BodyEncoding::from_headers(headers);
    let danger = state
        .jh_config
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map_or(crate::file_validation::ProtectionLevel::High, |c| {
            c.danger_level
        });

    let (tx, push_handle) = spawn_upload_push(
        state, file_id, filename, mime_type, host, capability, live_total,
    );

    let frames = body
        .into_data_stream()
        .map(|frame| frame.map_err(|e| std::io::Error::other(e.to_string())));
    // Gzip framing can add a little over the decoded size for incompressible
    // input; allow the upload overhead on the wire while the decoded cap stays
    // exactly the declared part/file size.
    let wire_cap = max_size.saturating_add(crate::constants::UPLOAD_SIZE_OVERHEAD_BYTES as i64);
    let decoded =
        pipe_body_to_sender(frames, &tx, filename, danger, encoding, wire_cap, max_size).await;
    drop(tx);

    // Await the push even on a decode error: its connection and upload slot
    // must be released before the handler returns.
    let pushed = push_handle
        .await
        .map_err(|_| AppError::TaskPanicked("streaming push task panicked".into()))?;
    match decoded {
        Ok(total) => {
            pushed.map_err(AppError::from_juicehost_error)?;
            Ok(total)
        }
        Err(err) => {
            let _ = pushed;
            Err(err)
        }
    }
}

/// Needs the final plaintext size for the encryption header, unknown until the
/// body ends.
#[expect(
    clippy::too_many_arguments,
    reason = "pipeline fns thread established context (state, ids, tokens); bundling params churns callers for no behavior gain"
)]
pub async fn stream_protected_upload_to_juicehost(
    mut field: axum::extract::multipart::Field<'_>,
    state: &Arc<AppState>,
    file_id: &str,
    filename: &str,
    mime_type: &str,
    host: Option<&str>,
    max_size: i64,
    capability: &str,
    dek: &crate::crypto_file::FileKey,
) -> Result<(i64, [u8; crate::crypto_file::HEADER_LEN]), AppError> {
    let first_chunk = field
        .chunk()
        .await
        .map_err(|e| {
            tracing::warn!("protected upload chunk read error: {:?}", e);
            AppError::InvalidMultipart
        })?
        .unwrap_or_default();

    if !first_chunk.is_empty() {
        let level = state
            .jh_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or(crate::file_validation::ProtectionLevel::High, |c| {
                c.danger_level
            });
        if let Some(err) = crate::file_validation::blocked_file_error(
            crate::file_validation::validate_file(filename, &first_chunk, level),
        ) {
            return Err(err);
        }
    }

    let (spool_tx, spool_handle) = crate::routes::upload::protected::spawn_spool_task(max_size);
    if spool_tx.send(Ok(first_chunk)).await.is_err() {
        return Err(AppError::TaskPanicked("spool task gone".into()));
    }
    while let Some(chunk) = field.chunk().await.map_err(|e| {
        tracing::warn!("protected upload chunk read error: {:?}", e);
        AppError::InvalidMultipart
    })? {
        if spool_tx.send(Ok(chunk)).await.is_err() {
            break;
        }
    }
    drop(spool_tx);
    let (spool_file, total) = spool_handle
        .await
        .map_err(|_| AppError::TaskPanicked("spool task panicked".into()))??;

    let header = crate::routes::upload::protected::push_encrypted_file(
        state,
        file_id,
        filename,
        mime_type,
        host,
        capability,
        spool_file.path(),
        total,
        dek,
    )
    .await?;
    let total_bytes =
        i64::try_from(total).map_err(|_| AppError::Internal("file too large".into()))?;
    Ok((total_bytes, header))
}

/// Bounds the compressed bytes before decompression, shared by both gzip paths.
fn multipart_chunk_stream(
    field: axum::extract::multipart::Field<'_>,
    wire_cap: i64,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + '_ {
    futures::stream::unfold((field, 0_i64), move |(mut f, mut total)| async move {
        match f.chunk().await {
            Ok(Some(chunk)) => {
                total += chunk.len() as i64;
                if total > wire_cap {
                    let err = std::io::Error::other("wire size limit exceeded");
                    return Some((Err(err), (f, total)));
                }
                Some((Ok(chunk), (f, total)))
            }
            Ok(None) => None,
            Err(e) => {
                let err = std::io::Error::other(e.body_text());
                Some((Err(err), (f, total)))
            }
        }
    })
}

/// The decoded prefix is validated before any ciphertext is produced.
#[expect(
    clippy::too_many_arguments,
    reason = "pipeline fns thread established context (state, ids, tokens); bundling params churns callers for no behavior gain"
)]
pub async fn stream_protected_gzip_upload_to_juicehost(
    field: axum::extract::multipart::Field<'_>,
    state: &Arc<AppState>,
    file_id: &str,
    filename: &str,
    mime_type: &str,
    host: Option<&str>,
    max_size: i64,
    capability: &str,
    danger: crate::file_validation::ProtectionLevel,
    dek: &crate::crypto_file::FileKey,
) -> Result<(i64, [u8; crate::crypto_file::HEADER_LEN]), AppError> {
    let (spool_tx, spool_handle) = crate::routes::upload::protected::spawn_spool_task(max_size);
    let chunk_stream = multipart_chunk_stream(field, max_size);

    pipe_gunzip_to_sender(
        Box::pin(chunk_stream),
        &spool_tx,
        filename,
        danger,
        max_size,
    )
    .await?;
    drop(spool_tx);
    let (spool_file, total) = spool_handle
        .await
        .map_err(|_| AppError::TaskPanicked("spool task panicked".into()))??;

    let header = crate::routes::upload::protected::push_encrypted_file(
        state,
        file_id,
        filename,
        mime_type,
        host,
        capability,
        spool_file.path(),
        total,
        dek,
    )
    .await?;
    let total_bytes =
        i64::try_from(total).map_err(|_| AppError::Internal("file too large".into()))?;
    Ok((total_bytes, header))
}

#[cfg(test)]
mod tests {
    use futures::stream;

    use super::*;

    fn gzip_wire(data: &[u8]) -> Vec<u8> {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn io_stream(chunks: Vec<Bytes>) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> {
        stream::iter(chunks.into_iter().map(Ok))
    }

    async fn drain(
        tx: mpsc::Sender<Result<Bytes, String>>,
        mut rx: mpsc::Receiver<Result<Bytes, String>>,
    ) -> Vec<u8> {
        drop(tx);
        let mut out = Vec::new();
        while let Some(item) = rx.recv().await {
            out.extend_from_slice(&item.unwrap());
        }
        out
    }

    #[tokio::test]
    async fn gunzip_roundtrip_multi_chunk() {
        let original = b"The quick brown fox jumps over the lazy dog. ".repeat(5000);
        let wire = gzip_wire(&original);

        let mut frames = Vec::new();
        let mut i = 0;
        while i < wire.len() {
            let end = (i + 7919).min(wire.len());
            frames.push(Bytes::copy_from_slice(&wire[i..end]));
            i = end;
        }
        let (tx, rx) = mpsc::channel(16);
        let total = pipe_gunzip_to_sender(
            io_stream(frames),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            100 * 1024 * 1024,
        )
        .await
        .unwrap();
        assert_eq!(total as usize, original.len());
        assert_eq!(drain(tx, rx).await, original);
    }

    #[tokio::test]
    async fn gunzip_rejects_zip_bomb() {
        let original = vec![0_u8; 4 * 1024 * 1024];
        let wire = gzip_wire(&original);
        assert!(wire.len() < 64 * 1024);
        let (tx, rx) = mpsc::channel(16);
        let err = pipe_gunzip_to_sender(
            io_stream(vec![Bytes::from(wire)]),
            &tx,
            "zeros.bin",
            crate::file_validation::ProtectionLevel::High,
            1024,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::PayloadTooLarge));
        drop(rx);
    }

    #[tokio::test]
    async fn gunzip_allows_exactly_the_decoded_cap() {
        let original = b"cap boundary ".repeat(1024);
        let wire = gzip_wire(&original);

        let (tx, rx) = mpsc::channel(16);
        let total = pipe_body_to_sender(
            io_stream(vec![Bytes::from(wire.clone())]),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            BodyEncoding::Gzip,
            1024 * 1024,
            original.len() as i64,
        )
        .await
        .unwrap();
        assert_eq!(total as usize, original.len());
        assert_eq!(drain(tx, rx).await, original);
    }

    #[tokio::test]
    async fn gunzip_rejects_one_byte_over_the_decoded_cap() {
        let original = b"cap boundary ".repeat(1024);
        let wire = gzip_wire(&original);
        let (tx, rx) = mpsc::channel(16);
        let err = pipe_body_to_sender(
            io_stream(vec![Bytes::from(wire)]),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            BodyEncoding::Gzip,
            1024 * 1024,
            original.len() as i64 - 1,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::PayloadTooLarge));
        drop(rx);
    }

    #[tokio::test]
    async fn gunzip_rejects_over_the_wire_cap() {
        let wire = gzip_wire(&vec![7_u8; 4096]);
        let wire_len = wire.len() as i64;
        let (tx, rx) = mpsc::channel(16);
        let err = pipe_body_to_sender(
            io_stream(vec![Bytes::from(wire)]),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            BodyEncoding::Gzip,
            wire_len - 1,
            1024 * 1024,
        )
        .await
        .unwrap_err();
        // The capped wire stream surfaces as a decoder read error.
        assert!(matches!(
            err,
            AppError::GzipDecodeFailed | AppError::PayloadTooLarge
        ));
        drop(rx);
    }

    #[tokio::test]
    async fn identity_respects_the_decoded_cap() {
        let data = Bytes::from_static(b"0123456789");
        let (tx, rx) = mpsc::channel(16);
        let total = pipe_body_to_sender(
            io_stream(vec![data.clone()]),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            BodyEncoding::Identity,
            10,
            10,
        )
        .await
        .unwrap();
        assert_eq!(total, 10);
        assert_eq!(drain(tx, rx).await, data);

        let (tx, rx) = mpsc::channel(16);
        let err = pipe_body_to_sender(
            io_stream(vec![data]),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            BodyEncoding::Identity,
            10,
            9,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::PayloadTooLarge));
        drop(rx);
    }

    #[test]
    fn encoding_comes_from_the_file_encoding_header() {
        use axum::http::{HeaderMap, HeaderName, HeaderValue};

        let mut headers = HeaderMap::new();
        assert_eq!(BodyEncoding::from_headers(&headers), BodyEncoding::Identity);
        headers.insert(
            HeaderName::from_static(juiceproto::headers::FILE_ENCODING),
            HeaderValue::from_static("gzip"),
        );
        assert_eq!(BodyEncoding::from_headers(&headers), BodyEncoding::Gzip);
        headers.insert(
            HeaderName::from_static(juiceproto::headers::FILE_ENCODING),
            HeaderValue::from_static("br"),
        );
        assert_eq!(BodyEncoding::from_headers(&headers), BodyEncoding::Identity);
    }

    #[tokio::test]
    async fn gunzip_rejects_corrupt_input() {
        let (tx, rx) = mpsc::channel(16);
        let err = pipe_gunzip_to_sender(
            io_stream(vec![Bytes::from_static(b"definitely not gzip")]),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            1024 * 1024,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::GzipDecodeFailed));
        drop(rx);
    }

    #[tokio::test]
    async fn gunzip_blocks_dangerous_type_before_forwarding() {
        let mut payload = b"MZ".to_vec();
        payload.extend_from_slice(&[0_u8; 2048]);
        let wire = gzip_wire(&payload);
        let (tx, rx) = mpsc::channel(16);
        let err = pipe_gunzip_to_sender(
            io_stream(vec![Bytes::from(wire)]),
            &tx,
            "evil.exe",
            crate::file_validation::ProtectionLevel::High,
            1024 * 1024,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::BlockedFileType(_)));
        drop(rx);
    }

    #[tokio::test]
    async fn gunzip_rejects_empty_input() {
        let (tx, rx) = mpsc::channel(16);
        let err = pipe_gunzip_to_sender(
            io_stream(vec![]),
            &tx,
            "notes.txt",
            crate::file_validation::ProtectionLevel::High,
            1024 * 1024,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::GzipDecodeFailed));
        drop(rx);
    }
}

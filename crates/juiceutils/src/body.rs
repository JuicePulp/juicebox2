//! Gzip request-body decoding shared by the upload paths.

use std::io;

use async_compression::tokio::bufread::GzipDecoder;
use axum::body::Body;
use bytes::Bytes;
use futures::{Stream, TryStreamExt as _};
use tokio::io::{AsyncReadExt as _, BufReader};
use tokio_util::io::{ReaderStream, StreamReader};

/// Read buffer for decoded chunks; also bounds how far one read can overshoot
/// the decoded cap.
pub const GZIP_READ_BUFFER_SIZE: usize = 128 * 1024;

/// Why a gzip body could not be decoded.
#[derive(Debug, thiserror::Error)]
pub enum GunzipError {
    #[error("gzip decompression failed")]
    Decode(#[source] io::Error),
    #[error("decoded body exceeds the size limit")]
    TooLarge,
}

/// Decodes a gzip-encoded axum body into a stream of decompressed chunks.
pub fn gunzip_stream(body: Body) -> impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static {
    let upstream = StreamReader::new(
        body.into_data_stream()
            .map_err(|error| io::Error::other(error.to_string())),
    );
    ReaderStream::new(GzipDecoder::new(BufReader::new(upstream)))
}

/// Decodes gzip frames from `stream`, failing with [`GunzipError::TooLarge`]
/// once the decoded size would exceed `decoded_cap`.
pub fn gunzip_capped<S>(
    stream: S,
    decoded_cap: usize,
) -> impl Stream<Item = Result<Bytes, GunzipError>>
where
    S: Stream<Item = Result<Bytes, io::Error>>,
{
    let decoder = Box::pin(GzipDecoder::new(BufReader::new(StreamReader::new(stream))));
    futures::stream::try_unfold(
        (decoder, vec![0_u8; GZIP_READ_BUFFER_SIZE], 0_usize),
        move |(mut decoder, mut buf, mut total)| async move {
            let n = decoder.read(&mut buf).await.map_err(GunzipError::Decode)?;
            if n == 0 {
                return Ok(None);
            }
            total = total.saturating_add(n);
            if total > decoded_cap {
                return Err(GunzipError::TooLarge);
            }
            Ok(Some((
                Bytes::copy_from_slice(&buf[..n]),
                (decoder, buf, total),
            )))
        },
    )
}

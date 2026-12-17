use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use futures::StreamExt;
use object_store::ObjectStoreExt;

use super::{
    ByteStream, FileData, FileMetadata, StorageBackend, StorageMetrics, TEMP_COUNTER,
    capability::{self, CapStore},
    common::{safe_extension, valid_component},
    freeze::{FreezeStore, ensure_not_frozen},
};
use crate::error::StorageError;

/// A reservation older than this was almost certainly left by a crashed
/// writer; the local backend uses the same abandonment window.
const RESERVATION_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// Deterministic fallback validator for S3-compatible stores that omit `ETag`.
/// It is derived only from immutable object metadata, so repeated reads of the
/// same object return the same quoted validator and `If-None-Match` can match.
fn etag_from_object_meta(meta: &object_store::ObjectMeta) -> String {
    if let Some(etag) = &meta.e_tag {
        return etag.clone();
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(meta.location.as_ref().as_bytes());
    hasher.update(meta.size.to_le_bytes());
    hasher.update(
        meta.last_modified
            .timestamp_nanos_opt()
            .unwrap_or(0)
            .to_le_bytes(),
    );
    if let Some(version) = &meta.version {
        hasher.update(version.as_bytes());
    }
    format!("\"{}\"", hex::encode(hasher.finalize()))
}

pub struct S3Backend {
    client: Arc<dyn object_store::ObjectStore>,
}

impl S3Backend {
    /// Builds the client; a plain `http://` endpoint is rejected unless explicitly allowed.
    pub fn new(
        bucket: &str,
        region: &str,
        endpoint: Option<&str>,
        access_key: &str,
        secret_key: &str,
        allow_http: bool,
    ) -> Result<Self, StorageError> {
        let mut builder = object_store::aws::AmazonS3Builder::new()
            .with_bucket_name(bucket)
            .with_region(region)
            .with_access_key_id(access_key)
            .with_secret_access_key(secret_key)
            .with_copy_if_not_exists(object_store::aws::S3CopyIfNotExists::Multipart);

        if let Some(ep) = endpoint {
            if ep.starts_with("http://") && !allow_http {
                return Err(StorageError::Io(
                    "S3_ENDPOINT uses HTTP; set S3_ALLOW_HTTP=true to allow it".into(),
                ));
            }
            builder = builder.with_endpoint(ep);
            builder = builder.with_allow_http(allow_http);
        }

        let client = builder.build()?;

        Ok(Self {
            client: Arc::new(client),
        })
    }

    pub(crate) fn object_key(id: &str, ext: &str) -> object_store::path::Path {
        object_store::path::Path::from(format!("files/{id}.{ext}"))
    }

    /// Returns the first object under `files/{id}.`; duplicate extensions must
    /// be prevented by reservations.
    async fn find_object(&self, id: &str) -> Result<object_store::ObjectMeta, StorageError> {
        use futures::StreamExt;

        let prefix = object_store::path::Path::from(format!("files/{id}."));
        let mut list = self.client.list(Some(&prefix));
        list.next()
            .await
            .ok_or(StorageError::NotFound)?
            .map_err(|e| StorageError::Io(format!("S3 list failed: {e}")))
    }

    fn temp_key(id: &str, ext: &str) -> object_store::path::Path {
        object_store::path::Path::from(format!(
            "files/.{}.{}.{}.{}.tmp",
            id,
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed),
            ext
        ))
    }

    fn reservation_key(id: &str) -> object_store::path::Path {
        object_store::path::Path::from(format!("files/.reservations/{id}"))
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    /// Deletes ID reservations older than [`RESERVATION_TTL`] whose target was
    /// never published. Safe to run periodically: the ID is only reusable once
    /// the target has been confirmed absent.
    pub async fn sweep_stale_reservations(&self) -> Result<u64, StorageError> {
        let prefix = object_store::path::Path::from("files/.reservations/");
        let cutoff = Self::now_secs().saturating_sub(RESERVATION_TTL.as_secs());
        let mut list = self.client.list(Some(&prefix));
        let mut removed = 0u64;
        while let Some(obj) = list.next().await {
            let obj =
                obj.map_err(|e| StorageError::Io(format!("S3 reservation list failed: {e}")))?;
            let Ok(data) = self.client.get(&obj.location).await else {
                continue;
            };
            let Ok(bytes) = data.bytes().await else {
                continue;
            };
            let Some(raw) = bytes.get(..8) else { continue };
            let created = u64::from_le_bytes(
                raw.try_into()
                    .expect("slice of exactly eight bytes is a u64 array"),
            );
            if created > cutoff {
                continue;
            }
            let Some(id) = obj.location.as_ref().rsplit('/').next() else {
                continue;
            };
            if !valid_component(id) {
                continue;
            }
            // A writer that finished after the timestamp was written may have
            // published the object; never free an ID that is actually in use.
            if !matches!(self.stat(id).await, Err(StorageError::NotFound)) {
                continue;
            }
            match self.client.delete(&obj.location).await {
                Ok(()) => removed += 1,
                Err(e) => tracing::warn!(
                    "failed to remove stale S3 reservation {}: {e}",
                    obj.location
                ),
            }
        }
        Ok(removed)
    }

    fn capability_key(id: &str) -> object_store::path::Path {
        object_store::path::Path::from(format!("files/.capabilities/{id}"))
    }

    fn freeze_key(id: &str) -> object_store::path::Path {
        object_store::path::Path::from(format!("files/.frozen/{id}"))
    }

    async fn frozen_marker_exists(&self, id: &str) -> Result<bool, StorageError> {
        if !valid_component(id) {
            return Ok(false);
        }
        match self.client.head(&Self::freeze_key(id)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(StorageError::Io(format!("freeze check failed: {e}"))),
        }
    }
}

#[async_trait::async_trait]
impl FreezeStore for S3Backend {
    async fn freeze(&self, id: &str, capability: Option<&str>) -> Result<bool, StorageError> {
        if !valid_component(id) {
            return Err(StorageError::Io("invalid logical ID".into()));
        }
        self.find_object(id).await?;
        if let Some(capability) = capability {
            capability::verify(self, id, capability).await?;
        }
        self.client
            .put(
                &Self::freeze_key(id),
                object_store::PutPayload::from(Bytes::new()),
            )
            .await
            .map(|_| true)
            .map_err(Into::into)
    }

    async fn unfreeze(&self, id: &str, capability: Option<&str>) -> Result<bool, StorageError> {
        if !valid_component(id) {
            return Err(StorageError::Io("invalid logical ID".into()));
        }
        self.find_object(id).await?;
        if let Some(capability) = capability {
            capability::verify(self, id, capability).await?;
        }
        let _ = self.client.delete(&Self::freeze_key(id)).await;
        Ok(true)
    }

    async fn is_frozen(&self, id: &str) -> Result<bool, StorageError> {
        self.frozen_marker_exists(id).await
    }
}

#[async_trait::async_trait]
impl CapStore for S3Backend {
    async fn cap_write(&self, id: &str, hash: &str) -> Result<(), StorageError> {
        self.client
            .put_opts(
                &Self::capability_key(id),
                object_store::PutPayload::from(Bytes::from(hash.to_string())),
                object_store::PutOptions {
                    mode: object_store::PutMode::Create,
                    ..Default::default()
                },
            )
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    async fn cap_read(&self, id: &str) -> Result<String, StorageError> {
        // Any failure is `Forbidden`; never distinguish missing from unreadable.
        let data = self
            .client
            .get(&Self::capability_key(id))
            .await
            .map_err(|_| StorageError::Forbidden)?
            .bytes()
            .await
            .map_err(|_| StorageError::Forbidden)?;
        // Invalid UTF-8 cannot match a hex digest; degrade to empty.
        Ok(std::str::from_utf8(&data).unwrap_or_default().to_string())
    }

    async fn cap_delete(&self, id: &str) {
        let _ = self.client.delete(&Self::capability_key(id)).await;
    }
}

impl S3Backend {
    async fn reserve_id(&self, id: &str) -> Result<object_store::path::Path, StorageError> {
        if !valid_component(id) {
            return Err(StorageError::Io("invalid logical ID".into()));
        }
        let reservation = Self::reservation_key(id);
        // Create mode makes the claim atomic; a second writer gets a precondition
        // failure. The timestamp lets the periodic sweep reclaim this ID if we
        // crash before releasing it.
        let payload = Bytes::from(Self::now_secs().to_le_bytes().to_vec());
        self.client
            .put_opts(
                &reservation,
                object_store::PutPayload::from(payload),
                object_store::PutOptions {
                    mode: object_store::PutMode::Create,
                    ..Default::default()
                },
            )
            .await?;
        match self.stat(id).await {
            Ok(_) => {
                let _ = self.client.delete(&reservation).await;
                return Err(StorageError::Conflict);
            }
            Err(StorageError::NotFound) => {}
            Err(error) => {
                let _ = self.client.delete(&reservation).await;
                return Err(error);
            }
        }
        Ok(reservation)
    }

    /// Best-effort release; a leaked reservation blocks the ID until cleaned
    /// up.
    async fn release_id(&self, reservation: &object_store::path::Path) {
        if let Err(e) = self.client.delete(reservation).await {
            tracing::warn!("failed to release S3 ID reservation {reservation}: {e}");
        }
    }

    async fn write_bytes(&self, id: &str, filename: &str, data: Bytes) -> Result<(), StorageError> {
        let ext = safe_extension(filename);
        let path = Self::object_key(id, &ext);
        let reservation = self.reserve_id(id).await?;

        let payload = object_store::PutPayload::from(data);

        let result = self
            .client
            .put_opts(
                &path,
                payload,
                object_store::PutOptions {
                    mode: object_store::PutMode::Create,
                    ..Default::default()
                },
            )
            .await;
        self.release_id(&reservation).await;
        result.map(|_| ()).map_err(Into::into)
    }

    /// Copies then deletes; a failed delete rolls back the copy so the rename
    /// is all or nothing.
    async fn rename_object(&self, old_id: &str, new_id: &str) -> Result<(), StorageError> {
        let meta = self.stat(old_id).await?;
        let source = Self::object_key(old_id, &meta.extension);
        let target = Self::object_key(new_id, &meta.extension);
        let reservation = self.reserve_id(new_id).await?;
        if let Err(error) = self.client.copy_if_not_exists(&source, &target).await {
            self.release_id(&reservation).await;
            return Err(error.into());
        }

        if let Err(e) = self.delete(old_id, None).await {
            let _ = self.client.delete(&target).await;
            self.release_id(&reservation).await;
            return Err(e);
        }
        self.release_id(&reservation).await;
        Ok(())
    }

    async fn write_stream(
        &self,
        id: &str,
        filename: &str,
        mut data: ByteStream,
    ) -> Result<u64, StorageError> {
        let ext = safe_extension(filename);
        let path = Self::object_key(id, &ext);
        // `reserve_id` atomically claims the ID and confirms that no object
        // exists under it; every writer of `files/{id}.*` must hold this
        // reservation. Uploading straight to the final key therefore keeps the
        // no-overwrite guarantee without the temp object and its extra full
        // server-side copy.
        let reservation = self.reserve_id(id).await?;
        let upload = self
            .client
            .put_multipart(&path)
            .await
            .map_err(|e| StorageError::Io(format!("S3 multipart init failed: {e}")));
        let upload = match upload {
            Ok(upload) => upload,
            Err(error) => {
                self.release_id(&reservation).await;
                return Err(error);
            }
        };
        let mut writer = object_store::WriteMultipart::new(upload);
        let mut total = 0u64;
        while let Some(chunk) = data.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    let _ = writer.abort().await;
                    self.release_id(&reservation).await;
                    return Err(e);
                }
            };
            total = total.saturating_add(chunk.len() as u64);
            writer.put(chunk);
            if let Err(e) = writer.wait_for_capacity(4).await {
                let _ = writer.abort().await;
                self.release_id(&reservation).await;
                return Err(StorageError::Io(format!("S3 upload failed: {e}")));
            }
        }
        if let Err(e) = writer.finish().await {
            // `finish` aborts the multipart upload when completion fails, but
            // the failure can be ambiguous (for example a timeout after S3
            // committed the complete). The reservation guarantees nobody else
            // wrote this ID, so an object that now exists can only be this
            // upload: report success. Otherwise release the ID for a retry.
            match self.stat(id).await {
                Ok(_) => {
                    self.release_id(&reservation).await;
                    return Ok(total);
                }
                Err(StorageError::NotFound) => {
                    self.release_id(&reservation).await;
                    return Err(StorageError::Io(format!("S3 upload failed: {e}")));
                }
                Err(stat_error) => {
                    // Indeterminate: keep the reservation so a retry cannot
                    // clobber a possibly published object. The TTL sweep
                    // reclaims it when the ID is really empty.
                    tracing::warn!(
                        "S3 upload for {id} failed ({e}) and its state could not be confirmed ({stat_error}); keeping reservation"
                    );
                    return Err(StorageError::Io(format!("S3 upload failed: {e}")));
                }
            }
        }
        self.release_id(&reservation).await;
        Ok(total)
    }

    async fn concat_objects(
        &self,
        target_id: &str,
        filename: &str,
        part_ids: &[&str],
    ) -> Result<(), StorageError> {
        use futures::StreamExt;

        let ext = safe_extension(filename);
        let reservation = self.reserve_id(target_id).await?;
        let target_path = Self::object_key(target_id, &ext);
        let temp_path = Self::temp_key(target_id, &ext);
        let upload = match self.client.put_multipart(&temp_path).await {
            Ok(upload) => upload,
            Err(e) => {
                self.release_id(&reservation).await;
                return Err(StorageError::Io(format!("S3 multipart init failed: {e}")));
            }
        };
        let mut writer = object_store::WriteMultipart::new(upload);
        let upload_result = async {
            // `object_store` 0.14 does not expose UploadPartCopy (its
            // `MultipartUpload::put_part` only accepts a payload), so a true
            // server-side multipart copy would require hand-rolled SigV4
            // requests. Instead, resolve every part up front and then overlap
            // the GETs; `buffered` preserves the order concatenation depends
            // on.
            let mut part_locations = Vec::with_capacity(part_ids.len());
            for part_id in part_ids {
                let prefix = object_store::path::Path::from(format!("files/{part_id}."));
                let mut list = self.client.list(Some(&prefix));
                let obj = list
                    .next()
                    .await
                    .ok_or(StorageError::NotFound)?
                    .map_err(|e| StorageError::Io(format!("S3 list failed for {part_id}: {e}")))?;
                ensure_not_frozen(self, part_id).await?;
                part_locations.push((part_id.to_string(), obj.location));
            }

            const PART_LOOKAHEAD: usize = 4;
            let client = Arc::clone(&self.client);
            let mut parts = futures::stream::iter(part_locations)
                .map(|(part_id, location)| {
                    let client = Arc::clone(&client);
                    async move {
                        let get_result = client.get(&location).await.map_err(|e| {
                            StorageError::Io(format!("S3 get failed for {part_id}: {e}"))
                        })?;
                        Ok::<_, StorageError>((part_id, get_result.into_stream()))
                    }
                })
                .buffered(PART_LOOKAHEAD);

            while let Some(part) = parts.next().await {
                let (part_id, mut stream) = part?;
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|e| {
                        StorageError::Io(format!("S3 read failed for {part_id}: {e}"))
                    })?;
                    writer.put(chunk);
                    writer
                        .wait_for_capacity(4)
                        .await
                        .map_err(|e| StorageError::Io(format!("S3 concat upload failed: {e}")))?;
                }
            }
            Ok::<(), StorageError>(())
        }
        .await;
        if let Err(error) = upload_result {
            let _ = writer.abort().await;
            self.release_id(&reservation).await;
            return Err(error);
        }
        if let Err(e) = writer.finish().await {
            if let Err(delete_error) = self.client.delete(&temp_path).await {
                tracing::warn!(
                    "failed to remove S3 temp object {} after concat failure: {}",
                    temp_path,
                    delete_error
                );
            }
            self.release_id(&reservation).await;
            return Err(StorageError::Io(format!("S3 concat upload failed: {e}")));
        }
        if let Err(error) = self
            .client
            .copy_if_not_exists(&temp_path, &target_path)
            .await
        {
            let _ = self.client.delete(&temp_path).await;
            self.release_id(&reservation).await;
            return Err(error.into());
        }
        let _ = self.client.delete(&temp_path).await;
        self.release_id(&reservation).await;

        for part_id in part_ids {
            if let Err(e) = self.delete(part_id, None).await {
                tracing::warn!("concat: failed to delete part {part_id}: {e}");
            }
        }

        Ok(())
    }
}

#[async_trait::async_trait]
impl StorageBackend for S3Backend {
    async fn put(
        &self,
        id: &str,
        filename: &str,
        data: Bytes,
        capability: Option<&str>,
    ) -> Result<(), StorageError> {
        capability::run_minted(self, id, capability, || async {
            self.write_bytes(id, filename, data).await
        })
        .await
    }

    async fn put_stream(
        &self,
        id: &str,
        filename: &str,
        data: ByteStream,
        capability: Option<&str>,
    ) -> Result<u64, StorageError> {
        capability::run_minted(self, id, capability, || async {
            self.write_stream(id, filename, data).await
        })
        .await
    }

    async fn get(&self, id: &str) -> Result<FileData, StorageError> {
        use futures::StreamExt;

        let prefix = object_store::path::Path::from(format!("files/{id}."));
        let mut list = self.client.list(Some(&prefix));

        let obj = list
            .next()
            .await
            .ok_or(StorageError::NotFound)?
            .map_err(|e| StorageError::Io(format!("S3 list failed: {e}")))?;
        ensure_not_frozen(self, id).await?;

        let get_result = self
            .client
            .get(&obj.location)
            .await
            .map_err(|e| StorageError::Io(format!("S3 get failed: {e}")))?;

        let etag = etag_from_object_meta(&get_result.meta);
        let size = get_result.meta.size;

        let data = get_result
            .bytes()
            .await
            .map_err(|e| StorageError::Io(format!("S3 read failed: {e}")))?;

        let key_str = obj.location.as_ref();
        let ext = key_str.rsplit('.').next().unwrap_or("bin").to_string();

        Ok(FileData {
            data,
            meta: FileMetadata {
                size,
                etag,
                extension: ext,
            },
        })
    }

    async fn delete(&self, id: &str, capability: Option<&str>) -> Result<bool, StorageError> {
        use futures::StreamExt;

        let prefix = object_store::path::Path::from(format!("files/{id}."));
        let mut list = self.client.list(Some(&prefix));

        let head = list.next().await;
        if head.is_none() {
            return Ok(false);
        }
        if let Some(capability) = capability {
            capability::verify(self, id, capability).await?;
        }
        ensure_not_frozen(self, id).await?;
        let obj: object_store::ObjectMeta = match head {
            Some(Ok(obj)) => obj,
            _ => return Ok(false),
        };

        self.client
            .delete(&obj.location)
            .await
            .map_err(|e| StorageError::Io(format!("S3 delete failed: {e}")))?;

        capability::remove(self, id).await;
        Ok(true)
    }

    async fn rename(
        &self,
        old_id: &str,
        new_id: &str,
        capability: Option<&str>,
    ) -> Result<(), StorageError> {
        if let Some(capability) = capability {
            capability::verify(self, old_id, capability).await?;
        }
        self.stat(old_id).await?;
        ensure_not_frozen(self, old_id).await?;
        capability::run_minted(self, new_id, capability, || async {
            self.rename_object(old_id, new_id).await
        })
        .await
    }

    async fn stat(&self, id: &str) -> Result<FileMetadata, StorageError> {
        let obj = self.find_object(id).await?;
        ensure_not_frozen(self, id).await?;

        let key_str = obj.location.as_ref();
        let ext = key_str.rsplit('.').next().unwrap_or("bin").to_string();
        let etag = etag_from_object_meta(&obj);

        Ok(FileMetadata {
            size: obj.size as u64,
            etag,
            extension: ext,
        })
    }

    async fn get_range_stream(
        &self,
        id: &str,
        start: u64,
        end: u64,
    ) -> Result<ByteStream, StorageError> {
        use futures::StreamExt;

        let obj = self.find_object(id).await?;
        ensure_not_frozen(self, id).await?;

        let result = self
            .client
            .get_opts(
                &obj.location,
                object_store::GetOptions {
                    range: Some(object_store::GetRange::Bounded(start..end + 1)),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| StorageError::Io(format!("S3 range get failed: {e}")))?;
        let stream = result.into_stream().map(|result| {
            result.map_err(|e| StorageError::Io(format!("S3 range read failed: {e}")))
        });
        Ok(Box::pin(stream))
    }

    async fn get_stream(&self, id: &str) -> Result<ByteStream, StorageError> {
        let obj = self.find_object(id).await?;
        ensure_not_frozen(self, id).await?;
        let stream = self
            .client
            .get(&obj.location)
            .await
            .map_err(|e| StorageError::Io(format!("S3 get failed: {e}")))?
            .into_stream()
            .map(|result| result.map_err(|e| StorageError::Io(format!("S3 read failed: {e}"))));
        Ok(Box::pin(stream))
    }

    fn storage_metrics(&self, min_free_bytes: u64) -> StorageMetrics {
        StorageMetrics {
            total_bytes: 0,
            used_bytes: 0,
            free_bytes: u64::MAX,
            min_free_bytes,
            out_of_space: false,
        }
    }

    async fn concat(
        &self,
        target_id: &str,
        filename: &str,
        part_ids: &[&str],
        capability: Option<&str>,
    ) -> Result<(), StorageError> {
        if let Some(capability) = capability {
            for part_id in part_ids {
                capability::verify(self, part_id, capability).await?;
            }
        }
        capability::run_minted(self, target_id, capability, || async {
            self.concat_objects(target_id, filename, part_ids).await
        })
        .await
    }
}

/// Precondition and already-exists failures map to `Conflict`; everything else
/// is `Io`.
impl From<object_store::Error> for StorageError {
    fn from(error: object_store::Error) -> Self {
        match error {
            object_store::Error::AlreadyExists { .. }
            | object_store::Error::Precondition { .. } => Self::Conflict,
            error => Self::Io(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::{StreamExt, stream::BoxStream};
    use object_store::{ObjectStore, memory::InMemory, path::Path};

    use super::*;

    /// `InMemory` matches list prefixes per path segment, while S3 (and the
    /// backend's `files/{id}.` lookups) match raw string prefixes. Delegate
    /// everything and only reinterpret `list`.
    #[derive(Debug)]
    struct StringPrefixStore(InMemory);

    impl std::fmt::Display for StringPrefixStore {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "string-prefix({})", self.0)
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for StringPrefixStore {
        async fn put_opts(
            &self,
            location: &Path,
            payload: object_store::PutPayload,
            opts: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            self.0.put_opts(location, payload, opts).await
        }

        async fn put_multipart_opts(
            &self,
            location: &Path,
            opts: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            self.0.put_multipart_opts(location, opts).await
        }

        async fn get_opts(
            &self,
            location: &Path,
            options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            self.0.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: BoxStream<'static, object_store::Result<Path>>,
        ) -> BoxStream<'static, object_store::Result<Path>> {
            self.0.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&Path>,
        ) -> BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
            let prefix = prefix.cloned();
            self.0
                .list(None)
                .filter(move |item| {
                    let keep = match (item, prefix.as_ref()) {
                        (Ok(meta), Some(prefix)) => {
                            meta.location.as_ref().starts_with(prefix.as_ref())
                        }
                        _ => true,
                    };
                    futures::future::ready(keep)
                })
                .boxed()
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.0.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &Path,
            to: &Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.0.copy_opts(from, to, options).await
        }
    }

    fn memory_backend() -> S3Backend {
        S3Backend {
            client: Arc::new(StringPrefixStore(InMemory::new())),
        }
    }

    async fn keys_under(backend: &S3Backend, prefix: &str) -> Vec<String> {
        let prefix = Path::from(prefix);
        let mut list = backend.client.list(Some(&prefix));
        let mut keys = Vec::new();
        while let Some(item) = list.next().await {
            keys.push(item.unwrap().location.to_string());
        }
        keys.sort();
        keys
    }

    #[tokio::test]
    async fn concat_preserves_part_order() {
        let backend = memory_backend();
        let ids = ["c0", "c1", "c2", "c3", "c4"];
        let mut expected = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            // Different sizes exercise offset-independent GET lookahead.
            let len = i * 4096 + 1;
            let data: Vec<u8> = (0..len).map(|b| ((i * 7 + b) % 251) as u8).collect();
            expected.extend_from_slice(&data);
            backend
                .put(id, "p.bin", Bytes::from(data), None)
                .await
                .unwrap();
        }

        backend
            .concat("merged", "merged.bin", &ids, None)
            .await
            .unwrap();

        assert_eq!(
            backend.get("merged").await.unwrap().data.as_ref(),
            expected
        );
        // Parts and the concat temp object are gone; only the target remains.
        assert_eq!(keys_under(&backend, "files").await, ["files/merged.bin"]);
    }

    #[tokio::test]
    async fn write_stream_publishes_the_final_key_directly() {
        let backend = memory_backend();
        let stream = futures::stream::iter([
            Ok(Bytes::from_static(b"abc")),
            Ok(Bytes::from_static(b"def")),
        ]);
        let written = backend
            .put_stream("w1", "f.bin", Box::pin(stream), None)
            .await
            .unwrap();
        assert_eq!(written, 6);
        assert_eq!(backend.get("w1").await.unwrap().data.as_ref(), b"abcdef");
        // No temp object and no leaked reservation.
        assert_eq!(keys_under(&backend, "files").await, ["files/w1.bin"]);
    }

    #[tokio::test]
    async fn write_stream_does_not_overwrite_an_existing_id() {
        let backend = memory_backend();
        backend
            .put("w2", "f.bin", Bytes::from_static(b"first"), None)
            .await
            .unwrap();
        let stream = futures::stream::once(async { Ok(Bytes::from_static(b"second")) });
        assert!(matches!(
            backend
                .put_stream("w2", "f.bin", Box::pin(stream), None)
                .await,
            Err(StorageError::Conflict)
        ));
        assert_eq!(backend.get("w2").await.unwrap().data.as_ref(), b"first");
    }
}

use std::sync::Arc;

use super::common::extract_extension;
use crate::storage::*;

#[test]
fn extract_extension_with_ext() {
    assert_eq!(extract_extension("test.png"), "png");
}

#[test]
fn extract_extension_no_ext() {
    assert_eq!(extract_extension("noext"), "bin");
}

#[test]
fn extract_extension_double_ext() {
    assert_eq!(extract_extension("file.tar.gz"), "gz");
}

#[test]
fn guess_mime_txt() {
    let mime = guess_mime("txt");
    assert!(mime.starts_with("text/plain"));
    assert!(mime.contains("charset=utf-8"));
}

#[test]
fn guess_mime_html() {
    let mime = guess_mime("html");
    assert!(mime.starts_with("text/html"));
}

#[test]
fn guess_mime_png() {
    assert_eq!(guess_mime("png"), "image/png");
}

#[test]
fn guess_mime_no_ext() {
    assert_eq!(guess_mime("bin"), "application/octet-stream");
}

#[test]
fn s3_object_key() {
    let key = S3Backend::object_key("abc123", "png");
    assert_eq!(key.as_ref(), "files/abc123.png");
}

async fn setup_local_backend() -> (tempfile::TempDir, LocalBackend) {
    let dir = tempfile::tempdir().unwrap();
    let backend = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    (dir, backend)
}

#[tokio::test]
async fn local_put_and_get() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("file1", "test.txt", Bytes::from("hello"), None)
        .await
        .unwrap();
    let data = backend.get("file1").await.unwrap();
    assert_eq!(data.data.as_ref(), b"hello");
    assert_eq!(data.meta.extension, "txt");
}

#[tokio::test]
async fn local_put_does_not_overwrite_existing_file() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("file1", "test.txt", Bytes::from("first"), None)
        .await
        .unwrap();
    assert!(matches!(
        backend
            .put("file1", "test.txt", Bytes::from("second"), None)
            .await,
        Err(StorageError::Conflict)
    ));
    assert_eq!(backend.get("file1").await.unwrap().data.as_ref(), b"first");
}

#[tokio::test]
async fn local_logical_id_is_unique_across_extensions() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("same", "first.txt", Bytes::from_static(b"first"), None)
        .await
        .unwrap();
    assert!(matches!(
        backend
            .put("same", "second.png", Bytes::from_static(b"second"), None)
            .await,
        Err(StorageError::Conflict)
    ));
    assert_eq!(backend.stat("same").await.unwrap().extension, "txt");
}

#[tokio::test]
async fn local_logical_id_reservation_is_atomic_across_extensions() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(LocalBackend::new(dir.path().to_path_buf(), 0).unwrap());
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let mut tasks = Vec::new();
    for filename in ["first.txt", "second.png"] {
        let backend = Arc::clone(&backend);
        let barrier = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            backend
                .put("raced", filename, Bytes::from_static(b"data"), None)
                .await
        }));
    }
    barrier.wait().await;
    let results = futures::future::join_all(tasks).await;
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Ok(Ok(()))))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Ok(Err(StorageError::Conflict))))
            .count(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn local_cache_rejects_symlink_entries() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    symlink(outside.path(), dir.path().join("linked.txt")).unwrap();
    let backend = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    assert!(backend.init_cache().await.is_err());
}

#[tokio::test]
async fn local_stream_failure_removes_partial_file() {
    let (dir, backend) = setup_local_backend().await;
    let stream = futures::stream::iter([
        Ok(Bytes::from_static(b"partial")),
        Err(StorageError::Io("request failed".into())),
    ]);
    assert!(
        backend
            .put_stream("broken", "file.txt", Box::pin(stream), None)
            .await
            .is_err()
    );
    assert!(backend.stat("broken").await.is_err());
    let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert!(entries.is_empty());
}

#[tokio::test]
async fn local_stream_does_not_overwrite_existing_file() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("file1", "test.txt", Bytes::from("first"), None)
        .await
        .unwrap();
    let stream = futures::stream::once(async { Ok(Bytes::from_static(b"second")) });
    assert!(matches!(
        backend
            .put_stream("file1", "test.txt", Box::pin(stream), None)
            .await,
        Err(StorageError::Conflict)
    ));
    assert_eq!(backend.get("file1").await.unwrap().data.as_ref(), b"first");
}

#[tokio::test]
async fn local_delete() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("d1", "f.bin", Bytes::from("data"), None)
        .await
        .unwrap();
    let deleted = backend.delete("d1", None).await.unwrap();
    assert!(deleted);
    assert!(backend.get("d1").await.is_err());
}

#[tokio::test]
async fn local_delete_not_found() {
    let (_dir, backend) = setup_local_backend().await;
    let deleted = backend.delete("nonexistent", None).await.unwrap();
    assert!(!deleted);
}

#[tokio::test]
async fn local_rename() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("old", "f.txt", Bytes::from("content"), None)
        .await
        .unwrap();
    backend.rename("old", "new", None).await.unwrap();
    assert!(backend.get("old").await.is_err());
    let data = backend.get("new").await.unwrap();
    assert_eq!(data.data.as_ref(), b"content");
}

#[tokio::test]
async fn local_rename_not_found() {
    let (_dir, backend) = setup_local_backend().await;
    let result = backend.rename("missing", "new", None).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn local_get_not_found() {
    let (_dir, backend) = setup_local_backend().await;
    let result = backend.get("nope").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn local_get_range_stream_rejects_inverted_range() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("range", "f.txt", Bytes::from_static(b"0123456789"), None)
        .await
        .unwrap();
    // start > end previously reached `end - start + 1` and underflowed.
    assert!(backend.get_range_stream("range", 7, 3).await.is_err());
    // start == size is out of bounds too.
    assert!(backend.get_range_stream("range", 10, 10).await.is_err());
    assert!(backend.get_range_stream("range", 0, 9).await.is_ok());
}

#[tokio::test]
async fn local_concat() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("p1", "a.txt", Bytes::from("hello"), None)
        .await
        .unwrap();
    backend
        .put("p2", "b.txt", Bytes::from(" world"), None)
        .await
        .unwrap();
    backend
        .concat("merged", "merged.txt", &["p1", "p2"], None)
        .await
        .unwrap();
    let data = backend.get("merged").await.unwrap();
    assert_eq!(data.data.as_ref(), b"hello world");
    assert!(backend.get("p1").await.is_err());
    assert!(backend.get("p2").await.is_err());
}

#[tokio::test]
async fn local_concat_many_parts_preserves_order_and_offsets() {
    let (_dir, backend) = setup_local_backend().await;
    let mut expected = Vec::new();
    let part_ids: Vec<String> = (0..8).map(|i| format!("mp{i}")).collect();
    for (i, id) in part_ids.iter().enumerate() {
        // Vary sizes, including empty and odd-sized parts, so every part lands
        // at a non-trivial offset.
        let len = match i {
            0 => 0,
            3 => 1,
            _ => 64 * 1024 + i,
        };
        let data: Vec<u8> = (0..len).map(|b| ((i * 31 + b) % 251) as u8).collect();
        expected.extend_from_slice(&data);
        backend
            .put(id, "p.bin", Bytes::from(data), None)
            .await
            .unwrap();
    }
    let parts: Vec<&str> = part_ids.iter().map(String::as_str).collect();
    backend
        .concat("merged", "merged.bin", &parts, None)
        .await
        .unwrap();

    let data = backend.get("merged").await.unwrap();
    assert_eq!(data.data.as_ref(), expected.as_slice());
    for id in &part_ids {
        assert!(matches!(
            backend.stat(id).await,
            Err(StorageError::NotFound)
        ));
    }
}

#[tokio::test]
async fn local_concat_failure_leaves_target_absent_and_parts_intact() {
    let (dir, backend) = setup_local_backend().await;
    backend
        .put("ok1", "a.bin", Bytes::from_static(b"hello"), None)
        .await
        .unwrap();
    backend
        .put("frozen", "b.bin", Bytes::from_static(b"world"), None)
        .await
        .unwrap();
    backend.freeze("frozen", None).await.unwrap();

    assert!(
        backend
            .concat("merged", "merged.bin", &["ok1", "frozen"], None)
            .await
            .is_err()
    );
    assert!(matches!(
        backend.stat("merged").await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(backend.get("ok1").await.unwrap().data.as_ref(), b"hello");

    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
}

#[tokio::test]
async fn local_capability_gates_mutations() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("f1", "a.txt", Bytes::from("data"), Some("cap"))
        .await
        .unwrap();
    assert!(matches!(
        backend.delete("f1", Some("wrong")).await,
        Err(StorageError::Forbidden)
    ));
    assert!(backend.get("f1").await.is_ok());
    backend.rename("f1", "f2", Some("cap")).await.unwrap();
    assert!(backend.delete("f2", Some("cap")).await.unwrap());
}

#[tokio::test]
async fn local_capability_missing_file_reports_not_found() {
    let (_dir, backend) = setup_local_backend().await;
    assert!(!backend.delete("ghost", Some("stale")).await.unwrap());
}

#[tokio::test]
async fn local_capability_failed_put_rolls_back() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("f1", "a.txt", Bytes::from("data"), None)
        .await
        .unwrap();
    assert!(matches!(
        backend
            .put("f1", "a.txt", Bytes::from("other"), Some("cap"))
            .await,
        Err(StorageError::Conflict)
    ));

    assert!(matches!(
        backend.delete("f1", Some("cap")).await,
        Err(StorageError::Forbidden)
    ));
    assert!(backend.delete("f1", None).await.unwrap());
}

#[tokio::test]
async fn local_storage_metrics() {
    let (_dir, backend) = setup_local_backend().await;
    let metrics = backend.storage_metrics(0);
    assert!(metrics.total_bytes > 0);
    assert!(!metrics.out_of_space);
}

#[tokio::test]
async fn local_cache_init() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("abc.txt"), "data").unwrap();
    let backend = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    backend.init_cache().await.unwrap();
    assert_eq!(
        backend.extensions.get("abc").map(|e| e.value().clone()),
        Some("txt".into())
    );
}

#[tokio::test]
async fn local_freeze_blocks_reads_with_frozen() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("fr1", "f.txt", Bytes::from("secret"), None)
        .await
        .unwrap();
    assert!(backend.freeze("fr1", None).await.unwrap());
    assert!(backend.is_frozen("fr1").await.unwrap());
    assert!(matches!(
        backend.stat("fr1").await,
        Err(StorageError::Frozen)
    ));
    assert!(matches!(
        backend.get("fr1").await,
        Err(StorageError::Frozen)
    ));
    assert!(matches!(
        backend.get_stream("fr1").await,
        Err(StorageError::Frozen)
    ));
    assert!(matches!(
        backend.get_range_stream("fr1", 0, 2).await,
        Err(StorageError::Frozen)
    ));
}

#[tokio::test]
async fn local_freeze_blocks_mutations() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("fr1", "f.txt", Bytes::from("secret"), None)
        .await
        .unwrap();
    backend.freeze("fr1", None).await.unwrap();
    assert!(matches!(
        backend.delete("fr1", None).await,
        Err(StorageError::Frozen)
    ));
    assert!(matches!(
        backend.rename("fr1", "fr2", None).await,
        Err(StorageError::Frozen)
    ));
    backend
        .put("other", "g.txt", Bytes::from("x"), None)
        .await
        .unwrap();
    assert!(matches!(
        backend
            .concat("tgt", "t.txt", &["fr1", "other"], None)
            .await,
        Err(StorageError::Frozen)
    ));
    assert!(backend.unfreeze("fr1", None).await.unwrap());
    assert!(!backend.is_frozen("fr1").await.unwrap());
    assert_eq!(backend.get("fr1").await.unwrap().data.as_ref(), b"secret");
}

#[tokio::test]
async fn local_freeze_requires_matching_capability() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("fr1", "f.txt", Bytes::from("secret"), Some("tok"))
        .await
        .unwrap();
    assert!(matches!(
        backend.freeze("fr1", Some("wrong")).await,
        Err(StorageError::Forbidden)
    ));
    assert!(!backend.is_frozen("fr1").await.unwrap());
    assert!(backend.freeze("fr1", Some("tok")).await.unwrap());
    assert!(backend.is_frozen("fr1").await.unwrap());
    assert!(matches!(
        backend.unfreeze("fr1", Some("wrong")).await,
        Err(StorageError::Forbidden)
    ));
    assert!(backend.is_frozen("fr1").await.unwrap());
    assert!(backend.unfreeze("fr1", Some("tok")).await.unwrap());
    assert!(!backend.is_frozen("fr1").await.unwrap());
}

#[tokio::test]
async fn local_freeze_is_idempotent_and_needs_existing_file() {
    let (_dir, backend) = setup_local_backend().await;
    assert!(matches!(
        backend.freeze("ghost", None).await,
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        backend.unfreeze("ghost", None).await,
        Err(StorageError::NotFound)
    ));
    backend
        .put("fr1", "f.txt", Bytes::from("secret"), None)
        .await
        .unwrap();
    assert!(backend.freeze("fr1", None).await.unwrap());
    assert!(backend.freeze("fr1", None).await.unwrap());
    assert!(backend.unfreeze("fr1", None).await.unwrap());
    assert!(backend.unfreeze("fr1", None).await.unwrap());
    assert!(!backend.is_frozen("fr1").await.unwrap());
}

#[tokio::test]
async fn local_freeze_rejects_invalid_ids() {
    let (_dir, backend) = setup_local_backend().await;
    assert!(backend.freeze("../evil", None).await.is_err());
    assert!(backend.freeze("a.b", None).await.is_err());
    assert!(!backend.is_frozen("../evil").await.unwrap());
    assert!(!backend.is_frozen("").await.unwrap());
}

#[tokio::test]
async fn local_freeze_marker_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let backend = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    backend
        .put("fr1", "f.txt", Bytes::from("secret"), None)
        .await
        .unwrap();
    backend.freeze("fr1", None).await.unwrap();
    drop(backend);
    let backend2 = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    backend2.init_cache().await.unwrap();
    assert!(backend2.is_frozen("fr1").await.unwrap());
    assert!(matches!(
        backend2.stat("fr1").await,
        Err(StorageError::Frozen)
    ));
    assert!(backend2.unfreeze("fr1", None).await.unwrap());
    assert_eq!(backend2.get("fr1").await.unwrap().data.as_ref(), b"secret");
}

#[cfg(unix)]
#[tokio::test]
async fn local_freeze_symlink_marker_fails_closed() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let backend = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    backend
        .put("fr1", "f.txt", Bytes::from("secret"), None)
        .await
        .unwrap();

    symlink(dir.path().join("fr1.txt"), dir.path().join(".frz.fr1")).unwrap();
    assert!(backend.is_frozen("fr1").await.unwrap());
    assert!(matches!(
        backend.stat("fr1").await,
        Err(StorageError::Frozen)
    ));

    drop(backend);
    let backend2 = LocalBackend::new(dir.path().to_path_buf(), 0).unwrap();
    backend2.init_cache().await.unwrap();
    assert!(backend2.is_frozen("fr1").await.unwrap());
}

#[tokio::test]
async fn link_or_rename_does_not_overwrite_existing_destination() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.tmp");
    let dst = dir.path().join("dst.bin");
    tokio::fs::write(&src, b"new").await.unwrap();
    tokio::fs::write(&dst, b"old").await.unwrap();

    let result = super::local::link_or_rename(&src, &dst).await;
    assert!(
        matches!(result, Err(StorageError::Conflict)),
        "existing destination must yield Conflict, got {result:?}"
    );
    assert_eq!(tokio::fs::read(&dst).await.unwrap(), b"old");
    assert_eq!(tokio::fs::read(&src).await.unwrap(), b"new");
}

#[tokio::test]
async fn link_or_rename_publishes_when_destination_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.tmp");
    let dst = dir.path().join("dst.bin");
    tokio::fs::write(&src, b"payload").await.unwrap();

    super::local::link_or_rename(&src, &dst).await.unwrap();
    assert_eq!(tokio::fs::read(&dst).await.unwrap(), b"payload");
    assert!(!tokio::fs::try_exists(&src).await.unwrap());
}

#[tokio::test]
async fn cleanup_removes_abandoned_parts_and_keeps_completed_target() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("part1", "a.mp4", Bytes::from_static(b"abc"), Some("cap"))
        .await
        .unwrap();
    backend
        .put("part2", "b.mp4", Bytes::from_static(b"defg"), Some("cap"))
        .await
        .unwrap();
    backend
        .put(
            "target",
            "c.mp4",
            Bytes::from_static(b"abcdefg"),
            Some("cap"),
        )
        .await
        .unwrap();

    let live = crate::live::LiveUploads::default();
    let stats = backend
        .cleanup_stale_before(
            &live,
            std::time::SystemTime::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(stats.files, 2);
    assert_eq!(stats.kept_targets, 1);
    assert!(matches!(
        backend.stat("part1").await,
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        backend.stat("part2").await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(
        backend.get("target").await.unwrap().data.as_ref(),
        b"abcdefg"
    );
}

#[tokio::test]
async fn cleanup_removes_a_group_that_never_completed() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("chunk1", "a.mp4", Bytes::from_static(b"abc"), Some("cap"))
        .await
        .unwrap();
    backend
        .put("chunk2", "b.mp4", Bytes::from_static(b"defg"), Some("cap"))
        .await
        .unwrap();

    let live = crate::live::LiveUploads::default();
    let stats = backend
        .cleanup_stale_before(
            &live,
            std::time::SystemTime::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(stats.files, 2);
    assert!(matches!(
        backend.stat("chunk1").await,
        Err(StorageError::NotFound)
    ));
    assert!(matches!(
        backend.stat("chunk2").await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn cleanup_skips_active_live_uploads() {
    let (_dir, backend) = setup_local_backend().await;
    backend
        .put("part1", "a.mp4", Bytes::from_static(b"abc"), Some("cap"))
        .await
        .unwrap();
    backend
        .put("part2", "b.mp4", Bytes::from_static(b"defg"), Some("cap"))
        .await
        .unwrap();

    let live = crate::live::LiveUploads::default();
    live.register_parts(
        "target",
        "c.mp4",
        "video/mp4",
        7,
        &[("part1".to_string(), 0, 3), ("part2".to_string(), 3, 4)],
    );
    let stats = backend
        .cleanup_stale_before(
            &live,
            std::time::SystemTime::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(stats.files, 0);
    assert!(backend.stat("part1").await.is_ok());
    assert!(backend.stat("part2").await.is_ok());
}

#[tokio::test]
async fn cleanup_removes_stale_live_temp_and_orphan_capability() {
    let (dir, backend) = setup_local_backend().await;
    tokio::fs::write(dir.path().join(".live.gone.tmp"), b"partial")
        .await
        .unwrap();
    tokio::fs::write(dir.path().join(".cap.gone"), b"hash")
        .await
        .unwrap();

    let live = crate::live::LiveUploads::default();
    let stats = backend
        .cleanup_stale_before(
            &live,
            std::time::SystemTime::now() + std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(stats.files, 2);
    assert!(!dir.path().join(".live.gone.tmp").exists());
    assert!(!dir.path().join(".cap.gone").exists());
}

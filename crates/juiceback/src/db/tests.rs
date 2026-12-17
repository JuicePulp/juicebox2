use rusqlite::Connection;

use super::*;

#[test]
fn host_nodes_are_seeded_and_crud_works() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();

    let seeded = list_host_nodes(&conn).unwrap();
    assert_eq!(seeded.len(), 3);
    assert!(seeded.iter().all(|node| node.official && node.enabled));

    let node = create_host_node(
        &conn,
        "Community-1",
        "https://box.example.com",
        "Europe",
        "storage",
        false,
        true,
    )
    .unwrap();
    assert!(!node.official);
    assert!(host_node_url_exists(&conn, "https://box.example.com", None).unwrap());
    assert!(!host_node_url_exists(&conn, "https://box.example.com", Some(node.id)).unwrap());

    let updated = update_host_node(
        &conn,
        node.id,
        "Community-2",
        "https://box.example.com",
        "Asia",
        "router",
        false,
        false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(updated.name, "Community-2");
    assert_eq!(updated.region, "Asia");
    assert_eq!(updated.kind, "router");
    assert!(!updated.enabled);
    assert!(
        list_enabled_host_nodes(&conn)
            .unwrap()
            .iter()
            .all(|candidate| candidate.id != node.id)
    );

    assert!(delete_host_node(&conn, node.id).unwrap());
    assert!(!delete_host_node(&conn, node.id).unwrap());
}

#[test]
fn session_storage_uses_only_token_hash() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();
    let token = crate::auth::new_session_token();
    let hash = crate::auth::session_token_hash(&token);
    create_session(&conn, &hash, "user-1", 10, 20).unwrap();

    let stored: String = conn
        .query_row("SELECT token_hash FROM sessions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, hash);
    assert_ne!(stored, token);
    assert_eq!(
        resolve_session(&conn, &hash, 11)
            .unwrap()
            .map(|(user_id, _)| user_id)
            .as_deref(),
        Some("user-1")
    );
    assert!(resolve_session(&conn, &hash, 20).unwrap().is_none());
}

#[test]
fn session_touch_is_coalesced_within_interval() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();
    let token = crate::auth::new_session_token();
    let hash = crate::auth::session_token_hash(&token);

    create_session(&conn, &hash, "user-1", 1000, 10_000).unwrap();

    let (user_id, last_seen) = resolve_session(&conn, &hash, 1010).unwrap().unwrap();
    assert_eq!(user_id, "user-1");
    assert_eq!(last_seen, 1000);

    let (_, last_seen) = resolve_session(
        &conn,
        &hash,
        1000 + crate::constants::SESSION_TOUCH_INTERVAL_SECS - 1,
    )
    .unwrap()
    .unwrap();
    assert_eq!(last_seen, 1000);

    let (_, last_seen) = resolve_session(
        &conn,
        &hash,
        1000 + crate::constants::SESSION_TOUCH_INTERVAL_SECS,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        last_seen,
        1000 + crate::constants::SESSION_TOUCH_INTERVAL_SECS
    );
}

#[test]
fn legacy_import_verifies_local_token_and_is_idempotent() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();
    let local = FileRecord::new(
        "local".into(),
        "a.txt".into(),
        "text/plain".into(),
        1,
        "valid-token".into(),
        10,
        20,
        None,
        None,
    );
    let remote = FileRecord::new(
        "remote".into(),
        "b.txt".into(),
        "text/plain".into(),
        1,
        "remote-token".into(),
        10,
        20,
        None,
        Some("https://elsewhere.test".into()),
    );
    insert_file(&conn, &local).unwrap();
    insert_file(&conn, &remote).unwrap();
    let records = vec![
        ClientFileRecord {
            id: "local".into(),
            token: "valid-token".into(),
            n: "ignored".into(),
            m: String::new(),
            s: 0,
            u: 0,
            e: 0,
        },
        ClientFileRecord {
            id: "remote".into(),
            token: "remote-token".into(),
            n: String::new(),
            m: String::new(),
            s: 0,
            u: 0,
            e: 0,
        },
        ClientFileRecord {
            id: "local".into(),
            token: "wrong".into(),
            n: String::new(),
            m: String::new(),
            s: 0,
            u: 0,
            e: 0,
        },
    ];

    assert_eq!(
        import_verified_client_files(&conn, "user-1", &records).unwrap(),
        1
    );
    assert_eq!(
        import_verified_client_files(&conn, "user-1", &records).unwrap(),
        0
    );
    let imported = list_client_files(&conn, "user-1").unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].n, "a.txt");
    assert!(
        !serde_json::to_string(&imported)
            .unwrap()
            .contains("valid-token")
    );
}

#[test]
fn removed_device_is_immediately_revoked() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();
    conn.execute(
        "INSERT INTO devices (id, user_id, device_name, paired_at, last_seen_at) VALUES ('d', 'u', 'test', 1, 1)",
        [],
    ).unwrap();
    assert!(device_belongs_to_user(&conn, "d", "u").unwrap());
    conn.execute("DELETE FROM devices WHERE id = 'd'", [])
        .unwrap();
    assert!(!device_belongs_to_user(&conn, "d", "u").unwrap());
}

#[test]
fn file_record_new_derives_storage_path_and_ready_state() {
    let record = FileRecord::new(
        "id1".into(),
        "test.txt".into(),
        "text/plain".into(),
        1024,
        "token1".into(),
        100,
        200,
        Some("1.2.3.4".into()),
        Some("https://files.example.com".into()),
    );
    assert_eq!(record.storage_path, "remote-id1");
    assert_eq!(record.status, FileRecord::STATUS_READY);
    assert_eq!(record.tier, FileRecord::TIER_STANDARD);
    assert!(!record.is_protected());
    assert_eq!(record.uploader_ip.as_deref(), Some("1.2.3.4"));
    assert_eq!(
        record.storage_host.as_deref(),
        Some("https://files.example.com")
    );
}

#[test]
fn file_record_from_upload_with_token_sets_expiry_from_ttl() {
    for (id, ttl_hours) in [("id2", 24.0), ("id3", 99999.0), ("id4", 0.0001)] {
        let before = chrono::Utc::now().timestamp();
        let record = FileRecord::from_upload_with_token(
            id.into(),
            "file.bin".into(),
            "application/octet-stream".into(),
            2048,
            ttl_hours,
            format!("tok-{id}"),
            None,
            None,
        );
        let expected_ttl = (ttl_hours * crate::constants::SECONDS_PER_HOUR_F64).round() as i64;
        assert_eq!(record.id, id);
        assert_eq!(record.size_bytes, 2048);
        assert_eq!(record.delete_token, format!("tok-{id}"));
        assert!(record.uploaded_at >= before);
        assert!(
            (record.expires_at - (record.uploaded_at + expected_ttl)).abs() <= 2,
            "ttl {ttl_hours}h produced expires_at {}",
            record.expires_at
        );
        assert!(record.uploader_ip.is_none());
        assert!(record.storage_host.is_none());
    }
}

fn setup_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();
    conn
}

#[test]
fn test_init_db_idempotent() {
    let conn = setup_db();
    init_db(&conn).unwrap();
}

#[test]
fn test_insert_get_file() {
    let conn = setup_db();
    let record = FileRecord::new(
        "test1".into(),
        "file.txt".into(),
        "text/plain".into(),
        100,
        "tok1".into(),
        1000,
        2000,
        Some("127.0.0.1".into()),
        None,
    );
    insert_file(&conn, &record).unwrap();
    let got = get_file(&conn, "test1").unwrap().unwrap();
    assert_eq!(got.id, "test1");
    assert_eq!(got.filename, "file.txt");
    assert_eq!(got.size_bytes, 100);
}

#[test]
fn test_get_file_not_found() {
    let conn = setup_db();
    assert!(get_file(&conn, "nonexistent").unwrap().is_none());
}

#[test]
fn finish_reservation_requires_token_and_uploading_status() {
    let conn = setup_db();
    let mut pending = FileRecord::new(
        "reserved".into(),
        "placeholder.txt".into(),
        "text/plain".into(),
        0,
        "secret".into(),
        100,
        200,
        None,
        None,
    );
    pending.status = "uploading".into();
    insert_file(&conn, &pending).unwrap();

    assert!(matches!(
        finish_reservation(
            &conn,
            "final.txt",
            "text/plain",
            4,
            "reserved",
            "wrong",
            None
        )
        .unwrap(),
        FinishReservationResult::InvalidToken
    ));
    assert_eq!(
        get_file(&conn, "reserved").unwrap().unwrap().status,
        "uploading"
    );
    let completed = finish_reservation(
        &conn,
        "final.txt",
        "text/plain",
        4,
        "reserved",
        "secret",
        None,
    )
    .unwrap();
    assert!(matches!(completed, FinishReservationResult::Completed(_)));

    assert!(matches!(
        finish_reservation(
            &conn,
            "again.txt",
            "text/plain",
            5,
            "reserved",
            "secret",
            None
        )
        .unwrap(),
        FinishReservationResult::NotUploading
    ));
    assert!(matches!(
        finish_reservation(
            &conn,
            "again.txt",
            "text/plain",
            5,
            "reserved",
            "wrong",
            None
        )
        .unwrap(),
        FinishReservationResult::InvalidToken
    ));
}

#[test]
fn finish_reservation_propagates_database_errors() {
    let conn = setup_db();
    conn.execute("DROP TABLE files", []).unwrap();
    assert!(
        finish_reservation(
            &conn,
            "final.txt",
            "text/plain",
            4,
            "reserved",
            "secret",
            None,
        )
        .is_err()
    );
}

#[test]
fn test_get_files_by_ids() {
    let conn = setup_db();
    for i in 0..3 {
        let record = FileRecord::new(
            format!("id{i}"),
            "f.txt".into(),
            "text/plain".into(),
            10,
            format!("tok{i}"),
            100,
            200,
            None,
            None,
        );
        insert_file(&conn, &record).unwrap();
    }
    let files = get_files_by_ids(&conn, &["id0".into(), "id2".into()]).unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.iter().any(|f| f.id == "id0"));
    assert!(files.iter().any(|f| f.id == "id2"));
}

#[test]
fn test_delete_file() {
    let conn = setup_db();
    let record = FileRecord::new(
        "del1".into(),
        "f.txt".into(),
        "text/plain".into(),
        10,
        "tok".into(),
        100,
        200,
        None,
        None,
    );
    insert_file(&conn, &record).unwrap();
    assert!(delete_file(&conn, "del1").unwrap());
    assert!(get_file(&conn, "del1").unwrap().is_none());
}

#[test]
fn test_list_all_files_ordered() {
    let conn = setup_db();
    for i in 0..3 {
        let record = FileRecord::new(
            format!("id{i}"),
            "f.txt".into(),
            "text/plain".into(),
            10,
            "tok".into(),
            1000 + i,
            2000,
            None,
            None,
        );
        insert_file(&conn, &record).unwrap();
    }
    let files = list_all_files(&conn).unwrap();
    assert_eq!(files.len(), 3);
    assert!(files[0].uploaded_at >= files[1].uploaded_at);
    assert!(files[1].uploaded_at >= files[2].uploaded_at);
}

#[test]
fn test_renew_file_id() {
    let conn = setup_db();
    let record = FileRecord::new(
        "old_id".into(),
        "f.txt".into(),
        "text/plain".into(),
        10,
        "tok".into(),
        100,
        200,
        None,
        None,
    );
    insert_file(&conn, &record).unwrap();
    assert!(renew_file_id(&conn, "old_id", "new_id", "remote-new_id", None).unwrap());
    assert!(get_file(&conn, "old_id").unwrap().is_none());
    let renewed = get_file(&conn, "new_id").unwrap().unwrap();
    assert_eq!(renewed.delete_token, "tok");
    assert_eq!(renewed.storage_path, "remote-new_id");
    assert_eq!(renewed.filename, "f.txt");
}

#[test]
fn test_renew_file_id_can_rename_file() {
    let conn = setup_db();
    let record = FileRecord::new(
        "old_id".into(),
        "f.txt".into(),
        "text/plain".into(),
        10,
        "tok".into(),
        100,
        200,
        None,
        None,
    );
    insert_file(&conn, &record).unwrap();
    assert!(
        renew_file_id(
            &conn,
            "old_id",
            "new_id",
            "remote-new_id",
            Some("renamed.txt")
        )
        .unwrap()
    );
    let renewed = get_file(&conn, "new_id").unwrap().unwrap();
    assert_eq!(renewed.filename, "renamed.txt");
}

#[test]
fn test_set_filename_updates_file_and_client_copy() {
    let conn = setup_db();
    let record = FileRecord::new(
        "file_id".into(),
        "f.txt".into(),
        "text/plain".into(),
        10,
        "tok".into(),
        100,
        200,
        None,
        None,
    );
    insert_file(&conn, &record).unwrap();
    let rec = ClientFileRecord {
        id: "file_id".into(),
        token: "tok".into(),
        n: "f.txt".into(),
        m: "text/plain".into(),
        s: 10,
        u: 100,
        e: 200,
    };
    replace_client_files(&conn, "client-1", &[rec]).unwrap();

    assert!(set_filename(&conn, "file_id", "g.txt").unwrap());
    assert_eq!(
        get_file(&conn, "file_id").unwrap().unwrap().filename,
        "g.txt"
    );
    let files = list_client_files(&conn, "client-1").unwrap();
    assert_eq!(files[0].n, "g.txt");
}

#[test]
fn test_list_expired() {
    let conn = setup_db();
    let past = FileRecord::new(
        "expired".into(),
        "f.txt".into(),
        "text/plain".into(),
        10,
        "tok".into(),
        100,
        1,
        None,
        None,
    );
    let future = FileRecord::new(
        "active".into(),
        "f.txt".into(),
        "text/plain".into(),
        10,
        "tok".into(),
        100,
        9_999_999_999,
        None,
        None,
    );
    insert_file(&conn, &past).unwrap();
    insert_file(&conn, &future).unwrap();
    let expired = list_expired_batch(&conn, "", 500).unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, "expired");
}

#[test]
fn expired_batch_paginates_with_cursor_and_skips_deleted() {
    let conn = setup_db();
    for i in 0..1200 {
        let mut record = FileRecord::new(
            format!("file-{i:05}"),
            "f.txt".into(),
            "text/plain".into(),
            10,
            "tok".into(),
            100,
            1,
            None,
            None,
        );

        if i % 10 == 0 {
            record.expires_at = 9_999_999_999;
        }
        insert_file(&conn, &record).unwrap();
    }
    delete_files_by_ids(
        &conn,
        &(0..100).map(|i| format!("file-{i:05}")).collect::<Vec<_>>(),
    )
    .unwrap();

    let mut seen = Vec::new();
    let mut cursor = String::new();
    loop {
        let batch = list_expired_batch(&conn, &cursor, 500).unwrap();
        if batch.is_empty() {
            break;
        }
        assert!(batch.len() <= 500);
        cursor = batch.last().unwrap().id.clone();
        seen.extend(batch.into_iter().map(|r| r.id));
    }

    assert_eq!(seen.len(), 990);
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 990);
    assert!(seen.iter().all(|id| !id.ends_with('0')));
}

#[test]
fn abandoned_batch_filters_status_and_paginates() {
    let conn = setup_db();
    for i in 0..30 {
        let mut record = FileRecord::new(
            format!("ab-{i:02}"),
            "f.txt".into(),
            "text/plain".into(),
            0,
            "tok".into(),
            50,
            9_999_999_999,
            None,
            None,
        );
        if i % 3 == 0 {
            record.status = "uploading".into();
        }
        insert_file(&conn, &record).unwrap();
    }
    let first = list_abandoned_uploads_batch(&conn, 0, "", 4).unwrap();
    assert_eq!(first.len(), 4);
    assert!(first.iter().all(|r| r.status == "uploading"));
    let cursor = first.last().unwrap().id.clone();
    let second = list_abandoned_uploads_batch(&conn, 0, &cursor, 100).unwrap();
    assert_eq!(second.len(), 6);
    assert!(second.iter().all(|r| r.status == "uploading"));
    let end = second.last().unwrap().id.clone();
    assert!(
        list_abandoned_uploads_batch(&conn, 0, &end, 100)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn cleanup_indexes_exist() {
    let conn = setup_db();
    for name in [
        "idx_expires_at",
        "idx_files_status_uploaded",
        "idx_pairing_codes_user",
        "idx_pairing_codes_ip",
        "idx_failed_logins_user_ip",
        "idx_client_files_client_uploaded",
        "idx_fetch_jobs_status_updated",
    ] {
        let found: String = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, name);
    }
}

#[test]
fn test_delete_files_by_ids() {
    let conn = setup_db();
    for i in 0..3 {
        let record = FileRecord::new(
            format!("bulk{i}"),
            "f.txt".into(),
            "text/plain".into(),
            10,
            "tok".into(),
            100,
            200,
            None,
            None,
        );
        insert_file(&conn, &record).unwrap();
    }
    let deleted = delete_files_by_ids(&conn, &["bulk0".into(), "bulk2".into()]).unwrap();
    assert_eq!(deleted, 2);
    assert!(get_file(&conn, "bulk0").unwrap().is_none());
    assert!(get_file(&conn, "bulk1").unwrap().is_some());
    assert!(get_file(&conn, "bulk2").unwrap().is_none());
}

#[test]
fn test_insert_list_delete_report() {
    let conn = setup_db();
    let id = insert_report(
        &conn,
        "http://example.com",
        "spam",
        "details",
        Some("1.2.3.4"),
        Some("a@b.com"),
        None,
    )
    .unwrap();
    assert!(id > 0);
    let reports = list_reports(&conn).unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].file_url, "http://example.com");
    assert!(delete_report(&conn, id).unwrap());
    assert!(list_reports(&conn).unwrap().is_empty());
}

#[test]
fn test_insert_list_delete_feedback() {
    let conn = setup_db();
    let id = insert_feedback(&conn, "great app", Some("a@b.com"), Some("1.2.3.4")).unwrap();
    assert!(id > 0);
    let feedback = list_feedback(&conn).unwrap();
    assert_eq!(feedback.len(), 1);
    assert_eq!(feedback[0].message, "great app");
    assert!(delete_feedback(&conn, id).unwrap());
    assert!(list_feedback(&conn).unwrap().is_empty());
}

#[test]
fn cleanup_ephemeral_data_removes_only_expired_or_retained_rows() {
    let conn = setup_db();
    create_session(&conn, "expired", "u", 1, 10).unwrap();
    create_session(&conn, "active", "u", 1, 200).unwrap();
    conn.execute(
        "INSERT INTO pairing_codes (code_hash, user_id, created_at, expires_at, used) VALUES
         ('expired', 'u', 1, 10, 0), ('used', 'u', 1, 200, 1), ('active', 'u', 1, 200, 0)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO reports (file_url, reason, details, created_at) VALUES ('old', 'r', '', 10), ('new', 'r', '', 90)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO feedback (message, created_at) VALUES ('old', 10), ('new', 90)",
        [],
    )
    .unwrap();

    assert_eq!(cleanup_ephemeral_data(&conn, 100, 50, 50).unwrap(), 5);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pairing_codes", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(list_reports(&conn).unwrap().len(), 1);
    assert_eq!(list_feedback(&conn).unwrap().len(), 1);
}

#[test]
fn failed_login_counts_are_scoped_to_username_and_ip() {
    let conn = setup_db();
    insert_failed_login_for_ip(&conn, "admin", "ip-a").unwrap();
    insert_failed_login_for_ip(&conn, "admin", "ip-a").unwrap();
    insert_failed_login_for_ip(&conn, "admin", "ip-b").unwrap();
    insert_failed_login_for_ip(&conn, "other", "ip-a").unwrap();

    assert_eq!(
        count_failed_logins_for_ip(&conn, "admin", "ip-a", 60).unwrap(),
        2
    );
    assert_eq!(
        count_failed_logins_for_ip(&conn, "admin", "ip-b", 60).unwrap(),
        1
    );
    delete_failed_logins_for_ip(&conn, "admin", "ip-a").unwrap();
    assert_eq!(
        count_failed_logins_for_ip(&conn, "admin", "ip-a", 60).unwrap(),
        0
    );
    assert_eq!(
        count_failed_logins_for_ip(&conn, "other", "ip-a", 60).unwrap(),
        1
    );
}

#[test]
fn test_ban_unban_ip() {
    let conn = setup_db();
    ban_ip(&conn, "10.0.0.1", "spam", "admin").unwrap();
    let record = get_ban_record(&conn, "10.0.0.1").unwrap().unwrap();
    assert_eq!(record.ip, "10.0.0.1");
    assert_eq!(record.reason, "spam");
    assert!(unban_ip(&conn, "10.0.0.1").unwrap());
    assert!(get_ban_record(&conn, "10.0.0.1").unwrap().is_none());
}

#[test]
fn test_load_banned_ips_set() {
    let conn = setup_db();
    ban_ip(&conn, "1.1.1.1", "r1", "admin").unwrap();
    ban_ip(&conn, "2.2.2.2", "r2", "admin").unwrap();
    let set = load_banned_ips_set(&conn).unwrap();
    assert_eq!(set.len(), 2);
    assert!(set.contains("1.1.1.1"));
    assert!(set.contains("2.2.2.2"));
}

#[test]
fn test_announcement_upsert() {
    let conn = setup_db();
    let a1 = upsert_announcement(&conn, "Hello", "https://example.com", "info", true).unwrap();
    assert!(a1.is_active);
    let a2 = upsert_announcement(&conn, "Updated", "https://new.com", "warning", true).unwrap();
    assert_eq!(a2.message, "Updated");
    let active = get_active_announcement(&conn).unwrap().unwrap();
    assert_eq!(active.id, a2.id);
}

#[test]
fn test_get_admin_by_username() {
    let conn = setup_db();
    let result = get_admin_by_username(&conn, "admin").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_update_client_file_id_swaps_key() {
    let conn = setup_db();
    let rec = ClientFileRecord {
        id: "old_id".into(),
        token: "tok".into(),
        n: "f.txt".into(),
        m: "text/plain".into(),
        s: 10,
        u: 100,
        e: 200,
    };
    replace_client_files(&conn, "client-1", &[rec]).unwrap();
    assert!(update_client_file_id(&conn, "client-1", "old_id", "new_id").unwrap());
    let files = list_client_files(&conn, "client-1").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, "new_id");
    assert_eq!(files[0].token, "tok");

    assert!(!update_client_file_id(&conn, "client-1", "missing", "x").unwrap());
}

#[test]
fn test_update_client_file_id_renames_filename() {
    let conn = setup_db();
    let rec = ClientFileRecord {
        id: "old_id".into(),
        token: "tok".into(),
        n: "f.txt".into(),
        m: "text/plain".into(),
        s: 10,
        u: 100,
        e: 200,
    };
    replace_client_files(&conn, "client-1", &[rec]).unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    assert!(
        update_client_file_id_in_tx(&tx, "client-1", "old_id", "new_id", Some("g.txt")).unwrap()
    );
    tx.commit().unwrap();
    let files = list_client_files(&conn, "client-1").unwrap();
    assert_eq!(files[0].id, "new_id");
    assert_eq!(files[0].n, "g.txt");
}

#[test]
fn test_update_client_file_id_clears_new_id_clash() {
    let conn = setup_db();
    let recs = vec![
        ClientFileRecord {
            id: "old_id".into(),
            token: "tok".into(),
            n: "f.txt".into(),
            m: String::new(),
            s: 10,
            u: 100,
            e: 200,
        },
        ClientFileRecord {
            id: "new_id".into(),
            token: "tok2".into(),
            n: "g.txt".into(),
            m: String::new(),
            s: 20,
            u: 100,
            e: 200,
        },
    ];
    replace_client_files(&conn, "client-1", &recs).unwrap();
    assert!(update_client_file_id(&conn, "client-1", "old_id", "new_id").unwrap());
    let files = list_client_files(&conn, "client-1").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, "new_id");
    assert_eq!(files[0].token, "tok");
}

#[test]
fn migrate_twice_is_stable() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();
    let version = schema_version(&conn).unwrap();
    assert_eq!(version, migration_count());
    assert!(version >= 1);
    init_db(&conn).unwrap();
    assert_eq!(schema_version(&conn).unwrap(), version);
}

#[test]
fn legacy_files_table_gains_new_columns() {
    let conn = Connection::open_in_memory().unwrap();

    conn.execute_batch(
        "CREATE TABLE files (
            id            TEXT PRIMARY KEY,
            filename      TEXT NOT NULL,
            mime_type     TEXT NOT NULL,
            size_bytes    INTEGER NOT NULL,
            storage_path  TEXT NOT NULL UNIQUE,
            delete_token  TEXT NOT NULL,
            uploaded_at   INTEGER NOT NULL,
            expires_at    INTEGER NOT NULL,
            uploader_ip   TEXT
        );",
    )
    .unwrap();
    init_db(&conn).unwrap();
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(files)")
        .unwrap()
        .query_map([], |row| row.get(1))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(cols.contains(&"storage_host".to_string()));
    assert!(cols.contains(&"status".to_string()));
    assert!(cols.contains(&"password_hash".to_string()));
    assert!(cols.contains(&"is_encrypted".to_string()));
    assert!(cols.contains(&"enc_header".to_string()));
    assert!(cols.contains(&"title".to_string()));
    assert!(cols.contains(&"author".to_string()));
    assert_eq!(schema_version(&conn).unwrap(), migration_count());
}

#[test]
fn protected_record_roundtrips_with_defaults_for_plain() {
    let conn = setup_db();

    let mut shielded = FileRecord::new(
        "locked".into(),
        "secret.bin".into(),
        "application/octet-stream".into(),
        41,
        "tok-lock".into(),
        1000,
        2000,
        None,
        None,
    );
    shielded.password_hash = Some("$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$hash".into());
    shielded.is_encrypted = true;
    shielded.enc_header = Some("4a424331100000000000000000".into());
    insert_file(&conn, &shielded).unwrap();

    let got = get_file(&conn, "locked").unwrap().unwrap();
    assert!(got.is_protected());
    assert!(got.is_encrypted);
    assert_eq!(
        got.password_hash.as_deref(),
        shielded.password_hash.as_deref()
    );
    assert_eq!(
        got.enc_header.as_deref(),
        Some("4a424331100000000000000000")
    );

    let plain = FileRecord::new(
        "open".into(),
        "file.txt".into(),
        "text/plain".into(),
        100,
        "tok-open".into(),
        1000,
        2000,
        None,
        None,
    );
    insert_file(&conn, &plain).unwrap();
    let got = get_file(&conn, "open").unwrap().unwrap();
    assert!(!got.is_protected());
    assert!(!got.is_encrypted);
    assert_eq!(got.password_hash, None);
    assert_eq!(got.enc_header, None);
}

#[test]
fn video_meta_roundtrips_and_defaults_empty() {
    let conn = setup_db();

    let mut record = FileRecord::new(
        "clipped".into(),
        "clip.mp4".into(),
        "video/mp4".into(),
        12,
        "tok-clip".into(),
        1000,
        2000,
        None,
        None,
    );
    record.title = "Me at the zoo".into();
    record.author = "jawed".into();
    insert_file(&conn, &record).unwrap();

    let got = get_file(&conn, "clipped").unwrap().unwrap();
    assert_eq!(got.title, "Me at the zoo");
    assert_eq!(got.author, "jawed");

    let plain = FileRecord::new(
        "plainmeta".into(),
        "a.txt".into(),
        "text/plain".into(),
        3,
        "tok-plainmeta".into(),
        1000,
        2000,
        None,
        None,
    );
    insert_file(&conn, &plain).unwrap();
    let got = get_file(&conn, "plainmeta").unwrap().unwrap();
    assert_eq!(got.title, "");
    assert_eq!(got.author, "");
}

#[test]
fn file_id_from_report_urls() {
    use super::reports::file_id_from_url;
    assert_eq!(
        file_id_from_url("https://box.example/f/Ab3dEf9Q.txt").as_deref(),
        Some("Ab3dEf9Q")
    );
    assert_eq!(
        file_id_from_url("https://box.example/f/Ab3dEf9Q").as_deref(),
        Some("Ab3dEf9Q")
    );
    assert_eq!(file_id_from_url("https://box.example/f/"), None);
    assert_eq!(file_id_from_url("not a url at all !!"), None);
    assert_eq!(file_id_from_url(""), None);
}

#[test]
fn renew_ids_are_atomic_in_transaction() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();

    conn.execute(
        "INSERT INTO files (id, filename, mime_type, size_bytes, storage_path, delete_token, uploaded_at, expires_at) VALUES ('old', 'a.txt', 'text/plain', 10, 'remote-old', 'tok', 1000, 2000)",
        [],
    )
    .unwrap();

    conn.unchecked_transaction()
        .map(|tx| {
            insert_alias(&tx, "old", "new").unwrap();
            assert!(renew_file_id(&tx, "old", "new", "remote-new", None).unwrap());
            tx.commit().unwrap();
        })
        .unwrap();
    assert_eq!(resolve_alias(&conn, "old").unwrap().as_deref(), Some("new"));

    let tx = conn.unchecked_transaction().unwrap();
    insert_alias(&tx, "new", "newer").unwrap();
    tx.execute("INSERT INTO files (id) VALUES (NULL)", [])
        .unwrap_err();
    tx.rollback().unwrap();
    assert!(resolve_alias(&conn, "new").unwrap().is_none());
}

#[test]
fn hot_tier_migration_and_promo_flow() {
    let conn = setup_db();
    assert!(schema_version(&conn).unwrap() >= 16);

    let rec = FileRecord::new(
        "hot1".into(),
        "movie.mp4".into(),
        "video/mp4".into(),
        1024,
        "tok-hot".into(),
        1000,
        9_999_999_999,
        None,
        Some("https://f-eu1.juicey.dev".into()),
    );
    insert_file(&conn, &rec).unwrap();
    let got = get_file(&conn, "hot1").unwrap().unwrap();
    assert_eq!(got.tier, "standard");
    assert_eq!(got.r2_key, "");
    assert!(!got.tier_pinned);

    let (count, bytes) = hot_usage(&conn).unwrap();
    assert_eq!((count, bytes), (0, 0));

    let candidates = list_promo_candidates(&conn, 9_999_999_000, 500).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, "hot1");

    set_file_tier(&conn, "hot1", "hot", "hot/hot1.mp4").unwrap();
    let got = get_file(&conn, "hot1").unwrap().unwrap();
    assert_eq!(got.tier, "hot");
    assert_eq!(got.r2_key, "hot/hot1.mp4");
    assert!(!got.tier_pinned);

    let (count, bytes) = hot_usage(&conn).unwrap();
    assert_eq!((count, bytes), (1, 1024));

    let candidates = list_promo_candidates(&conn, 9_999_999_000, 500).unwrap();
    assert!(candidates.is_empty());

    upsert_promo_state(&conn, &[("hot1".to_string(), 60, 5, 2000)]).unwrap();
    let seen = read_promo_state(&conn, &["hot1".to_string()]).unwrap();
    assert_eq!(seen.get("hot1"), Some(&(60, 5, 2000)));

    assert_eq!(prune_promo_state(&conn).unwrap(), 0);
    conn.execute("DELETE FROM files WHERE id = 'hot1'", [])
        .unwrap();
    assert_eq!(prune_promo_state(&conn).unwrap(), 1);
}

#[test]
fn cool_candidates_track_last_activity() {
    let conn = setup_db();
    let rec = FileRecord::new(
        "cool1".into(),
        "clip.mp4".into(),
        "video/mp4".into(),
        1024,
        "tok-cool".into(),
        1000,
        9_999_999_999,
        None,
        Some("https://f.juicey.dev".into()),
    );
    insert_file(&conn, &rec).unwrap();
    set_file_tier(&conn, "cool1", "hot", "hot/cool1.mp4").unwrap();

    let candidates = list_cool_candidates(&conn, 1000, 10).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, "cool1");
    assert_eq!(candidates[0].last_activity_at, 1000);

    upsert_promo_state(&conn, &[("cool1".to_string(), 0, 0, 5000)]).unwrap();
    assert!(list_cool_candidates(&conn, 2000, 10).unwrap().is_empty());
    assert_eq!(
        list_cool_candidates(&conn, 5000, 10).unwrap()[0].last_activity_at,
        5000
    );

    record_file_hit(&conn, "cool1", "ip", HitKind::View, 6000).unwrap();
    assert!(list_cool_candidates(&conn, 5000, 10).unwrap().is_empty());
    assert_eq!(
        list_cool_candidates(&conn, 6000, 10).unwrap()[0].last_activity_at,
        6000
    );

    set_file_tier_manual(&conn, "cool1", "hot", "hot/cool1.mp4").unwrap();
    assert!(
        list_cool_candidates(&conn, i64::MAX, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn manual_tier_pins_and_skips_auto_promo() {
    let conn = setup_db();
    let rec = FileRecord::new(
        "pin1".into(),
        "clip.mp4".into(),
        "video/mp4".into(),
        2048,
        "tok-pin".into(),
        1000,
        9_999_999_999,
        None,
        Some("https://f.juicey.dev".into()),
    );
    insert_file(&conn, &rec).unwrap();
    assert_eq!(
        list_promo_candidates(&conn, 9_999_999_000, 500)
            .unwrap()
            .len(),
        1
    );

    set_file_tier_manual(&conn, "pin1", "standard", "").unwrap();
    let got = get_file(&conn, "pin1").unwrap().unwrap();
    assert_eq!(got.tier, "standard");
    assert!(got.tier_pinned);
    assert!(
        list_promo_candidates(&conn, 9_999_999_000, 500)
            .unwrap()
            .is_empty()
    );

    set_file_tier_manual(&conn, "pin1", "hot", "hot/pin1.mp4").unwrap();
    let got = get_file(&conn, "pin1").unwrap().unwrap();
    assert_eq!(got.tier, "hot");
    assert_eq!(got.r2_key, "hot/pin1.mp4");
    assert!(got.tier_pinned);
    assert!(
        list_promo_candidates(&conn, 9_999_999_000, 500)
            .unwrap()
            .is_empty()
    );

    set_file_tier(&conn, "pin1", "standard", "").unwrap();
    let got = get_file(&conn, "pin1").unwrap().unwrap();
    assert_eq!(got.tier, "standard");
    assert!(!got.tier_pinned);
    assert_eq!(
        list_promo_candidates(&conn, 9_999_999_000, 500)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn embed_mime_allowlist_skips_archives() {
    use crate::jobs::promo::embed_mime_eligible;
    assert!(embed_mime_eligible("image/png"));
    assert!(embed_mime_eligible("image/jpeg; charset=utf-8"));
    assert!(embed_mime_eligible("video/mp4"));
    assert!(embed_mime_eligible("application/pdf"));
    assert!(embed_mime_eligible("text/plain"));
    assert!(embed_mime_eligible("application/json"));
    assert!(embed_mime_eligible("application/ld+json"));
    assert!(!embed_mime_eligible("application/zip"));
    assert!(!embed_mime_eligible("application/x-7z-compressed"));
    assert!(!embed_mime_eligible("application/octet-stream"));
    assert!(!embed_mime_eligible("video/webm"));
    assert!(!embed_mime_eligible("audio/mpeg"));
    assert!(!embed_mime_eligible(""));
}

#[test]
fn embed_cooldown_gates_repeat_attempts() {
    let conn = setup_db();
    assert!(super::promo::embed_attempt_due(&conn, "e1", 10_000, 21_600).unwrap());
    super::promo::record_embed_attempt(&conn, "e1", 10_000).unwrap();
    assert!(!super::promo::embed_attempt_due(&conn, "e1", 10_001, 21_600).unwrap());
    assert!(super::promo::embed_attempt_due(&conn, "e1", 10_000 + 21_600, 21_600).unwrap());
    super::promo::record_embed_attempt(&conn, "e1", 20_000).unwrap();
    assert!(!super::promo::embed_attempt_due(&conn, "e1", 20_001, 21_600).unwrap());
}

#[test]
fn host_api_keys_are_listed_and_revocable() {
    let conn = Connection::open_in_memory().unwrap();
    init_db(&conn).unwrap();
    let id = create_host_api_key(&conn, "first", "hash-a", "jbk_aaaaaaaa", "admin").unwrap();
    create_host_api_key(&conn, "second", "hash-b", "jbk_bbbbbbbb", "admin").unwrap();

    let keys = list_host_api_keys(&conn).unwrap();
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().all(|key| key.enabled));
    assert_eq!(
        list_active_host_api_key_hashes(&conn).unwrap(),
        vec!["hash-a".to_string(), "hash-b".to_string()]
    );

    assert!(revoke_host_api_key(&conn, id, "admin").unwrap());
    assert!(!revoke_host_api_key(&conn, id, "admin").unwrap());

    assert_eq!(
        list_active_host_api_key_hashes(&conn).unwrap(),
        vec!["hash-b".to_string()]
    );
    let revoked = list_host_api_keys(&conn)
        .unwrap()
        .into_iter()
        .find(|key| key.id == id)
        .unwrap();
    assert!(!revoked.enabled);
    assert_eq!(revoked.revoked_by, "admin");
    assert!(revoked.revoked_at.is_some());
}

fn content_index_record(id: &str, size: i64, uploaded_at: i64, expires_at: i64) -> FileRecord {
    let mut record = FileRecord::new(
        id.into(),
        format!("{id}.bin"),
        "application/octet-stream".into(),
        size,
        format!("tok-{id}"),
        uploaded_at,
        expires_at,
        None,
        None,
    );
    record.expires_at = expires_at;
    record
}

#[test]
fn content_index_matches_only_same_owner_live_ready_files() {
    let conn = setup_db();
    let now = chrono::Utc::now().timestamp();
    let record = content_index_record("ci-1", 42, now, now + 3600);
    insert_file(&conn, &record).unwrap();
    add_client_file(&conn, "user-a", &record).unwrap();
    record_content_index(&conn, "user-a", "abc123", 42, "ci-1", record.expires_at).unwrap();

    let hit = find_live_content_file(&conn, "user-a", "abc123", 42, now).unwrap();
    assert_eq!(hit.unwrap().id, "ci-1");
    // Never leak across users, sizes, or hashes.
    assert!(
        find_live_content_file(&conn, "user-b", "abc123", 42, now)
            .unwrap()
            .is_none()
    );
    assert!(
        find_live_content_file(&conn, "user-a", "abc123", 43, now)
            .unwrap()
            .is_none()
    );
    assert!(
        find_live_content_file(&conn, "user-a", "def456", 42, now)
            .unwrap()
            .is_none()
    );
}

#[test]
fn content_index_ignores_expired_deleted_and_reowned_files() {
    let conn = setup_db();
    let now = chrono::Utc::now().timestamp();
    let record = content_index_record("ci-2", 7, now, now + 60);
    insert_file(&conn, &record).unwrap();
    add_client_file(&conn, "user-a", &record).unwrap();
    record_content_index(&conn, "user-a", "hash-2", 7, "ci-2", record.expires_at).unwrap();

    // Expiry is decided by the live files row, not the stored index copy.
    assert!(
        find_live_content_file(&conn, "user-a", "hash-2", 7, now + 60)
            .unwrap()
            .is_none()
    );
    assert!(
        find_live_content_file(&conn, "user-a", "hash-2", 7, now)
            .unwrap()
            .is_some()
    );

    remove_client_file(&conn, "user-a", "ci-2").unwrap();
    assert!(
        find_live_content_file(&conn, "user-a", "hash-2", 7, now)
            .unwrap()
            .is_none()
    );
    add_client_file(&conn, "user-a", &record).unwrap();

    delete_file(&conn, "ci-2").unwrap();
    assert!(
        find_live_content_file(&conn, "user-a", "hash-2", 7, now)
            .unwrap()
            .is_none()
    );
}

#[test]
fn content_index_ignores_protected_and_unfinished_files() {
    let conn = setup_db();
    let now = chrono::Utc::now().timestamp();

    let mut protected = content_index_record("ci-3", 9, now, now + 600);
    protected.password_hash = Some("$argon2id$hash".into());
    insert_file(&conn, &protected).unwrap();
    add_client_file(&conn, "user-a", &protected).unwrap();
    record_content_index(&conn, "user-a", "hash-3", 9, "ci-3", protected.expires_at).unwrap();
    assert!(
        find_live_content_file(&conn, "user-a", "hash-3", 9, now)
            .unwrap()
            .is_none()
    );

    let mut pending = content_index_record("ci-4", 9, now, now + 600);
    pending.status = FileRecord::STATUS_UPLOADING.into();
    insert_file(&conn, &pending).unwrap();
    add_client_file(&conn, "user-a", &pending).unwrap();
    record_content_index(&conn, "user-a", "hash-4", 9, "ci-4", pending.expires_at).unwrap();
    assert!(
        find_live_content_file(&conn, "user-a", "hash-4", 9, now)
            .unwrap()
            .is_none()
    );

    let peer = FileRecord::new_peer(
        "ci-peer".into(),
        "p.bin".into(),
        "application/octet-stream".into(),
        9,
        "tok-peer".into(),
        now,
        now + 600,
        "https://relay.example",
        "device".into(),
    );
    insert_file(&conn, &peer).unwrap();
    add_client_file(&conn, "user-a", &peer).unwrap();
    record_content_index(&conn, "user-a", "hash-5", 9, "ci-peer", peer.expires_at).unwrap();
    assert!(
        find_live_content_file(&conn, "user-a", "hash-5", 9, now)
            .unwrap()
            .is_none()
    );
}

#[test]
fn content_index_refreshes_key_and_prunes_dead_rows() {
    let conn = setup_db();
    let now = chrono::Utc::now().timestamp();

    let stale = content_index_record("ci-stale", 3, now, now - 1);
    insert_file(&conn, &stale).unwrap();
    record_content_index(
        &conn,
        "user-a",
        "stale-hash",
        3,
        "ci-stale",
        stale.expires_at,
    )
    .unwrap();

    let old = content_index_record("ci-old", 5, now, now + 600);
    insert_file(&conn, &old).unwrap();
    record_content_index(&conn, "user-a", "same-hash", 5, "ci-old", old.expires_at).unwrap();

    let new = content_index_record("ci-new", 5, now + 10, now + 600);
    insert_file(&conn, &new).unwrap();
    add_client_file(&conn, "user-a", &new).unwrap();
    record_content_index(&conn, "user-a", "same-hash", 5, "ci-new", new.expires_at).unwrap();

    let hit = find_live_content_file(&conn, "user-a", "same-hash", 5, now).unwrap();
    assert_eq!(hit.unwrap().id, "ci-new");
    let stale_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_content_index WHERE sha256_hex = 'stale-hash'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stale_rows, 0);
}

#[test]
fn sha256_hex_is_normalized_and_validated() {
    let upper = "AB".repeat(32);
    assert_eq!(normalize_sha256_hex(&upper).unwrap(), "ab".repeat(32));
    assert_eq!(
        normalize_sha256_hex(&format!("  {}  ", "0".repeat(64))).unwrap(),
        "0".repeat(64)
    );
    for bad in ["", "abc", &"z".repeat(64), &"0".repeat(63), &"0".repeat(65)] {
        assert!(normalize_sha256_hex(bad).is_none(), "accepted {bad:?}");
    }
}

#[test]
fn owned_content_index_registration_matches_preflight_rules() {
    let conn = setup_db();
    let now = chrono::Utc::now().timestamp();

    let ready = content_index_record("ci-reg", 11, now, now + 600);
    insert_file(&conn, &ready).unwrap();
    add_client_file(&conn, "user-a", &ready).unwrap();
    assert!(record_owned_content_index(&conn, "user-a", "reg-hash", "ci-reg", now).unwrap());
    assert_eq!(
        find_live_content_file(&conn, "user-a", "reg-hash", 11, now)
            .unwrap()
            .unwrap()
            .id,
        "ci-reg"
    );

    // Another user cannot register a file they do not own.
    assert!(!record_owned_content_index(&conn, "user-b", "reg-hash", "ci-reg", now).unwrap());
    // Expired files are refused at registration time, not just lookup time.
    assert!(!record_owned_content_index(&conn, "user-a", "reg-hash", "ci-reg", now + 600).unwrap());
    // Unknown ids are a no-op.
    assert!(!record_owned_content_index(&conn, "user-a", "reg-hash", "missing", now).unwrap());

    let mut protected = content_index_record("ci-reg-prot", 11, now, now + 600);
    protected.password_hash = Some("$argon2id$hash".into());
    insert_file(&conn, &protected).unwrap();
    add_client_file(&conn, "user-a", &protected).unwrap();
    assert!(!record_owned_content_index(&conn, "user-a", "reg-hash", "ci-reg-prot", now).unwrap());

    let mut pending = content_index_record("ci-reg-pending", 11, now, now + 600);
    pending.status = FileRecord::STATUS_UPLOADING.into();
    insert_file(&conn, &pending).unwrap();
    add_client_file(&conn, "user-a", &pending).unwrap();
    assert!(
        !record_owned_content_index(&conn, "user-a", "reg-hash", "ci-reg-pending", now).unwrap()
    );

    let peer = FileRecord::new_peer(
        "ci-reg-peer".into(),
        "p.bin".into(),
        "application/octet-stream".into(),
        11,
        "tok-peer".into(),
        now,
        now + 600,
        "https://relay.example",
        "device".into(),
    );
    insert_file(&conn, &peer).unwrap();
    add_client_file(&conn, "user-a", &peer).unwrap();
    assert!(!record_owned_content_index(&conn, "user-a", "reg-hash", "ci-reg-peer", now).unwrap());
}

//! Server-side record of the parts issued for a parallel direct upload.
//!
//! `/upload/direct/parallel/reserve` mints the part ids; `/complete` must never
//! trust a client-supplied list, so the issued set is persisted here and read
//! back as the only authority for what may be concatenated.

use rusqlite::{Connection, Result, params};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParallelUploadPart {
    pub part_index: usize,
    pub part_id: String,
    pub part_size: u64,
}

/// Stores the whole issued set for `file_id` in one transaction.
pub fn insert_parallel_parts(
    conn: &Connection,
    file_id: &str,
    parts: &[ParallelUploadPart],
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO parallel_upload_parts (file_id, part_index, part_id, part_size)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for part in parts {
            stmt.execute(params![
                file_id,
                part.part_index as i64,
                part.part_id,
                part.part_size as i64
            ])?;
        }
    }
    tx.commit()
}

/// Ordered by `part_index`, which is the order the parts must be concatenated.
pub fn get_parallel_parts(conn: &Connection, file_id: &str) -> Result<Vec<ParallelUploadPart>> {
    let mut stmt = conn.prepare(
        "SELECT part_index, part_id, part_size
         FROM parallel_upload_parts
         WHERE file_id = ?1
         ORDER BY part_index",
    )?;
    let rows = stmt.query_map(params![file_id], |row| {
        Ok(ParallelUploadPart {
            part_index: row.get::<_, i64>(0)? as usize,
            part_id: row.get(1)?,
            part_size: row.get::<_, i64>(2)? as u64,
        })
    })?;
    rows.collect()
}

/// Called once the parent file is finished; rows are only useful while the
/// upload is still `uploading`.
pub fn delete_parallel_parts(conn: &Connection, file_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM parallel_upload_parts WHERE file_id = ?1",
        params![file_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_round_trip_in_index_order() {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init_db(&conn).unwrap();
        let parts = vec![
            ParallelUploadPart {
                part_index: 1,
                part_id: "part-b".into(),
                part_size: 20,
            },
            ParallelUploadPart {
                part_index: 0,
                part_id: "part-a".into(),
                part_size: 10,
            },
        ];
        insert_parallel_parts(&conn, "parent", &parts).unwrap();

        let loaded = get_parallel_parts(&conn, "parent").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].part_index, 0);
        assert_eq!(loaded[0].part_id, "part-a");
        assert_eq!(loaded[1].part_index, 1);
        assert_eq!(loaded[1].part_id, "part-b");

        delete_parallel_parts(&conn, "parent").unwrap();
        assert!(get_parallel_parts(&conn, "parent").unwrap().is_empty());
    }

    #[test]
    fn part_id_cannot_belong_to_two_parents() {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::init_db(&conn).unwrap();
        let part = ParallelUploadPart {
            part_index: 0,
            part_id: "shared".into(),
            part_size: 1,
        };
        insert_parallel_parts(&conn, "first", std::slice::from_ref(&part)).unwrap();
        assert!(insert_parallel_parts(&conn, "second", &[part]).is_err());
    }
}

use super::{CaptureError, CaptureService};
use crate::services::storage::{RawBlob, dib};
use rusqlite::{OptionalExtension, params};

impl CaptureService {
    /// 每批只解压一对外置位图。游标限定首次运行时的存量，新采集直接共享。
    pub(crate) fn compact_storage_batch(&self) -> Result<Option<(i64, i64)>, CaptureError> {
        let mut db = self.database.connect_rewrite()?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS storage_compaction (
            version INTEGER PRIMARY KEY,cursor INTEGER NOT NULL,end_id INTEGER NOT NULL);
            INSERT OR IGNORE INTO storage_compaction SELECT 1,0,coalesce(max(id),0) FROM clipboard_formats;")?;
        let (cursor, end): (i64, i64) = db.query_row(
            "SELECT cursor,end_id FROM storage_compaction WHERE version=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if cursor >= end {
            return Ok(None);
        }
        let mut next = cursor;
        {
            let mut query=db.prepare("SELECT id,byte_length FROM clipboard_formats WHERE id>?1 AND id<=?2 ORDER BY id LIMIT 32")?;
            let mut rows = query.query(params![cursor, end])?;
            let mut bytes = 0i64;
            while let Some(row) = rows.next()? {
                next = row.get(0)?;
                bytes = bytes.saturating_add(row.get::<_, i64>(1)?);
                if bytes >= 2 * 1024 * 1024 {
                    break;
                }
            }
            if next == cursor {
                next = end;
            }
        }
        let pair=db.query_row("SELECT d.id,d.uuid,v.uuid,d.blob_id,v.blob_id,
                a.sha256,a.byte_length,a.relative_path,b.sha256,b.byte_length,b.relative_path
            FROM clipboard_formats d JOIN clipboard_formats v ON v.item_id=d.item_id
                AND v.format_namespace='windows' AND v.format_key='CF_DIBV5'
            JOIN binary_blobs a ON a.id=d.blob_id JOIN binary_blobs b ON b.id=v.blob_id
            WHERE d.id>?1 AND d.id<=?2 AND d.format_namespace='windows' AND d.format_key='CF_DIB'
                AND d.dib_recipe IS NULL AND v.dib_recipe IS NULL AND d.format_kind='image' AND v.format_kind='image'
                AND a.storage_state='ready' AND b.storage_state='ready'
                AND a.sha256=d.data_hash AND b.sha256=v.data_hash AND a.byte_length=d.byte_length AND b.byte_length=v.byte_length
                AND a.byte_length<=268435456 AND b.byte_length<=268435456
            ORDER BY d.id LIMIT 1",params![cursor,next],|r| {
                let blob=|i:usize|->rusqlite::Result<RawBlob>{Ok(RawBlob::from_record(r.get(i)?,r.get::<_,i64>(i+1)? as u64,r.get::<_,String>(i+2)?))};
                Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,blob(5)?,blob(8)?))
            }).optional()?;
        let next = pair.as_ref().map_or(next, |p| p.0);
        let mut shared = None;
        if let Some((_, d, v, old, base, a, b)) = pair {
            let verified = self.blob_store.read(&a).and_then(|original| {
                self.blob_store
                    .read(&b)
                    .map(|bytes| dib::recipe(&original, &bytes))
            });
            match verified {
                Ok(Some(recipe)) => shared = Some((d, v, old, base, a, b, recipe)),
                Ok(None) => {}
                Err(error) => tracing::warn!(format_id=next,%error,"保留无法校验的历史位图"),
            }
        }
        let tx = db.transaction()?;
        if tx.execute(
            "UPDATE storage_compaction SET cursor=?1 WHERE version=1 AND cursor=?2",
            params![next, cursor],
        )? == 0
        {
            return Ok(None);
        }
        // 同一条 SQL 比较并截取，避免用读阶段的旧预览覆盖刚编辑的内容。
        tx.execute("UPDATE clipboard_formats SET preview_text=substr(preview_text,1,128),preview_shared=1
            WHERE id>?1 AND id<=?2 AND preview_shared=0 AND length(CAST(preview_text AS BLOB))>512
            AND preview_text=(SELECT preview_text FROM clipboard_items WHERE id=clipboard_formats.item_id)",params![cursor,next])?;
        let mut unused = None;
        if let Some((d, v, old, base, a, b, recipe)) = shared {
            let changed=tx.execute("UPDATE clipboard_formats SET dib_recipe=?1,blob_id=?2 WHERE uuid=?3 AND blob_id=?4 AND dib_recipe IS NULL AND data_hash=?5
                AND EXISTS(SELECT 1 FROM clipboard_formats v WHERE v.item_id=clipboard_formats.item_id AND v.uuid=?6 AND v.blob_id=?2 AND v.data_hash=?7 AND v.dib_recipe IS NULL)",params![recipe,base,d,old,a.sha256(),v,b.sha256()])?!=0;
            if changed {
                unused = Some((old, a));
            }
        }
        tx.commit()?;
        // 在独立写事务中重新判断引用，避免回收被并发采集或其他条目复用的文件。
        if let Some((id, blob)) = unused {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if tx.execute("DELETE FROM binary_blobs WHERE id=?1 AND sha256=?2 AND NOT EXISTS(SELECT 1 FROM clipboard_formats WHERE blob_id=?1)",params![id,blob.sha256()])?!=0 {
                self.blob_store.delete_if_unreferenced(&blob,0)?;
            }
            tx.commit()?;
        }
        Ok(Some((next, end)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{
        capture::mock::MockClipboardSource, database::Database, storage::RawBlobStore,
    };
    #[test]
    fn resumes_legacy_preview_compaction_without_replacing_distinct_text() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open(dir.path().join("test.sqlite3")).unwrap();
        let store = RawBlobStore::new(dir.path()).unwrap();
        let capture = CaptureService::new(database.clone(), store.clone());
        for i in 0..33 {
            capture
                .store_captured_clipboard(
                    &MockClipboardSource::text(&format!("{i}{}", "文".repeat(600))).capture(),
                )
                .unwrap();
        }
        let c = database.connect_write().unwrap();
        c.execute("UPDATE clipboard_formats SET preview_text=(SELECT preview_text FROM clipboard_items WHERE id=item_id),preview_shared=0",[]).unwrap();
        c.execute(
            "UPDATE clipboard_formats SET preview_text=preview_text || '差异' WHERE id=1",
            [],
        )
        .unwrap();
        assert_eq!(capture.compact_storage_batch().unwrap(), Some((32, 33)));
        let resumed = CaptureService::new(database, store);
        assert_eq!(resumed.compact_storage_batch().unwrap(), Some((33, 33)));
        assert_eq!(resumed.compact_storage_batch().unwrap(), None);
        assert_eq!(
            c.query_row(
                "SELECT sum(preview_shared) FROM clipboard_formats",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            32
        );
        assert!(
            c.query_row(
                "SELECT preview_text FROM clipboard_formats WHERE id=1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap()
            .ends_with("差异")
        );
    }
}

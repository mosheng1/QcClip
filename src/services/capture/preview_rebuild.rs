use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use unicode_segmentation::UnicodeSegmentation;

use super::{CaptureError, CaptureService, preview::decode_text};
use crate::{
    domain::capture::{FormatKind, FormatRole, RawFormat, classify_format_role},
    services::storage::RawBlob,
};

impl CaptureService {
    // 先检查断点，让主窗口在统计总数或读取首批原文前就能展示任务。
    pub(crate) fn preview_rebuild_pending(&self) -> Result<bool, CaptureError> {
        let db = self.database.connect_rewrite()?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS text_preview_rebuild (
                version INTEGER PRIMARY KEY, cursor INTEGER NOT NULL, end_id INTEGER NOT NULL,
                completed INTEGER NOT NULL, total INTEGER NOT NULL)",
        )?;
        db.execute(
            "INSERT OR IGNORE INTO text_preview_rebuild
             SELECT 1, 0, 0, 0, 0 WHERE NOT EXISTS (SELECT 1 FROM clipboard_formats WHERE format_kind = 'text')",
            [],
        )?;
        Ok(db.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM text_preview_rebuild WHERE version = 1 AND cursor >= end_id)",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn rebuild_preview_batch(&self) -> Result<Option<(i64, i64, bool)>, CaptureError> {
        let mut db = self.database.connect_rewrite()?;
        let state: Option<(i64, i64, i64, i64)> = db.query_row(
            "SELECT cursor, end_id, completed, total FROM text_preview_rebuild WHERE version = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?;
        let Some((mut cursor, end, mut completed, total)) = state else {
            let (end, total): (i64, i64) = db.query_row(
                "SELECT coalesce(max(id), 0), count(*) FROM clipboard_formats WHERE format_kind = 'text'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            db.execute(
                "INSERT OR IGNORE INTO text_preview_rebuild VALUES (1, 0, ?1, 0, ?2)",
                params![end, total],
            )?;
            return Ok((total > 0).then_some((0, total, false)));
        };
        if cursor >= end {
            return Ok(None);
        }
        let previous = cursor;
        let mut changes = Vec::new();
        let mut bytes = 0_i64;
        {
            let mut statement = db.prepare(
                "SELECT f.id, f.uuid, f.item_id, f.is_primary, f.format_namespace, f.format_key,
                        f.format_name, f.encoding, f.byte_length, f.data_hash, f.inline_data,
                        b.relative_path, CAST(f.preview_text AS BLOB)
                 FROM clipboard_formats f NOT INDEXED LEFT JOIN binary_blobs b ON b.id = f.blob_id
                 WHERE f.id > ?1 AND f.id <= ?2 AND f.format_kind = 'text' AND f.preview_shared=0 ORDER BY f.id LIMIT 100",
            )?;
            let mut rows = statement.query(params![cursor, end])?;
            while bytes < 2 * 1024 * 1024 {
                let Some(row) = rows.next()? else {
                    if cursor == previous {
                        cursor = end;
                    }
                    break;
                };
                cursor = row.get(0)?;
                completed += 1;
                let length: i64 = row.get(8)?;
                bytes += length;
                let Some(old) = row.get::<_, Option<Vec<u8>>>(12)? else {
                    continue;
                };
                let key: String = row.get(5)?;
                let name: String = row.get(6)?;
                if classify_format_role(FormatKind::Text, &key, &name) != FormatRole::PlainText {
                    continue;
                }
                let Some(hash) = row.get::<_, Option<[u8; 32]>>(9)? else {
                    continue;
                };
                let data = if let Some(data) = row.get::<_, Option<Vec<u8>>>(10)? {
                    if Sha256::digest(&data)[..] != hash {
                        continue;
                    }
                    data
                } else if let Some(path) = row.get::<_, Option<String>>(11)? {
                    let blob = RawBlob::from_record(hash, length as u64, path);
                    let Ok(data) = self.blob_store.read(&blob) else {
                        tracing::warn!(format_id = cursor, "无法读取原文，保留旧预览");
                        continue;
                    };
                    data
                } else {
                    continue;
                };
                let mut format = RawFormat::captured(
                    row.get::<_, String>(4)?,
                    key,
                    name,
                    FormatKind::Text,
                    data,
                    0,
                    true,
                );
                format.encoding = row.get(7)?;
                let text = decode_text(&format);
                let text = text.trim_matches('\0');
                // 无效 UTF-8 预览从校验过的原文恢复，正常预览只修复首尾空白。
                let restore = match std::str::from_utf8(&old) {
                    Ok(previous) => {
                        !previous.is_empty() && text != previous && text.trim() == previous
                    }
                    Err(_) => !text.trim().is_empty(),
                };
                if restore {
                    changes.push((
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, bool>(3)?,
                        hash,
                        old,
                        text.to_owned(),
                        text.graphemes(true).count() as i64,
                    ));
                }
            }
        }
        let tx = db.transaction()?;
        if tx.execute(
            "UPDATE text_preview_rebuild SET cursor = ?1, completed = ?2
             WHERE version = 1 AND cursor = ?3",
            params![cursor, completed, previous],
        )? == 0
        {
            return Ok(None);
        }
        let mut changed = false;
        for (uuid, item, primary, hash, old, text, count) in changes {
            if tx.execute(
                "UPDATE clipboard_formats SET preview_text = ?1, preview_char_count = ?2
                WHERE uuid = ?3 AND data_hash = ?4 AND CAST(preview_text AS BLOB) = ?5 AND is_primary = ?6",
                params![text, count, uuid, hash, old, primary],
            )? == 0
            {
                continue;
            }
            changed = true;
            if primary {
                tx.execute(
                    "UPDATE clipboard_items SET preview_text = ?1, preview_char_count = ?2
                    WHERE id = ?3 AND CAST(preview_text AS BLOB) = ?4",
                    params![text, count, item, old],
                )?;
            }
        }
        tx.commit()?;
        Ok(Some((
            if cursor >= end {
                total
            } else {
                completed.min(total - 1)
            },
            total,
            changed,
        )))
    }
}

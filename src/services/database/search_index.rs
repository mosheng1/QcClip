use rusqlite::{Connection, TransactionBehavior, params, types::ValueRef};

#[path = "search_index/terms.rs"]
mod terms;

const BATCH_SIZE: i64 = 16;

// 派生索引不保存正文、词频或位置；原文始终是最终匹配和高亮的依据。
pub(super) fn ensure_schema(connection: &Connection) -> rusqlite::Result<()> {
    let transaction = connection.unchecked_transaction()?;
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS clipboard_search_meta(
             slot INTEGER PRIMARY KEY CHECK(slot=1), cursor INTEGER NOT NULL);
         INSERT OR IGNORE INTO clipboard_search_meta VALUES(1, 0);
         CREATE VIRTUAL TABLE IF NOT EXISTS clipboard_search_fts USING fts5(
             terms, content='', contentless_delete=1, detail=none, tokenize='ascii');
         CREATE TABLE IF NOT EXISTS clipboard_search_pending(
             item_id INTEGER PRIMARY KEY REFERENCES clipboard_items(id) ON DELETE CASCADE);
         CREATE TABLE IF NOT EXISTS clipboard_search_fallback(
             item_id INTEGER PRIMARY KEY REFERENCES clipboard_items(id) ON DELETE CASCADE);",
    )?;
    // 触发器仅使用内建 SQL，旧版应用写入、同步和数据导入也会使索引失效。
    for (table, id, fields) in [
        ("clipboard_items", "id", "preview_text"),
        (
            "clipboard_formats",
            "item_id",
            "item_id,preview_text,preview_shared",
        ),
        (
            "clipboard_history",
            "item_id",
            "item_id,last_source_app_name",
        ),
        ("clipboard_item_notes", "item_id", "item_id,note_text"),
        ("sync_sources", "item_id", "item_id,app_name,device_name"),
    ] {
        transaction.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS search_{table}_insert AFTER INSERT ON {table} BEGIN
                 INSERT INTO clipboard_search_pending VALUES(NEW.{id}) ON CONFLICT(item_id) DO NOTHING; END;
             CREATE TRIGGER IF NOT EXISTS search_{table}_update AFTER UPDATE OF {fields} ON {table} BEGIN
                 INSERT INTO clipboard_search_pending SELECT OLD.{id}
                     WHERE EXISTS(SELECT 1 FROM clipboard_items WHERE id=OLD.{id}) ON CONFLICT(item_id) DO NOTHING;
                 INSERT INTO clipboard_search_pending VALUES(NEW.{id}) ON CONFLICT(item_id) DO NOTHING; END;"
        ))?;
        if table == "clipboard_items" {
            transaction.execute_batch(
                "CREATE TRIGGER IF NOT EXISTS search_clipboard_items_delete AFTER DELETE ON clipboard_items BEGIN
                     DELETE FROM clipboard_search_fts WHERE rowid=OLD.id; END;",
            )?;
        } else {
            transaction.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS search_{table}_delete AFTER DELETE ON {table} BEGIN
                     INSERT INTO clipboard_search_pending SELECT OLD.{id}
                         WHERE EXISTS(SELECT 1 FROM clipboard_items WHERE id=OLD.{id}) ON CONFLICT(item_id) DO NOTHING; END;"
            ))?;
        }
    }
    transaction.commit()
}

pub(super) fn candidate_filter(
    connection: &Connection,
    pattern: &str,
) -> rusqlite::Result<Option<String>> {
    let installed: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='clipboard_search_fts')",
        [], |row| row.get(0),
    )?;
    if !installed {
        return Ok(None);
    }
    #[cfg(not(test))]
    if connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM clipboard_search_pending)
             OR coalesce((SELECT max(id) FROM clipboard_items),0) > (SELECT cursor FROM clipboard_search_meta WHERE slot=1)",
        [], |row| row.get::<_,bool>(0),
    )? {
        schedule(connection);
    }
    let Some(expression) = terms::query(pattern) else {
        return Ok(None);
    };
    // 表达式只包含十六进制编码 token 和固定操作符，不插入用户 SQL。
    // 未建好、刚编辑、超出索引上限的记录始终回退原文，读快照内无漏检窗口。
    Ok(Some(format!(
        "(i.id > (SELECT cursor FROM clipboard_search_meta WHERE slot=1) OR i.id IN (
            SELECT rowid FROM clipboard_search_fts WHERE clipboard_search_fts MATCH '{expression}'
            UNION SELECT item_id FROM clipboard_search_pending
                WHERE item_id <= (SELECT cursor FROM clipboard_search_meta WHERE slot=1)
            UNION SELECT item_id FROM clipboard_search_fallback))"
    )))
}

// 每批读取和写入在同一短事务内完成，避免并发编辑后清除新的失效标记。
pub(super) fn index_batch(connection: &mut Connection) -> rusqlite::Result<usize> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let cursor: i64 = transaction.query_row(
        "SELECT cursor FROM clipboard_search_meta WHERE slot=1",
        [],
        |row| row.get(0),
    )?;
    let ids = {
        let mut statement = transaction.prepare(
            "SELECT item_id FROM clipboard_search_pending WHERE item_id <= ?1
             UNION ALL SELECT id FROM clipboard_items WHERE id > ?1 ORDER BY 1 LIMIT ?2",
        )?;
        statement
            .query_map(params![cursor, BATCH_SIZE], |row| row.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut content = transaction.prepare(
        "SELECT CASE WHEN octet_length(text)>262144 THEN NULL ELSE text END,
                coalesce(octet_length(text)>262144,0) FROM (
         SELECT preview_text AS text FROM clipboard_items WHERE id=?1
         UNION ALL SELECT preview_text FROM clipboard_formats WHERE item_id=?1 AND preview_shared=0
         UNION ALL SELECT note_text FROM clipboard_item_notes WHERE item_id=?1
         UNION ALL SELECT last_source_app_name FROM clipboard_history WHERE item_id=?1
         UNION ALL SELECT app_name FROM sync_sources WHERE item_id=?1
         UNION ALL SELECT device_name FROM sync_sources WHERE item_id=?1)",
    )?;
    let mut next_cursor = cursor;
    for &id in &ids {
        let mut document = terms::Document::default();
        let mut rows = content.query([id])?;
        while let Some(row) = rows.next()? {
            if row.get::<_, bool>(1)? {
                document.mark_overflow();
                break;
            }
            if let ValueRef::Text(bytes) | ValueRef::Blob(bytes) = row.get_ref(0)? {
                document.add(bytes);
            }
            if document.overflowed() {
                break;
            }
        }
        transaction.execute("DELETE FROM clipboard_search_fts WHERE rowid=?1", [id])?;
        match document.finish() {
            Some(terms) => {
                transaction.execute(
                    "INSERT INTO clipboard_search_fts(rowid,terms) VALUES(?1,?2)",
                    params![id, terms],
                )?;
                transaction.execute(
                    "DELETE FROM clipboard_search_fallback WHERE item_id=?1",
                    [id],
                )?;
            }
            None => {
                transaction.execute(
                    "INSERT OR IGNORE INTO clipboard_search_fallback VALUES(?1)",
                    [id],
                )?;
            }
        }
        transaction.execute(
            "DELETE FROM clipboard_search_pending WHERE item_id=?1",
            [id],
        )?;
        next_cursor = next_cursor.max(id);
    }
    drop(content);
    if next_cursor != cursor {
        transaction.execute(
            "UPDATE clipboard_search_meta SET cursor=?1 WHERE slot=1",
            [next_cursor],
        )?;
    }
    transaction.commit()?;
    Ok(ids.len())
}

#[cfg(not(test))]
fn schedule(connection: &Connection) {
    use std::{
        collections::HashSet,
        path::PathBuf,
        sync::{LazyLock, Mutex},
    };
    static RUNNING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);
    let Some(path) = connection
        .path()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
    else {
        return;
    };
    if !RUNNING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(path.clone())
    {
        return;
    }
    let worker_path = path.clone();
    let spawn = std::thread::Builder::new()
        .name("clipboard-search-index".into())
        .spawn(move || {
            let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                let database = {
                    let _operation = crate::services::data_runtime::begin_operation()?;
                    super::Database::open(&worker_path)?
                };
                loop {
                    let count = {
                        let mut connection = database.connect_write()?;
                        // 专用连接限制页缓存和临时数据；每批释放连接，允许导入切换数据。
                        connection
                            .execute_batch("PRAGMA cache_size=-2048; PRAGMA temp_store=FILE;")?;
                        index_batch(&mut connection)?
                    };
                    if count == 0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Ok(())
            })();
            if let Err(error) = result {
                tracing::debug!("搜索索引构建暂停：{error}");
            }
            RUNNING
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&worker_path);
        });
    if let Err(error) = spawn {
        RUNNING
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&path);
        tracing::warn!("无法启动搜索索引任务：{error}");
    }
}

#[cfg(test)]
#[path = "search_index/tests.rs"]
mod tests;

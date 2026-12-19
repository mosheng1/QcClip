use crate::services::{capture::CaptureService, database::Database, storage::RawBlobStore};
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Status {
    Ready,
    Confirm,
    Resume,
}

pub(crate) fn status(root: &Path) -> Result<Status> {
    let path = root.join("qcclip.sqlite3");
    if !path.try_exists()? {
        return Ok(Status::Ready);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if matches!(version, 1 | 2) {
        return Ok(Status::Confirm);
    }
    if version == 3 && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='storage_compaction')",
        [], |r|r.get::<_,bool>(0),
    )? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM storage_compaction WHERE version=1)",
        [], |r|r.get::<_,bool>(0),
    )? {
        return Ok(Status::Resume);
    }
    Ok(Status::Ready)
}

pub(crate) fn run(root: &Path, mut progress: impl FnMut(&'static str, u64, u64)) -> Result<String> {
    progress("正在升级数据库结构", 0, 0);
    if super::apply_pending_import(root)? && status(root)? == Status::Ready {
        return Ok("已应用暂存的导入数据。".into());
    }
    optimize(root, |phase, done, total| {
        progress(phase, done, total);
        true
    })
}

// 导入副本只做存储升级，不能进入启动时的本机暂存导入流程。
pub(crate) fn optimize(
    root: &Path,
    mut report: impl FnMut(&'static str, u64, u64) -> bool,
) -> Result<String> {
    let mut progress = |phase, done, total| -> Result<()> {
        if report(phase, done, total) {
            Ok(())
        } else {
            Err("操作已取消".into())
        }
    };
    let db = Database::open(root.join("qcclip.sqlite3"))?;
    let store = RawBlobStore::new(root)?;
    let capture = CaptureService::new(db.clone(), store);
    let conn = db.connect_rewrite()?;
    if capture.preview_rebuild_pending()? {
        progress("正在修复历史文本预览", 0, 0)?;
        while let Some((done, total, _)) = capture.rebuild_preview_batch()? {
            progress("正在修复历史文本预览", done as u64, total as u64)?;
        }
    }
    let (mut cursor, end): (i64, i64) = conn.query_row(
        "SELECT cursor,end_id FROM storage_compaction WHERE version=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (mut done, total): (i64, i64) = conn.query_row(
        "SELECT count(*) FILTER (WHERE id<=?1),count(*) FROM clipboard_formats WHERE id<=?2",
        [cursor, end],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    progress("正在优化剪贴板存储", done as u64, total as u64)?;
    let mut count =
        conn.prepare("SELECT count(*) FROM clipboard_formats WHERE id>?1 AND id<=?2")?;
    while let Some((next, _)) = capture.compact_storage_batch()? {
        done += count.query_row([cursor, next], |r| r.get::<_, i64>(0))?;
        cursor = next;
        progress("正在优化剪贴板存储", done as u64, total as u64)?;
    }
    progress("正在检查数据完整性", 0, 0)?;
    if cursor < end
        || conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? != "ok"
        || conn.prepare("PRAGMA foreign_key_check")?.exists([])?
    {
        return Err("数据完整性检查未通过，已保留升级进度。请检查原始数据或恢复备份。".into());
    }
    let (images, text): (i64, i64) = conn.query_row(
        "SELECT count(dib_recipe),count(*) FILTER (WHERE preview_shared=1) FROM clipboard_formats",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    conn.execute(
        "DELETE FROM storage_compaction WHERE version=1 AND cursor>=end_id",
        [],
    )?;
    Ok(format!(
        "已处理 {total} 个格式，共享 {images} 个位图和 {text} 个文本预览。"
    ))
}

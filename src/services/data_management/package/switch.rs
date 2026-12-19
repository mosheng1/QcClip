use super::{ImportMode, Result, Scope, snapshot};
use rusqlite::Connection;
use std::{fs, io::Write, path::Path};
// 仅替换可变目录。数据库事务内记录交接 ID，崩溃重启时按提交结果决定恢复方向。
const SWITCH: &str = ".package-switch";
const MUTABLE: [&str; 3] = ["config.json", "sound", "image_library"];

pub(crate) fn recover(root: &Path) -> Result<()> {
    let switch = root.join(SWITCH);
    if !switch.try_exists()? {
        return Ok(());
    }
    let marker = switch.join("ready");
    if marker.try_exists()? {
        let id = fs::read_to_string(&marker)?;
        let db = Connection::open_with_flags(
            root.join("qcclip.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let committed = db.table_exists(Some(rusqlite::MAIN_DB), c"package_commit")?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM package_commit WHERE id=?1)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?;
        if !committed {
            for name in MUTABLE {
                let old = switch.join("old").join(name);
                let current = root.join(name);
                if old.try_exists()? || switch.join("absent").join(name).try_exists()? {
                    if current.try_exists()? {
                        super::super::remove_imported_entry(&current)?;
                    }
                    if old.try_exists()? {
                        super::super::rename_with_retry(&old, &current)?;
                    }
                }
            }
        }
        fs::remove_file(marker)?;
    }
    // 已完成提交或回滚，残留的暂存文件可在下次导入前重试清理。
    if let Err(error) = fs::remove_dir_all(switch) {
        tracing::warn!(%error, "清理导入暂存目录失败");
    }
    Ok(())
}

pub(super) fn prepare(root: &Path, source: &Path, scope: &Scope, mode: ImportMode) -> Result<()> {
    let dir = root.join(SWITCH);
    fs::create_dir(&dir)?;
    let new = dir.join("new");
    fs::create_dir(&new)?;
    if scope.settings {
        if source.join("config.json").is_file() {
            snapshot::copy_file(source, &new, "config.json")?;
        }
        if source.join("sound").is_dir() {
            snapshot::copy_directory(root, &new, "sound")?;
            snapshot::copy_directory(source, &new, "sound")?;
        }
    }
    if scope.gallery {
        if mode == ImportMode::Merge {
            snapshot::copy_directory(root, &new, "image_library")?;
        }
        snapshot::merge_gallery(source, &new, mode)?;
    }
    Ok(())
}

pub(super) fn publish(db: &Connection, root: &Path) -> Result<()> {
    let dir = root.join(SWITCH);
    let id = uuid::Uuid::new_v4().to_string();
    db.execute_batch("CREATE TABLE IF NOT EXISTS main.package_commit(id TEXT PRIMARY KEY); DELETE FROM main.package_commit;")?;
    db.execute("INSERT INTO main.package_commit VALUES(?1)", [&id])?;
    let old = dir.join("old");
    let absent = dir.join("absent");
    fs::create_dir(&old)?;
    fs::create_dir(&absent)?;
    for name in MUTABLE {
        if dir.join("new").join(name).try_exists()? && !root.join(name).try_exists()? {
            fs::write(absent.join(name), [])?;
        }
    }
    let mut marker = atomic_write_file::AtomicWriteFile::open(dir.join("ready"))?;
    marker.write_all(id.as_bytes())?;
    marker.as_file().sync_all()?;
    marker.commit()?;
    for name in MUTABLE {
        let new = dir.join("new").join(name);
        if !new.try_exists()? {
            continue;
        }
        let current = root.join(name);
        if current.try_exists()? {
            super::super::rename_with_retry(&current, &old.join(name)).map_err(|e| {
                super::super::import_io_error(e, "备份原数据", name.as_ref(), &current)
            })?;
        }
        super::super::rename_with_retry(&new, &current)?;
    }
    Ok(())
}

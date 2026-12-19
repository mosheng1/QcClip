use super::{DataManagementService, ExportOptions, ImportMode, Manifest, Result, Scope, invalid};
use crate::services::{
    database::Database,
    storage::{RawBlob, RawBlobStore},
};
use rusqlite::Connection;
use std::{fs, path::Path, time::Duration};

pub(super) fn copy_current(
    job: &super::PackageJob,
    service: &DataManagementService,
    target: &Path,
) -> Result<()> {
    copy_database(job, service, target)?;
    for path in super::super::managed_files(&service.data_root)? {
        job.check()?;
        let relative = path
            .strip_prefix(&service.data_root)
            .map_err(|_| super::Error::Message("数据目录无效".into()))?;
        if relative.components().count() == 1
            && relative.to_string_lossy().starts_with("qcclip.sqlite3")
        {
            continue;
        }
        copy_file(&service.data_root, target, &relative.to_string_lossy())?;
    }
    Ok(())
}

fn copy_database(
    job: &super::PackageJob,
    service: &DataManagementService,
    target: &Path,
) -> Result<()> {
    let source = service.database.connect_read()?;
    let writable = service.database.connect()?;
    if !Database::maintenance_supported(&writable)? {
        return invalid("较新结构的数据库请使用新版程序导出");
    }
    let mut destination = Connection::open(target.join("qcclip.sqlite3"))?;
    copy_pages(job, &source, &mut destination)?;
    destination.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(())
}

pub(crate) fn copy_pages(
    job: &super::PackageJob,
    source: &Connection,
    destination: &mut Connection,
) -> Result<()> {
    use rusqlite::backup::{Backup, StepResult};
    let backup = Backup::new(source, destination)?;
    let label = job.progress().label;
    let mut retries = 0;
    loop {
        let step = backup.step(512)?;
        let pages = backup.progress();
        job.report(
            label,
            (pages.pagecount - pages.remaining) as u64,
            pages.pagecount as u64,
        )?;
        match step {
            StepResult::Done => break,
            StepResult::More => retries = 0,
            _ if retries < 100 => {
                retries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => return invalid("数据库正在使用，请稍后重试"),
        }
    }
    Ok(())
}

pub(super) fn export(
    job: &super::PackageJob,
    service: &DataManagementService,
    root: &Path,
    options: &ExportOptions,
) -> Result<Manifest> {
    if !options.scope.history && !options.scope.favorites {
        // 仅设置或图库时，包仍需携带一个有效的空数据库。
        Database::open(root.join("qcclip.sqlite3"))?;
        copy_options(service, root, options)?;
        return manifest(root, options.scope.clone(), false);
    }
    copy_database(job, service, root)?;
    let mut db = Connection::open(root.join("qcclip.sqlite3"))?;
    job.observe_sql(&db)?;
    db.execute_batch("PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction()?;
    if !options.scope.history {
        tx.execute("DELETE FROM clipboard_history", [])?;
    } else if let Some(days) = options.history_days {
        if days == 0 || days > 36500 {
            return invalid("历史天数应为 1–36500");
        }
        let cutoff = chrono::Utc::now().timestamp_millis() - i64::from(days) * 86_400_000;
        tx.execute(
            "DELETE FROM clipboard_history WHERE last_seen_at < ?1",
            [cutoff],
        )?;
    }
    if !options.scope.favorites {
        tx.execute("DELETE FROM favorites", [])?;
    } else if !options.favorite_tags.is_empty() {
        tx.execute_batch("CREATE TEMP TABLE selected_tags (id INTEGER PRIMARY KEY);")?;
        for tag in &options.favorite_tags {
            tx.execute("INSERT OR IGNORE INTO selected_tags VALUES (?1)", [tag])?;
        }
        tx.execute("DELETE FROM favorites WHERE NOT EXISTS (SELECT 1 FROM clipboard_item_tags t JOIN selected_tags s ON s.id=t.tag_id WHERE t.item_id=favorites.item_id)", [])?;
    }
    tx.execute_batch("DELETE FROM clipboard_items WHERE id NOT IN (SELECT item_id FROM favorites UNION SELECT item_id FROM clipboard_history);
        DELETE FROM tags WHERE id NOT IN (SELECT tag_id FROM clipboard_item_tags);
        DELETE FROM application_icon_cache;
        DELETE FROM application_icon_assets WHERE id NOT IN (SELECT last_source_app_icon_id FROM clipboard_history WHERE last_source_app_icon_id IS NOT NULL);
        DELETE FROM binary_blobs WHERE id NOT IN (SELECT blob_id FROM clipboard_formats WHERE blob_id IS NOT NULL);
        DELETE FROM sync_items; DELETE FROM sync_watermarks; DELETE FROM sync_receipts; DELETE FROM sync_local_activity; DELETE FROM legacy_import_records;")?;
    tx.commit()?;
    let mut resources = Vec::new();
    for table in ["binary_blobs", "application_icon_assets"] {
        let mut statement = db.prepare(&format!("SELECT relative_path FROM {table}"))?;
        resources.extend(
            statement
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?,
        );
    }
    let store =
        RawBlobStore::new(&service.data_root).map_err(super::DataManagementError::Storage)?;
    let canonical_root = dunce::canonicalize(&service.data_root)?;
    for item in managed_ids(&db)? {
        if let Some(paths) =
            crate::services::sync::managed_file_list(&db, &store, &service.data_root, item)?
        {
            for path in paths {
                resources.push(
                    path.strip_prefix(&canonical_root)
                        .map_err(|_| super::Error::Message("受管理文件路径无效".into()))?
                        .to_string_lossy()
                        .to_string(),
                );
            }
        }
    }
    resources.sort_unstable();
    resources.dedup();
    let total = resources.len() as u64;
    for (n, relative) in resources.into_iter().enumerate() {
        job.report("package.snapshot", n as u64, total)?;
        copy_file(&service.data_root, root, &relative)?;
    }
    copy_options(service, root, options)?;
    db.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
    drop(db);
    manifest(
        root,
        options.scope.clone(),
        options.history_days.is_some() || !options.favorite_tags.is_empty(),
    )
}

fn copy_options(
    service: &DataManagementService,
    root: &Path,
    options: &ExportOptions,
) -> Result<()> {
    if options.scope.settings && service.data_root.join("config.json").is_file() {
        copy_file(&service.data_root, root, "config.json")?;
        copy_directory(&service.data_root, root, "sound")?;
    }
    if options.scope.gallery {
        copy_directory(&service.data_root, root, "image_library")?;
    }
    Ok(())
}

pub(super) fn manifest(root: &Path, scope: Scope, filtered: bool) -> Result<Manifest> {
    let connection = Connection::open(root.join("qcclip.sqlite3"))?;
    Ok(Manifest {
        version: 2,
        full_backup: false,
        created_at: chrono::Utc::now().timestamp_millis(),
        scope,
        history_count: connection.query_row("SELECT COUNT(*) FROM clipboard_history", [], |r| {
            r.get::<_, i64>(0)
        })? as u64,
        favorite_count: connection
            .query_row("SELECT COUNT(*) FROM favorites", [], |r| r.get::<_, i64>(0))?
            as u64,
        filtered,
    })
}

pub(super) fn validate(job: &super::PackageJob, root: &Path, manifest: &Manifest) -> Result<()> {
    if !root.join("qcclip.sqlite3").is_file() {
        return invalid("数据包缺少数据库");
    }
    job.report("package.checking", 0, 0)?;
    let db = Database::open(root.join("qcclip.sqlite3"))?;
    let writable = db.connect()?;
    if !Database::maintenance_supported(&writable)? {
        return invalid("请使用新版程序导入此数据包");
    }
    drop(writable);
    let connection = db.connect_read()?;
    job.observe_sql(&connection)?;
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if integrity != "ok" || connection.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return invalid("数据包数据库完整性校验失败");
    }
    let actual = self::manifest(root, manifest.scope.clone(), manifest.filtered)?;
    if actual.history_count != manifest.history_count
        || actual.favorite_count != manifest.favorite_count
    {
        return invalid("数据包清单与实际内容不一致");
    }
    let store = RawBlobStore::new(root).map_err(super::DataManagementError::Storage)?;
    let mut statement = connection.prepare(
        "SELECT sha256,byte_length,relative_path FROM binary_blobs b
         WHERE NOT EXISTS(SELECT 1 FROM clipboard_formats f WHERE f.blob_id=b.id AND f.dib_recipe IS NOT NULL)",
    )?;
    let mut blobs = statement.query_map([], |r| {
        Ok(RawBlob::from_record(
            r.get(0)?,
            r.get::<_, i64>(1)? as u64,
            r.get::<_, String>(2)?,
        ))
    })?;
    // 共享位图按还原次数计数，不再额外计算已随还原校验的基础资源。
    let total: i64 = connection.query_row(
        "SELECT (SELECT count(*) FROM binary_blobs) + (SELECT count(*) FROM application_icon_assets)
              + count(*) FILTER (WHERE storage_kind='inline')
              + count(dib_recipe) - count(DISTINCT blob_id) FILTER (WHERE dib_recipe IS NOT NULL)
         FROM clipboard_formats",
        [],
        |r| r.get(0),
    )?;
    job.report("package.checking", 0, total as u64)?;
    // 普通资源按流校验，最多两个工作线程。需要完整还原的共享位图仍串行处理。
    loop {
        let batch = blobs
            .by_ref()
            .take(512)
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if batch.is_empty() {
            break;
        }
        let verify = |part: &[RawBlob]| -> Result<()> {
            for blob in part {
                job.check()?;
                store
                    .verify(blob)
                    .map_err(super::DataManagementError::Storage)?;
                job.advance();
            }
            Ok(())
        };
        if batch.len() < 64 {
            verify(&batch)?;
        } else {
            let (left, right) = batch.split_at(batch.len() / 2);
            std::thread::scope(|scope| -> Result<()> {
                let worker = scope.spawn(|| verify(left));
                let result = verify(right);
                worker
                    .join()
                    .map_err(|_| super::Error::Message("资源校验任务意外结束".into()))??;
                result
            })?;
        }
    }
    use sha2::{Digest, Sha256};
    let mut inline_statement = connection.prepare(
        "SELECT inline_data, data_hash FROM clipboard_formats WHERE storage_kind='inline'",
    )?;
    let mut inline_rows = inline_statement.query([])?;
    while let Some(row) = inline_rows.next()? {
        job.check()?;
        let bytes: Vec<u8> = row.get(0)?;
        let hash: Vec<u8> = row.get(1)?;
        if hash != Sha256::digest(&bytes).as_slice() {
            return invalid("数据包内的剪贴板内容校验失败");
        }
        job.advance();
    }
    let mismatch: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM clipboard_formats f JOIN binary_blobs b ON b.id=f.blob_id WHERE f.dib_recipe IS NULL AND (f.data_hash<>b.sha256 OR f.byte_length<>b.byte_length))", [], |r| r.get(0))?;
    if mismatch {
        return invalid("数据包资源与剪贴板格式不一致");
    }
    // 共享位图的 read 已校验基础资源的长度及哈希，再逐条校验还原结果。
    let mut shared = connection.prepare("SELECT b.sha256,b.byte_length,b.relative_path,f.dib_recipe,f.byte_length,f.data_hash FROM clipboard_formats f JOIN binary_blobs b ON b.id=f.blob_id WHERE f.dib_recipe IS NOT NULL")?;
    let mut shared_rows = shared.query([])?;
    while let Some(row) = shared_rows.next()? {
        job.check()?;
        let blob = RawBlob::from_record(
            row.get(0)?,
            row.get::<_, i64>(1)? as u64,
            row.get::<_, String>(2)?,
        );
        let recipe = crate::services::storage::dib::DibRecipe::read(row, 3)?;
        store
            .read(&blob)
            .and_then(|bytes| crate::services::storage::dib::restore(bytes, recipe))
            .map_err(super::DataManagementError::Storage)?;
        job.advance();
    }
    let mut icons =
        connection.prepare("SELECT relative_path,sha256 FROM application_icon_assets")?;
    let mut rows = icons.query([])?;
    while let Some(row) = rows.next()? {
        job.check()?;
        let relative = row.get::<_, String>(0)?.replace('\\', "/");
        if !relative.starts_with("data/app-icons/") || relative.split('/').count() != 3 {
            return invalid("数据包图标路径无效");
        }
        let path = super::super::safe_join(root, &relative)?;
        if super::super::hash_file(&path)? != row.get::<_, [u8; 32]>(1)? {
            return invalid("数据包图标校验失败");
        }
        job.advance();
    }
    if manifest.scope.settings && root.join("config.json").exists() {
        let _: crate::config::AppConfig =
            serde_json::from_slice(&fs::read(root.join("config.json"))?)?;
    }
    // 不读取普通文件引用指向的本机文件，只验证包内受管理的同步文件。
    for id in managed_ids(&connection)? {
        job.check()?;
        crate::services::sync::managed_file_list(&connection, &store, root, id)?;
    }
    Ok(())
}

pub(super) fn copy_file(source: &Path, target: &Path, relative: &str) -> Result<()> {
    let path = super::super::safe_join(source, relative)?;
    if !fs::symlink_metadata(&path)?.is_file() {
        return invalid("数据包资源不是普通文件");
    }
    let canonical = dunce::canonicalize(&path)?;
    if !canonical.starts_with(dunce::canonicalize(source)?) {
        return invalid("数据包资源路径超出数据目录");
    }
    let target = super::super::safe_join(target, relative)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    // 原始资源按内容寻址且不可变，同盘时用链接固定快照，普通配置和图库始终复制。
    if Path::new(relative).parent() == Some(Path::new("data"))
        && matches!(
            path.extension().and_then(|x| x.to_str()),
            Some("zst" | "bin")
        )
        && fs::hard_link(&path, &target).is_ok()
    {
        return Ok(());
    }
    fs::copy(path, target)?;
    Ok(())
}
pub(super) fn copy_directory(source: &Path, target: &Path, relative: &str) -> Result<()> {
    let path = super::super::safe_join(source, relative)?;
    if !path.exists() {
        return Ok(());
    }
    fs::create_dir_all(super::super::safe_join(target, relative)?)?;
    let mut files = Vec::new();
    super::super::collect_files(source, &path, &mut files)?;
    for file in files {
        copy_file(
            source,
            target,
            &file.strip_prefix(source).unwrap().to_string_lossy(),
        )?;
    }
    Ok(())
}

// 表名和列名由程序固定，包内只提供数据。所有临时映射随连接释放。
fn merge_rows(db: &Connection, source: &Path, scope: &Scope, mode: ImportMode) -> Result<()> {
    db.create_scalar_function(
        "package_uuid",
        0,
        rusqlite::functions::FunctionFlags::SQLITE_DIRECTONLY,
        |_| Ok(uuid::Uuid::new_v4().to_string()),
    )?;
    db.execute(
        "ATTACH DATABASE ?1 AS incoming",
        [source
            .join("qcclip.sqlite3")
            .to_str()
            .ok_or_else(|| super::Error::Message("数据包路径无效".into()))?],
    )?;
    db.execute_batch("CREATE TEMP TABLE choices(replacing INTEGER,history INTEGER); CREATE TEMP TABLE wanted(id INTEGER PRIMARY KEY);")?;
    db.execute(
        "INSERT INTO choices VALUES(?1,?2)",
        [mode == ImportMode::Replace, scope.history],
    )?;
    for (table, enabled) in [
        ("clipboard_history", scope.history),
        ("favorites", scope.favorites),
    ] {
        if enabled {
            db.execute(
                &format!("INSERT OR IGNORE INTO wanted SELECT item_id FROM incoming.{table}"),
                [],
            )?;
            if mode == ImportMode::Replace {
                db.execute(&format!("DELETE FROM main.{table}"), [])?;
            }
        }
    }
    db.execute_batch(include_str!("merge.sql"))?;
    for (table,enabled,query) in [
        ("clipboard_history",scope.history,"INSERT INTO main.clipboard_history(uuid,item_id,first_seen_at,last_seen_at,capture_count,paste_count,last_pasted_at,is_pinned,sort_order,last_source_app_name,last_source_app_path,last_source_app_icon_id,updated_at)
SELECT package_uuid(),m.local_id,h.first_seen_at,h.last_seen_at,h.capture_count,h.paste_count,h.last_pasted_at,h.is_pinned,
    CASE h.is_pinned WHEN 1 THEN ?1 ELSE ?2 END + 1000000*row_number() OVER(PARTITION BY h.is_pinned ORDER BY h.sort_order),
    h.last_source_app_name,h.last_source_app_path,l.id,h.updated_at
FROM incoming.clipboard_history h JOIN selected_items m ON m.source_id=h.item_id
LEFT JOIN incoming.application_icon_assets a ON a.id=h.last_source_app_icon_id LEFT JOIN main.application_icon_assets l ON l.sha256=a.sha256
WHERE NOT EXISTS(SELECT 1 FROM main.clipboard_history old WHERE old.item_id=m.local_id);"),
        ("favorites",scope.favorites,"INSERT INTO main.favorites(uuid,item_id,is_pinned,sort_order,paste_count,last_pasted_at,added_at,updated_at)
SELECT package_uuid(),m.local_id,f.is_pinned,
    CASE f.is_pinned WHEN 1 THEN ?1 ELSE ?2 END + 1000000*row_number() OVER(PARTITION BY f.is_pinned ORDER BY f.sort_order),
    f.paste_count,f.last_pasted_at,f.added_at,f.updated_at
FROM incoming.favorites f JOIN selected_items m ON m.source_id=f.item_id
WHERE NOT EXISTS(SELECT 1 FROM main.favorites old WHERE old.item_id=m.local_id);"),
    ] {
        if enabled {
            let last=|pinned:bool|db.query_row(&format!("SELECT coalesce(max(sort_order),0) FROM main.{table} WHERE is_pinned=?1"),[pinned],|r|r.get::<_,i64>(0));
            db.execute(query,[last(true)?,last(false)?])?;
        }
    }
    Ok(())
}

fn managed_ids(db: &Connection) -> rusqlite::Result<Vec<i64>> {
    db.prepare(
        "SELECT item_id FROM clipboard_formats WHERE format_namespace='qcclip' AND format_key=?1",
    )?
    .query_map([crate::services::sync::MANAGED_FILES_KEY], |r| r.get(0))?
    .collect()
}

pub(super) fn merge(
    job: &super::PackageJob,
    service: &DataManagementService,
    source: &Path,
    scope: &Scope,
    mode: ImportMode,
    full_backup: bool,
) -> Result<()> {
    job.report("package.merging", 0, 0)?;
    let target = service.data_root();
    let mut db = service.database.connect_rewrite()?;
    job.observe_sql(&db)?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    let switching = scope.settings || scope.gallery;
    let mut added = Vec::new();
    let result = (|| -> Result<()> {
        if switching {
            super::switch::prepare(target, source, scope, mode)?;
        }
        let tx = db.transaction()?;
        if scope.history || scope.favorites {
            merge_rows(&tx, source, scope, mode)?;
            // 旧指纹不含可分辨的范围，只有同时恢复两个列表才能替换整个迁移记录表。
            if full_backup && mode == ImportMode::Replace && scope.history && scope.favorites {
                tx.execute_batch(
                    "DELETE FROM main.legacy_import_records;
                     INSERT INTO main.legacy_import_records(source_key,item_id,imported_at)
                     SELECT r.source_key, m.local_id, r.imported_at FROM incoming.legacy_import_records r
                     LEFT JOIN selected_items m ON m.source_id=r.item_id;",
                )?;
            }
            install_resources(job, &tx, source, target, &mut added)?;
            let (new,reused)=tx.query_row("SELECT count(*) FILTER (WHERE NOT existing),count(*) FILTER(WHERE existing) FROM selected_items",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?;
            job.counts(new as u64, reused as u64, added.len() as u64);
        }
        job.commit()?;
        if switching {
            super::switch::publish(&tx, target)?;
        }
        tx.commit()?;
        Ok(())
    })();
    if result.is_err() {
        for path in added {
            if let Err(error) = fs::remove_file(path) {
                tracing::warn!(%error,"清理未提交的导入资源失败");
            }
        }
    }
    if switching {
        if let Err(e) = super::switch::recover(target) {
            if let Err(error) = result {
                return Err(super::Error::Message(format!(
                    "导入失败：{error}；回滚失败：{e}，请重启后重试"
                )));
            }
            tracing::warn!("已提交导入，清理临时文件失败：{e}");
        } else if let Err(e) = db.execute_batch("DROP TABLE IF EXISTS main.package_commit;") {
            tracing::warn!("清除导入标记失败：{e}");
        }
    }
    result
}

fn install_resources(
    job: &super::PackageJob,
    tx: &Connection,
    source: &Path,
    target: &Path,
    added: &mut Vec<std::path::PathBuf>,
) -> Result<()> {
    let source_db = Connection::open_with_flags(
        source.join("qcclip.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    // 只校验新增条目将要复用的本机资源，避免已有文件损坏时仍提交新的引用。
    let local = RawBlobStore::new(target).map_err(super::DataManagementError::Storage)?;
    let mut reused = tx.prepare(
        "SELECT l.sha256,l.byte_length,l.relative_path FROM wanted_blobs w
         JOIN incoming.binary_blobs b ON b.id=w.id JOIN main.binary_blobs l ON l.sha256=b.sha256
         WHERE NOT EXISTS (SELECT 1 FROM new_files WHERE path=l.relative_path)",
    )?;
    let mut rows = reused.query([])?;
    while let Some(row) = rows.next()? {
        job.check()?;
        let blob = RawBlob::from_record(
            row.get(0)?,
            row.get::<_, i64>(1)? as u64,
            row.get::<_, String>(2)?,
        );
        local
            .verify(&blob)
            .map_err(super::DataManagementError::Storage)?;
    }
    let mut files = tx
        .prepare("SELECT path FROM new_files")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let source_store = RawBlobStore::new(source).map_err(super::DataManagementError::Storage)?;
    let canonical_source = dunce::canonicalize(source)?;
    for id in managed_ids(&source_db)? {
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM selected_items WHERE source_id=?1 AND NOT existing)",
            [id],
            |r| r.get::<_, bool>(0),
        )? {
            continue;
        }
        if let Some(paths) =
            crate::services::sync::managed_file_list(&source_db, &source_store, source, id)?
        {
            for path in paths {
                files.push(
                    path.strip_prefix(&canonical_source)
                        .map_err(|_| super::Error::Message("受管理文件路径无效".into()))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let total = files.len() as u64;
    for (index, path) in files.into_iter().enumerate() {
        job.report("package.writing", index as u64, total)?;
        let destination = super::super::safe_join(target, &path)?;
        if destination.try_exists()? {
            if super::super::hash_file(&destination)?
                != super::super::hash_file(&source.join(&path))?
            {
                return invalid("导入资源与本机同路径资源冲突");
            }
            continue;
        }
        let relative = std::path::Path::new(&path);
        if !relative.starts_with("data")
            || relative
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return invalid("数据包资源路径无效");
        }
        let parent = destination.parent().unwrap();
        fs::create_dir_all(parent)?;
        if !dunce::canonicalize(parent)?.starts_with(dunce::canonicalize(target.join("data"))?) {
            return invalid("导入资源路径超出数据目录");
        }
        let resource = source.join(&path);
        // 解包文件已经完整校验，同盘优先无覆盖链接，临时目录释放后仅保留正式引用。
        if fs::hard_link(&resource, &destination).is_ok() {
            added.push(destination.clone());
            fs::OpenOptions::new()
                .write(true)
                .open(&destination)?
                .sync_all()?;
            continue;
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        std::io::copy(&mut fs::File::open(source.join(&path))?, &mut temp)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&destination).map_err(|e| e.error)?;
        added.push(destination);
    }
    Ok(())
}

pub(super) fn merge_gallery(source: &Path, target: &Path, mode: ImportMode) -> Result<()> {
    let source_service =
        crate::services::image_library::ImageLibraryService::new(source.join("image_library"));
    let target_service =
        crate::services::image_library::ImageLibraryService::new(target.join("image_library"));
    if mode == ImportMode::Replace {
        let dir = target.join("image_library");
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
        copy_directory(source, target, "image_library")?;
        for group in source_service
            .load_groups()
            .map_err(super::Error::Message)?
        {
            fs::create_dir_all(dir.join(group.name))?;
        }
        return Ok(());
    }
    let mut groups = target_service
        .load_groups()
        .map_err(super::Error::Message)?;
    for mut group in source_service
        .load_groups()
        .map_err(super::Error::Message)?
    {
        if let Some(existing) = groups
            .iter()
            .find(|g| g.name.eq_ignore_ascii_case(&group.name))
        {
            let source_dir = source.join("image_library").join(&group.name);
            let target_dir = target.join("image_library").join(&existing.name);
            fs::create_dir_all(&target_dir)?;
            if source_dir.is_dir() {
                for entry in fs::read_dir(&source_dir)? {
                    let entry = entry?;
                    if !entry.file_type()?.is_file() {
                        continue;
                    }
                    let mut destination = target_dir.join(entry.file_name());
                    if destination.exists() {
                        if super::super::hash_file(&destination)?
                            == super::super::hash_file(&entry.path())?
                        {
                            continue;
                        }
                        let extension = entry
                            .path()
                            .extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or("png")
                            .to_owned();
                        let hash = super::super::hash_file(&entry.path())?;
                        let name = hash
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>();
                        destination = target_dir.join(format!("import-{name}.{extension}"));
                        if destination.exists() {
                            if super::super::hash_file(&destination)? == hash {
                                continue;
                            }
                            return invalid("图库合并文件发生哈希路径冲突");
                        }
                    }
                    fs::copy(entry.path(), destination)?;
                }
            }
            continue;
        }
        let old_id = group.id.clone();
        if groups.iter().any(|g| g.id == group.id) {
            group.id = uuid::Uuid::new_v4().to_string();
        }
        copy_directory(source, target, &format!("image_library/{}", group.name))?;
        fs::create_dir_all(target.join("image_library").join(&group.name))?;
        // 组图标使用 ID 命名，合并后与新 ID 一致。
        let icon = format!("image_library/.groups_icons/{}.png", group.id);
        let source_icon = source.join(format!("image_library/.groups_icons/{old_id}.png"));
        if source_icon.is_file() {
            fs::create_dir_all(target.join("image_library/.groups_icons"))?;
            fs::copy(source_icon, target.join(&icon))?;
        }
        groups.push(group);
    }
    fs::create_dir_all(target.join("image_library"))?;
    fs::write(
        target.join("image_library/groups.json"),
        serde_json::to_vec_pretty(&groups)?,
    )?;
    Ok(())
}

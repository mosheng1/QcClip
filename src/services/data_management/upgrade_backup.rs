use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::{managed_files, path_is_within_root};

// 直接读旧库，不能走会自动迁移的 Database::open。
pub(crate) fn create(
    root: &Path,
    target: &Path,
    mut progress: impl FnMut(&'static str, u64, u64) -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let parent = target.parent().ok_or("备份路径无效")?;
    if path_is_within_root(target, root)? || path_is_within_root(parent, root)? {
        return Err("请将备份保存在应用数据目录以外".into());
    }
    let temp = tempfile::tempdir_in(parent)?;
    let snapshot = temp.path().join("qcclip.sqlite3");
    let source = Connection::open_with_flags(
        root.join("qcclip.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut dest = Connection::open(&snapshot)?;
    {
        let copy = Backup::new(&source, &mut dest)?;
        loop {
            let step = copy.step(512)?;
            let p = copy.progress();
            if !progress(
                "正在备份数据库",
                (p.pagecount - p.remaining) as u64,
                p.pagecount as u64,
            ) {
                return Err("备份已取消".into());
            }
            match step {
                StepResult::Done => break,
                StepResult::More => (),
                _ => return Err("数据库正在使用，请稍后重试".into()),
            }
        }
    }
    let version: i32 = dest.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !matches!(version, 1 | 2)
        || dest.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? != "ok"
    {
        return Err("旧数据库版本或完整性检查未通过".into());
    }
    drop(dest);
    drop(source);
    let folder = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("无法识别数据目录名")?;
    let note = format!(
        "QcClip 升级前备份  {}  数据库 V{version}\r\n原数据目录：{}\r\n\r\n\
        1. 从托盘完全退出 QcClip，安装旧版 v1.0.0-beta.9，暂时不要启动。\r\n\
        2. 将原数据目录改名留存，例如 {folder}-新版数据。请勿覆盖或混合新旧文件。\r\n\
        3. 将压缩包内的 {folder} 文件夹解压到原数据目录的上一级，确认 qcclip.sqlite3 位于原数据目录中。\r\n\
        4. 启动旧版并核对历史、收藏和粘贴。便携版请将数据文件夹放在旧版程序旁。\r\n\r\n\
        备份不包含升级后新增的数据。再次启动新版会提示升级。此文件未加密，请妥善保管。\r\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        root.display()
    );
    let mut files = vec![(
        snapshot.clone(),
        "qcclip.sqlite3".to_owned(),
        snapshot.metadata()?.len(),
    )];
    for path in managed_files(root)? {
        let name = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("备份文件名无效")?
            .replace('\\', "/");
        if !matches!(
            name.as_str(),
            "qcclip.sqlite3" | "qcclip.sqlite3-wal" | "qcclip.sqlite3-shm"
        ) {
            let length = path.metadata()?.len();
            files.push((path, name, length));
        }
    }
    let total = files.iter().map(|f| f.2).sum::<u64>();
    #[cfg(windows)]
    {
        use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::HSTRING};
        let mut available = 0;
        // 快照已占用磁盘，此时只估算打包所需的额外空间。
        if unsafe {
            GetDiskFreeSpaceExW(
                &HSTRING::from(parent.as_os_str()),
                Some(&mut available),
                None,
                None,
            )
        }
        .is_ok()
            && available < total
        {
            return Err(format!(
                "备份位置剩余 {} MiB，按未压缩大小预计还需 {} MiB，请更换位置。",
                available / 1048576,
                total.div_ceil(1048576)
            )
            .into());
        }
    }
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    let mut zip = ZipWriter::new(output.as_file_mut());
    let fast = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1));
    zip.start_file("回退说明.txt", fast)?;
    zip.write_all(note.as_bytes())?;
    let mut buffer = vec![0; 256 * 1024];
    let mut written = 0;
    for (path, name, length) in &files {
        let options = if name.ends_with(".sqlite3") || name.ends_with(".json") {
            fast
        } else {
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
        };
        zip.start_file(
            format!("{folder}/{name}"),
            options.large_file(*length >= u32::MAX as u64),
        )?;
        let mut input = File::open(path)?;
        let start = written;
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            zip.write_all(&buffer[..n])?;
            written += n as u64;
            if !progress("正在打包数据", written, total) {
                return Err("备份已取消".into());
            }
        }
        if written - start != *length {
            return Err(format!("备份期间文件发生变化：{name}").into());
        }
    }
    zip.finish()?.sync_all()?;
    // 完整读回每个条目，触发 ZIP 的 CRC 校验，确认无误才发布目标文件。
    let mut archive = ZipArchive::new(output.reopen()?)?;
    if archive.len() != files.len() + 1 {
        return Err("备份文件数量不一致".into());
    }
    let mut checked = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let start = checked;
        loop {
            let n = entry.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            checked += n as u64;
            if !progress("正在校验备份", checked, total + note.len() as u64) {
                return Err("备份已取消".into());
            }
        }
        if checked - start != entry.size() {
            return Err(io::Error::other("备份文件大小不一致").into());
        }
    }
    drop(archive);
    output.persist(target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn restores_wal_snapshot_and_resources_without_migrating_source() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("我的剪贴板");
        fs::create_dir_all(root.join("data")).unwrap();
        let db = Connection::open(root.join("qcclip.sqlite3")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=2; CREATE TABLE history(value); INSERT INTO history VALUES (42);").unwrap();
        fs::write(root.join("data/图片.bin.zst"), b"raw").unwrap();
        let target = dir.path().join("backup.zip");
        fs::write(&target, b"old").unwrap();
        assert!(create(&root, &target, |phase, _, _| phase != "正在校验备份").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(create(&root, &root.join("backup.zip"), |_, _, _| true).is_err());
        create(&root, &target, |_, _, _| true).unwrap();
        let out = dir.path().join("restore");
        ZipArchive::new(File::open(target).unwrap())
            .unwrap()
            .extract(&out)
            .unwrap();
        assert!(
            fs::read_to_string(out.join("回退说明.txt"))
                .unwrap()
                .contains(&root.display().to_string())
        );
        let restored = out.join("我的剪贴板");
        assert_eq!(
            fs::read(restored.join("data/图片.bin.zst")).unwrap(),
            b"raw"
        );
        assert!(!restored.join("qcclip.sqlite3-wal").exists());
        let copy = Connection::open(restored.join("qcclip.sqlite3")).unwrap();
        for conn in [&db, &copy] {
            assert_eq!(
                conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "wal"
            );
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                    .unwrap(),
                2
            );
            assert_eq!(
                conn.query_row("SELECT value FROM history", [], |r| r.get::<_, i32>(0))
                    .unwrap(),
                42
            );
        }
    }
}

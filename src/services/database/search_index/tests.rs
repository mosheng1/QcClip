use super::super::search::SearchMatcher;
use super::*;

fn database() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE clipboard_items(id INTEGER PRIMARY KEY,preview_text TEXT);
         CREATE TABLE clipboard_formats(item_id INTEGER REFERENCES clipboard_items(id) ON DELETE CASCADE,preview_shared INTEGER,preview_text TEXT);
         CREATE TABLE clipboard_history(item_id INTEGER REFERENCES clipboard_items(id) ON DELETE CASCADE,last_source_app_name TEXT);
         CREATE TABLE clipboard_item_notes(item_id INTEGER REFERENCES clipboard_items(id) ON DELETE CASCADE,note_text TEXT);
         CREATE TABLE sync_sources(item_id INTEGER REFERENCES clipboard_items(id) ON DELETE CASCADE,app_name TEXT,device_name TEXT);",
    ).unwrap();
    ensure_schema(&connection).unwrap();
    connection
}

fn rebuild(connection: &mut Connection) {
    while index_batch(connection).unwrap() != 0 {}
}

fn candidates(connection: &Connection, pattern: &str) -> Vec<i64> {
    let filter = candidate_filter(connection, pattern).unwrap().unwrap();
    connection
        .prepare(&format!(
            "SELECT i.id FROM clipboard_items i WHERE {filter} ORDER BY i.id"
        ))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn pending_updates_deletes_and_reused_ids_never_hide_matches() {
    let mut db = database();
    db.execute(
        "INSERT INTO clipboard_items VALUES(1,'普通正文'),(2,'重庆剪贴板')",
        [],
    )
    .unwrap();
    assert!(candidates(&db, "cqjtb").contains(&2));
    rebuild(&mut db);
    assert_eq!(candidates(&db, "cqjtb"), [2]);
    assert_eq!(candidates(&db, "重庆JTB"), [2]);
    db.execute(
        "UPDATE clipboard_items SET preview_text='重庆剪贴板' WHERE id=1",
        [],
    )
    .unwrap();
    assert_eq!(candidates(&db, "cqjtb"), [1, 2]);
    rebuild(&mut db);
    assert_eq!(candidates(&db, "cqjtb"), [1, 2]);
    db.execute("DELETE FROM clipboard_items", []).unwrap();
    assert!(candidates(&db, "cqjtb").is_empty());
    assert_eq!(
        db.query_row("SELECT count(*) FROM clipboard_search_fts", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute("INSERT INTO clipboard_items VALUES(1,'重庆剪贴板')", [])
        .unwrap();
    assert_eq!(candidates(&db, "cqjtb"), [1]);
}

#[test]
fn upserts_do_not_override_dirty_marker_conflict_handling() {
    let db = database();
    db.execute("INSERT INTO clipboard_items VALUES(1,'初始正文')", [])
        .unwrap();
    for text in ["第一次编辑", "第二次编辑"] {
        db.execute("INSERT INTO clipboard_items VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET preview_text=excluded.preview_text", [text]).unwrap();
        assert_eq!(candidates(&db, "jtb"), [1]);
    }
    db.execute(
        "INSERT OR REPLACE INTO clipboard_items VALUES(1,'替换正文')",
        [],
    )
    .unwrap();
    assert_eq!(candidates(&db, "jtb"), [1]);
}

#[test]
#[ignore = "100,000-record release benchmark; run explicitly with --ignored --nocapture"]
fn benchmark_100k_records() {
    use rusqlite::functions::FunctionFlags;
    use std::time::Instant;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("search.sqlite3");
    let mut db = database();
    db.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    drop(db);
    db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-2048; PRAGMA temp_store=FILE; PRAGMA mmap_size=33554432;").unwrap();
    let transaction = db.transaction().unwrap();
    let mut insert = transaction
        .prepare("INSERT INTO clipboard_items VALUES(?1,?2)")
        .unwrap();
    let characters = "工作项目开发测试会议报告计划文件内容地址用户管理系统网络数据服务工具版本资料结果保存记录备注更新通知下载图片处理当前正常完成任务进度".chars().collect::<Vec<_>>();
    let mut random = 0x12345678_u64;
    for id in 1..=100_000_i64 {
        let mut text = format!("记录 {id}: https://example.com/project/{id}/notes\n");
        for _ in 0..160 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            text.push(characters[random as usize % characters.len()]);
        }
        if id % 1000 == 0 {
            text.push_str(" 重庆剪贴板财务报表");
        }
        if id == 93821 {
            text.push_str(" invoice-93821");
        }
        insert.execute(params![id, text]).unwrap();
    }
    drop(insert);
    transaction.commit().unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let before = std::fs::metadata(&path).unwrap().len();
    let started = Instant::now();
    rebuild(&mut db);
    let build_seconds = started.elapsed().as_secs_f64();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let after = std::fs::metadata(&path).unwrap().len();
    println!(
        "records=100000 text_chars=160+metadata build_seconds={build_seconds:.3} db_before_bytes={before} db_after_bytes={after} index_bytes={}",
        after - before
    );
    for pattern in [
        "cqjtb",
        "chongqingjiantieban",
        "重庆jtb",
        "财务报表",
        "invoice-93821",
        "qzxqzx",
        "gz",
    ] {
        let matcher = SearchMatcher::new(pattern).unwrap();
        db.create_scalar_function(
            "verify_text",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            move |ctx| {
                Ok(match ctx.get_raw(0) {
                    ValueRef::Text(bytes) => matcher.is_match(bytes),
                    _ => false,
                })
            },
        )
        .unwrap();
        let filtered = candidate_filter(&db, pattern).unwrap().unwrap();
        let mut baseline = Vec::new();
        let mut indexed = Vec::new();
        let mut baseline_count = 0;
        for _ in 0..5 {
            let started = Instant::now();
            baseline_count = db
                .query_row(
                    "SELECT count(*) FROM clipboard_items i WHERE verify_text(i.preview_text)",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap();
            baseline.push(started.elapsed().as_secs_f64() * 1000.0);
            let started = Instant::now();
            let count = db.query_row(&format!("SELECT count(*) FROM clipboard_items i WHERE {filtered} AND verify_text(i.preview_text)"), [], |r| r.get::<_,i64>(0)).unwrap();
            indexed.push(started.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(baseline_count, count, "{pattern}");
        }
        let candidate_count = db
            .query_row(
                &format!("SELECT count(*) FROM clipboard_items i WHERE {filtered}"),
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        baseline.sort_by(f64::total_cmp);
        indexed.sort_by(f64::total_cmp);
        println!(
            "query={pattern:?} matches={baseline_count} candidates={candidate_count} scan_median_ms={:.3} indexed_median_ms={:.3} speedup={:.2}",
            baseline[2],
            indexed[2],
            baseline[2] / indexed[2]
        );
    }
    #[cfg(target_os = "windows")]
    {
        let output = std::process::Command::new("powershell.exe").args(["-NoProfile", "-Command", &format!("Get-Process -Id {} | Select-Object WorkingSet64,PeakWorkingSet64,PrivateMemorySize64 | ConvertTo-Json -Compress", std::process::id())]).output().unwrap();
        println!(
            "process_memory={}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }
}

#[test]
fn every_field_invalidates_and_overflow_falls_back() {
    let mut db = database();
    db.execute_batch(
        "INSERT INTO clipboard_items VALUES(1,NULL);
        INSERT INTO clipboard_formats VALUES(1,0,NULL);
        INSERT INTO clipboard_history VALUES(1,NULL);
        INSERT INTO clipboard_item_notes VALUES(1,NULL);
        INSERT INTO sync_sources VALUES(1,NULL,NULL);",
    )
    .unwrap();
    for (table, field) in [
        ("clipboard_items", "preview_text"),
        ("clipboard_formats", "preview_text"),
        ("clipboard_history", "last_source_app_name"),
        ("clipboard_item_notes", "note_text"),
        ("sync_sources", "app_name"),
        ("sync_sources", "device_name"),
    ] {
        rebuild(&mut db);
        assert!(candidates(&db, "cqjtb").is_empty());
        db.execute(&format!("UPDATE {table} SET {field}='重庆剪贴板'"), [])
            .unwrap();
        assert_eq!(candidates(&db, "cqjtb"), [1]);
        rebuild(&mut db);
        assert_eq!(candidates(&db, "cqjtb"), [1]);
        db.execute(&format!("UPDATE {table} SET {field}=NULL"), [])
            .unwrap();
    }
    let long = format!("{}重庆剪贴板", "正文".repeat(100_000));
    db.execute("UPDATE clipboard_items SET preview_text=?", [long])
        .unwrap();
    rebuild(&mut db);
    assert_eq!(candidates(&db, "cqjtb"), [1]);
    assert_eq!(
        db.query_row("SELECT count(*) FROM clipboard_search_fallback", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        1
    );
    db.execute("UPDATE clipboard_items SET preview_text='短正文'", [])
        .unwrap();
    rebuild(&mut db);
    assert!(candidates(&db, "cqjtb").is_empty());
}

#[test]
fn generated_pinyin_and_literal_queries_have_no_false_negatives() {
    let mut db = database();
    let texts = [
        "🙂重庆剪贴板2027",
        "我的剪貼板记录",
        "银行行长重新启动",
        "女儿和吕布",
        "C:/工作文件/日报2027.txt",
        "QC剪贴板2027",
        "𠀀𠮷与ABC%_\\.*[x]",
        "上海重庆厦门长安",
    ];
    for (index, text) in texts.iter().enumerate() {
        db.execute(
            "INSERT INTO clipboard_items VALUES(?1,?2)",
            params![(index + 1) as i64, text],
        )
        .unwrap();
    }
    rebuild(&mut db);
    let queries = [
        "jiantieban",
        "jtb",
        "JTB",
        "JIANTIEBAN",
        "jianTB",
        "剪tb",
        "jtban",
        "jiantieb",
        "cqjiantieb",
        "chongqing",
        "zhongqing",
        "cq",
        "yinhang",
        "yinxing",
        "hhz",
        "🙂cq",
        "gongzuowenjian",
        "gz文件",
        "ribao2027.txt",
        "qc剪tb2027",
        "重庆JTB2027",
        "he",
        "𠮷",
        "abc%_\\.*[x]",
        "nver",
        "lvbu",
        "xiamen",
        "xian",
        "上海cq",
        "2027",
    ];
    let mut matches = 0;
    for query in queries {
        let matcher = SearchMatcher::new(query).unwrap();
        let candidates = candidates(&db, query);
        for (index, text) in texts.iter().enumerate() {
            if matcher.is_match(text.as_bytes()) {
                matches += 1;
                assert!(
                    candidates.contains(&((index + 1) as i64)),
                    "{query}: {text}"
                );
            }
        }
    }
    assert!(matches > 30);
    for (index, text) in texts.iter().enumerate() {
        let chars = text.chars().collect::<Vec<_>>();
        for start in 0..chars.len() {
            for len in 1..=6.min(chars.len() - start) {
                let literal = chars[start..start + len].iter().collect::<String>();
                for query in [literal.clone(), literal.to_ascii_uppercase()] {
                    assert!(
                        candidates(&db, &query).contains(&((index + 1) as i64)),
                        "literal {query}: {text}"
                    );
                }
            }
        }
    }
    // 穷举短音节的全拼、首字母、混拼及末尾前缀，逐个和真实匹配器核对。
    for first in ["chong", "zhong", "c", "z", "重庆", "银", "yin", "y"] {
        for last in ["qing", "q", "qin", "hang", "xing", "h", "x", "行", ""] {
            let query = format!("{first}{last}");
            let matcher = SearchMatcher::new(&query).unwrap();
            let candidates = candidates(&db, &query);
            for (index, text) in texts.iter().enumerate() {
                if matcher.is_match(text.as_bytes()) {
                    assert!(
                        candidates.contains(&((index + 1) as i64)),
                        "{query}: {text}"
                    );
                }
            }
        }
    }
}

#[test]
fn mixed_syllable_combinations_and_partial_suffixes_never_lose_matches() {
    let mut db = database();
    let words = [
        [("重", "chong"), ("庆", "qing"), ("行", "hang")],
        [("银", "yin"), ("行", "xing"), ("长", "zhang")],
        [("女", "nv"), ("吕", "lv"), ("儿", "er")],
        [("西", "xi"), ("安", "an"), ("门", "men")],
        [("𠀀", "he"), ("贴", "tie"), ("板", "ban")],
        [("A", "a"), ("工", "gong"), ("作", "zuo")],
        [("🙂", "🙂"), ("剪", "jian"), ("板", "ban")],
        [("%", "%"), ("中", "zhong"), ("文", "wen")],
    ];
    for (index, word) in words.iter().enumerate() {
        let text = word.iter().map(|(literal, _)| *literal).collect::<String>();
        db.execute(
            "INSERT INTO clipboard_items VALUES(?1,?2)",
            params![index as i64 + 1, format!("前缀{text}后缀")],
        )
        .unwrap();
    }
    rebuild(&mut db);
    let mut checked = 0;
    for (index, word) in words.iter().enumerate() {
        let text = word.iter().map(|(literal, _)| *literal).collect::<String>();
        let variants = |(literal, pinyin): (&str, &str)| {
            vec![
                literal.to_owned(),
                pinyin.to_owned(),
                pinyin.chars().take(1).collect(),
            ]
        };
        let mut endings = variants(word[2]);
        if word[2].1.is_ascii() {
            for end in 1..word[2].1.len() {
                endings.push(word[2].1[..end].to_owned());
            }
        }
        for first in variants(word[0]) {
            for middle in variants(word[1]) {
                for last in &endings {
                    let pattern = format!("{first}{middle}{last}");
                    for pattern in [pattern.clone(), pattern.to_ascii_uppercase()] {
                        if SearchMatcher::new(&pattern)
                            .unwrap()
                            .is_match(text.as_bytes())
                        {
                            checked += 1;
                            assert!(
                                candidates(&db, &pattern).contains(&(index as i64 + 1)),
                                "{pattern}: {text}"
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 500, "only checked {checked} matches");
}

#[test]
fn wal_reader_keeps_consistent_candidates_during_reindexing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.sqlite3");
    let db = database();
    db.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    drop(db);
    let mut writer = Connection::open(&path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL; INSERT INTO clipboard_items VALUES(1,'重庆剪贴板');",
        )
        .unwrap();
    rebuild(&mut writer);
    let mut reader = Connection::open(&path).unwrap();
    let snapshot = reader.transaction().unwrap();
    assert_eq!(candidates(&snapshot, "cqjtb"), [1]);
    writer
        .execute(
            "UPDATE clipboard_items SET preview_text='银行备注' WHERE id=1",
            [],
        )
        .unwrap();
    rebuild(&mut writer);
    assert_eq!(candidates(&snapshot, "cqjtb"), [1]);
    snapshot.commit().unwrap();
    assert!(candidates(&reader, "cqjtb").is_empty());
    assert_eq!(candidates(&reader, "yhbz"), [1]);
}

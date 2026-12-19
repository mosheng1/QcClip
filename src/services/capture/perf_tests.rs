use std::{hint::black_box, time::Instant};

use rusqlite::params;
use serde_json::{Value, json};

use super::{CaptureService, hash_clipboard};
use crate::{
    domain::capture::{CapturedClipboard, FormatKind, RawFormat},
    services::{database::Database, storage::RawBlobStore},
};

fn plain(value: &str) -> CapturedClipboard {
    CapturedClipboard {
        formats: vec![RawFormat::captured(
            "windows",
            "CF_UNICODETEXT",
            "CF_UNICODETEXT",
            FormatKind::Text,
            value
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect(),
            0,
            true,
        )],
        primary_format_identity: Some(("windows".to_owned(), "CF_UNICODETEXT".to_owned())),
        preview_candidate: None,
        source_application: Default::default(),
    }
}

fn rich(value: &str, variant: usize, private_bytes: usize) -> CapturedClipboard {
    let mut captured = plain(value);
    captured.formats.push(RawFormat::captured(
        "windows",
        "registered:HTML Format",
        "HTML Format",
        FormatKind::Html,
        format!("<span style='color:rgb({variant},0,0)'>{value}</span>").into_bytes(),
        1,
        true,
    ));
    for index in 0..23 {
        captured.formats.push(RawFormat::captured(
            "windows",
            format!("registered:基准格式{index}"),
            format!("基准格式{index}"),
            FormatKind::Custom,
            vec![index as u8; private_bytes],
            captured.formats.len() as u32,
            true,
        ));
    }
    captured
}

pub(crate) fn seed(database: &Database, count: usize) {
    let mut connection = database.connect_write().expect("无法连接性能测试库");
    let transaction = connection.transaction().expect("无法创建准备事务");
    for index in 0..count {
        let value = format!("基准历史{index:08} {}", "abcdefghijklmnop".repeat(32));
        let captured = plain(&value);
        let hashed = hash_clipboard(&captured).expect("无法计算准备数据哈希");
        transaction.prepare(
            "INSERT INTO clipboard_items (uuid,hash_version,content_hash,content_kind,created_at,updated_at)
             VALUES (?1,2,?2,'text',1,1)"
        ).expect("无法准备内容语句").execute(params![format!("种子内容{index}"), hashed.content_hash.as_slice()]).expect("无法插入准备内容");
        let item_id = transaction.last_insert_rowid();
        transaction.prepare(
            "INSERT INTO clipboard_formats (uuid,item_id,format_order,format_namespace,format_key,format_name,format_kind,
                is_primary,storage_kind,inline_data,byte_length,data_hash,restore_state,capture_state,preview_text,preview_char_count,preview_content_kind,created_at)
             VALUES (?1,?2,0,'windows','CF_UNICODETEXT','CF_UNICODETEXT','text',1,'inline',?3,?4,?5,'restorable','captured',?6,?7,'text',1)"
        ).expect("无法准备格式语句").execute(params![format!("种子格式{index}"),item_id,captured.formats[0].bytes,
            captured.formats[0].bytes.as_ref().expect("缺少准备字节").len() as i64,hashed.format_hashes[0].as_ref().expect("缺少格式哈希").as_slice(),value,value.chars().count() as i64]).expect("无法插入准备格式");
        transaction.prepare(
            "UPDATE clipboard_items SET capture_state='ready',format_count=1,total_bytes=?1,preview_text=?2,preview_char_count=?3 WHERE id=?4"
        ).expect("无法准备内容统计语句").execute(params![captured.formats[0].bytes.as_ref().expect("缺少准备字节").len() as i64,value,value.chars().count() as i64,item_id]).expect("无法完成准备内容");
        transaction.prepare(
            "INSERT INTO clipboard_history (uuid,item_id,first_seen_at,last_seen_at,sort_order,updated_at) VALUES (?1,?2,1,1,?2,1)"
        ).expect("无法准备历史语句").execute(params![format!("种子历史{index}"),item_id]).expect("无法插入准备历史");
    }
    transaction.commit().expect("无法完成准备事务");
}

fn measure(mut operation: impl FnMut(usize), count: usize) -> Value {
    let mut elapsed = Vec::with_capacity(count);
    for index in 0..count + 5 {
        let started = Instant::now();
        operation(index);
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        if index >= 5 {
            elapsed.push(millis);
        }
    }
    elapsed.sort_by(f64::total_cmp);
    json!({"samples":count,"mean_ms":elapsed.iter().sum::<f64>()/count as f64,
        "p50_ms":elapsed[count / 2],"p95_ms":elapsed[(count * 95 / 100).min(count-1)],"max_ms":elapsed[count-1]})
}

#[test]
#[ignore = "手动评估列表分页耗时，只使用临时数据库"]
fn list_page_latency() {
    use crate::services::database::{FavoriteRepository, HistoryRepository, query::HistoryQuery};

    let directory = tempfile::tempdir().unwrap();
    let database = Database::open(directory.path().join("list.sqlite3")).unwrap();
    let blobs = RawBlobStore::new(directory.path()).unwrap();
    seed(&database, 50_000);
    database
        .connect_write()
        .unwrap()
        .execute_batch(
            "INSERT INTO favorites(uuid,item_id,sort_order,added_at,updated_at)
         SELECT uuid,item_id,sort_order,1,1 FROM clipboard_history WHERE id % 5 = 0;",
        )
        .unwrap();
    let history = HistoryRepository::new(database.clone(), blobs.clone());
    let favorites = FavoriteRepository::with_blob_store(database, blobs);
    let query = HistoryQuery {
        preview_char_limit: Some(300),
        load_image_sources: true,
        load_html_content: true,
        html_content_char_limit: Some(300),
        ..Default::default()
    };
    let policy = crate::config::HistoryConfig::default();
    let history_ids = history.ordered_ids_scoped(&query, &policy).unwrap();
    let favorite_ids = favorites.ordered_ids(&query).unwrap();
    for (name, ids) in [("历史", &history_ids[..16]), ("收藏", &favorite_ids[..16])] {
        let timings = measure(
            |_| {
                let rows = if name == "历史" {
                    history.query_by_ids_scoped(&query, ids, &policy).unwrap()
                } else {
                    favorites.query_by_ids(&query, ids).unwrap()
                };
                assert!(
                    rows.iter()
                        .map(|row| row.history_id)
                        .eq(ids.iter().copied())
                );
                assert!(rows.iter().all(|row| {
                    row.preview_text
                        .starts_with(&format!("基准历史{:08} ", row.item_id - 1))
                }));
            },
            20,
        );
        println!("{name}分页耗时（毫秒）{timings}");
    }
}

#[test]
#[ignore = "手动评估入库耗时，创建临时数据库，不操作真实历史"]
fn capture_storage_latency() {
    let sizes = std::env::var("QCCLIP_CAPTURE_BENCH_SIZES")
        .unwrap_or_else(|_| "1000,10000,50000".to_owned());
    let samples: usize = std::env::var("QCCLIP_CAPTURE_BENCH_SAMPLES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(40);
    assert!(samples > 0, "样本数量必须大于零");
    let mut results = Vec::new();
    for size in sizes
        .split(',')
        .map(|value| value.parse::<usize>().expect("历史数量无效"))
    {
        let directory = tempfile::tempdir().expect("无法创建性能测试目录");
        let database =
            Database::open(directory.path().join("perf.sqlite3")).expect("无法创建性能测试库");
        let blobs = RawBlobStore::new(directory.path()).expect("无法创建性能测试文件存储");
        let service = CaptureService::new(database.clone(), blobs);
        seed(&database, size);
        for merge in [false, true] {
            // 仅在临时库切换版本，利用兼容保护关闭同文合并，作为固定成本的近似对照。
            database
                .connect_write()
                .expect("无法连接性能测试库")
                .pragma_update(
                    None,
                    "user_version",
                    crate::services::database::CURRENT_SCHEMA_VERSION + i32::from(!merge),
                )
                .expect("无法设置参考路径");
            let name = format!("{size}-{merge}");
            let mut record = |scenario: &str, stats: Value| {
                let row = json!({"history":size,"merge":merge,"scenario":scenario,"timing":stats});
                println!("{row}");
                results.push(row);
            };
            record(
                "连接与结构校验",
                measure(
                    |_| {
                        black_box(database.connect_write().expect("无法连接测试库"));
                    },
                    samples,
                ),
            );
            let new_captures: Vec<_> = (0..samples + 5)
                .map(|index| plain(&format!("新文本-{name}-{index}")))
                .collect();
            record(
                "新短文本",
                measure(
                    |index| {
                        black_box(
                            service
                                .store_captured_clipboard(&new_captures[index])
                                .expect("无法保存新文本"),
                        );
                    },
                    samples,
                ),
            );
            let repeat = plain(&format!("重复-{name}"));
            service
                .store_captured_clipboard(&repeat)
                .expect("无法准备重复文本");
            record(
                "重复短文本",
                measure(
                    |_| {
                        black_box(
                            service
                                .store_captured_clipboard(&repeat)
                                .expect("无法保存重复文本"),
                        );
                    },
                    samples,
                ),
            );
            let long_prefix = "abcdefgh".repeat(8192);
            let long_captures: Vec<_> = (0..samples + 5)
                .map(|index| plain(&format!("{long_prefix}-{name}-{index}")))
                .collect();
            record(
                "新64KiB文本",
                measure(
                    |index| {
                        black_box(
                            service
                                .store_captured_clipboard(&long_captures[index])
                                .expect("无法保存长文本"),
                        );
                    },
                    samples,
                ),
            );
            record(
                "重复64KiB文本",
                measure(
                    |_| {
                        black_box(
                            service
                                .store_captured_clipboard(&long_captures[0])
                                .expect("无法重复保存长文本"),
                        );
                    },
                    samples,
                ),
            );
            for (label, private_bytes) in [
                ("25格式小内容", 128),
                ("25格式大内容", 256 * 1024),
                ("25格式低压缩率大内容", 128 * 1024),
            ] {
                let value = format!("多格式-{name}-{label}");
                let mut first = rich(&value, 0, private_bytes);
                let mut second = rich(&value, 1, private_bytes);
                if label.contains("低压缩率") {
                    for (index, format) in first.formats.iter_mut().enumerate().skip(2) {
                        let mut state = index as u32;
                        for byte in format.bytes.as_mut().expect("缺少私有格式字节") {
                            state ^= state << 13;
                            state ^= state >> 17;
                            state ^= state << 5;
                            *byte = state as u8;
                        }
                        second.formats[index].bytes = format.bytes.clone();
                    }
                }
                service
                    .store_captured_clipboard(&first)
                    .expect("无法准备多格式内容");
                record(
                    &format!("{label}重复复制"),
                    measure(
                        |_| {
                            black_box(
                                service
                                    .store_captured_clipboard(&first)
                                    .expect("无法重复保存多格式内容"),
                            );
                        },
                        samples,
                    ),
                );
                let plain = plain(&value);
                service
                    .store_captured_clipboard(&plain)
                    .expect("无法准备纯文本补充");
                record(
                    &format!("{label}后复制纯文本"),
                    measure(
                        |_| {
                            black_box(
                                service
                                    .store_captured_clipboard(&plain)
                                    .expect("无法保存纯文本补充"),
                            );
                        },
                        samples,
                    ),
                );
                record(
                    &format!("{label}更改HTML"),
                    measure(
                        |index| {
                            black_box(
                                service
                                    .store_captured_clipboard(if index % 2 == 0 {
                                        &first
                                    } else {
                                        &second
                                    })
                                    .expect("无法更新格式内容"),
                            );
                        },
                        samples,
                    ),
                );
            }
            if merge {
                database.connect_write().expect("无法连接测试库").execute_batch(
                    "UPDATE clipboard_formats SET preview_text=NULL,preview_char_count=NULL,preview_content_kind=NULL
                     WHERE item_id IN (SELECT id FROM clipboard_items ORDER BY id LIMIT 32);"
                ).expect("无法准备旧记录回退场景");
                let captures: Vec<_> = (0..samples + 5)
                    .map(|index| plain(&format!("旧记录回退-{name}-{index}")))
                    .collect();
                record(
                    "32条旧记录缺少预览时新短文本",
                    measure(
                        |index| {
                            black_box(
                                service
                                    .store_captured_clipboard(&captures[index])
                                    .expect("无法验证旧记录回退"),
                            );
                        },
                        samples,
                    ),
                );
            }
        }
    }
    if let Ok(output) = std::env::var("QCCLIP_CAPTURE_BENCH_OUTPUT") {
        std::fs::write(
            output,
            serde_json::to_vec_pretty(&results).expect("无法编码性能结果"),
        )
        .expect("无法保存性能结果");
    }
}

#[test]
#[ignore = "手动对比大文本搜索首批和全部结果的耗时，只使用临时数据库"]
fn long_text_search_latency() {
    use crate::services::database::{HistoryRepository, query::HistoryQuery};
    let directory = tempfile::tempdir().unwrap();
    let database = Database::open(directory.path().join("search.sqlite3")).unwrap();
    let history = HistoryRepository::new(
        database.clone(),
        RawBlobStore::new(directory.path()).unwrap(),
    );
    seed(&database, 5000);
    let text = "大文本搜索混合内容 abcdefghijklmnopqrstuvwxyz 1234567890\n";
    let text = text.repeat(65536 / text.len());
    let db = database.connect_write().unwrap();
    db.execute("UPDATE clipboard_items SET preview_text=?1 || id || CASE WHEN id%100=0 THEN '特殊目标' ELSE '' END",[&text]).unwrap();
    db.execute("UPDATE clipboard_formats SET preview_shared=1,preview_text=(SELECT substr(preview_text,1,128) FROM clipboard_items WHERE id=item_id)",[]).unwrap();
    drop(db);
    for (term, max_items) in [
        ("特殊目标", None),
        ("不存在", None),
        ("大文本", None),
        ("特殊目标", Some(500)),
    ] {
        let query = HistoryQuery {
            search: Some(term.to_owned()),
            limit: 16,
            preview_char_limit: Some(300),
            ..Default::default()
        };
        let policy = crate::config::HistoryConfig {
            max_items,
            ..Default::default()
        };
        for _ in 0..3 {
            let start = Instant::now();
            let expected = history.ordered_snapshot_scoped(&query, &policy).unwrap();
            history
                .query_by_ids_scoped(&query, &expected.ids[..expected.ids.len().min(16)], &policy)
                .unwrap();
            let previous = start.elapsed();
            let (tx, rx) = async_channel::unbounded();
            std::thread::scope(|scope| {
                let start = Instant::now();
                scope.spawn(|| history.stream_search(&query, &policy, tx).unwrap());
                let mut ids = Vec::new();
                let mut first = None;
                while let Ok((batch, records)) = rx.recv_blocking() {
                    if first.is_none() {
                        first = Some(start.elapsed());
                        assert_eq!(
                            batch.ids,
                            records.iter().map(|r| r.history_id).collect::<Vec<_>>()
                        );
                    }
                    ids.extend(batch.ids);
                }
                println!(
                    "{term} {max_items:?} 原查询 {previous:?} 首批 {first:?} 完成 {:?}",
                    start.elapsed()
                );
                assert_eq!(ids, expected.ids);
            });
        }
    }
}

#[test]
#[ignore = "通过 QCCLIP_STORAGE_SAMPLE 指定只读样本目录，仅迁移临时副本"]
fn storage_snapshot_round_trip() {
    use crate::services::{
        database::{HistoryRepository, query::HistoryQuery},
        storage::{RawBlob, dib::DibRecipe},
    };
    let source = std::path::PathBuf::from(
        std::env::var_os("QCCLIP_STORAGE_SAMPLE").expect("未指定只读样本"),
    );
    let original = rusqlite::Connection::open_with_flags(
        source.join("qcclip.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("snapshot.sqlite3");
    original.backup(rusqlite::MAIN_DB, &path, None).unwrap();
    drop(original);
    let store = RawBlobStore::new(temp.path()).unwrap();
    let database = Database::open(&path).unwrap();
    let c = database.connect_read().unwrap();
    let mut paths=c.prepare("SELECT DISTINCT b.relative_path FROM binary_blobs b JOIN clipboard_formats f ON f.blob_id=b.id WHERE f.format_key IN ('CF_DIB','CF_DIBV5')").unwrap();
    for row in paths.query_map([], |r| r.get::<_, String>(0)).unwrap() {
        let relative = std::path::PathBuf::from(row.unwrap());
        assert_eq!(relative.parent(), Some(std::path::Path::new("data")));
        std::fs::copy(source.join(&relative), temp.path().join(&relative)).unwrap();
    }
    let history = HistoryRepository::new(database.clone(), store.clone());
    let searches = || {
        ["a", "文", "图片", "不存在的搜索样本"].map(|term| {
            history
                .ordered_ids(&HistoryQuery {
                    search: Some(term.into()),
                    ..Default::default()
                })
                .unwrap()
        })
    };
    let size = || {
        std::fs::read_dir(temp.path().join("data"))
            .unwrap()
            .filter_map(|e| e.unwrap().metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum::<u64>()
    };
    let before = size();
    let expected = searches();
    let service = CaptureService::new(database.clone(), store.clone());
    let start = Instant::now();
    let mut batches = 0;
    while service.compact_storage_batch().unwrap().is_some() {
        batches += 1;
        if batches % 500 == 0 {
            println!("已处理 {batches} 批");
        }
    }
    println!(
        "处理 {batches} 批耗时 {:?}，回收 {} 字节",
        start.elapsed(),
        before - size()
    );
    assert!(expected == searches(), "查询结果或顺序变化");
    let mut q=c.prepare("SELECT b.sha256,b.byte_length,b.relative_path,f.dib_recipe,f.byte_length,f.data_hash FROM clipboard_formats f JOIN binary_blobs b ON b.id=f.blob_id WHERE f.dib_recipe IS NOT NULL").unwrap();
    let mut rows = q.query([]).unwrap();
    let mut checked = 0;
    while let Some(r) = rows.next().unwrap() {
        let blob = RawBlob::from_record(
            r.get(0).unwrap(),
            r.get::<_, i64>(1).unwrap() as u64,
            r.get::<_, String>(2).unwrap(),
        );
        DibRecipe::read(r, 3)
            .unwrap()
            .unwrap()
            .restore(store.read(&blob).unwrap())
            .unwrap();
        checked += 1;
    }
    assert!(
        !c.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert_eq!(
        c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    let shared: i64 = c
        .query_row(
            "SELECT sum(preview_shared) FROM clipboard_formats",
            [],
            |r| r.get(0),
        )
        .unwrap();
    println!("已校验 {checked} 个共享位图，{shared} 个预览引用，4 组搜索顺序一致");
}

//! 搜索性能回归测试：在合成的历史数据上对比字面量与正则表达式扫描耗时。
//! 运行：`cargo test --bin QcClip search_performance -- --nocapture`

use std::time::{Duration, Instant};

use rusqlite::{Connection, params};

use super::query::{HistoryQuery, SearchScope, append_search_filter, build_search_matcher};

const ITEM_COUNT: usize = 10_000;

fn fixture() -> Connection {
    let mut db = Connection::open_in_memory().expect("无法创建性能测试数据库");
    db.execute_batch(
        "CREATE TABLE clipboard_items (id INTEGER PRIMARY KEY, preview_text TEXT);
         CREATE TABLE clipboard_history (
             id INTEGER PRIMARY KEY, item_id INTEGER UNIQUE, last_source_app_name TEXT,
             paste_count INTEGER, is_pinned INTEGER, sort_order INTEGER, last_seen_at INTEGER
         );
         CREATE TABLE clipboard_formats (item_id INTEGER, preview_shared INTEGER, preview_text TEXT);
         CREATE INDEX ix_perf_formats_item ON clipboard_formats(item_id);
         CREATE TABLE clipboard_item_notes (item_id INTEGER PRIMARY KEY, note_text TEXT);
         CREATE TABLE sync_sources (item_id INTEGER PRIMARY KEY, app_name TEXT, device_name TEXT);",
    )
    .expect("无法创建性能测试表");

    let apps = [
        "WeChat",
        "Chrome",
        "Edge",
        "VSCode",
        "RustRover",
        "Notepad",
        "Excel",
        "Terminal",
    ];
    let devices = ["DESKTOP-PC", "LAPTOP-DEV", "MacBook-Pro"];
    let tx = db.transaction().expect("无法开启事务");
    {
        let mut item = tx
            .prepare("INSERT INTO clipboard_items (id, preview_text) VALUES (?1, ?2)")
            .expect("无法准备 item 语句");
        let mut history = tx
            .prepare(
                "INSERT INTO clipboard_history
                 (id, item_id, last_source_app_name, paste_count, is_pinned, sort_order, last_seen_at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)",
            )
            .expect("无法准备 history 语句");
        let mut note = tx
            .prepare("INSERT INTO clipboard_item_notes (item_id, note_text) VALUES (?1, ?2)")
            .expect("无法准备 note 语句");
        let mut sync = tx
            .prepare(
                "INSERT INTO sync_sources (item_id, app_name, device_name) VALUES (?1, ?2, ?3)",
            )
            .expect("无法准备 sync 语句");

        for id in 1..=ITEM_COUNT {
            let i = id as i64;
            let app = apps[i as usize % apps.len()];
            let body = format!(
                "第 {i} 条剪贴板记录：访问 https://pan.example.cn/s/{:08x} 或 https://example.com/docs/{}，\
                 日期 2026-12-30，日志内容 ERROR timeout retry token={:016x}。\
                 {}",
                i * 2654435761,
                i % 97,
                (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
                "常规中文正文内容用于填充预览长度，模拟真实剪贴板条目。".repeat(6)
            );
            item.execute(params![i, body]).expect("插入 item 失败");
            history
                .execute(params![i, i, app, i % 5, i, 1_700_000_000 + i])
                .expect("插入 history 失败");
            if i % 5 == 0 {
                note.execute(params![i, format!("备注 {i}：用于后续检索的标签")])
                    .expect("插入 note 失败");
            }
            if i % 2 == 0 {
                sync.execute(params![i, app, devices[i as usize % devices.len()]])
                    .expect("插入 sync 失败");
            }
        }
    }
    tx.commit().expect("提交测试数据失败");
    db
}

fn measure(db: &Connection, label: &str, query: &HistoryQuery) -> (usize, Duration) {
    let mut conditions = Vec::new();
    let parameters: Vec<rusqlite::types::Value> = Vec::new();
    append_search_filter(db, &mut conditions, query, None).expect("无法构建搜索条件");
    let sql = format!(
        "SELECT COUNT(*) FROM clipboard_history AS h
         CROSS JOIN clipboard_items AS i ON i.id = h.item_id
         WHERE {}",
        conditions.join(" AND ")
    );
    let mut best = Duration::MAX;
    let mut count = 0;
    for _ in 0..3 {
        let start = Instant::now();
        count = db
            .query_row(&sql, rusqlite::params_from_iter(&parameters), |row| {
                row.get::<_, i64>(0)
            })
            .expect("搜索查询失败") as usize;
        best = best.min(start.elapsed());
    }
    eprintln!("{label:<46} {count:>6} 条命中   3 次最优耗时 {best:?}");
    (count, best)
}

#[test]
fn search_performance() {
    let db = fixture();
    let all = SearchScope::default();
    let content_only = SearchScope {
        content: true,
        app_name: false,
        device_name: false,
        note: false,
    };
    let app_only = SearchScope {
        content: false,
        app_name: true,
        device_name: false,
        note: false,
    };

    eprintln!("=== {} 条记录，正则与字面量搜索性能 ===", ITEM_COUNT);
    let (literal_hits, literal_time) = measure(
        &db,
        "字面量：example.cn",
        &HistoryQuery {
            search: Some("example.cn".to_owned()),
            search_scope: all,
            ..Default::default()
        },
    );
    let (regex_hits, regex_time) = measure(
        &db,
        "正则：https?://[\\w.-]+/s/[0-9a-f]+",
        &HistoryQuery {
            search: Some(r"https?://[\w.-]+/s/[0-9a-f]+".to_owned()),
            search_regex: true,
            search_scope: all,
            ..Default::default()
        },
    );
    let (complex_hits, complex_time) = measure(
        &db,
        "正则：(?i)error|warn|timeout",
        &HistoryQuery {
            search: Some("(?i)error|warn|timeout".to_owned()),
            search_regex: true,
            search_scope: all,
            ..Default::default()
        },
    );
    let (content_hits, content_time) = measure(
        &db,
        "正则（仅正文）：token=[0-9a-f]{16}",
        &HistoryQuery {
            search: Some("token=[0-9a-f]{16}".to_owned()),
            search_regex: true,
            search_scope: content_only,
            ..Default::default()
        },
    );
    let (app_hits, app_time) = measure(
        &db,
        "正则（仅应用名称）：RustRover|Edge",
        &HistoryQuery {
            search: Some("RustRover|Edge".to_owned()),
            search_regex: true,
            search_scope: app_only,
            ..Default::default()
        },
    );

    assert_eq!(literal_hits, ITEM_COUNT);
    assert_eq!(regex_hits, ITEM_COUNT);
    assert_eq!(complex_hits, ITEM_COUNT);
    assert_eq!(content_hits, ITEM_COUNT);
    assert_eq!(app_hits, ITEM_COUNT / 4);
    assert!(
        regex_time < Duration::from_secs(10),
        "正则搜索耗时过长：{regex_time:?}"
    );
    assert!(
        complex_time < Duration::from_secs(10),
        "复杂正则搜索耗时过长：{complex_time:?}"
    );
    assert!(
        content_time < Duration::from_secs(10) && app_time < Duration::from_secs(10),
        "范围搜索耗时过长：{content_time:?} / {app_time:?}"
    );
    eprintln!(
        "字面量 {literal_time:?} vs 正则 {regex_time:?}（约 {:.2}×）",
        regex_time.as_secs_f64() / literal_time.as_secs_f64().max(0.000001)
    );
}

#[test]
fn regex_engine_is_linear_on_pathological_pattern() {
    let payload = format!("{}X", "a".repeat(20_000));
    let matcher = build_search_matcher(r"(a+)+$", true, true).expect("正则应合法");
    let start = Instant::now();
    assert!(!matcher.is_match(payload.as_bytes()));
    let elapsed = start.elapsed();
    eprintln!("回溯敏感模式 (a+)+$ 扫描 20KB 耗时：{elapsed:?}");
    assert!(
        elapsed < Duration::from_secs(5),
        "正则引擎不应出现指数级回溯：{elapsed:?}"
    );
}

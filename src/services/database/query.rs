use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use rusqlite::{
    Connection,
    functions::FunctionFlags,
    types::{Value, ValueRef},
};
use thiserror::Error;

use crate::domain::{
    capture::{FormatKind, FormatRole},
    clipboard::{
        ApplicationIconSource, ClipboardItemId, ContentKind, FormatPreview, HistoryItemId,
        ImageDimensions, ImagePreviewSource, select_user_visible_previews,
    },
};
use crate::services::storage::{RawBlob, RawBlobStore};

use super::{DatabaseError, search::SearchMatcher, search_index};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum HistoryContentFilter {
    Text,
    Image,
    File,
    Link,
}

impl HistoryContentFilter {
    pub const fn content_kind(self) -> ContentKind {
        match self {
            Self::Text => ContentKind::Text,
            Self::Image => ContentKind::Image,
            Self::File => ContentKind::FileList,
            Self::Link => ContentKind::Link,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PasteFilter {
    Unpasted,
    Pasted,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HistoryFilter {
    Text,
    Image,
    File,
    Link,
    Unpasted,
    Pasted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryQuery {
    pub search: Option<String>,
    pub content_filters: HashSet<HistoryContentFilter>,
    pub paste_filter: Option<PasteFilter>,
    /// 当前列表选择的标签；为空时不按标签筛选。
    pub tag_ids: Vec<i64>,
    /// 多个标签的匹配方式；`false` 表示匹配任意标签，`true` 表示匹配全部标签。
    pub tag_match_all: bool,
    pub include_pinned: bool,
    pub offset: u32,
    pub limit: u32,
    /// 列表预览文本的最大字符数；为 `None` 时不裁剪。
    pub preview_char_limit: Option<usize>,
    pub trim_preview_whitespace: bool,
    /// 是否加载图片和文件列表的原始数据引用。
    pub load_image_sources: bool,
    /// 是否加载 HTML 原始内容供界面渲染。
    pub load_html_content: bool,
    /// HTML 列表预览的最大可见字符数；为 `None` 时不裁剪。
    pub html_content_char_limit: Option<usize>,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            search: None,
            content_filters: HashSet::new(),
            paste_filter: None,
            tag_ids: Vec::new(),
            tag_match_all: false,
            include_pinned: true,
            offset: 0,
            limit: 100,
            preview_char_limit: None,
            trim_preview_whitespace: false,
            load_image_sources: false,
            load_html_content: false,
            html_content_char_limit: None,
        }
    }
}

pub(super) fn append_tag_filter(
    conditions: &mut Vec<String>,
    parameters: &mut Vec<Value>,
    query: &HistoryQuery,
) {
    append_tag_filter_for_item(conditions, parameters, query, "i.id");
}

pub(super) fn append_tag_filter_for_item(
    conditions: &mut Vec<String>,
    parameters: &mut Vec<Value>,
    query: &HistoryQuery,
    item_id_expression: &str,
) {
    if query.tag_ids.is_empty() {
        return;
    }

    if query.tag_match_all {
        for tag_id in &query.tag_ids {
            conditions.push(format!(
                "EXISTS (
                    SELECT 1
                    FROM clipboard_item_tags AS cit_filter
                    WHERE cit_filter.item_id = {item_id_expression}
                      AND cit_filter.tag_id = ?
                )"
            ));
            parameters.push(Value::Integer(*tag_id));
        }
    } else {
        let placeholders = vec!["?"; query.tag_ids.len()].join(", ");
        conditions.push(format!(
            "EXISTS (
                SELECT 1
                FROM clipboard_item_tags AS cit_filter
                WHERE cit_filter.item_id = {item_id_expression}
                  AND cit_filter.tag_id IN ({placeholders})
            )"
        ));
        parameters.extend(query.tag_ids.iter().copied().map(Value::Integer));
    }
}

pub(super) fn append_search_filter(
    connection: &Connection,
    conditions: &mut Vec<String>,
    query: &HistoryQuery,
    stream: Option<&SearchSender>,
) -> Result<(), HistoryQueryError> {
    let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    if let Some(sender) = stream.cloned() {
        // 界面丢弃查询任务后，让已开始的长文本扫描也能及时退出。
        connection.progress_handler(256, Some(move || sender.is_closed()))?;
    }
    // 候选查询只需小缓存；限制映射窗口，避免海量长正文扩大进程工作集。
    connection.execute_batch(
        "PRAGMA mmap_size=33554432; PRAGMA cache_size=-2048; PRAGMA temp_store=FILE;",
    )?;
    // 原文先走字节匹配；需要时再匹配拼音，避免复制或转换整段预览。
    let matcher = search_matcher(search)?;
    let candidate_filter = search_index::candidate_filter(connection, search)?;
    connection.create_scalar_function(
        "search_contains",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        move |ctx| {
            Ok(match ctx.get_raw(0) {
                ValueRef::Text(text) | ValueRef::Blob(text) => matcher.is_match(text),
                _ => false,
            })
        },
    )?;
    let exact_filter = "(search_contains(h.last_source_app_name)
          OR EXISTS (
              SELECT 1 FROM clipboard_item_notes AS n_search
              WHERE n_search.item_id = i.id AND search_contains(n_search.note_text)
          )
          OR EXISTS (
              SELECT 1 FROM sync_sources AS s_search WHERE s_search.item_id = i.id
                AND (search_contains(s_search.app_name) OR search_contains(s_search.device_name))
          )
          OR search_contains(i.preview_text)
          OR EXISTS (
              SELECT 1 FROM clipboard_formats AS f_search
              WHERE f_search.item_id = i.id AND f_search.preview_shared = 0 AND search_contains(f_search.preview_text)
          ))";
    conditions.push(match candidate_filter {
        // CASE 保证先检查索引候选，避免优化器重排后先扫描大正文。
        Some(filter) => format!("CASE WHEN {filter} THEN {exact_filter} ELSE 0 END"),
        None => exact_filter.to_owned(),
    });
    Ok(())
}

fn search_matcher(search: &str) -> Result<SearchMatcher, HistoryQueryError> {
    SearchMatcher::new(search)
        .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)).into())
}

// 短文本保留全文，超出预览上限时才从首次命中处向前回溯。高亮使用 UTF-8 字节偏移。
fn excerpt(
    bytes: &[u8],
    matcher: &SearchMatcher,
    limit: usize,
    note: bool,
) -> Option<Arc<crate::domain::clipboard::SearchExcerpt>> {
    let hit = matcher.find(bytes)?;
    let matched = std::str::from_utf8(&bytes[hit.clone()])
        .ok()?
        .chars()
        .take(limit)
        .count();
    // 只检查命中两侧各一个窗口；UTF-8 每个字符最多占 4 字节。
    let mut left = hit.start.saturating_sub(4 * limit);
    while left < hit.start && bytes[left] & 0xc0 == 0x80 {
        left += 1;
    }
    let mut right = bytes.len().min(hit.start + 4 * limit);
    while right < bytes.len() && bytes[right] & 0xc0 == 0x80 {
        right -= 1;
    }
    let before = std::str::from_utf8(&bytes[left..hit.start]).ok()?;
    let after = std::str::from_utf8(&bytes[hit.start..right]).ok()?;
    let remaining = limit.saturating_sub(after.chars().take(limit).count());
    let context = before
        .chars()
        .rev()
        .take(12.min(limit.saturating_sub(matched)))
        .take_while(|&ch| ch != '\n' && ch != '\r')
        .count();
    // 末尾不足一窗时向前补齐，短文本连同换行一起保留。
    let start = before
        .char_indices()
        .rev()
        .nth(remaining.max(context))
        .map_or(0, |(i, ch)| i + ch.len_utf8());
    let mut text = String::new();
    let mut value = &before[start..];
    if left + start > 0 && matched + context < limit {
        text.push('…');
        if remaining > context {
            value = &value[value.chars().next()?.len_utf8()..];
        }
    }
    let prefix = text.len();
    text.extend(
        value
            .chars()
            .chain(after.chars())
            .take(limit - usize::from(prefix > 0)),
    );
    let mut highlights = matcher
        .find_iter(&text.as_bytes()[prefix..])
        .map(|m| m.start + prefix..m.end + prefix)
        .collect::<Vec<_>>();
    if highlights.is_empty() {
        highlights.push(prefix..text.len());
    }
    Some(Arc::new(crate::domain::clipboard::SearchExcerpt {
        text,
        highlights,
        note,
    }))
}

pub(super) fn load_search_excerpts(
    db: &Connection,
    query: &HistoryQuery,
    records: &mut [HistoryListRecord],
) -> Result<(), HistoryQueryError> {
    let (Some(term), Some(limit)) = (
        query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        query.preview_char_limit.filter(|&v| v > 0),
    ) else {
        return Ok(());
    };
    let limit = limit.min(300);
    let matcher = search_matcher(term)?;
    let mut statement = db.prepare(
        // 图片体积可参与筛选，但主预览和独立格式中的体积占位文字都不能替代正文。
        "SELECT i.preview_text FROM clipboard_items i WHERE i.id=?1 AND NOT EXISTS (
            SELECT 1 FROM clipboard_formats f WHERE f.item_id=i.id
            AND f.format_kind='image' AND f.preview_text=i.preview_text
        )
        UNION ALL SELECT preview_text FROM clipboard_formats
        WHERE item_id=?1 AND preview_shared=0 AND format_kind!='image'",
    )?;
    for record in records {
        record.search_excerpt = excerpt(record.note_text.as_bytes(), &matcher, limit, true);
        if record.search_excerpt.is_some() {
            continue;
        }
        let mut rows = statement.query([record.item_id])?;
        while let Some(row) = rows.next()? {
            if let ValueRef::Text(text) = row.get_ref(0)?
                && let Some(found) = excerpt(text, &matcher, limit, false)
            {
                record.search_excerpt = Some(found);
                break;
            }
        }
    }
    Ok(())
}

impl HistoryQuery {
    pub fn from_filters(filters: impl IntoIterator<Item = HistoryFilter>) -> Self {
        let mut query = Self::default();
        let mut unpasted = false;
        let mut pasted = false;
        for filter in filters {
            match filter {
                HistoryFilter::Text => {
                    query.content_filters.insert(HistoryContentFilter::Text);
                }
                HistoryFilter::Image => {
                    query.content_filters.insert(HistoryContentFilter::Image);
                }
                HistoryFilter::File => {
                    query.content_filters.insert(HistoryContentFilter::File);
                }
                HistoryFilter::Link => {
                    query.content_filters.insert(HistoryContentFilter::Link);
                }
                HistoryFilter::Unpasted => unpasted = true,
                HistoryFilter::Pasted => pasted = true,
            }
        }
        query.paste_filter = match (unpasted, pasted) {
            (true, false) => Some(PasteFilter::Unpasted),
            (false, true) => Some(PasteFilter::Pasted),
            _ => None,
        };
        query
    }
}

#[derive(Debug, Default)]
pub struct ListOrderSnapshot {
    pub ids: Vec<HistoryItemId>,
    pub paste_counts: Vec<u64>,
}

pub(crate) type SearchSender = async_channel::Sender<(ListOrderSnapshot, Vec<HistoryListRecord>)>;

/// 按最终显示顺序读取候选行。每行都带匹配标志，稀疏命中时也能按时发出已找到的结果。
pub(super) fn stream_search_rows(
    mut rows: rusqlite::Rows<'_>,
    query: &HistoryQuery,
    mut remaining: Option<u32>,
    sender: SearchSender,
    load_first: impl FnOnce(
        &HistoryQuery,
        &[HistoryItemId],
    ) -> Result<Vec<HistoryListRecord>, HistoryQueryError>,
) -> Result<(), HistoryQueryError> {
    let mut batch = ListOrderSnapshot::default();
    let mut load_first = Some(load_first);
    let mut sent = 0;
    let mut last = Instant::now();
    loop {
        let row = rows.next()?;
        let mut finished = row.is_none();
        if let Some(row) = row {
            if let Some(left) = &mut remaining
                && !row.get::<_, bool>(2)?
            {
                *left -= 1;
                finished = *left == 0;
            }
            if row.get::<_, bool>(3)? {
                batch.ids.push(row.get(0)?);
                batch.paste_counts.push(paste_count(row)?);
            }
        }
        let first_page = query.limit as usize;
        let interval = if sent == 0 {
            16
        } else if sent < first_page {
            40
        } else {
            100
        };
        if !batch.ids.is_empty()
            && (finished
                || (sent == 0 && batch.ids.len() >= first_page)
                || last.elapsed() >= Duration::from_millis(interval))
        {
            let records = if let Some(load) = load_first.take() {
                // 命中 ID 和首批详情来自同一读快照，无需再次匹配长文本。
                load(query, &batch.ids)?
            } else {
                Vec::new()
            };
            sent += batch.ids.len();
            if sender
                .try_send((std::mem::take(&mut batch), records))
                .is_err()
            {
                break;
            }
            last = Instant::now();
        }
        if finished {
            break;
        }
    }
    Ok(())
}

fn paste_count(row: &rusqlite::Row<'_>) -> Result<u64, HistoryQueryError> {
    u64::try_from(row.get::<_, i64>(1)?)
        .map_err(|_| HistoryQueryError::InvalidNonNegativeValue("paste_count".to_owned()))
}

pub(super) fn collect_order_snapshot(
    mut rows: rusqlite::Rows<'_>,
    include_heat: bool,
) -> Result<ListOrderSnapshot, HistoryQueryError> {
    let mut snapshot = ListOrderSnapshot::default();
    while let Some(row) = rows.next()? {
        snapshot.ids.push(row.get(0)?);
        if include_heat {
            snapshot.paste_counts.push(paste_count(row)?);
        }
    }
    Ok(snapshot)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryListRecord {
    pub search_excerpt: Option<Arc<crate::domain::clipboard::SearchExcerpt>>,
    /// 当前列表关系 ID：历史查询返回历史 ID，收藏查询返回收藏 ID。
    pub history_id: HistoryItemId,
    pub item_id: ClipboardItemId,
    pub favorite_id: Option<i64>,
    pub tag_ids: Vec<i64>,
    pub note_text: String,
    pub preview_text: String,
    pub preview_char_count: usize,
    pub preview_options: Vec<FormatPreview>,
    pub all_format_options: Vec<FormatPreview>,
    pub content_kind: ContentKind,
    pub last_seen_at: i64,
    pub paste_count: u64,
    pub is_pinned: bool,
    pub sort_order: i64,
    pub source_app_name: Option<String>,
    pub source_device_name: Option<String>,
    pub source_app_icon: Option<ApplicationIconSource>,
}

#[derive(Default)]
pub(super) struct LoadedPreviewOptions {
    pub(super) visible: Vec<FormatPreview>,
    pub(super) all: Vec<FormatPreview>,
}

pub(super) fn parse_tag_ids(value: &str) -> Result<Vec<i64>, HistoryQueryError> {
    let mut tag_ids = value
        .split(',')
        .filter(|value| !value.is_empty())
        .map(|value| {
            let tag_id = value
                .parse::<i64>()
                .map_err(|_| HistoryQueryError::InvalidNonNegativeValue("tag_id".to_owned()))?;
            if tag_id < 0 {
                return Err(HistoryQueryError::InvalidNonNegativeValue(
                    "tag_id".to_owned(),
                ));
            }
            Ok(tag_id)
        })
        .collect::<Result<Vec<_>, _>>()?;
    tag_ids.sort_unstable();
    tag_ids.dedup();
    Ok(tag_ids)
}

#[derive(Debug, Error)]
pub enum HistoryQueryError {
    #[error("无法连接历史数据库：{0}")]
    Database(#[from] DatabaseError),
    #[error("历史查询失败：{0}")]
    Sql(#[from] rusqlite::Error),
    #[error("数据库包含无效的图片尺寸")]
    InvalidImageDimensions,
    #[error("数据库包含无效的非负数值：{0}")]
    InvalidNonNegativeValue(String),
    #[error("数据库包含无效的图片数据引用：{0}")]
    InvalidImageSource(String),
    #[error("数据库包含无效的应用图标资源：{0}")]
    InvalidApplicationIcon(String),
    #[error("读取 HTML 原始数据失败：{0}")]
    HtmlStorage(#[from] crate::services::storage::RawBlobError),
    #[error("读取文件列表原始数据失败：{0}")]
    FileListStorage(crate::services::storage::RawBlobError),
    #[error("数据库中的文件列表数据引用无效：{0}")]
    InvalidFileListSource(String),
}

pub(super) fn parse_application_icon_source(
    hash: Option<Vec<u8>>,
    byte_length: Option<i64>,
    relative_path: Option<String>,
) -> Result<Option<ApplicationIconSource>, HistoryQueryError> {
    if hash.is_none() && byte_length.is_none() && relative_path.is_none() {
        return Ok(None);
    }
    let hash =
        hash.ok_or_else(|| HistoryQueryError::InvalidApplicationIcon("缺少图标哈希".to_owned()))?;
    let byte_length = byte_length
        .ok_or_else(|| HistoryQueryError::InvalidApplicationIcon("缺少图标长度".to_owned()))?;
    let relative_path = relative_path
        .ok_or_else(|| HistoryQueryError::InvalidApplicationIcon("缺少图标路径".to_owned()))?;
    let sha256: [u8; 32] = hash.try_into().map_err(|hash: Vec<u8>| {
        HistoryQueryError::InvalidApplicationIcon(format!("图标哈希长度为 {}，应为 32", hash.len()))
    })?;
    let byte_length = u64::try_from(byte_length)
        .map_err(|_| HistoryQueryError::InvalidApplicationIcon("图标长度不能为负数".to_owned()))?;
    if relative_path.trim().is_empty() {
        return Err(HistoryQueryError::InvalidApplicationIcon(
            "图标路径不能为空".to_owned(),
        ));
    }
    Ok(Some(ApplicationIconSource {
        sha256,
        byte_length,
        relative_path,
    }))
}

pub(super) fn parse_content_kind(value: &str) -> Result<ContentKind, HistoryQueryError> {
    match value {
        "text" => Ok(ContentKind::Text),
        "link" => Ok(ContentKind::Link),
        "image" => Ok(ContentKind::Image),
        "file_list" => Ok(ContentKind::FileList),
        "mixed" => Ok(ContentKind::Mixed),
        "custom" => Ok(ContentKind::Custom),
        "unknown" => Ok(ContentKind::Unknown),
        _ => Ok(ContentKind::Unknown),
    }
}

pub(super) fn parse_format_kind(value: &str) -> Result<FormatKind, HistoryQueryError> {
    Ok(FormatKind::from_str(value).unwrap_or(FormatKind::Unknown))
}

pub(super) fn load_preview_options(
    connection: &Connection,
    item_ids: &[ClipboardItemId],
    query: &HistoryQuery,
    blob_store: Option<&RawBlobStore>,
) -> Result<HashMap<ClipboardItemId, LoadedPreviewOptions>, HistoryQueryError> {
    if item_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let preview_text = preview_text_expression(
        "CASE WHEN f.preview_shared=1 THEN (SELECT preview_text FROM clipboard_items WHERE id=f.item_id) ELSE f.preview_text END",
        query.preview_char_limit,
    );
    let placeholders = vec!["?"; item_ids.len()].join(", ");
    let load_html = u8::from(query.load_html_content);
    let load_images = u8::from(query.load_image_sources);
    let mut statement = connection.prepare(&format!(
        "SELECT
            format_namespace,
            format_key,
            format_name,
            format_order,
            format_kind,
            {preview_text},
            preview_char_count,
            preview_content_kind,
            image_width,
            image_height,
            restore_state,
            f.storage_kind,
            CASE
                WHEN {load_html} AND f.format_kind = 'html' THEN f.inline_data
                WHEN {load_images} AND f.format_kind IN ('image', 'file_list') THEN f.inline_data
                ELSE NULL
            END,
            b.sha256,
            b.byte_length,
            b.relative_path, f.item_id, f.dib_recipe,f.byte_length,f.data_hash
         FROM clipboard_formats AS f
         LEFT JOIN binary_blobs AS b ON b.id = f.blob_id
         WHERE f.item_id IN ({placeholders})
         ORDER BY f.item_id, f.format_order"
    ))?;
    let rows = statement.query_map(rusqlite::params_from_iter(item_ids), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, Option<i64>>(6)?,
            row.get::<_, Option<String>>(7)?,
            row.get::<_, Option<i64>>(8)?,
            row.get::<_, Option<i64>>(9)?,
            row.get::<_, String>(10)?,
            row.get::<_, String>(11)?,
            row.get::<_, Option<Vec<u8>>>(12)?,
            row.get::<_, Option<Vec<u8>>>(13)?,
            row.get::<_, Option<i64>>(14)?,
            row.get::<_, Option<String>>(15)?,
            row.get::<_, i64>(16)?,
            crate::services::storage::dib::DibRecipe::read(row, 17)?,
        ))
    })?;
    let mut groups = HashMap::<_, (Vec<FormatPreview>, Vec<Option<ImagePreviewSource>>)>::new();
    for row in rows {
        let (
            format_namespace,
            format_key,
            format_name,
            format_order,
            format_kind,
            text,
            char_count,
            content_kind,
            image_width,
            image_height,
            restore_state,
            storage_kind,
            inline_data,
            blob_sha256,
            blob_byte_length,
            blob_relative_path,
            item_id,
            dib,
        ) = row?;
        let (previews, image_sources) = groups.entry(item_id).or_default();
        let char_count = char_count.unwrap_or(0);
        let content_kind = content_kind.unwrap_or_else(|| "unknown".to_owned());
        let known_format = FormatKind::from_str(&format_kind).is_some();
        let supported_storage = matches!(storage_kind.as_str(), "inline" | "external");
        let format_kind = parse_format_kind(&format_kind)?;
        let image_dimensions = parse_image_dimensions(image_width, image_height)?;
        let mut preview = FormatPreview {
            format_namespace,
            format_key,
            format_name,
            format_order: u32::try_from(format_order).map_err(|_| {
                HistoryQueryError::InvalidNonNegativeValue(
                    "clipboard_formats.format_order".to_owned(),
                )
            })?,
            format_kind,
            text,
            char_count: usize::try_from(char_count).map_err(|_| {
                HistoryQueryError::InvalidNonNegativeValue(
                    "clipboard_formats.preview_char_count".to_owned(),
                )
            })?,
            content_kind: parse_content_kind(&content_kind)?,
            html_content: None,
            image_source: None,
            image_dimensions,
            is_restorable: known_format && supported_storage && restore_state == "restorable",
        };
        let source = (
            storage_kind,
            inline_data,
            blob_sha256,
            blob_byte_length,
            blob_relative_path,
        );
        if query.trim_preview_whitespace && preview.role() == FormatRole::PlainText {
            let leading = preview.text.len() - preview.text.trim_start().len();
            if leading > 0
                && leading == preview.text.len()
                && let Some(limit) = query.preview_char_limit
            {
                // 整段预览都是空白时才补读，避免正文被截断在列表预览范围之外。
                preview.text = connection.query_row(
                    "SELECT CASE WHEN f.preview_shared=1 THEN (SELECT preview_text FROM clipboard_items WHERE id=f.item_id) ELSE f.preview_text END FROM clipboard_formats f
                     WHERE item_id = ?1 AND format_namespace = ?2 AND format_key = ?3",
                    rusqlite::params![item_id, preview.format_namespace, preview.format_key],
                    |row| {
                        let text = row.get_ref(0)?.as_str().map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                0,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?;
                        Ok(text.trim_start().chars().take(limit).collect())
                    },
                )?;
            } else if leading > 0 {
                preview.text.drain(..leading);
            }
            preview.text.truncate(preview.text.trim_end().len());
        }
        if supported_storage && query.load_html_content && preview.role() == FormatRole::Html {
            preview.html_content =
                load_html_content_source(source, query.html_content_char_limit, blob_store)?;
            image_sources.push(None);
        } else if supported_storage
            && query.load_image_sources
            && matches!(
                preview.format_kind,
                FormatKind::Image | FormatKind::FileList
            )
        {
            image_sources.push(load_image_preview_source(source, dib)?);
        } else {
            image_sources.push(None);
        }
        previews.push(preview);
    }
    Ok(groups
        .into_iter()
        .map(|(id, (previews, sources))| {
            (
                id,
                select_preview_options(previews, sources, query.load_image_sources),
            )
        })
        .collect())
}

fn select_preview_options(
    mut previews: Vec<FormatPreview>,
    image_sources: Vec<Option<ImagePreviewSource>>,
    load_image_sources: bool,
) -> LoadedPreviewOptions {
    if load_image_sources {
        let all = previews.clone();
        for (preview, image_source) in previews.iter_mut().zip(image_sources) {
            if matches!(
                preview.format_kind,
                FormatKind::Image | FormatKind::FileList
            ) {
                preview.image_source = image_source;
            }
        }

        let mut visible_previews = select_user_visible_previews(&previews);
        let mut image_fallbacks = previews
            .into_iter()
            .filter(|preview| {
                preview.role() == crate::domain::capture::FormatRole::Image
                    && preview.is_restorable
                    && preview.image_source.is_some()
                    && !visible_previews.iter().any(|visible| {
                        visible.format_namespace == preview.format_namespace
                            && visible.format_key == preview.format_key
                    })
            })
            .collect::<Vec<_>>();
        image_fallbacks.sort_by_key(image_fallback_priority);
        visible_previews.extend(image_fallbacks);
        return LoadedPreviewOptions {
            visible: visible_previews,
            all,
        };
    }
    LoadedPreviewOptions {
        visible: select_user_visible_previews(&previews),
        all: previews,
    }
}

fn parse_image_dimensions(
    width: Option<i64>,
    height: Option<i64>,
) -> Result<Option<ImageDimensions>, HistoryQueryError> {
    match (width, height) {
        (None, None) => Ok(None),
        (Some(width), Some(height)) if width > 0 && height > 0 => Ok(Some(ImageDimensions {
            width: u32::try_from(width).map_err(|_| HistoryQueryError::InvalidImageDimensions)?,
            height: u32::try_from(height).map_err(|_| HistoryQueryError::InvalidImageDimensions)?,
        })),
        _ => Err(HistoryQueryError::InvalidImageDimensions),
    }
}

const MAX_HTML_CONTENT_BYTES: i64 = 2 * 1024 * 1024;

fn load_html_content_source(
    source: (
        String,
        Option<Vec<u8>>,
        Option<Vec<u8>>,
        Option<i64>,
        Option<String>,
    ),
    max_visible_chars: Option<usize>,
    blob_store: Option<&RawBlobStore>,
) -> Result<Option<Arc<str>>, HistoryQueryError> {
    let bytes = match source {
        (storage_kind, Some(bytes), None, None, None) if storage_kind == "inline" => {
            if bytes.len() as i64 > MAX_HTML_CONTENT_BYTES {
                return Ok(None);
            }
            bytes
        }
        (storage_kind, None, Some(sha256), Some(byte_length), Some(relative_path))
            if storage_kind == "external" && byte_length <= MAX_HTML_CONTENT_BYTES =>
        {
            let Some(blob_store) = blob_store else {
                return Ok(None);
            };
            let sha256: [u8; 32] = sha256.try_into().map_err(|value: Vec<u8>| {
                HistoryQueryError::InvalidImageSource(format!(
                    "HTML 原始数据哈希长度为 {}，应为 32",
                    value.len()
                ))
            })?;
            blob_store.read(&RawBlob::from_record(
                sha256,
                u64::try_from(byte_length).map_err(|_| {
                    HistoryQueryError::InvalidNonNegativeValue(
                        "clipboard_formats.byte_length".to_owned(),
                    )
                })?,
                relative_path,
            ))?
        }
        _ => return Ok(None),
    };

    let html = String::from_utf8_lossy(&bytes);
    let html = match max_visible_chars {
        Some(max_visible_chars) => {
            crate::domain::html::truncate_for_preview(&html, max_visible_chars)
        }
        None => html.into_owned(),
    };
    Ok(Some(html.into()))
}

fn image_fallback_priority(preview: &FormatPreview) -> u8 {
    match preview.format_key.to_ascii_lowercase().as_str() {
        "cf_dib" => 0,
        "cf_dibv5" => 1,
        _ => 2,
    }
}

fn load_image_preview_source(
    source: (
        String,
        Option<Vec<u8>>,
        Option<Vec<u8>>,
        Option<i64>,
        Option<String>,
    ),
    dib: Option<crate::services::storage::dib::DibRecipe>,
) -> Result<Option<ImagePreviewSource>, HistoryQueryError> {
    match source {
        (storage_kind, Some(bytes), None, None, None) if storage_kind == "inline" => {
            Ok(Some(ImagePreviewSource::Inline {
                bytes: bytes.into(),
            }))
        }
        (storage_kind, None, Some(sha256), Some(byte_length), Some(relative_path))
            if storage_kind == "external" =>
        {
            let sha256: [u8; 32] = sha256.try_into().map_err(|value: Vec<u8>| {
                HistoryQueryError::InvalidImageSource(format!(
                    "哈希长度为 {}，应为 32",
                    value.len()
                ))
            })?;
            let byte_length = u64::try_from(byte_length).map_err(|_| {
                HistoryQueryError::InvalidNonNegativeValue(
                    "clipboard_formats.image_byte_length".to_owned(),
                )
            })?;
            Ok(Some(ImagePreviewSource::External {
                dib,
                sha256,
                byte_length,
                relative_path,
            }))
        }
        (storage_kind, None, None, None, None) if storage_kind == "none" => Ok(None),
        (storage_kind, ..) => Err(HistoryQueryError::InvalidImageSource(format!(
            "存储类型“{storage_kind}”的数据结构不完整"
        ))),
    }
}

pub(super) fn preview_text_expression(column: &str, preview_char_limit: Option<usize>) -> String {
    let column = format!("COALESCE({column}, '')");
    preview_char_limit.map_or(column.clone(), |limit| {
        let limit = limit.min(i64::MAX as usize);
        format!("substr({column}, 1, {limit})")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinyin_search_filter_matches_each_searchable_field() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE clipboard_items(id INTEGER, preview_text TEXT);
             CREATE TABLE clipboard_history(item_id INTEGER, last_source_app_name TEXT);
             CREATE TABLE clipboard_item_notes(item_id INTEGER, note_text TEXT);
             CREATE TABLE sync_sources(item_id INTEGER, app_name TEXT, device_name TEXT);
             CREATE TABLE clipboard_formats(item_id INTEGER, preview_shared INTEGER, preview_text TEXT);
             INSERT INTO clipboard_items VALUES (1, NULL);
             INSERT INTO clipboard_history VALUES (1, NULL);
             INSERT INTO clipboard_item_notes VALUES (1, NULL);
             INSERT INTO sync_sources VALUES (1, NULL, NULL);
             INSERT INTO clipboard_formats VALUES (1, 0, NULL);",
        ).unwrap();
        let query = HistoryQuery {
            search: Some("JTB".into()),
            ..Default::default()
        };
        let mut conditions = Vec::new();
        append_search_filter(&db, &mut conditions, &query, None).unwrap();
        let sql = format!(
            "SELECT {} FROM clipboard_items i JOIN clipboard_history h ON h.item_id=i.id",
            conditions.join(" AND ")
        );
        for (table, field) in [
            ("clipboard_items", "preview_text"),
            ("clipboard_history", "last_source_app_name"),
            ("clipboard_item_notes", "note_text"),
            ("sync_sources", "app_name"),
            ("sync_sources", "device_name"),
            ("clipboard_formats", "preview_text"),
        ] {
            assert!(!db.query_row(&sql, [], |row| row.get::<_, bool>(0)).unwrap());
            db.execute(&format!("UPDATE {table} SET {field}=?1"), ["🙂剪贴板"])
                .unwrap();
            assert!(
                db.query_row(&sql, [], |row| row.get::<_, bool>(0)).unwrap(),
                "{table}.{field}"
            );
            db.execute(&format!("UPDATE {table} SET {field}=NULL"), [])
                .unwrap();
        }
    }

    #[test]
    fn search_excerpt_uses_character_context_and_byte_highlights() {
        let matcher = search_matcher("目标abc").unwrap();
        let path = r"C:\Users\示例\wechat_files\wxid_目标AbC\msg\video";
        let short = excerpt(path.as_bytes(), &matcher, 300, false).unwrap();
        assert_eq!(short.text, path);
        assert_eq!(&short.text[short.highlights[0].clone()], "目标AbC");

        let text = format!(
            "{}\n🙂目标AbC 目标ABC{}",
            "长".repeat(1024),
            "文".repeat(512)
        );
        let hit = excerpt(text.as_bytes(), &matcher, 300, false).unwrap();
        assert!(hit.text.starts_with("…🙂目标AbC"));
        assert_eq!(hit.text.chars().count(), 300);
        assert_eq!(
            hit.highlights
                .iter()
                .map(|r| &hit.text[r.clone()])
                .collect::<Vec<_>>(),
            ["目标AbC", "目标ABC"]
        );
        let near_end = format!("{}目标ABC", "日志内容".repeat(100));
        let hit = excerpt(near_end.as_bytes(), &matcher, 300, false).unwrap();
        assert_eq!(hit.text.chars().count(), 300);
        assert!(hit.text.ends_with("目标ABC"));
        assert_eq!(&hit.text[hit.highlights.last().unwrap().clone()], "目标ABC");
        assert!(excerpt("无关文字".as_bytes(), &matcher, 300, false).is_none());
    }

    #[test]
    fn pinyin_search_excerpt_highlights_original_characters_beyond_preview() {
        let matcher = search_matcher("JTB").unwrap();
        let text = format!(
            "{}\n🙂剪贴板 剪貼板 JTB{}",
            "长".repeat(1024),
            "文".repeat(512)
        );
        let hit = excerpt(text.as_bytes(), &matcher, 300, true).unwrap();
        assert!(hit.text.starts_with("…🙂剪贴板"));
        assert!(hit.note);
        assert_eq!(hit.text.chars().count(), 300);
        assert_eq!(
            hit.highlights
                .iter()
                .map(|range| &hit.text[range.clone()])
                .collect::<Vec<_>>(),
            ["剪贴板", "剪貼板", "JTB"]
        );
        for limit in 1..=5 {
            let hit = excerpt("🙂剪贴板".as_bytes(), &matcher, limit, false).unwrap();
            assert!(hit.text.chars().count() <= limit);
            assert!(!hit.highlights.is_empty());
            for range in &hit.highlights {
                assert!(hit.text.get(range.clone()).is_some());
            }
        }
    }

    #[test]
    fn all_filter_states_convert_to_query_parameters() {
        let query = HistoryQuery::from_filters([
            HistoryFilter::Text,
            HistoryFilter::Image,
            HistoryFilter::File,
            HistoryFilter::Link,
            HistoryFilter::Unpasted,
        ]);
        assert_eq!(query.content_filters.len(), 4);
        assert_eq!(query.paste_filter, Some(PasteFilter::Unpasted));

        let both_paste_states =
            HistoryQuery::from_filters([HistoryFilter::Unpasted, HistoryFilter::Pasted]);
        assert_eq!(both_paste_states.paste_filter, None);
    }
}

use super::{HistoryCleanupError, HistoryDeleteError, HistoryRepository, current_timestamp_millis};
use crate::config::cleanup::{Field, Op, Rule, Unit};
use rusqlite::{
    Connection, TransactionBehavior, functions::FunctionFlags, params_from_iter, types::Value,
};
use std::collections::HashSet;

pub(crate) struct CleanupPreview {
    pub rule: Rule,
    pub rows: Vec<CleanupRow>,
    pub protected: usize,
    pub pinned: usize,
    pub favorites: usize,
    pub tagged: usize,
    pub noted: usize,
}

impl CleanupPreview {
    // 少量清理与列表删除一样复用空闲页，只有批量清理才暂停监听并回收磁盘空间。
    pub(crate) fn is_bulk(&self) -> bool {
        self.rows.len() >= 64
    }
}

pub(crate) struct CleanupRow {
    id: i64,
    history_uuid: String,
    content_hash: [u8; 32],
    pub item_id: i64,
    captures: i64,
    pub time: i64,
    pub text: String,
    pub source: String,
    pub kind: String,
    pub has_image: bool,
}

impl CleanupRow {
    fn key(&self) -> (&str, &[u8; 32], i64, i64) {
        (
            &self.history_uuid,
            &self.content_hash,
            self.captures,
            self.time,
        )
    }
}

const SOURCE: &str = "CASE WHEN h.capture_count > 0 THEN h.last_source_app_name ELSE COALESCE(s.app_name, h.last_source_app_name) END";
const TAGGED: &str = "EXISTS (SELECT 1 FROM clipboard_item_tags t WHERE t.item_id=i.id)";

impl HistoryRepository {
    pub(crate) fn cleanup_sources(&self) -> Result<Vec<String>, HistoryCleanupError> {
        let db = self.database.connect_read()?;
        let mut stmt = db.prepare(&format!(
            "SELECT DISTINCT {SOURCE} AS source FROM clipboard_history h
             LEFT JOIN sync_sources s ON s.item_id=h.item_id
             WHERE trim(source)<>'' ORDER BY source COLLATE NOCASE"
        ))?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?)
    }

    pub(crate) fn preview_cleanup(
        &self,
        rule: &Rule,
    ) -> Result<CleanupPreview, HistoryCleanupError> {
        let db = self.database.connect_read()?;
        let tx = db.unchecked_transaction()?;
        matching(&tx, rule, None)
    }

    pub(crate) fn apply_cleanup(
        &self,
        preview: &CleanupPreview,
    ) -> Result<usize, HistoryDeleteError> {
        if preview.rows.is_empty() {
            return Ok(0);
        }
        let mut db = self.database.connect_rewrite()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 在删除事务中复核条件和保护项，排除预览后新增、重建或重新复制的记录。
        let expected: HashSet<_> = preview.rows.iter().map(CleanupRow::key).collect();
        let current = matching(&tx, &preview.rule, Some(&preview.rows))?;
        let ids: Vec<_> = current
            .rows
            .iter()
            .filter(|row| expected.contains(&row.key()))
            .map(|row| row.id)
            .collect();
        self.delete_in_transaction(tx, &ids)
    }
}

fn matching(
    db: &Connection,
    rule: &Rule,
    candidates: Option<&[CleanupRow]>,
) -> Result<CleanupPreview, HistoryCleanupError> {
    if !rule.valid() {
        return Err(HistoryCleanupError::InvalidRule);
    }
    let mut args = Vec::<Value>::new();
    let mut predicates = Vec::new();
    let now = current_timestamp_millis();
    for (index, c) in rule.conditions.iter().enumerate() {
        let negate = if c.op == Op::NotIn { "NOT" } else { "" };
        let predicate = match c.field {
            Field::Time => {
                let factor = match c.unit {
                    Unit::Minutes => 60_000,
                    Unit::Hours => 3_600_000,
                    Unit::Days => 86_400_000,
                };
                args.push(Value::Integer(
                    now - c.values[0]
                        .parse::<i64>()
                        .map_err(|_| HistoryCleanupError::InvalidRule)?
                        * factor,
                ));
                if c.op == Op::Older {
                    "h.last_seen_at < ?"
                } else {
                    "h.last_seen_at >= ?"
                }
                .to_owned()
            }
            Field::Pastes => {
                args.push(Value::Integer(
                    c.values[0]
                        .parse()
                        .map_err(|_| HistoryCleanupError::InvalidRule)?,
                ));
                let cmp = match c.op {
                    Op::Greater => ">",
                    Op::Less => "<",
                    _ => "=",
                };
                format!("h.paste_count {cmp} ?")
            }
            Field::Tag if c.op == Op::Untagged => format!("NOT {TAGGED}"),
            Field::Kind | Field::Tag | Field::Source => {
                let slots = vec!["?"; c.values.len()].join(",");
                args.extend(c.values.iter().cloned().map(Value::Text));
                match c.field {
                    Field::Kind => format!(
                        "{negate} EXISTS (SELECT 1 FROM clipboard_formats f WHERE f.item_id=i.id AND f.preview_content_kind IN ({slots}))"
                    ),
                    Field::Source => format!("({SOURCE}) {negate} IN ({slots})"),
                    _ => {
                        // 标签被删除或改名后，不能让“不属于”扩大为匹配全部历史。
                        let mut lookup =
                            db.prepare("SELECT EXISTS(SELECT 1 FROM tags WHERE name=?)")?;
                        for name in &c.values {
                            if !lookup.query_row([name], |r| r.get::<_, bool>(0))? {
                                return Err(HistoryCleanupError::InvalidRule);
                            }
                        }
                        format!(
                            "{negate} EXISTS (SELECT 1 FROM clipboard_item_tags t JOIN tags g ON g.id=t.tag_id WHERE t.item_id=i.id AND g.name IN ({slots}))"
                        )
                    }
                }
            }
            Field::Note if c.op == Op::IsEmpty => "n.item_id IS NULL".to_owned(),
            Field::Note if c.op == Op::IsNotEmpty => "n.item_id IS NOT NULL".to_owned(),
            Field::Text | Field::Note => {
                let matcher = c.matcher().map_err(|_| HistoryCleanupError::InvalidRule)?;
                let function = format!("cleanup_match_{index}");
                db.create_scalar_function(
                    function.as_str(),
                    1,
                    FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                    move |ctx| {
                        Ok(ctx
                            .get_raw(0)
                            .as_str()
                            .is_ok_and(|text| matcher.is_match(text)))
                    },
                )?;
                if c.field == Field::Note {
                    let negate = if c.op == Op::Excludes { "NOT" } else { "" };
                    format!("(n.item_id IS NOT NULL AND {negate} {function}(n.note_text))")
                } else {
                    // 不包含：至少有一个文本格式，且所有文本格式都没有命中。
                    let text = "FROM clipboard_formats f WHERE f.item_id=i.id AND f.format_kind IN ('text','html') AND f.preview_content_kind IN ('text','link','mixed')";
                    let hit = format!(
                        "EXISTS (SELECT 1 {text} AND {function}(CASE WHEN f.preview_shared=1 THEN i.preview_text ELSE f.preview_text END))"
                    );
                    if c.op == Op::Excludes {
                        format!("(EXISTS (SELECT 1 {text}) AND NOT {hit})")
                    } else {
                        hit
                    }
                }
            }
        };
        predicates.push(predicate);
    }
    let mut filter = if rule.all_history {
        "1".to_owned()
    } else {
        let conditions = predicates.join(if rule.match_all { " AND " } else { " OR " });
        format!("i.capture_state='ready' AND ({conditions})")
    };
    // 按主键复核预览命中的记录。大批量沿用全量匹配，避免超出 SQL 参数上限。
    if let Some(rows) = candidates.filter(|rows| rows.len() <= 512) {
        let slots = vec!["?"; rows.len()].join(",");
        filter.push_str(&format!(" AND h.id IN ({slots})"));
        args.extend(rows.iter().map(|row| Value::Integer(row.id)));
    }
    let mut stmt = db.prepare(&format!(
        "SELECT h.id, h.uuid, i.content_hash, h.capture_count, h.last_seen_at,
                COALESCE(substr(i.preview_text,1,120),''), COALESCE({SOURCE},''), i.content_kind,
                h.is_pinned, EXISTS(SELECT 1 FROM favorites f WHERE f.item_id=i.id), {TAGGED}, i.id,
                EXISTS(SELECT 1 FROM clipboard_formats m WHERE m.item_id=i.id AND m.preview_content_kind='image'),
                n.item_id IS NOT NULL
         FROM clipboard_history h JOIN clipboard_items i ON i.id=h.item_id
         LEFT JOIN sync_sources s ON s.item_id=i.id
         LEFT JOIN clipboard_item_notes n ON n.item_id=i.id
         WHERE {filter} ORDER BY h.last_seen_at DESC, h.id DESC"
    ))?;
    let mut query = stmt.query(params_from_iter(args))?;
    let mut preview = CleanupPreview {
        rule: rule.clone(),
        rows: vec![],
        protected: 0,
        pinned: 0,
        favorites: 0,
        tagged: 0,
        noted: 0,
    };
    while let Some(row) = query.next()? {
        let pinned = rule.keep_pinned && row.get(8)?;
        let favorite = rule.keep_favorites && row.get(9)?;
        let tagged = rule.keep_tagged && row.get(10)?;
        let noted = rule.keep_noted && row.get(13)?;
        if pinned || favorite || tagged || noted {
            // 各保护项可重叠，总数按历史记录去重。
            preview.protected += 1;
            preview.pinned += usize::from(pinned);
            preview.favorites += usize::from(favorite);
            preview.tagged += usize::from(tagged);
            preview.noted += usize::from(noted);
            continue;
        }
        preview.rows.push(CleanupRow {
            id: row.get(0)?,
            history_uuid: row.get(1)?,
            content_hash: row.get(2)?,
            item_id: row.get(11)?,
            captures: row.get(3)?,
            time: row.get(4)?,
            text: row.get(5)?,
            source: row.get(6)?,
            kind: row.get(7)?,
            has_image: row.get(12)?,
        });
    }
    Ok(preview)
}

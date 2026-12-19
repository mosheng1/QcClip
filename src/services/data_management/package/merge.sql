-- 临时映射以包内 ID 为键，已存在的内容只补关系，不读取或写入其格式。
CREATE TEMP TABLE selected_items (source_id INTEGER PRIMARY KEY, local_id INTEGER, existing INTEGER NOT NULL);
INSERT INTO selected_items
SELECT s.id, l.id, l.id IS NOT NULL FROM wanted w
JOIN incoming.clipboard_items s ON s.id=w.id
LEFT JOIN main.clipboard_items l ON l.hash_version=s.hash_version AND l.content_hash=s.content_hash;

CREATE TEMP TABLE wanted_blobs(id INTEGER PRIMARY KEY);
INSERT OR IGNORE INTO wanted_blobs
SELECT f.blob_id FROM selected_items m JOIN incoming.clipboard_formats f ON f.item_id=m.source_id
WHERE NOT m.existing AND f.blob_id IS NOT NULL;
CREATE TEMP TABLE wanted_icons(id INTEGER PRIMARY KEY);

-- 只拷贝新增引用；同一哈希优先复用本机文件及路径。
CREATE TEMP TABLE new_files(path TEXT PRIMARY KEY);
INSERT INTO new_files SELECT b.relative_path FROM wanted_blobs w JOIN incoming.binary_blobs b ON b.id=w.id
WHERE NOT EXISTS(SELECT 1 FROM main.binary_blobs l WHERE l.sha256=b.sha256);
INSERT INTO main.binary_blobs(uuid,sha256,byte_length,relative_path,storage_state,last_error,created_at,last_verified_at)
SELECT package_uuid(),b.sha256,b.byte_length,b.relative_path,b.storage_state,b.last_error,b.created_at,b.last_verified_at
FROM wanted_blobs w JOIN incoming.binary_blobs b ON b.id=w.id
WHERE NOT EXISTS(SELECT 1 FROM main.binary_blobs l WHERE l.sha256=b.sha256);

INSERT INTO main.clipboard_items(uuid,origin_kind,hash_version,content_hash,content_kind,preview_text,preview_char_count,format_count,total_bytes,created_at,updated_at)
SELECT package_uuid(),'imported',s.hash_version,s.content_hash,s.content_kind,s.preview_text,s.preview_char_count,s.format_count,s.total_bytes,s.created_at,s.updated_at
FROM selected_items m JOIN incoming.clipboard_items s ON s.id=m.source_id WHERE NOT m.existing;
UPDATE selected_items AS m SET local_id=(SELECT l.id FROM incoming.clipboard_items s JOIN main.clipboard_items l
    ON l.hash_version=s.hash_version AND l.content_hash=s.content_hash WHERE s.id=m.source_id) WHERE NOT existing;

INSERT INTO main.clipboard_formats(uuid,item_id,format_order,format_namespace,format_key,format_name,native_format_id,format_kind,is_primary,
    storage_kind,inline_data,blob_id,byte_length,data_hash,restore_state,image_width,image_height,restore_error_code,restore_error_message,
    mime_type,encoding,preview_text,preview_char_count,preview_content_kind,capture_state,error_code,error_message,created_at,dib_recipe,preview_shared)
SELECT package_uuid(),m.local_id,f.format_order,f.format_namespace,f.format_key,f.format_name,f.native_format_id,f.format_kind,f.is_primary,
    f.storage_kind,f.inline_data,l.id,f.byte_length,f.data_hash,f.restore_state,f.image_width,f.image_height,f.restore_error_code,f.restore_error_message,
    f.mime_type,f.encoding,f.preview_text,f.preview_char_count,f.preview_content_kind,f.capture_state,f.error_code,f.error_message,f.created_at,f.dib_recipe,f.preview_shared
FROM selected_items m JOIN incoming.clipboard_formats f ON f.item_id=m.source_id
LEFT JOIN incoming.binary_blobs b ON b.id=f.blob_id LEFT JOIN main.binary_blobs l ON l.sha256=b.sha256 WHERE NOT m.existing;
UPDATE main.clipboard_items AS l SET capture_state=s.capture_state FROM selected_items m
JOIN incoming.clipboard_items s ON s.id=m.source_id WHERE NOT m.existing AND l.id=m.local_id;

DELETE FROM main.clipboard_item_tags WHERE (SELECT replacing FROM choices) AND item_id IN (SELECT local_id FROM selected_items);
DELETE FROM main.clipboard_item_notes WHERE (SELECT replacing FROM choices) AND item_id IN (SELECT local_id FROM selected_items);

-- 同名标签复用本机颜色和顺序；新增标签排在已有标签之后。
INSERT INTO main.tags(uuid,name,normalized_name,color,sort_order,created_at,updated_at)
SELECT package_uuid(),t.name,t.normalized_name,t.color,
    (SELECT coalesce(max(sort_order),0) FROM main.tags)+1000000*row_number() OVER(ORDER BY t.id),t.created_at,t.updated_at
FROM incoming.tags t WHERE NOT EXISTS(SELECT 1 FROM main.tags l WHERE l.normalized_name=t.normalized_name)
AND EXISTS(SELECT 1 FROM incoming.clipboard_item_tags r JOIN selected_items m ON m.source_id=r.item_id WHERE r.tag_id=t.id);
INSERT INTO main.clipboard_item_tags(uuid,item_id,tag_id,created_at,updated_at)
SELECT package_uuid(),m.local_id,l.id,r.created_at,r.updated_at FROM incoming.clipboard_item_tags r
JOIN selected_items m ON m.source_id=r.item_id JOIN incoming.tags t ON t.id=r.tag_id
JOIN main.tags l ON l.normalized_name=t.normalized_name WHERE true ON CONFLICT(item_id,tag_id) DO NOTHING;
INSERT INTO main.clipboard_item_notes(uuid,item_id,note_text,created_at,updated_at)
SELECT package_uuid(),m.local_id,n.note_text,n.created_at,n.updated_at FROM incoming.clipboard_item_notes n
JOIN selected_items m ON m.source_id=n.item_id WHERE true ON CONFLICT(item_id) DO NOTHING;
INSERT INTO main.sync_sources(item_id,device_id,device_name,app_name)
SELECT m.local_id,s.device_id,s.device_name,s.app_name FROM incoming.sync_sources s
JOIN selected_items m ON m.source_id=s.item_id WHERE true ON CONFLICT(item_id) DO NOTHING;

INSERT OR IGNORE INTO wanted_icons SELECT h.last_source_app_icon_id FROM incoming.clipboard_history h
WHERE (SELECT history FROM choices) AND h.last_source_app_icon_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM selected_items m JOIN main.clipboard_history l ON l.item_id=m.local_id WHERE m.source_id=h.item_id);
INSERT INTO new_files SELECT a.relative_path FROM wanted_icons w JOIN incoming.application_icon_assets a ON a.id=w.id
WHERE NOT EXISTS(SELECT 1 FROM main.application_icon_assets l WHERE l.sha256=a.sha256);
INSERT INTO main.application_icon_assets(uuid,sha256,relative_path,byte_length,width,height,created_at,last_used_at)
SELECT package_uuid(),a.sha256,a.relative_path,a.byte_length,a.width,a.height,a.created_at,a.last_used_at
FROM wanted_icons w JOIN incoming.application_icon_assets a ON a.id=w.id
WHERE NOT EXISTS(SELECT 1 FROM main.application_icon_assets l WHERE l.sha256=a.sha256);

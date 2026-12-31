use super::*;

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;

pub(super) struct InitialListPage {
    snapshot: ListOrderSnapshot,
    positions: HashMap<HistoryItemId, usize>,
    records: Vec<HistoryListRecord>,
}

impl InitialListPage {
    pub(super) fn new(snapshot: ListOrderSnapshot, records: Vec<HistoryListRecord>) -> Self {
        // 跟随查询在后台建立位置索引，避免首帧在界面线程逐条插入。
        let positions = snapshot
            .ids
            .iter()
            .enumerate()
            .map(|(index, &id)| (id, index))
            .collect();
        Self {
            snapshot,
            positions,
            records,
        }
    }
}

fn saved_item_row_id(
    item_id: ClipboardItemId,
    tab: TabId,
    history: &HistoryRepository,
    favorites: &FavoriteRepository,
) -> Result<Option<HistoryItemId>, HistoryQueryError> {
    match tab {
        TabId::Clipboard => history.history_id_for_item(item_id),
        TabId::Favorites => favorites.favorite_id_for_item(item_id),
        TabId::Emoji => Ok(None),
    }
}

impl MainWindow {
    pub(super) fn rebuild_list_order_positions(&mut self) {
        self.list_order_positions.clear();
        self.list_order_positions.reserve(self.list_order_ids.len());
        self.list_order_positions.extend(
            self.list_order_ids
                .iter()
                .enumerate()
                .map(|(index, history_id)| (*history_id, index)),
        );
    }

    pub(super) fn reindex_list_order_positions(&mut self, range: Range<usize>) {
        for index in
            range.start.min(self.list_order_ids.len())..range.end.min(self.list_order_ids.len())
        {
            self.list_order_positions
                .insert(self.list_order_ids[index], index);
        }
    }

    pub(super) fn move_list_order_item_to_position(
        &mut self,
        history_id: HistoryItemId,
        target_position: usize,
    ) -> bool {
        let Some(source_position) = self.list_order_positions.get(&history_id).copied() else {
            return false;
        };
        if source_position == target_position || target_position >= self.list_order_ids.len() {
            return false;
        }

        if source_position < target_position {
            self.list_order_ids[source_position..=target_position].rotate_left(1);
        } else {
            self.list_order_ids[target_position..=source_position].rotate_right(1);
        }
        self.list_heatmap
            .move_item(source_position, target_position);
        if let Some(cache) = self.list_layout_cache.as_ref() {
            cache.sizes.move_item(source_position, target_position);
        }

        self.reindex_list_order_positions(
            source_position.min(target_position)..source_position.max(target_position) + 1,
        );
        true
    }

    pub(crate) fn invalidate_list_layout_cache(&mut self) {
        self.list_layout_generation = self.list_layout_generation.wrapping_add(1);
        self.list_layout_cache = None;
    }

    pub fn replace_items(&mut self, mut items: Vec<ClipboardListItem>) {
        self.adaptive_item_heights.clear();
        self.adaptive_height_cache_key = None;
        self.invalidate_list_layout_cache();
        items.sort_by(compare_list_items);
        if self.total_item_count == 0 {
            self.total_item_count = items.len();
        }
        self.selected_item_id = self
            .selected_item_id
            .filter(|history_id| self.list_order_positions.contains_key(history_id));
        if self.selected_item_id.is_none() {
            self.selected_item_id = items.first().map(|item| item.history_id);
        }
        self.list_status = if items.is_empty() {
            ListStatus::Empty
        } else {
            ListStatus::Ready
        };
        for item in &mut items {
            item.is_selected = Some(item.history_id) == self.selected_item_id;
        }
        assign_page_shortcuts(&mut items, 0);
        self.items = items;
        let loaded_ids = self
            .items
            .iter()
            .map(|item| item.history_id)
            .collect::<Vec<_>>();
        self.loaded_items = self
            .items
            .iter()
            .cloned()
            .map(|item| (item.history_id, item))
            .collect();
        self.mark_list_items_loaded(loaded_ids);
    }

    pub(super) fn mark_list_items_loaded(
        &mut self,
        history_ids: impl IntoIterator<Item = HistoryItemId>,
    ) {
        let history_ids = history_ids.into_iter().collect::<Vec<_>>();
        if history_ids.is_empty() {
            return;
        }

        self.list_item_load_animation_generation =
            self.list_item_load_animation_generation.wrapping_add(1);
        let generation = self.list_item_load_animation_generation;
        for (order, history_id) in history_ids.into_iter().enumerate() {
            self.list_item_load_animations
                .insert(history_id, ListItemLoadAnimation { generation, order });
        }
    }

    pub fn load_page(&mut self, cx: &mut Context<Self>, offset: usize, page_size: usize) {
        self.load_page_with_animation(cx, offset, page_size, true);
    }

    pub(crate) fn load_page_without_animation(
        &mut self,
        cx: &mut Context<Self>,
        offset: usize,
        page_size: usize,
    ) {
        self.load_page_with_animation(cx, offset, page_size, false);
    }

    fn load_page_with_animation(
        &mut self,
        cx: &mut Context<Self>,
        offset: usize,
        page_size: usize,
        animate_loaded: bool,
    ) {
        if self.active_tab == TabId::Emoji
            || offset >= self.total_item_count
            || self.is_loading_more
            || !matches!(self.list_status, ListStatus::Ready)
        {
            return;
        }

        let page_size = page_size.clamp(1, MAX_QUERY_PAGE_SIZE);
        let page_end = offset.saturating_add(page_size).min(self.total_item_count);
        let requested_ids = self
            .list_order_ids
            .get(offset..page_end)
            .unwrap_or_default()
            .iter()
            .copied()
            .filter(|id| !self.loaded_items.contains_key(id))
            .collect::<Vec<_>>();
        if requested_ids.is_empty() {
            return;
        }
        self.loading_page_range = Some(offset..page_end);
        let generation = self.query_generation;
        let policy = crate::config_runtime::history_config(cx);
        let query = self.page_query(offset, page_size, cx);
        let active_tab = self.active_tab;
        let history_repository = self.history_repository.clone();
        let favorite_repository = self.favorite_repository.clone();
        self.is_loading_more = true;
        let query_task = cx.background_spawn(async move {
            if active_tab == TabId::Favorites {
                favorite_repository.query_by_ids(&query, &requested_ids)
            } else {
                history_repository.query_by_ids_scoped(&query, &requested_ids, &policy)
            }
        });
        self.list_query_task = Some(cx.spawn(async move |this, cx| {
            let result = query_task.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    if let Some((page_loaded, page_range)) =
                        this.accept_page_result(generation, animate_loaded, result)
                    {
                        if page_loaded {
                            this.load_pending_selection(page_range, cx);
                        } else {
                            this.pending_selection_index = None;
                        }
                        cx.notify();
                    }
                });
            }
        }));
        cx.notify();
    }

    pub(super) fn load_pending_selection(
        &mut self,
        loaded_range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.pending_selection_index else {
            return;
        };
        let Some(history_id) = self.list_order_ids.get(index).copied() else {
            self.pending_selection_index = None;
            return;
        };
        if self.selected_item_id != Some(history_id) || self.loaded_items.contains_key(&history_id)
        {
            self.pending_selection_index = None;
            return;
        }
        if loaded_range.contains(&index) {
            self.pending_selection_index = None;
            return;
        }
        self.pending_selection_index = None;
        self.load_page(cx, index, 1);
    }

    pub(crate) fn trim_loaded_items(&mut self, visible_range: Range<usize>) {
        let keep = |id: &HistoryItemId| {
            Some(*id) == self.list_drag_source_id
                || self
                    .list_order_positions
                    .get(id)
                    .is_some_and(|index| visible_range.contains(index))
        };
        self.loaded_items.retain(|id, _| keep(id));
        self.list_item_load_animations.retain(|id, _| keep(id));
        self.items.retain(|item| keep(&item.history_id));
        self.reconcile_selection();
    }

    pub(crate) fn trim_image_cache(
        &mut self,
        cache_range: Range<usize>,
        mut window: Option<&mut Window>,
    ) {
        // 列表增量重排后，非顶部缓存会先清空索引，等待新页面数据到达。
        // 此时不能把仍可复用的图片误判为过期，否则会导致视口图片反复解码。
        if self.loaded_items.is_empty() && !self.loaded_images.is_empty() {
            return;
        }
        let allowed_item_ids: HashSet<_> = self
            .list_order_ids
            .get(cache_range)
            .unwrap_or_default()
            .iter()
            .filter_map(|history_id| self.loaded_items.get(history_id))
            .map(|item| item.item_id)
            .collect();
        let stale_keys = self
            .loaded_images
            .keys()
            .filter(|key| !allowed_item_ids.contains(&key.item_id))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            if let Some(loaded) = self.loaded_images.remove(&key)
                && let Some(window) = window.as_deref_mut()
            {
                let _ = window.drop_image(loaded.image);
            }
        }
        self.image_load_failures
            .retain(|key| allowed_item_ids.contains(&key.item_id));
        self.image_cache_item_ids = allowed_item_ids;
    }

    pub(crate) fn trim_html_image_cache(
        &mut self,
        cache_range: Range<usize>,
        display_priority: ClipboardDisplayPriority,
        mut window: Option<&mut Window>,
    ) {
        // 列表增量重排期间先保留缓存，避免新页面到达前重复加载图片。
        if self.loaded_items.is_empty() && !self.loaded_html_images.is_empty() {
            return;
        }
        let allowed_paths = self.html_image_paths_for_range(cache_range, display_priority);
        let stale_paths = self
            .loaded_html_images
            .keys()
            .filter(|path| !allowed_paths.contains(*path))
            .cloned()
            .collect::<Vec<_>>();
        for path in stale_paths {
            if let Some(image) = self.loaded_html_images.remove(&path)
                && let Some(window) = window.as_deref_mut()
            {
                let _ = window.drop_image(image);
            }
        }
        self.html_image_load_failures
            .retain(|path| allowed_paths.contains(path));
        self.html_image_cache_paths = allowed_paths;
    }

    pub(super) fn html_image_paths_for_range(
        &self,
        range: Range<usize>,
        display_priority: ClipboardDisplayPriority,
    ) -> HashSet<PathBuf> {
        range
            .flat_map(|index| {
                self.list_order_ids
                    .get(index)
                    .and_then(|history_id| self.loaded_items.get(history_id))
                    .into_iter()
                    .filter_map(|item| {
                        select_user_visible_previews_with_priority(
                            &item.preview_options,
                            &display_priority_roles(display_priority),
                        )
                        .into_iter()
                        .next()
                    })
                    .filter_map(|preview| preview.html_content)
                    .flat_map(|html| html_preview::local_image_paths(&html))
            })
            .take(MAX_HTML_IMAGE_PATHS_PER_RANGE)
            .collect()
    }

    pub(crate) fn trim_application_icon_cache(
        &mut self,
        cache_range: Range<usize>,
        mut window: Option<&mut Window>,
    ) {
        if self.loaded_items.is_empty() && !self.loaded_application_icons.is_empty() {
            return;
        }
        let allowed_keys: HashSet<_> = self
            .list_order_ids
            .get(cache_range)
            .unwrap_or_default()
            .iter()
            .filter_map(|history_id| self.loaded_items.get(history_id))
            .filter_map(|item| item.source_app_icon.as_ref())
            .map(ApplicationIconKey::new)
            .collect();
        let stale_keys = self
            .loaded_application_icons
            .keys()
            .filter(|key| !allowed_keys.contains(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            if let Some(image) = self.loaded_application_icons.remove(&key)
                && let Some(window) = window.as_deref_mut()
            {
                let _ = window.drop_image(image);
            }
        }
        self.application_icon_load_failures
            .retain(|key| allowed_keys.contains(key));
    }

    pub(crate) fn ensure_images_for_range(
        &mut self,
        range: Range<usize>,
        max_size: (u32, u32),
        display_priority: ClipboardDisplayPriority,
        cx: &mut Context<Self>,
    ) {
        for index in range {
            let Some(item) = self
                .list_order_ids
                .get(index)
                .and_then(|id| self.loaded_items.get(id))
            else {
                continue;
            };
            let Some(preview) = select_user_visible_previews_with_priority(
                &item.preview_options,
                &display_priority_roles(display_priority),
            )
            .into_iter()
            .find(|p| p.content_kind == ContentKind::Image && p.image_source.is_some()) else {
                continue;
            };
            // 备选成功时也用首选格式的键，列表渲染才能取到同一张图。
            let key =
                ImagePreviewKey::new(item.item_id, &preview.format_namespace, &preview.format_key);
            if self.loaded_images.contains_key(&key)
                || self.image_load_failures.contains(&key)
                || !self.image_loading.insert(key.clone())
            {
                continue;
            }
            // 查询保留了被界面合并的图片格式，优先使用已保存的数据，最后尝试文件路径。
            let mut candidates = item
                .preview_options
                .iter()
                .filter(|p| p.content_kind == ContentKind::Image && p.image_source.is_some())
                .cloned()
                .collect::<Vec<_>>();
            candidates.sort_by_key(|p| {
                (
                    p.format_namespace != key.format_namespace || p.format_key != key.format_key,
                    p.format_kind == FormatKind::FileList,
                )
            });
            let service = self.image_preview_service.clone();
            let task = cx.background_spawn(async move {
                let mut errors = Vec::new();
                for candidate in candidates {
                    let Some(source) = candidate.image_source else {
                        continue;
                    };
                    match service.load_with_dimensions_hint(
                        &source,
                        candidate.format_kind,
                        &candidate.format_key,
                        max_size,
                        candidate.image_dimensions,
                    ) {
                        Ok(loaded) => return Ok(loaded),
                        Err(error) => errors.push(format!("{}: {error}", candidate.format_key)),
                    }
                }
                Err(errors.join("；"))
            });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| {
                        this.image_loading.remove(&key);
                        match result {
                            Ok(loaded) if this.image_cache_item_ids.contains(&key.item_id) => {
                                if let Some(dimensions) = loaded.dimensions {
                                    this.update_image_preview_dimensions(&key, dimensions);
                                }
                                this.loaded_images.insert(key, loaded);
                                cx.notify();
                            }
                            Ok(_) => {}
                            Err(error) => {
                                tracing::warn!(item_id = key.item_id, %error, "列表图片预览所有候选均加载失败");
                                this.image_load_failures.insert(key);
                            }
                        }
                    });
                }
            })
            .detach();
        }
    }

    pub(super) fn update_image_preview_dimensions(
        &mut self,
        key: &ImagePreviewKey,
        dimensions: ImageDimensions,
    ) {
        for item in self
            .loaded_items
            .values_mut()
            .filter(|item| item.item_id == key.item_id)
        {
            for preview in item
                .preview_options
                .iter_mut()
                .chain(item.all_format_options.iter_mut())
            {
                if preview.format_namespace == key.format_namespace
                    && preview.format_key == key.format_key
                {
                    if preview.image_dimensions != Some(dimensions) {
                        preview.image_dimensions = Some(dimensions);
                        if let Some(cache) = &mut self.list_layout_cache {
                            cache.dirty_ids.insert(item.history_id);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn ensure_cached_html_images(
        &mut self,
        max_size: (u32, u32),
        cx: &mut Context<Self>,
    ) {
        for path in &self.html_image_cache_paths {
            if self.loaded_html_images.contains_key(path)
                || self.html_image_load_failures.contains(path)
                || !self.html_image_loading.insert(path.clone())
            {
                continue;
            }
            let path = path.clone();
            let service = self.image_preview_service.clone();
            let task_path = path.clone();
            let task =
                cx.background_spawn(async move { service.load_local_path(&task_path, max_size) });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| {
                        this.html_image_loading.remove(&path);
                        match result {
                            Ok(image) if this.html_image_cache_paths.contains(&path) => {
                                this.loaded_html_images.insert(path, image);
                                // 图文混排的自适应行高依赖图片尺寸，加载完成后需重新估算。
                                if let Some(cache) = &mut this.list_layout_cache {
                                    cache.dirty_ids.extend(
                                        this.loaded_items
                                            .values()
                                            .filter(|item| {
                                                item.preview_options
                                                    .iter()
                                                    .any(|preview| preview.html_content.is_some())
                                            })
                                            .map(|item| item.history_id),
                                    );
                                }
                                cx.notify();
                            }
                            Ok(_) => {}
                            Err(error) if this.html_image_cache_paths.contains(&path) => {
                                this.html_image_load_failures.insert(path.clone());
                                tracing::warn!(%error, "加载 HTML 本地图片失败");
                            }
                            Err(_) => {}
                        }
                    });
                }
            })
            .detach();
        }
    }

    pub(crate) fn ensure_application_icons_for_range(
        &mut self,
        range: Range<usize>,
        max_size: (u32, u32),
        cx: &mut Context<Self>,
    ) {
        let requests = range
            .filter_map(|index| {
                self.list_order_ids
                    .get(index)
                    .and_then(|history_id| self.loaded_items.get(history_id))
            })
            .filter_map(|item| item.source_app_icon.as_ref())
            .map(|source| (ApplicationIconKey::new(source), source.clone()))
            .collect::<Vec<_>>();
        for (key, source) in requests {
            if self.loaded_application_icons.contains_key(&key)
                || self.application_icon_load_failures.contains(&key)
                || !self.application_icon_loading.insert(key.clone())
            {
                continue;
            }
            let service = self.image_preview_service.clone();
            let task = cx.background_spawn(async move {
                let source = ImagePreviewSource::External {
                    dib: None,
                    sha256: source.sha256,
                    byte_length: source.byte_length,
                    relative_path: source.relative_path,
                };
                service.load(&source, FormatKind::Image, "application-icon", max_size)
            });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| {
                        this.application_icon_loading.remove(&key);
                        match result {
                            Ok(image) => {
                                this.loaded_application_icons.insert(key, image);
                                cx.notify();
                            }
                            Err(error) => {
                                this.application_icon_load_failures.insert(key);
                                tracing::warn!(%error, "加载来源应用图标失败");
                            }
                        }
                    });
                }
            })
            .detach();
        }
    }

    pub(crate) fn trim_file_list_cache(
        &mut self,
        cache_range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 列表增量重排期间索引会短暂清空；保留已有文件列表实体，避免非顶部视口反复重建。
        if self.loaded_items.is_empty() && !self.file_list_views.is_empty() {
            return;
        }
        let allowed_keys = self
            .list_order_ids
            .get(cache_range)
            .unwrap_or_default()
            .iter()
            .filter_map(|history_id| self.loaded_items.get(history_id))
            .flat_map(|item| {
                item.preview_options.iter().filter_map(|preview| {
                    if preview.format_kind != FormatKind::FileList
                        || preview.content_kind != ContentKind::FileList
                    {
                        return None;
                    }
                    preview.image_source.as_ref().map(|_| {
                        FileListKey::new(
                            item.item_id,
                            &preview.format_namespace,
                            &preview.format_key,
                        )
                    })
                })
            })
            .collect::<HashSet<_>>();
        self.file_list_cache_keys = allowed_keys.clone();
        let stale_keys = self
            .file_list_views
            .keys()
            .filter(|key| !allowed_keys.contains(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            self.drop_file_list_view(&key, window, cx);
        }
        self.file_list_failures
            .retain(|key| allowed_keys.contains(key));
    }

    pub(crate) fn ensure_file_lists_for_range(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let requests = range
            .filter_map(|index| {
                self.list_order_ids
                    .get(index)
                    .and_then(|history_id| self.loaded_items.get(history_id))
            })
            .flat_map(|item| {
                item.preview_options.iter().filter_map(|preview| {
                    if preview.format_kind != FormatKind::FileList
                        || preview.content_kind != ContentKind::FileList
                    {
                        return None;
                    }
                    preview.image_source.as_ref().map(|source| {
                        (
                            FileListKey::new(
                                item.item_id,
                                &preview.format_namespace,
                                &preview.format_key,
                            ),
                            source.clone(),
                        )
                    })
                })
            })
            .collect::<Vec<_>>();
        for (key, source) in requests {
            if self.file_list_views.contains_key(&key)
                || self.file_list_failures.contains(&key)
                || !self.file_list_loading.insert(key.clone())
            {
                continue;
            }
            let service = self.image_preview_service.clone();
            let task = cx.background_spawn(async move { service.load_file_list_paths(&source) });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| {
                        this.file_list_loading.remove(&key);
                        if !this.file_list_cache_keys.contains(&key) {
                            return;
                        }
                        match result {
                            Ok(paths) => {
                                let paths = Arc::new(paths);
                                let view = cx.new(|_| FileListView::new(paths));
                                if let Some(cache) = &mut this.list_layout_cache {
                                    cache.dirty_ids.extend(
                                        this.loaded_items
                                            .values()
                                            .filter(|item| item.item_id == key.item_id)
                                            .map(|item| item.history_id),
                                    );
                                }
                                this.file_list_views.insert(key, view);
                                cx.notify();
                            }
                            Err(error) => {
                                tracing::warn!(%error, "文件列表路径读取失败");
                                this.file_list_failures.insert(key);
                            }
                        }
                    });
                }
            })
            .detach();
        }
    }

    pub(crate) fn file_list_for(
        &self,
        item_id: ClipboardItemId,
        format_namespace: &str,
        format_key: &str,
    ) -> Option<Entity<FileListView>> {
        self.file_list_views
            .get(&FileListKey::new(item_id, format_namespace, format_key))
            .cloned()
    }

    pub(crate) fn cleanup_file_list_cache(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.file_list_cache_needs_cleanup {
            return;
        }
        let keys = self.file_list_views.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            self.drop_file_list_view(&key, window, cx);
        }
        self.file_list_cache_keys.clear();
        self.file_list_failures.clear();
        self.file_list_cache_needs_cleanup = false;
    }

    pub(super) fn drop_file_list_view(
        &mut self,
        key: &FileListKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.file_list_views.remove(key) else {
            return;
        };
        let images = view.update(cx, |view, _| view.take_images());
        for image in images {
            let _ = window.drop_image(image);
        }
    }

    pub(crate) fn image_for(
        &self,
        item_id: ClipboardItemId,
        format_namespace: &str,
        format_key: &str,
    ) -> Option<LoadedImagePreview> {
        self.loaded_images
            .get(&ImagePreviewKey::new(item_id, format_namespace, format_key))
            .cloned()
    }

    pub(crate) fn application_icon_for(
        &self,
        source: &ApplicationIconSource,
    ) -> Option<Arc<RenderImage>> {
        self.loaded_application_icons
            .get(&ApplicationIconKey::new(source))
            .cloned()
    }

    pub(super) fn clear_image_cache(&mut self) {
        // 后台任务不能被简单地从集合中移除，否则刷新期间会为同一张图片重复启动解码。
        // 任务完成后会根据当前缓存范围决定是否丢弃结果。
        self.image_load_failures.clear();
        self.image_cache_item_ids.clear();
        self.image_cache_invalidated_item_ids.clear();
        self.html_image_load_failures.clear();
        self.html_image_cache_paths.clear();
        self.image_cache_needs_cleanup = true;
    }

    pub(super) fn clear_file_list_cache(&mut self) {
        // 资源需要在下一帧拿到 Window 后释放；后台路径任务完成后会检查当前缓存范围。
        self.file_list_cache_keys.clear();
        self.file_list_failures.clear();
        self.file_list_cache_needs_cleanup = true;
    }

    pub(super) fn invalidate_image_cache_item(&mut self, item_id: ClipboardItemId) {
        self.image_cache_invalidated_item_ids.insert(item_id);
        self.image_cache_needs_cleanup = true;
    }

    pub(crate) fn cleanup_image_cache(&mut self, window: &mut Window) {
        if !self.image_cache_needs_cleanup {
            return;
        }
        if self.image_cache_invalidated_item_ids.is_empty() {
            for (_, loaded) in self.loaded_images.drain() {
                let _ = window.drop_image(loaded.image);
            }
            for (_, image) in self.loaded_html_images.drain() {
                let _ = window.drop_image(image);
            }
        } else {
            let stale_keys = self
                .loaded_images
                .keys()
                .filter(|key| self.image_cache_invalidated_item_ids.contains(&key.item_id))
                .cloned()
                .collect::<Vec<_>>();
            for key in stale_keys {
                if let Some(loaded) = self.loaded_images.remove(&key) {
                    let _ = window.drop_image(loaded.image);
                }
            }
        }
        self.image_cache_invalidated_item_ids.clear();
        self.image_cache_needs_cleanup = false;
    }

    pub(super) fn refresh_list_item_for_tab(
        &mut self,
        source_tab: TabId,
        list_item_id: HistoryItemId,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab != source_tab {
            self.refresh_history(cx);
            return;
        }
        self.refresh_list_item(list_item_id, cx);
    }

    /// 只更新当前已加载条目的元数据，不重新统计数量和读取完整排序 ID。
    /// 收藏关系在剪贴板历史页不会改变列表顺序，适合走这条快速路径。
    pub(super) fn refresh_loaded_list_item(
        &mut self,
        source_tab: TabId,
        list_item_id: HistoryItemId,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab != source_tab {
            self.refresh_history(cx);
            return;
        }
        let generation = self.query_generation;
        let policy = crate::config_runtime::history_config(cx);
        let query = self.page_query(0, 1, cx);
        let active_tab = self.active_tab;
        let history_repository = self.history_repository.clone();
        let favorite_repository = self.favorite_repository.clone();
        let query_task = cx.background_spawn(async move {
            if active_tab == TabId::Favorites {
                favorite_repository.find_by_id(list_item_id, &query)
            } else {
                history_repository.find_by_id_scoped(list_item_id, &query, &policy)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = query_task.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    if generation != this.query_generation || this.active_tab != active_tab {
                        return;
                    }
                    match result {
                        Ok(Some(record)) => this.apply_loaded_list_record(record),
                        Ok(None) => this.refresh_list_item(list_item_id, cx),
                        Err(error) => tracing::error!("列表元数据更新失败：{error}"),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 同步任意来源的粘贴计数变更。通常只就地更新内存中的计数；只有当前列表的顺序
    /// 或粘贴状态筛选结果可能变化时，才按单条增量同步位置和成员。
    pub(crate) fn apply_pasted_item(
        &mut self,
        event: crate::services::paste::PastedItem,
        cx: &mut Context<Self>,
    ) {
        if let Some(panes) = self.split_panes.clone() {
            for pane in panes {
                pane.update(cx, |pane, cx| pane.apply_pasted_item(event, cx));
            }
            return;
        }
        use crate::services::paste::PasteOrderTarget;

        let (record, order_target) = match self.active_tab {
            TabId::Clipboard => (event.history, PasteOrderTarget::Clipboard),
            TabId::Favorites => (event.favorite, PasteOrderTarget::Favorites),
            TabId::Emoji => return,
        };
        let Some((list_item_id, paste_count)) = record else {
            return;
        };
        // 首次粘贴会让条目在“已粘贴/未粘贴”筛选之间切换。
        let filter_membership_changed =
            paste_count == 1 && self.history_query().paste_filter.is_some();
        if event.moved_to_first == Some(order_target) || filter_membership_changed {
            self.refresh_list_item(list_item_id, cx);
            return;
        }

        if let Some(index) = self.list_order_positions.get(&list_item_id).copied() {
            self.list_heatmap.update(index, paste_count);
        }
        for item in &mut self.items {
            if item.history_id == list_item_id {
                item.paste_count = paste_count;
            }
        }
        if let Some(item) = self.loaded_items.get_mut(&list_item_id) {
            item.paste_count = paste_count;
        }
        cx.notify();
    }

    fn apply_loaded_list_record(&mut self, record: HistoryListRecord) {
        if let Some(index) = self.list_order_positions.get(&record.history_id).copied() {
            self.list_heatmap.update(index, record.paste_count);
        }
        let mut item = record_to_list_item(record);
        let history_id = item.history_id;
        let old_shortcut = self
            .items
            .iter()
            .find(|existing| existing.history_id == history_id)
            .map(|existing| existing.shortcut.clone());
        if let Some(shortcut) = old_shortcut {
            item.shortcut = shortcut;
        }
        item.is_selected = self.selected_item_id == Some(history_id);
        for existing in &mut self.items {
            if existing.history_id == history_id {
                *existing = item.clone();
            }
        }
        if let Some(previous) = self.loaded_items.get_mut(&history_id) {
            if (previous.note_text != item.note_text || previous.tag_ids != item.tag_ids)
                && let Some(cache) = &mut self.list_layout_cache
            {
                cache.dirty_ids.insert(history_id);
            }
            *previous = item;
        }
    }

    /// 新记录或重复捕获记录只查询单条数据，再增量更新当前顺序。
    pub(super) fn refresh_new_list_item(
        &mut self,
        history_id: HistoryItemId,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab != TabId::Clipboard
            || self.list_search_task.is_some()
            || !matches!(self.list_status, ListStatus::Ready | ListStatus::Empty)
        {
            self.refresh_history(cx);
            return;
        }
        let generation = self.query_generation;
        let policy = crate::config_runtime::history_config(cx);
        let query = self.page_query(0, 1, cx);
        let repository = self.history_repository.clone();
        let query_task = cx.background_spawn(async move {
            let record = repository.find_by_id_scoped(history_id, &query, &policy)?;
            let pinned_count = if record.is_some() {
                repository.pinned_count(&query)?
            } else {
                0
            };
            Ok::<_, HistoryQueryError>((record, pinned_count))
        });
        cx.spawn(async move |this, cx| {
            let result = query_task.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    if generation != this.query_generation || this.active_tab != TabId::Clipboard {
                        return;
                    }
                    match result {
                        Ok((record, pinned_count)) => {
                            let is_new_list_item =
                                !this.list_order_positions.contains_key(&history_id);
                            if this.apply_history_record_change(history_id, record, pinned_count) {
                                if is_new_list_item
                                    && crate::config_runtime::clipboard_config(cx)
                                        .auto_scroll_to_top
                                {
                                    // 窗口隐藏时新增条目，延迟滚动会在显示动画的折叠视口中执行，
                                    // 直接设置偏移避免首项被按视口底部对齐。
                                    this.list_scroll_handle
                                        .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
                                    this.list_smooth_scroll.reset();
                                }
                                cx.notify();
                            }
                        }
                        Err(error) => tracing::error!("新增列表项查询失败：{error}"),
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn refresh_pinned_list_item(
        &mut self,
        source_tab: TabId,
        list_item_id: HistoryItemId,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab != source_tab
            || self.list_search_task.is_some()
            || !matches!(self.list_status, ListStatus::Ready | ListStatus::Empty)
        {
            self.refresh_history(cx);
            return;
        }
        let generation = self.query_generation;
        let policy = crate::config_runtime::history_config(cx);
        let query = self.page_query(0, 1, cx);
        let active_tab = self.active_tab;
        let history_repository = self.history_repository.clone();
        let favorite_repository = self.favorite_repository.clone();
        let query_task = cx.background_spawn(async move {
            if active_tab == TabId::Favorites {
                let record = favorite_repository.find_by_id(list_item_id, &query)?;
                let pinned_count = favorite_repository.pinned_count(&query)?;
                Ok::<_, HistoryQueryError>((record, pinned_count))
            } else {
                let record = history_repository.find_by_id_scoped(list_item_id, &query, &policy)?;
                let pinned_count = history_repository.pinned_count(&query)?;
                Ok::<_, HistoryQueryError>((record, pinned_count))
            }
        });
        cx.spawn(async move |this, cx| {
            let result = query_task.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    if generation != this.query_generation || this.active_tab != active_tab {
                        return;
                    }
                    match result {
                        Ok((Some(record), pinned_count)) => {
                            if this.apply_pinned_list_record(list_item_id, record, pinned_count) {
                                cx.notify();
                            } else {
                                this.refresh_list_item(list_item_id, cx);
                            }
                        }
                        Ok((None, _)) => this.refresh_history(cx),
                        Err(error) => tracing::error!("置顶列表项更新失败：{error}"),
                    }
                });
            }
        })
        .detach();
    }

    fn apply_pinned_list_record(
        &mut self,
        list_item_id: HistoryItemId,
        record: HistoryListRecord,
        pinned_count: usize,
    ) -> bool {
        let Some(source_position) = self.list_order_positions.get(&list_item_id).copied() else {
            return false;
        };
        let target_position = if record.is_pinned {
            0
        } else {
            pinned_count.min(self.list_order_ids.len().saturating_sub(1))
        };
        self.move_list_order_item_to_position(list_item_id, target_position);
        self.apply_loaded_list_record(record);
        self.items.sort_by(compare_list_items);
        refresh_shortcuts_after_move_to(
            &mut self.items,
            list_item_id,
            source_position,
            target_position,
        );
        self.sync_loaded_shortcuts();
        true
    }

    pub(super) fn apply_removed_list_items(&mut self, history_ids: &[HistoryItemId]) -> bool {
        if self.list_search_task.is_some()
            || !matches!(self.list_status, ListStatus::Ready | ListStatus::Empty)
        {
            return false;
        }
        if history_ids.is_empty() {
            return true;
        }
        let removed_ids: HashSet<_> = history_ids.iter().copied().collect();
        let mut removed_positions = history_ids
            .iter()
            .filter_map(|history_id| self.list_order_positions.get(history_id).copied())
            .collect::<Vec<_>>();
        removed_positions.sort_unstable();
        removed_positions.dedup();
        if removed_positions.is_empty() {
            return true;
        }
        self.list_heatmap.remove_positions(&removed_positions);
        let visible_removed_count = removed_positions.len();
        for history_id in history_ids {
            if let Some(item) = self.loaded_items.get(history_id) {
                self.invalidate_image_cache_item(item.item_id);
            }
        }
        if let [position] = removed_positions.as_slice() {
            let removed_id = self.list_order_ids.remove(*position);
            self.list_order_positions.remove(&removed_id);
            self.reindex_list_order_positions(*position..self.list_order_ids.len());
        } else {
            self.list_order_ids
                .retain(|history_id| !removed_ids.contains(history_id));
            self.rebuild_list_order_positions();
        }
        self.items
            .retain(|item| !removed_ids.contains(&item.history_id));
        self.loaded_items
            .retain(|history_id, _| !removed_ids.contains(history_id));
        self.adaptive_item_heights
            .retain(|history_id, _| !removed_ids.contains(history_id));
        self.list_item_load_animations
            .retain(|history_id, _| !removed_ids.contains(history_id));
        self.total_item_count = self.total_item_count.saturating_sub(visible_removed_count);
        self.invalidate_list_layout_cache();
        refresh_shortcuts_after_removal(&mut self.items, &removed_positions);
        self.sync_loaded_shortcuts();
        if self
            .selected_item_id
            .is_some_and(|id| removed_ids.contains(&id))
        {
            self.selected_item_id = self.items.first().map(|item| item.history_id);
        }
        self.multi_selected_item_ids
            .retain(|history_id| !removed_ids.contains(history_id));
        if self.multi_selected_item_ids.is_empty() {
            self.multi_selection_anchor = None;
        } else if self
            .multi_selection_anchor
            .is_some_and(|id| removed_ids.contains(&id))
        {
            self.multi_selection_anchor = self.multi_selected_item_ids.first().copied();
        }
        for item in &mut self.items {
            item.is_selected = self.selected_item_id == Some(item.history_id);
        }
        self.has_more_items = self.loaded_items.len() < self.total_item_count;
        self.list_status = if self.total_item_count == 0 {
            ListStatus::Empty
        } else {
            ListStatus::Ready
        };
        true
    }

    fn apply_history_record_change(
        &mut self,
        history_id: HistoryItemId,
        record: Option<HistoryListRecord>,
        pinned_count: usize,
    ) -> bool {
        let source_position = self.list_order_positions.get(&history_id).copied();
        let Some(record) = record else {
            if source_position.is_none() {
                return false;
            }
            self.apply_removed_list_items(&[history_id]);
            return true;
        };

        let item = record_to_list_item(record);
        let target_position = if item.is_pinned { 0 } else { pinned_count };
        let presentation_changed = self.loaded_items.get(&history_id).is_none_or(|previous| {
            previous.preview_text != item.preview_text
                || previous.preview_options != item.preview_options
                || previous.all_format_options != item.all_format_options
                || previous.content_kind != item.content_kind
                || previous.note_text != item.note_text
                || previous.tag_ids != item.tag_ids
                || previous.source_app_name != item.source_app_name
                || previous.source_device_name != item.source_device_name
                || previous.source_app_icon != item.source_app_icon
        });
        let destination_position;
        if let Some(source_position) = source_position {
            destination_position = target_position.min(self.list_order_ids.len().saturating_sub(1));
            self.list_heatmap.update(source_position, item.paste_count);
            self.move_list_order_item_to_position(history_id, destination_position);
        } else {
            destination_position = target_position.min(self.list_order_ids.len());
            self.list_order_ids.insert(destination_position, history_id);
            self.list_heatmap
                .insert(destination_position, item.paste_count);
            self.reindex_list_order_positions(destination_position..self.list_order_ids.len());
            self.total_item_count = self.total_item_count.saturating_add(1);
            if self.selected_item_id.is_none() && self.total_item_count == 1 {
                self.selected_item_id = Some(history_id);
            }
        }
        let mut item = item;
        if let Some(shortcut) = self
            .loaded_items
            .get(&history_id)
            .map(|existing| existing.shortcut.clone())
        {
            item.shortcut = shortcut;
        }
        item.is_selected = self.selected_item_id == Some(history_id);
        self.items
            .retain(|existing| existing.history_id != history_id);
        insert_sorted_item(&mut self.items, item.clone());
        self.loaded_items.insert(history_id, item);
        if presentation_changed {
            self.adaptive_item_heights.remove(&history_id);
            if let Some(cache) = &mut self.list_layout_cache {
                cache.dirty_ids.insert(history_id);
            }
        }
        if let Some(source_position) = source_position {
            refresh_shortcuts_after_move_to(
                &mut self.items,
                history_id,
                source_position,
                destination_position,
            );
        } else {
            refresh_shortcuts_after_insert(&mut self.items, history_id, destination_position);
            self.mark_list_items_loaded([history_id]);
        }
        self.sync_loaded_shortcuts();
        self.has_more_items = self.loaded_items.len() < self.total_item_count;
        self.list_status = ListStatus::Ready;
        true
    }

    pub(crate) fn refresh_captured_history_item(
        &mut self,
        history_id: HistoryItemId,
        cx: &mut Context<Self>,
    ) {
        if let Some(panes) = self.split_panes.clone() {
            for pane in panes {
                pane.update(cx, |pane, cx| {
                    pane.refresh_captured_history_item(history_id, cx)
                });
            }
            return;
        }
        match self.active_tab {
            TabId::Emoji => {}
            TabId::Favorites => self.refresh_history(cx),
            TabId::Clipboard => {
                let policy = crate::config_runtime::history_config(cx);
                if policy.retention_days.is_some() || policy.max_items.is_some() {
                    self.refresh_list_item(history_id, cx);
                } else {
                    self.refresh_new_list_item(history_id, cx);
                }
            }
        }
    }

    pub(crate) fn refresh_saved_item(&mut self, item_id: ClipboardItemId, cx: &mut Context<Self>) {
        if let Some(panes) = self.split_panes.clone() {
            for pane in panes {
                pane.update(cx, |pane, cx| pane.refresh_saved_item(item_id, cx));
            }
            return;
        }
        if self.active_tab == TabId::Emoji {
            return;
        }
        let generation = self.query_generation;
        let active_tab = self.active_tab;
        let history = self.history_repository.clone();
        let favorites = self.favorite_repository.clone();
        let query_task = cx.background_spawn(async move {
            saved_item_row_id(item_id, active_tab, &history, &favorites)
        });
        cx.spawn(async move |this, cx| {
            let result = query_task.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    if generation != this.query_generation || active_tab != this.active_tab {
                        return;
                    }
                    match result {
                        Ok(Some(row_id)) => this.refresh_list_item(row_id, cx),
                        Ok(None) => this.refresh_history(cx),
                        Err(error) => tracing::error!("保存条目行 ID 查询失败：{error}"),
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn refresh_list_item(
        &mut self,
        list_item_id: HistoryItemId,
        cx: &mut Context<Self>,
    ) {
        if self.list_search_task.is_some()
            || !matches!(self.list_status, ListStatus::Ready | ListStatus::Empty)
        {
            self.refresh_history(cx);
            return;
        }
        let generation = self.query_generation;
        let policy = crate::config_runtime::history_config(cx);
        let query = self.page_query(0, 1, cx);
        let active_tab = self.active_tab;
        let repository = self.history_repository.clone();
        let favorite_repository = self.favorite_repository.clone();
        let query_task = cx.background_spawn(async move {
            let record = if active_tab == TabId::Favorites {
                favorite_repository.find_by_id(list_item_id, &query)?
            } else {
                repository.find_by_id_scoped(list_item_id, &query, &policy)?
            };
            let snapshot = if active_tab == TabId::Favorites {
                favorite_repository.ordered_snapshot(&query)?
            } else {
                repository.ordered_snapshot_scoped(&query, &policy)?
            };
            Result::<(Option<HistoryListRecord>, ListOrderSnapshot), HistoryQueryError>::Ok((
                record, snapshot,
            ))
        });
        cx.spawn(async move |this, cx| {
            let result = query_task.await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| {
                    if generation != this.query_generation || this.active_tab != active_tab {
                        return;
                    }
                    match result {
                        Ok((record, snapshot)) => {
                            this.apply_list_record(list_item_id, record, snapshot)
                        }
                        Err(error) => tracing::error!("列表增量更新失败：{error}"),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn reconcile_selection(&mut self) {
        self.multi_selected_item_ids
            .retain(|history_id| self.list_order_positions.contains_key(history_id));
        if self.multi_selected_item_ids.is_empty() {
            self.multi_selection_anchor = None;
        }
        for item in &mut self.items {
            item.is_selected = Some(item.history_id) == self.selected_item_id;
        }
        self.selected_item_id = self
            .selected_item_id
            .filter(|history_id| self.list_order_positions.contains_key(history_id));
    }

    pub(super) fn sync_loaded_shortcuts(&mut self) {
        for item in &self.items {
            if let Some(loaded_item) = self.loaded_items.get_mut(&item.history_id) {
                loaded_item.shortcut.clone_from(&item.shortcut);
            }
        }
    }

    pub(super) fn history_query(&self) -> HistoryQuery {
        let mut query =
            HistoryQuery::from_filters(self.filters.active_filters().map(|filter| match filter {
                FilterId::Text => HistoryFilter::Text,
                FilterId::Image => HistoryFilter::Image,
                FilterId::File => HistoryFilter::File,
                FilterId::Link => HistoryFilter::Link,
                FilterId::Unpasted => HistoryFilter::Unpasted,
                FilterId::Pasted => HistoryFilter::Pasted,
            }));
        query.search = (!self.search_query.trim().is_empty()).then(|| self.search_query.clone());
        query.search_regex = self.search_regex;
        query.search_ignore_case = self.search_ignore_case;
        query.search_scope = self.search_scope;
        if query.search_regex
            && let Some(term) = query.search.as_deref()
            && crate::services::database::query::build_search_matcher(
                term,
                true,
                self.search_ignore_case,
            )
            .is_err()
        {
            // 正则无效时先保持原列表，界面会显示语法错误提示。
            query.search = None;
        }
        query.tag_ids = self.selected_tag_ids.iter().copied().collect::<Vec<_>>();
        query.tag_ids.sort_unstable();
        query.tag_match_all = self.tags_match_all;
        query
    }

    pub(super) fn page_query(&self, offset: usize, page_size: usize, cx: &App) -> HistoryQuery {
        let mut query = self.history_query();
        query.offset = u32::try_from(offset).unwrap_or(u32::MAX);
        query.limit = u32::try_from(page_size)
            .unwrap_or(u32::MAX)
            .min(MAX_QUERY_PAGE_SIZE as u32);
        query.preview_char_limit = Some(LIST_PREVIEW_CHAR_LIMIT);
        query.trim_preview_whitespace =
            !crate::config_runtime::appearance_config(cx).show_surrounding_whitespace;
        query.load_image_sources = true;
        query.load_html_content = true;
        query.html_content_char_limit = Some(LIST_PREVIEW_CHAR_LIMIT);
        query
    }

    pub(super) fn append_search_batch(
        &mut self,
        batch: ListOrderSnapshot,
        records: Vec<HistoryListRecord>,
    ) {
        let start = self.list_order_ids.len();
        self.list_order_ids.extend(batch.ids);
        self.total_item_count = self.list_order_ids.len();
        self.reindex_list_order_positions(start..self.total_item_count);
        for (index, count) in (start..).zip(batch.paste_counts) {
            self.list_heatmap.insert(index, count);
        }
        // 只在首批初始化选择和已加载内容，后续交给虚拟列表按需取页。
        if start == 0 {
            self.replace_items(records.into_iter().map(record_to_list_item).collect());
        }
        self.has_more_items = self.loaded_items.len() < self.total_item_count;
    }

    pub(super) fn accept_query_result(
        &mut self,
        generation: u64,
        result: Result<InitialListPage, HistoryQueryError>,
    ) -> bool {
        if generation != self.query_generation {
            return false;
        }
        match result {
            Ok(InitialListPage {
                snapshot,
                positions,
                records,
            }) => {
                self.total_item_count = snapshot.ids.len();
                self.list_heatmap.replace(snapshot.paste_counts);
                self.list_order_ids = snapshot.ids;
                self.list_order_positions = positions;
                let items = records.into_iter().map(record_to_list_item).collect();
                self.is_loading_more = false;
                self.replace_items(items);
                self.has_more_items = self.loaded_items.len() < self.total_item_count;
            }
            Err(error) => {
                self.items.clear();
                self.loaded_items.clear();
                self.list_order_ids.clear();
                self.list_order_positions.clear();
                self.list_heatmap.replace(Vec::new());
                self.clear_image_cache();
                self.clear_file_list_cache();
                self.total_item_count = 0;
                self.selected_item_id = None;
                self.has_more_items = false;
                self.is_loading_more = false;
                tracing::error!("剪贴板列表查询失败：{error}");
                self.list_status = ListStatus::Error;
            }
        }
        true
    }

    pub(super) fn accept_page_result(
        &mut self,
        generation: u64,
        animate_loaded: bool,
        result: Result<Vec<HistoryListRecord>, HistoryQueryError>,
    ) -> Option<(bool, Range<usize>)> {
        if generation != self.query_generation {
            return None;
        }
        self.is_loading_more = false;
        let page_range = self.loading_page_range.take().unwrap_or_default();
        let page_loaded = match result {
            Ok(records) => {
                let page_loaded = !records.is_empty();
                let mut newly_loaded = Vec::new();
                for record in records {
                    let Some(&index) = self.list_order_positions.get(&record.history_id) else {
                        continue;
                    };
                    // 请求期间可能发生重排或增量刷新，保留已更新的记录和实际位置。
                    if self.loaded_items.contains_key(&record.history_id) {
                        continue;
                    }
                    self.list_heatmap.update(index, record.paste_count);
                    let mut item = record_to_list_item(record);
                    item.shortcut = format!("Ctrl+{}", index + 1);
                    let history_id = item.history_id;
                    // 重排期间可能只清空了索引，替换仍保留在行数组中的旧记录。
                    self.items
                        .retain(|existing| existing.history_id != history_id);
                    self.loaded_items.insert(history_id, item.clone());
                    insert_sorted_item(&mut self.items, item);
                    newly_loaded.push(history_id);
                }
                if let Some(cache) = &mut self.list_layout_cache {
                    cache.dirty_ids.extend(newly_loaded.iter().copied());
                }
                if animate_loaded {
                    self.mark_list_items_loaded(newly_loaded);
                } else {
                    for history_id in newly_loaded {
                        self.list_item_load_animations.remove(&history_id);
                    }
                }
                self.has_more_items = self.loaded_items.len() < self.total_item_count;
                self.sync_loaded_shortcuts();
                self.reconcile_selection();
                page_loaded
            }
            Err(error) => {
                tracing::error!("剪贴板列表分页加载失败：{error}");
                false
            }
        };
        Some((page_loaded, page_range))
    }

    pub(super) fn apply_list_record(
        &mut self,
        list_item_id: HistoryItemId,
        record: Option<HistoryListRecord>,
        snapshot: ListOrderSnapshot,
    ) {
        if self.list_drag_source_id.is_some() {
            return;
        }
        let total = snapshot.ids.len();
        let was_loaded = self.loaded_items.contains_key(&list_item_id);
        let has_record = record.is_some();
        self.list_heatmap.replace(snapshot.paste_counts);
        self.list_order_ids = snapshot.ids;
        self.rebuild_list_order_positions();
        self.invalidate_list_layout_cache();
        // 被更新或删除的内容可能改变预览高度，其他行的缓存可以继续复用。
        self.adaptive_item_heights.remove(&list_item_id);
        let updated_item = record
            .as_ref()
            .map(|record| record_to_list_item(record.clone()));
        if let Some(updated_item) = updated_item.as_ref()
            && let Some(existing) = self
                .items
                .iter()
                .find(|item| item.history_id == list_item_id)
            && compare_list_items(existing, updated_item) == Ordering::Equal
        {
            let mut updated_item = updated_item.clone();
            updated_item.shortcut = existing.shortcut.clone();
            for item in &mut self.items {
                if item.history_id == list_item_id {
                    *item = updated_item.clone();
                }
            }
            for item in self.loaded_items.values_mut() {
                if item.history_id == list_item_id {
                    *item = updated_item.clone();
                }
            }
            self.total_item_count = total;
            self.has_more_items = self.loaded_items.len() < total;
            self.list_status = if self.items.is_empty() {
                ListStatus::Empty
            } else {
                ListStatus::Ready
            };
            self.reconcile_selection();
            return;
        }

        if record.is_none()
            && !self
                .items
                .iter()
                .any(|item| item.history_id == list_item_id)
        {
            // 当前筛选不包含这条新内容，列表数据没有变化，不要重置非顶部的缓存索引。
            self.total_item_count = total;
            self.has_more_items = self.loaded_items.len() < total;
            return;
        }
        let previous_item_ids: HashSet<_> = self.items.iter().map(|item| item.item_id).collect();
        let loaded_prefix = self.loaded_items.len() == self.items.len()
            && self
                .items
                .iter()
                .all(|item| self.loaded_items.contains_key(&item.history_id));
        self.total_item_count = total;
        let previous_len = self.items.len();
        self.items.retain(|item| item.history_id != list_item_id);
        if let Some(record) = record {
            insert_sorted_item(&mut self.items, record_to_list_item(record));
            if self.has_more_items && self.items.len() > previous_len {
                self.items.pop();
            }
        }
        let current_item_ids: HashSet<_> = self.items.iter().map(|item| item.item_id).collect();
        for item_id in previous_item_ids.difference(&current_item_ids) {
            self.invalidate_image_cache_item(*item_id);
        }
        if self.selected_item_id.is_some()
            && !self
                .items
                .iter()
                .any(|item| Some(item.history_id) == self.selected_item_id)
        {
            self.selected_item_id = self.items.first().map(|item| item.history_id);
        }
        refresh_shortcuts_for_order(&mut self.items, &self.list_order_positions);
        if loaded_prefix {
            self.loaded_items = self
                .items
                .iter()
                .cloned()
                .map(|item| (item.history_id, item))
                .collect();
        } else {
            self.loaded_items.clear();
        }
        self.has_more_items = self.loaded_items.len() < self.total_item_count;
        self.reconcile_selection();
        self.list_status = if self.items.is_empty() {
            ListStatus::Empty
        } else {
            ListStatus::Ready
        };
        if has_record && !was_loaded {
            self.mark_list_items_loaded([list_item_id]);
        }
    }
}

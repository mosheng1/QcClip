use crate::ui::scale::ui_rem;
use gpui_component::tooltip::ManagedTooltipExt as _;

use unicode_segmentation::UnicodeSegmentation;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

#[cfg(target_os = "windows")]
use gpui::Bounds;
use gpui::prelude::*;
use gpui::{
    Along as _, Animation, AnimationExt, AnyElement, AnyWindowHandle, App, ClickEvent, Context,
    DragMoveEvent, Element, ElementId, Entity, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, MouseButton, ObjectFit, Pixels, Point, PromptLevel, Render, RenderImage, ScrollEvent,
    SharedString, Size, StatefulInteractiveElement, Window, canvas, div, img, linear_color_stop,
    linear_gradient, point, px, size,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{
    ActiveTheme as _, ReorderableVirtualListSizes, ThemeColor, VirtualListScrollHandle,
    tooltip::Tooltip, v_flex, v_virtual_list_reorderable,
};

use super::tags_panel::TagDrag;

#[cfg(target_os = "windows")]
use crate::platform::drag_preview::DragPreviewService;
use crate::{
    config::{
        ADAPTIVE_MAX_LINES_MAX, ADAPTIVE_MAX_LINES_MIN, CardItemGap, ClipboardDisplayPriority,
        ClipboardMouseAction, ClipboardMouseBehavior, ItemDisplayField, ItemRegionVisibility,
        ListItemHeight, ListItemStyle, PreviewTrigger, SearchEngine, WindowMaterial,
    },
    config_runtime,
    domain::{
        capture::{FormatKind, FormatRole},
        clipboard::{
            ClipboardItemId, ClipboardListItem, ContentKind, FormatPreview, HistoryItemId,
            ImageDimensions, ImagePreviewSource, SearchExcerpt, Tag, is_empty_textual_preview,
            is_image_only_html, select_user_visible_previews_with_priority,
        },
    },
    i18n::{self, Translator},
    platform::window::logical_to_physical_desktop,
    services::{capture::extract_links, image_preview::LoadedImagePreview},
    ui::{hover_icon, html as html_preview, icon},
    windows::main::state::{
        FileListKey, ListDropTarget, ListItemLoadAnimation, ListLayoutCache, ListLayoutCacheKey,
        ListReorderAnimation, ListStatus, MainWindow, SimultaneousDisplay, display_priority_roles,
    },
    windows::main::{
        MainWindowService,
        file_list::{FileListView, file_list_preview_height},
        tabs::TabId,
    },
    windows::menu::{
        DropdownAnchor, DropdownItem, DropdownItemId, DropdownModel, MenuActionId, MenuIcon,
        MenuItem, MenuModel, MenuService,
    },
    windows::preview::{PreviewAnchor, PreviewRect, PreviewSource, PreviewWindowService},
};

#[cfg(target_os = "windows")]
use crate::platform::external_drag::ExternalDragService;

mod context_menu;
mod heat_scrollbar;
mod info_row;
mod metrics;
mod reorder;

pub(crate) use context_menu::confirm_remove_from_favorites;
use context_menu::{
    OPEN_ALL_LINKS_ACTION, OPEN_CONTAINING_FOLDER_ACTION, OPEN_LINK_ACTION_PREFIX,
    OPEN_TEXT_PATH_ACTION_PREFIX, OPEN_WITH_DEFAULT_ACTION, PIN_TO_SCREEN_ACTION,
    SPLIT_WORDS_ACTION, favorite_item_context_menu, history_item_context_menu,
    parse_toggle_tag_action, plain_text_file_paths, tag_color_value, truncate_link_label,
};
use info_row::InfoRowState;
use metrics::*;

const MIN_PREFETCH_ROWS: usize = 4;
const DEFAULT_ADAPTIVE_PREVIEW_LINES: usize = 3;
const ADAPTIVE_IMAGE_PREVIEW_LINES: usize = 8;
const PREVIEW_FONT_SCALE: f32 = 0.875;
const PREVIEW_LINE_HEIGHT_SCALE: f32 = 1.25;
const META_ROW_HEIGHT_SCALE: f32 = 1.25;
const ROW_VERTICAL_PADDING_SCALE: f32 = 0.5;
const SIMULTANEOUS_PREVIEW_GAP_PX: f32 = 3.0;
const MAX_ROW_BORDER_WIDTH: f32 = 2.0;
const CARD_HORIZONTAL_INSET: f32 = 8.0;
const CARD_RADIUS: f32 = 8.0;
const CARD_BORDER_WIDTH: f32 = 1.5;
const STATUS_BORDER_WIDTH: f32 = 3.0;
const ROW_HORIZONTAL_PADDING: f32 = 10.0;
const IMAGE_PREVIEW_OVERSAMPLE: u32 = 2;
const IMAGE_PREVIEW_MAX_WIDTH: u32 = 4096;
const LIST_REORDER_ANIMATION_DURATION: Duration = Duration::from_millis(260);
const LIST_ITEM_LOAD_ANIMATION_DURATION: Duration = Duration::from_millis(180);
const LIST_ITEM_LOAD_ANIMATION_DELAY: Duration = Duration::from_millis(10);
const LIST_ITEM_LOAD_ANIMATION_MAX_DELAY: Duration = Duration::from_millis(20);
const DRAG_PREVIEW_BACKGROUND_OPACITY: f32 = 0.8;
/// 多选拖拽预览中每层堆叠卡片相对上一层的错位距离。
const DRAG_STACK_STEP: f32 = 6.0;
const DRAG_STACK_MAX_LAYERS: usize = 2;
const LIST_BOTTOM_BAR_HEIGHT: f32 = 6.0;
const ADD_TO_FAVORITES_ACTION: &str = "add-to-favorites";
const EDIT_ITEM_ACTION: &str = "edit-item";
const EDIT_NOTE_ACTION: &str = "edit-note";

#[derive(Clone)]
struct ListItemDrag {
    source_tab: TabId,
    history_id: HistoryItemId,
    is_pinned: bool,
    selected: bool,
    selection_number: Option<usize>,
    item: ClipboardListItem,
    metrics: ListItemMetrics,
    list_item_style: ListItemStyle,
    display_previews: Vec<FormatPreview>,
    image: Option<LoadedImagePreview>,
    source_app_icon: Option<Arc<RenderImage>>,
    file_list: Option<Entity<FileListView>>,
    tags: Vec<Tag>,
    preview_size: Rc<Cell<Option<Size<Pixels>>>>,
    /// 拖拽开始时写入：大于 1 表示拖拽整个多选集合，预览显示为堆叠样式且不参与列表重排。
    stack_count: Rc<Cell<usize>>,
}

impl ListItemDrag {
    fn is_multi(&self) -> bool {
        self.stack_count.get() > 1
    }
}

fn drag_stack_offset(stack_count: usize) -> f32 {
    stack_count.saturating_sub(1).min(DRAG_STACK_MAX_LAYERS) as f32 * DRAG_STACK_STEP
}

struct ListItemDragPreview {
    drag: ListItemDrag,
    html_images: HashMap<PathBuf, Arc<RenderImage>>,
    render_preview: bool,
}

impl Render for ListItemDragPreview {
    fn render(&mut self, _window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.render_preview {
            return div().into_any_element();
        }

        render_drag_preview(&self.drag, &self.html_images, &self.drag.item.shortcut, cx)
    }
}

#[derive(PartialEq)]
struct ClipboardRowContent {
    item: ClipboardListItem,
    can_reorder: bool,
    focused: bool,
    selection_number: Option<usize>,
    multi_selection_active: bool,
    metrics: ListItemMetrics,
    list_item_style: ListItemStyle,
    display_priority: ClipboardDisplayPriority,
    preview_priority: ClipboardDisplayPriority,
    display_previews: Vec<FormatPreview>,
    html_images: HashMap<PathBuf, Arc<RenderImage>>,
    image: Option<LoadedImagePreview>,
    source_app_icon: Option<Arc<RenderImage>>,
    file_list: Option<Entity<FileListView>>,
    active_tab: TabId,
    tags: Vec<Tag>,
    reorder_animation: Option<(u64, Pixels)>,
    load_animation: Option<(u64, usize)>,
    load_offset: Pixels,
    hover_allowed: bool,
    appearance: crate::config::AppearanceConfig,
    clipboard: crate::config::ClipboardConfig,
    minute: u64,
}

struct ClipboardRowView {
    content: ClipboardRowContent,
    main_window: gpui::WeakEntity<MainWindow>,
}

impl Render for ClipboardRowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = &self.content;
        self.main_window
            .update(cx, |_, cx| {
                render_row(
                    content.item.clone(),
                    content.can_reorder,
                    content.focused.then_some(content.item.history_id),
                    content.selection_number,
                    content.multi_selection_active,
                    content.metrics,
                    content.list_item_style,
                    content.display_priority,
                    content.preview_priority,
                    content.display_previews.clone(),
                    &content.html_images,
                    content.image.clone(),
                    content.source_app_icon.clone(),
                    content.file_list.clone(),
                    content.active_tab,
                    &content.tags,
                    content.reorder_animation,
                    content
                        .load_animation
                        .map(|(generation, order)| ListItemLoadAnimation { generation, order }),
                    content.load_offset,
                    content.hover_allowed,
                    window,
                    cx,
                )
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

fn render_cached_row(
    content: ClipboardRowContent,
    info_row_state: Option<(Entity<InfoRowState>, usize)>,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let main_window = cx.entity().downgrade();
    let row_height = content.metrics.row_height;
    let row_id = content.item.history_id;
    let mut content = Some(content);
    let row = window.use_keyed_state(
        (
            "clipboard-row-view",
            content.as_ref().unwrap().item.history_id as u64,
        ),
        cx,
        |_, _| ClipboardRowView {
            content: content.take().unwrap(),
            main_window,
        },
    );
    // 内容变化当帧走普通视图，丢弃旧的绘制缓存；后续稳定帧才复用。
    let changed = content.is_some_and(|content| {
        row.update(cx, |row, _| {
            if row.content == content {
                false
            } else {
                row.content = content;
                true
            }
        })
    });
    let space_row = (row.read(cx).content.clipboard.preview_trigger == PreviewTrigger::Space)
        .then(|| row.clone());
    let element = if changed {
        row.into_any_element()
    } else {
        let mut slot = div().w_full().h(row_height);
        row.cached(slot.style().clone()).into_any_element()
    };
    // 缓存命中时 GPUI 会跳过行内的绘制回调，鼠标命中必须在缓存外逐帧更新。
    let element = if let Some(row) = space_row {
        div()
            .relative()
            .w_full()
            .h(row_height)
            .child(element)
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        if hitbox.is_hovered(window) {
                            let row = row.read(cx);
                            let target = SpacePreview {
                                pane: row.main_window.clone(),
                                source: row_preview_source(
                                    &row.content.item,
                                    row.content.active_tab,
                                ),
                                bounds,
                                item: row.content.item.clone(),
                                priority: row.content.preview_priority,
                            };
                            cx.global_mut::<MainWindowService>().space_preview = Some(target);
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .into_any_element()
    } else {
        element
    };
    if let Some((state, index)) = info_row_state {
        let main_window = cx.entity().downgrade();
        div()
            .id(("clipboard-info-hover", row_id as u64))
            .w_full()
            .h(row_height)
            .on_hover(move |hovered, window, cx| {
                if *hovered
                    && (!window.is_window_hovered()
                        || !MenuService::hover_animation_allowed(cx)
                        || cx.has_active_drag())
                {
                    return;
                }
                let animated = config_runtime::animation_enabled(
                    cx,
                    crate::config::AnimationKind::ListItemHover,
                );
                if state.update(cx, |state, _| {
                    state.set_hovered(row_id, index, *hovered, animated, std::time::Instant::now())
                }) {
                    let _ = main_window.update(cx, |_, cx| cx.notify());
                }
            })
            .child(element)
            .into_any_element()
    } else {
        element
    }
}

pub(crate) fn quick_paste_row_metrics(
    window: &Window,
    cx: &App,
) -> (Pixels, Pixels, Pixels, Pixels) {
    let appearance = config_runtime::appearance_config(cx);
    let metrics = ListItemMetrics::from_rem_size(
        window.rem_size(),
        ListItemStyle::Card,
        appearance.card_item_gap,
        ListItemHeight::ExtraSmall,
        appearance.adaptive_max_lines,
    )
    .with_font_metrics(crate::ui::fonts::AppFontMetrics::from_window(window, cx));
    (
        metrics.row_height,
        metrics.content_height,
        metrics.preview_font_size,
        metrics.preview_height,
    )
}

pub fn render(
    active_tab: TabId,
    can_reorder: bool,
    selected_item_id: Option<HistoryItemId>,
    multi_selected_item_ids: &[HistoryItemId],
    list_status: &ListStatus,
    scroll_handle: &VirtualListScrollHandle,
    heatmap: &mut crate::windows::main::state::ListHeatmap,
    heat_scrollbar: &crate::windows::main::state::HeatScrollbarState,
    adaptive_item_heights: &mut HashMap<HistoryItemId, Pixels>,
    list_layout_cache: &mut Option<ListLayoutCache>,
    list_layout_generation: u64,
    query_generation: u64,
    total_item_count: usize,
    list_order_ids: &[HistoryItemId],
    list_order_positions: &HashMap<HistoryItemId, usize>,
    loaded_items: &HashMap<HistoryItemId, ClipboardListItem>,
    html_images: &HashMap<PathBuf, Arc<RenderImage>>,
    file_list_views: &HashMap<FileListKey, Entity<FileListView>>,
    toolbar_bottom: Pixels,
    toolbar_dragging: bool,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let appearance = crate::config_runtime::appearance_config(cx);
    let list_item_style = appearance.list_item_style;
    let metrics = ListItemMetrics::from_rem_size(
        window.rem_size(),
        list_item_style,
        appearance.card_item_gap,
        appearance.list_item_height,
        appearance.adaptive_max_lines,
    )
    .with_info_row(appearance.item_display.shows_info_row())
    .with_font_metrics(crate::ui::fonts::AppFontMetrics::from_window(window, cx))
    .with_note_display(appearance.only_show_notes)
    .with_info_row_progress(
        if appearance.item_display.info_visibility == ItemRegionVisibility::Hover {
            0.0
        } else {
            1.0
        },
    );
    let clipboard = crate::config_runtime::clipboard_config(cx);
    let display_priority = clipboard.display_priority;
    let preview_priority = clipboard.preview_priority.resolve(display_priority);
    let simultaneous_display = SimultaneousDisplay::from_config(&clipboard);
    match list_status {
        ListStatus::Ready => render_rows(
            active_tab,
            can_reorder,
            selected_item_id,
            multi_selected_item_ids,
            scroll_handle,
            heatmap,
            heat_scrollbar,
            adaptive_item_heights,
            list_layout_cache,
            list_layout_generation,
            query_generation,
            total_item_count,
            list_order_ids,
            list_order_positions,
            loaded_items,
            html_images,
            file_list_views,
            metrics,
            list_item_style,
            appearance.card_item_gap,
            display_priority,
            preview_priority,
            simultaneous_display,
            toolbar_bottom,
            toolbar_dragging,
            window,
            cx,
        ),
        ListStatus::Loading => {
            let translator = i18n::translator(cx);
            render_status_with_toolbar(
                &translator.translate("main.list.loading"),
                active_tab == TabId::Favorites,
                toolbar_bottom,
                toolbar_dragging,
                scroll_handle,
                cx.theme().colors,
                cx,
            )
        }
        ListStatus::Empty => {
            let translator = i18n::translator(cx);
            render_status_with_toolbar(
                &translator.translate("main.list.empty"),
                active_tab == TabId::Favorites,
                toolbar_bottom,
                toolbar_dragging,
                scroll_handle,
                cx.theme().colors,
                cx,
            )
        }
        ListStatus::Error => render_status_element_with_toolbar(
            error_message(cx),
            active_tab == TabId::Favorites,
            toolbar_bottom,
            toolbar_dragging,
            scroll_handle,
            cx,
        ),
    }
}

fn render_status_with_toolbar(
    message: &str,
    show_new_favorite: bool,
    toolbar_bottom: Pixels,
    toolbar_dragging: bool,
    scroll_handle: &VirtualListScrollHandle,
    theme: ThemeColor,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    render_status_element_with_toolbar(
        status_message(message, theme),
        show_new_favorite,
        toolbar_bottom,
        toolbar_dragging,
        scroll_handle,
        cx,
    )
}

fn render_status_element_with_toolbar(
    status: AnyElement,
    show_new_favorite: bool,
    toolbar_bottom: Pixels,
    toolbar_dragging: bool,
    scroll_handle: &VirtualListScrollHandle,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    if !show_new_favorite {
        return status;
    }
    let entity = cx.entity().clone();
    v_flex()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(
            canvas(
                move |bounds, _, cx| {
                    entity.update(cx, |this, _| {
                        this.floating_toolbar_container_bounds = bounds;
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .child(status)
        .child(super::floating_toolbar::render(
            toolbar_bottom,
            toolbar_dragging,
            true,
            scroll_handle,
            cx,
        ))
        .into_any_element()
}

fn status_message(message: &str, theme: ThemeColor) -> AnyElement {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(theme.muted_foreground)
        .child(message.to_owned())
        .into_any_element()
}

fn error_message(cx: &mut Context<MainWindow>) -> AnyElement {
    let theme = cx.theme().colors;
    let translator = i18n::translator(cx);
    div()
        .flex_1()
        .min_h_0()
        .px_4()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .text_sm()
        .text_color(theme.muted_foreground)
        .child(translator.translate("main.list.error"))
        .child(
            div()
                .id("retry-history-query")
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(theme.primary)
                .text_color(theme.primary_foreground)
                .child(translator.translate("common.retry"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_history(cx);
                })),
        )
        .into_any_element()
}

fn horizontal_header_enabled(display: &crate::config::ItemDisplayConfig) -> bool {
    let toolbar_info_enabled = display.toolbar_visibility != ItemRegionVisibility::Hidden
        && (display.enabled(ItemDisplayField::Source)
            || display.enabled(ItemDisplayField::Shortcut));
    let action_enabled = display.actions_visibility != ItemRegionVisibility::Hidden
        && [
            ItemDisplayField::Edit,
            ItemDisplayField::PinToScreen,
            ItemDisplayField::SplitWords,
            ItemDisplayField::Note,
            ItemDisplayField::PastePlain,
            ItemDisplayField::OpenDefault,
            ItemDisplayField::OpenBrowser,
            ItemDisplayField::Favorite,
            ItemDisplayField::Pin,
            ItemDisplayField::Delete,
        ]
        .into_iter()
        .any(|field| display.enabled(field));
    toolbar_info_enabled || action_enabled
}

fn render_rows(
    active_tab: TabId,
    can_reorder: bool,
    selected_item_id: Option<HistoryItemId>,
    multi_selected_item_ids: &[HistoryItemId],
    scroll_handle: &VirtualListScrollHandle,
    heatmap: &mut crate::windows::main::state::ListHeatmap,
    heat_scrollbar: &crate::windows::main::state::HeatScrollbarState,
    adaptive_item_heights: &mut HashMap<HistoryItemId, Pixels>,
    list_layout_cache: &mut Option<ListLayoutCache>,
    list_layout_generation: u64,
    query_generation: u64,
    total_item_count: usize,
    list_order_ids: &[HistoryItemId],
    list_order_positions: &HashMap<HistoryItemId, usize>,
    loaded_items: &HashMap<HistoryItemId, ClipboardListItem>,
    html_images: &HashMap<PathBuf, Arc<RenderImage>>,
    file_list_views: &HashMap<FileListKey, Entity<FileListView>>,
    metrics: ListItemMetrics,
    list_item_style: ListItemStyle,
    card_item_gap: CardItemGap,
    display_priority: ClipboardDisplayPriority,
    preview_priority: ClipboardDisplayPriority,
    simultaneous_display: SimultaneousDisplay,
    toolbar_bottom: Pixels,
    toolbar_dragging: bool,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let translator = i18n::translator(cx);
    let hover_allowed = window.is_window_hovered() && MenuService::hover_animation_allowed(cx);
    let clipboard_config = config_runtime::clipboard_config(cx);
    let horizontal = clipboard_config.window_position.uses_horizontal_list();
    let item_display = config_runtime::appearance_config(cx).item_display;
    let show_horizontal_header = horizontal && horizontal_header_enabled(&item_display);
    let viewport_height = scroll_handle.bounds().size.height;
    let metrics = if horizontal {
        metrics.with_horizontal_card(
            if viewport_height > px(0.0) {
                viewport_height
            } else {
                (window.viewport_size().height - metrics.rem_size * 5.25)
                    .max(metrics.rem_size * 5.0)
            },
            show_horizontal_header,
        )
    } else {
        metrics
    };
    let measured_width = scroll_handle.bounds().size.width;
    let viewport_width = if measured_width > px(0.0) {
        measured_width
    } else {
        let clipboard = config_runtime::clipboard_config(cx);
        if clipboard.effective_list_layout() == crate::config::ClipboardListLayout::SideBySide {
            window.viewport_size().width / 2.0
        } else {
            window.viewport_size().width
        }
    };
    let list_width = if horizontal {
        metrics.horizontal_item_width()
    } else {
        viewport_width
    };
    let preview_width = if horizontal {
        available_preview_width_with_card_inset(
            list_width,
            list_item_style,
            window.rem_size(),
            metrics.horizontal_card_inset,
        )
    } else {
        available_preview_width(list_width, list_item_style, window.rem_size())
    };
    let layout_key = ListLayoutCacheKey {
        viewport_width,
        viewport_height: if horizontal { viewport_height } else { px(0.0) },
        horizontal,
        rem_size: window.rem_size(),
        font_metrics: crate::ui::fonts::AppFontMetrics::from_window(window, cx),
        list_item_style,
        card_item_gap,
        list_item_height: metrics.height,
        adaptive_max_lines: metrics.adaptive_max_lines as u8,
        only_show_notes: metrics.only_show_notes,
        show_info_row: metrics.show_meta && metrics.info_row_progress > 0.0,
        show_horizontal_header,
        display_priority,
        simultaneous_display,
        query_generation,
        // 标签行会改变条目高度，固定预览行数也需在内容更新后重新计算布局。
        layout_generation: list_layout_generation,
        total_item_count,
    };
    // 风格/行高切换会扩大虚拟列表的预取范围。此时补齐的条目只是布局变化后
    // 首次进入视口，不属于用户主动加载的新内容，不应再启动整批滑入动画。
    let list_layout_settings_changed = list_layout_cache.as_ref().is_some_and(|cache| {
        cache.key.viewport_width == layout_key.viewport_width
            && cache.key.rem_size == layout_key.rem_size
            && cache.key.query_generation == layout_key.query_generation
            && cache.key.total_item_count == layout_key.total_item_count
            && (cache.key.list_item_style != layout_key.list_item_style
                || cache.key.card_item_gap != layout_key.card_item_gap
                || cache.key.list_item_height != layout_key.list_item_height
                || cache.key.adaptive_max_lines != layout_key.adaptive_max_lines
                || cache.key.font_metrics != layout_key.font_metrics
                || cache.key.only_show_notes != layout_key.only_show_notes
                || cache.key.show_info_row != layout_key.show_info_row
                || cache.key.show_horizontal_header != layout_key.show_horizontal_header)
    });
    let mut measure_row = |index: usize| {
        let history_id = list_order_ids.get(index).copied();
        let measured_row_height = history_id
            .and_then(|history_id| loaded_items.get(&history_id))
            .map(|item| {
                let file_count = file_list_view_for_item(
                    item,
                    display_priority,
                    simultaneous_display,
                    file_list_views,
                )
                .map(|view| view.read(cx).path_count());
                metrics
                    .for_item(
                        item,
                        display_priority,
                        simultaneous_display,
                        html_images,
                        file_count,
                        preview_width,
                        window,
                    )
                    .row_height
            });
        let row_height = resolve_row_height(
            history_id,
            measured_row_height,
            metrics.row_height,
            adaptive_item_heights,
        );
        size(list_width, row_height)
    };
    if let Some(cache) = list_layout_cache
        .as_mut()
        .filter(|cache| cache.key == layout_key)
    {
        // 用 ID 记录待测量的行，拖拽重排后仍能找到正确位置。
        for id in cache.dirty_ids.drain() {
            if let Some(&index) = list_order_positions.get(&id) {
                cache.sizes.set_size(index, measure_row(index));
            }
        }
    } else {
        let sizes = (0..total_item_count).map(measure_row).collect();
        *list_layout_cache = Some(ListLayoutCache {
            key: layout_key,
            sizes: ReorderableVirtualListSizes::new(sizes),
            dirty_ids: Default::default(),
        });
    }
    let layout_cache = list_layout_cache
        .as_ref()
        .expect("列表布局缓存应该已初始化");
    let item_sizes = layout_cache.sizes.clone();
    let info_on_hover = item_display.shows_info_row()
        && item_display.info_visibility == ItemRegionVisibility::Hover;
    let info_row_state =
        window.use_keyed_state("clipboard-info-rows", cx, |_, _| InfoRowState::default());
    let now = std::time::Instant::now();
    let (info_progress, info_animating) = info_row_state.update(cx, |state, cx| {
        if state.query_generation != Some(query_generation) {
            *state = InfoRowState::default();
            state.query_generation = Some(query_generation);
        }
        let animated =
            config_runtime::animation_enabled(cx, crate::config::AnimationKind::ListItemHover);
        if !info_on_hover || !hover_allowed || cx.has_active_drag() {
            state.collapse(info_on_hover && animated, now);
        }
        if !animated {
            state.finish();
        }
        state.frame(now)
    });
    for (history_id, (previous_index, progress)) in &info_progress {
        let index = if list_order_ids.get(*previous_index) == Some(history_id) {
            Some(*previous_index)
        } else {
            list_order_positions.get(history_id).copied()
        };
        if let Some(index) = index {
            let base = loaded_items
                .get(history_id)
                .map(|item| {
                    let file_count = file_list_view_for_item(
                        item,
                        display_priority,
                        simultaneous_display,
                        file_list_views,
                    )
                    .map(|view| view.read(cx).path_count());
                    metrics.for_item(
                        item,
                        display_priority,
                        simultaneous_display,
                        html_images,
                        file_count,
                        preview_width,
                        window,
                    )
                })
                .unwrap_or(metrics);
            let row = if info_on_hover {
                base.with_info_row_progress(*progress)
            } else {
                base
            };
            item_sizes.set_size(index, size(list_width, row.row_height));
        }
    }
    if info_animating {
        let main_window = cx.entity().downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = main_window.update(cx, |_, cx| cx.notify());
        });
    }
    let multi_selected_item_ids = multi_selected_item_ids.to_vec();
    let mut list = v_virtual_list_reorderable(
        cx.entity(),
        "clipboard-history-list",
        item_sizes.clone(),
        move |this, range: Range<usize>, window, cx| {
            let reorder_animation = this
                .list_reorder_animation
                .as_ref()
                .map(|animation| (animation.generation, animation.start_offsets.clone()));
            let rows = range
                .clone()
                .map(|index| {
                    let history_id = this.list_order_ids.get(index).copied();
                    history_id
                        .and_then(|history_id| this.loaded_items.get(&history_id))
                        .cloned()
                        .map(|item| {
                            let item_history_id = item.history_id;
                            let is_drag_placeholder = this.is_list_drag_source(item.history_id);
                            let preferred_roles = display_priority_roles(display_priority);
                            let display_previews = simultaneous_display
                                .select(&item.preview_options, &preferred_roles);
                            let image = display_previews
                                .iter()
                                .find(|preview| {
                                    preview.content_kind == ContentKind::Image
                                        && preview.image_source.is_some()
                                })
                                .and_then(|preview| {
                                    this.image_for(
                                        item.item_id,
                                        &preview.format_namespace,
                                        &preview.format_key,
                                    )
                                });
                            let file_list = display_previews.first().and_then(|preview| {
                                if preview.format_kind != FormatKind::FileList
                                    || preview.content_kind != ContentKind::FileList
                                {
                                    return None;
                                }
                                preview.image_source.as_ref().and_then(|_| {
                                    this.file_list_for(
                                        item.item_id,
                                        &preview.format_namespace,
                                        &preview.format_key,
                                    )
                                })
                            });
                            let file_count = file_list
                                .as_ref()
                                .map(|file_list| file_list.read(cx).path_count());
                            let source_app_icon = item
                                .source_app_icon
                                .as_ref()
                                .and_then(|source| this.application_icon_for(source));
                            let row_metrics = metrics
                                .for_item(
                                    &item,
                                    display_priority,
                                    simultaneous_display,
                                    &this.loaded_html_images,
                                    file_count,
                                    available_preview_width(
                                        list_width,
                                        list_item_style,
                                        window.rem_size(),
                                    ),
                                    window,
                                )
                                .with_info_row_progress(if info_on_hover {
                                    info_progress
                                        .get(&item_history_id)
                                        .map_or(0.0, |(_, progress)| *progress)
                                } else {
                                    1.0
                                });
                            let load_animation =
                                if matches!(active_tab, TabId::Clipboard | TabId::Favorites) {
                                    this.list_item_load_animations
                                        .get(&item.history_id)
                                        .copied()
                                } else {
                                    None
                                };
                            if is_drag_placeholder {
                                render_placeholder_row(row_metrics, list_item_style, cx)
                            } else {
                                let selection_number = multi_selected_item_ids
                                    .iter()
                                    .position(|id| *id == item.history_id)
                                    .map(|index| index + 1);
                                render_cached_row(
                                    ClipboardRowContent {
                                        focused: this.list_drag_source_id.is_none()
                                            && selected_item_id == Some(item_history_id),
                                        item,
                                        can_reorder,
                                        selection_number,
                                        multi_selection_active: !multi_selected_item_ids.is_empty(),
                                        metrics: row_metrics,
                                        list_item_style,
                                        display_priority,
                                        preview_priority,
                                        display_previews,
                                        html_images: this.loaded_html_images.clone(),
                                        image,
                                        source_app_icon,
                                        file_list,
                                        active_tab,
                                        tags: this.tags.clone(),
                                        reorder_animation: reorder_animation.as_ref().and_then(
                                            |(generation, offsets)| {
                                                offsets
                                                    .get(&item_history_id)
                                                    .copied()
                                                    .map(|offset| (*generation, offset))
                                            },
                                        ),
                                        load_animation: load_animation.map(|animation| {
                                            (animation.generation, animation.order)
                                        }),
                                        load_offset: list_width,
                                        hover_allowed,
                                        appearance: config_runtime::appearance_config(cx),
                                        clipboard: config_runtime::clipboard_config(cx),
                                        minute: std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .map(|duration| duration.as_secs() / 60)
                                            .unwrap_or_default(),
                                    },
                                    (info_on_hover && hover_allowed)
                                        .then(|| (info_row_state.clone(), index)),
                                    window,
                                    cx,
                                )
                            }
                        })
                        .unwrap_or_else(|| {
                            render_loading_row(
                                index,
                                metrics,
                                list_item_style,
                                cx.theme().colors,
                                &translator,
                            )
                        })
                })
                .collect::<Vec<_>>();

            // 先完成当前帧的行构造，再清理下一帧不需要的内容，避免行高与行内容来自不同缓存状态。
            if !range.is_empty() {
                let visible_rows = range.end.saturating_sub(range.start).max(1);
                let prefetch_rows = (visible_rows / 2).max(MIN_PREFETCH_ROWS);
                let cache_start = range.start.saturating_sub(prefetch_rows);
                let cache_end = range
                    .end
                    .saturating_add(prefetch_rows)
                    .min(this.total_item_count);
                let cache_range = cache_start..cache_end;
                // 驻留区比预取区多留一小段，反向滚动时复用已加载的行和资源。
                let retained = cache_start.saturating_sub(MIN_PREFETCH_ROWS)
                    ..cache_end
                        .saturating_add(MIN_PREFETCH_ROWS)
                        .min(this.total_item_count);
                this.trim_loaded_items(retained.clone());
                this.trim_image_cache(retained.clone(), Some(window));
                this.trim_html_image_cache(
                    cache_range.clone(),
                    display_priority,
                    simultaneous_display,
                    Some(window),
                );
                this.trim_application_icon_cache(retained.clone(), Some(window));
                this.trim_file_list_cache(retained, window, cx);
                this.ensure_images_for_range(
                    cache_range.clone(),
                    (
                        IMAGE_PREVIEW_MAX_WIDTH,
                        u32::from(metrics.resource_preview_height())
                            .max(1)
                            .saturating_mul(IMAGE_PREVIEW_OVERSAMPLE),
                    ),
                    display_priority,
                    cx,
                );
                this.ensure_cached_html_images(
                    (
                        IMAGE_PREVIEW_MAX_WIDTH,
                        u32::from(metrics.resource_preview_height())
                            .max(1)
                            .saturating_mul(IMAGE_PREVIEW_OVERSAMPLE),
                    ),
                    cx,
                );
                this.ensure_application_icons_for_range(cache_range.clone(), (32, 32), cx);
                this.ensure_file_lists_for_range(cache_range.clone(), cx);
                // 缓存范围包含可见区域前后的预取区；向上滚动时也要检查前方缺失项，
                // 否则数据会等到进入视口后才开始加载。
                let missing_index = (cache_start..cache_end).find(|index| {
                    this.list_order_ids
                        .get(*index)
                        .is_some_and(|history_id| !this.loaded_items.contains_key(history_id))
                });
                if let Some(offset) = missing_index {
                    let page_size = cache_end
                        .saturating_sub(offset)
                        .max(visible_rows.saturating_mul(2))
                        .max(MIN_PREFETCH_ROWS.saturating_mul(2));
                    if list_layout_settings_changed {
                        this.load_page_without_animation(cx, offset, page_size);
                    } else {
                        this.load_page(cx, offset, page_size);
                    }
                }
            }

            rows
        },
    )
    .with_axis(if horizontal {
        gpui::Axis::Horizontal
    } else {
        gpui::Axis::Vertical
    })
    .track_scroll(scroll_handle)
    .with_cross_axis_measurement(false)
    .overflow_hidden()
    .h_full()
    .w_full();
    if list_item_style == ListItemStyle::Card && !horizontal {
        list = list.py(metrics.card_vertical_inset);
    }

    let heat_scrollbar_enabled = config_runtime::clipboard_config(cx).heat_scrollbar_enabled;
    let list_container = div()
        .id("clipboard-list-drop-surface")
        .relative()
        .flex_grow_1()
        .min_h_0()
        .w_full()
        .on_drop(cx.listener(reorder::drop_item))
        .on_mouse_up_all({
            let main = cx.entity().downgrade();
            move |event, phase, _, window, cx| {
                if phase != gpui::DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                let _ = main.update(cx, |this, cx| {
                    if this.list_drag_source_id.is_none() || this.list_reorder_commit_pending {
                        return;
                    }
                    #[cfg(target_os = "windows")]
                    if ExternalDragService::ole_active(cx) {
                        // 原生拖放会在返回时统一决定提交或取消。
                        cx.stop_active_drag(window);
                        return;
                    }
                    // 另一窗口可能先收到 MouseUp，GPUI 此时不会再派发 Drop。
                    if !cx.has_active_drag() {
                        reorder::release(this, window, cx);
                    }
                });
            }
        })
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                #[cfg(target_os = "windows")]
                if ExternalDragService::ole_active(cx) {
                    return;
                }
                if this.list_drag_source_id.is_none() || this.list_reorder_commit_pending {
                    return;
                }
                if this.list_drop_target.is_some() {
                    cx.stop_active_drag(window);
                }
                reorder::release(this, window, cx);
            }),
        )
        .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
            if !event.modifiers.control {
                PreviewWindowService::hide(cx);
            }
            this.handle_list_scroll_wheel(event, window, cx);
        }))
        .child(list)
        .when(heat_scrollbar_enabled, |this| {
            this.child(heat_scrollbar::render(
                heatmap.buckets(),
                heat_scrollbar,
                scroll_handle,
                viewport_width,
                if horizontal {
                    gpui::Axis::Horizontal
                } else {
                    gpui::Axis::Vertical
                },
                window,
                cx,
            ))
        })
        .when(!heat_scrollbar_enabled, |this| {
            if horizontal {
                this.horizontal_scrollbar(scroll_handle)
            } else {
                this.vertical_scrollbar(scroll_handle)
            }
        });
    let list_container = if horizontal
        || clipboard_config.effective_list_layout() != crate::config::ClipboardListLayout::Single
    {
        let entity = cx.entity();
        gpui_component::ElementExt::on_prepaint(list_container, move |bounds, _, cx| {
            if (horizontal && bounds.size.height != viewport_height)
                || (!horizontal && bounds.size.width != viewport_width)
            {
                entity.update(cx, |_, cx| cx.notify());
            }
        })
    } else {
        list_container
    };

    v_flex()
        .flex_grow_1()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(
            canvas(
                {
                    let entity = cx.entity().clone();
                    move |bounds, _, cx| {
                        entity.update(cx, |this, _| {
                            this.floating_toolbar_container_bounds = bounds;
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .child(list_container)
        .when(!horizontal, |this| {
            this.child(div().h(px(LIST_BOTTOM_BAR_HEIGHT)).w_full().flex_shrink_0())
        })
        .child(super::floating_toolbar::render(
            toolbar_bottom,
            toolbar_dragging,
            active_tab == TabId::Favorites,
            scroll_handle,
            cx,
        ))
        .into_any_element()
}

fn current_reorder_animation_offsets(
    animation: &ListReorderAnimation,
) -> HashMap<HistoryItemId, Pixels> {
    let progress = (animation.started_at.elapsed().as_secs_f32()
        / LIST_REORDER_ANIMATION_DURATION.as_secs_f32())
    .clamp(0.0, 1.0);
    let remaining = 1.0 - gpui::ease_in_out(progress);
    animation
        .start_offsets
        .iter()
        .filter_map(|(history_id, offset)| {
            let offset = px(f32::from(*offset) * remaining);
            (offset != px(0.0)).then_some((*history_id, offset))
        })
        .collect()
}

fn source_application_icon(
    item: &ClipboardListItem,
    image: Option<Arc<RenderImage>>,
    theme: ThemeColor,
    translator: &Translator,
    horizontal: bool,
) -> AnyElement {
    let icon = if item.source_device_name.is_some() {
        img("assets/icon32.png")
            .size(ui_rem(16.0))
            .object_fit(ObjectFit::Contain)
            .into_any_element()
    } else {
        image
            .map(|image| {
                img(image)
                    .size(ui_rem(16.0))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            })
            .unwrap_or_else(|| {
                icon("square-x-filled", 14.0, theme.muted_foreground).into_any_element()
            })
    };
    let tooltip = i18n::clipboard_source(
        translator,
        item.source_app_name.as_deref(),
        item.source_device_name.as_deref(),
    );

    let mut icon_container = div()
        .id(("source-application-icon", item.history_id as u64))
        .size(ui_rem(20.0))
        .flex()
        .items_center()
        .justify_center();
    if horizontal {
        icon_container = icon_container.relative().top(px(-1.0));
    }
    icon_container
        .child(icon)
        .managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .into_any_element()
}

fn render_tag_row(
    item: &ClipboardListItem,
    tags: &[Tag],
    metrics: ListItemMetrics,
    theme: ThemeColor,
    hover_allowed: bool,
) -> Option<AnyElement> {
    if item.tag_ids.is_empty() {
        return None;
    }
    let item_tags = item
        .tag_ids
        .iter()
        .filter_map(|tag_id| tags.iter().find(|tag| tag.id == *tag_id))
        .collect::<Vec<_>>();
    let tooltip = item_tags
        .iter()
        .map(|tag| tag.name.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut label = String::new();
    let mut highlights = Vec::with_capacity(item_tags.len());
    for tag in item_tags {
        if !label.is_empty() {
            label.push_str("  ");
        }
        let start = label.len();
        label.push('●');
        highlights.push((
            start..label.len(),
            gpui::HighlightStyle {
                color: Some(gpui::Hsla::from(gpui::rgb(tag_color_value(&tag.color)))),
                ..Default::default()
            },
        ));
        label.push(' ');
        label.push_str(&tag.name);
    }

    Some(
        div()
            .id(("clipboard-tag-row", item.history_id as u64))
            .w_full()
            .min_w_0()
            .h(metrics.meta_row_height)
            .mt(metrics.rem_size * 0.125)
            .flex_none()
            .flex()
            .items_center()
            .gap(ui_rem(6.0))
            .text_size(metrics.meta_font_size)
            .line_height(metrics.meta_row_height)
            .text_color(theme.muted_foreground)
            .whitespace_nowrap()
            .child(
                div()
                    .id(("clipboard-tag-count", item.history_id as u64))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(ui_rem(3.0))
                    .child(icon("tags", 12.0, theme.muted_foreground))
                    .child(item.tag_ids.len().to_string())
                    .when(hover_allowed, |this| {
                        this.managed_tooltip(move |window, cx| {
                            Tooltip::new(tooltip.clone())
                                .max_w(ui_rem(360.0))
                                .build(window, cx)
                        })
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(gpui::StyledText::new(label).with_highlights(highlights)),
            )
            .into_any_element(),
    )
}

fn hover_action_fields(
    item: &ClipboardListItem,
    active_tab: TabId,
    display: &crate::config::ItemDisplayConfig,
) -> Vec<ItemDisplayField> {
    use ItemDisplayField::*;
    [
        Edit,
        PinToScreen,
        SplitWords,
        Note,
        PastePlain,
        OpenDefault,
        OpenBrowser,
        Favorite,
        Pin,
        Delete,
    ]
    .into_iter()
    .filter(|field| display.enabled(*field))
    .filter(|field| match field {
        Edit | SplitWords => has_editable_text(item),
        PastePlain => {
            context_menu::has_file_list(item)
                || item.all_format_options.iter().any(|preview| {
                    preview.role() == FormatRole::PlainText
                        && preview.is_restorable
                        && !is_empty_textual_preview(preview)
                })
        }
        OpenDefault => can_open_with_default(item),
        OpenBrowser => has_plain_text_links(item),
        Delete => active_tab != TabId::Favorites,
        _ => true,
    })
    .collect()
}

fn render_hover_actions(
    item: &ClipboardListItem,
    active_tab: TabId,
    hover_allowed: bool,
    multi_selection_active: bool,
    cx: &mut Context<MainWindow>,
) -> Option<(AnyElement, usize)> {
    if multi_selection_active {
        return None;
    }
    let display = config_runtime::appearance_config(cx).item_display;
    if display.actions_visibility == ItemRegionVisibility::Hidden {
        return None;
    }
    let fields = hover_action_fields(item, active_tab, &display);
    let button_count = fields.len();
    if button_count == 0 {
        return None;
    }
    let expanded_width =
        gpui_component::Theme::global(cx).font_size * (button_count as f32 * 20.0 / 16.0);
    let visible = display.actions_visibility.is_visible(false);
    let animations_enabled =
        crate::config_runtime::animation_enabled(cx, crate::config::AnimationKind::ListActions);
    let row_id = item.history_id;
    let item = item.clone();
    let main_window = cx.entity();
    let buttons = canvas(
        move |bounds, window, cx| {
            let visible_bounds = bounds.intersect(&window.content_mask().bounds);
            if visible_bounds.size.width <= px(0.0) || visible_bounds.size.height <= px(0.0) {
                return None;
            }
            // 按动画后的实际裁剪范围构造按钮，收起后的行不再布局整棵按钮树。
            let mut buttons = main_window.update(cx, |_, cx| {
                render_hover_action_buttons(&item, active_tab, &fields, cx)
            });
            buttons.layout_as_root(bounds.size.into(), window, cx);
            buttons.prepaint_at(bounds.origin, window, cx);
            Some(buttons)
        },
        |_, buttons, window, cx| {
            if let Some(mut buttons) = buttons {
                buttons.paint(window, cx);
            }
        },
    )
    .w(expanded_width)
    .h_full()
    .flex_none();
    Some((
        div()
            .id(("hover-actions", row_id as u64))
            .h_full()
            .w(if visible { expanded_width } else { px(0.0) })
            .opacity(if visible { 1.0 } else { 0.0 })
            .flex()
            .items_center()
            .flex_none()
            .overflow_hidden()
            .when(hover_allowed && animations_enabled, |this| {
                this.animate_layout(move |style, window, cx| {
                    let progress =
                        crate::ui::hover_transition(style.opacity.unwrap_or(1.), 160, window, cx);
                    style.size.width = (expanded_width * progress).into();
                    style.opacity = Some(progress);
                })
            })
            .when(
                hover_allowed && display.actions_visibility == ItemRegionVisibility::Hover,
                |this| {
                    this.group_hover(format!("clipboard-row-hover-{row_id}"), |style| {
                        style.w(expanded_width).opacity(1.0)
                    })
                },
            )
            .child(buttons)
            .into_any_element(),
        button_count,
    ))
}

fn render_hover_action_buttons(
    item: &ClipboardListItem,
    active_tab: TabId,
    fields: &[ItemDisplayField],
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let translator = i18n::translator(cx);
    let theme = cx.theme().colors;
    let row_id = item.history_id;
    let item_id = item.item_id;
    let favorite_id = item.favorite_id;
    let is_pinned = item.is_pinned;
    let is_favorites_tab = active_tab == TabId::Favorites;
    let is_favorite = is_favorites_tab || favorite_id.is_some();
    let main_window = cx.entity();

    let favorite_tooltip = if is_favorite {
        translator.translate("main.menu.remove_from_favorites")
    } else {
        translator.translate("main.menu.add_to_favorites")
    };
    let delete_tooltip = translator.translate("main.menu.delete");

    // 文件条目的纯文本粘贴优先使用文件路径。
    let plain_text_format = if context_menu::has_file_list(item) {
        Some((
            "windows".to_owned(),
            context_menu::FILE_PATH_FORMAT_KEY.to_owned(),
        ))
    } else {
        item.all_format_options
            .iter()
            .filter(|preview| {
                preview.role() == FormatRole::PlainText
                    && preview.is_restorable
                    && !is_empty_textual_preview(preview)
            })
            .min_by_key(|preview| preview.format_order)
            .map(|preview| (preview.format_namespace.clone(), preview.format_key.clone()))
    };

    let paste_plain_button = plain_text_format.map(|(format_namespace, format_key)| {
        let paste_window = main_window.clone();
        hover_action_button(
            ("hover-action-paste-plain", row_id as u64),
            "clipboard-typography",
            translator.translate("main.menu.paste_as_plain_text"),
            theme.muted_foreground,
            theme,
            move |_, _, cx| {
                cx.stop_propagation();
                paste_window.update(cx, |this, cx| {
                    this.paste_item_format(
                        item_id,
                        format_namespace.clone(),
                        format_key.clone(),
                        cx,
                    );
                });
            },
        )
    });

    let default_open_button = can_open_with_default(item).then(|| {
        let open_window = main_window.clone();
        hover_action_button(
            ("hover-action-open-default", row_id as u64),
            "external-link",
            translator.translate("main.menu.open_with_default"),
            theme.muted_foreground,
            theme,
            move |_, _, cx| {
                cx.stop_propagation();
                PreviewWindowService::hide(cx);
                MainWindowService::cancel_hover_preview(cx);
                open_window.update(cx, |this, cx| {
                    this.open_item_with_default(item_id, cx);
                });
            },
        )
    });

    let browser_button = has_plain_text_links(item).then(|| {
        let browser_window = main_window.clone();
        hover_action_button(
            ("hover-action-open-browser", row_id as u64),
            "external-link",
            translator.translate("main.menu.open_in_browser"),
            theme.muted_foreground,
            theme,
            move |event, window, cx| {
                cx.stop_propagation();
                PreviewWindowService::hide(cx);
                MainWindowService::cancel_hover_preview(cx);
                open_browser_links_from_button(
                    browser_window.clone(),
                    item_id,
                    event.position(),
                    window,
                    cx,
                );
            },
        )
    });

    let edit_button = has_editable_text(item).then(|| {
        let edit_window = main_window.clone();
        hover_action_button(
            ("hover-action-edit", row_id as u64),
            "edit",
            translator.translate("main.menu.edit"),
            theme.muted_foreground,
            theme,
            move |_, _, cx| {
                cx.stop_propagation();
                PreviewWindowService::hide(cx);
                MainWindowService::cancel_hover_preview(cx);
                edit_window.update(cx, |this, cx| this.edit_item(item_id, cx));
            },
        )
    });

    let pin_to_screen_button = hover_action_button(
        ("hover-action-pin-to-screen", row_id as u64),
        "sticker",
        translator.translate("main.menu.pin_to_screen"),
        theme.muted_foreground,
        theme,
        move |_, _, cx| {
            cx.stop_propagation();
            PreviewWindowService::hide(cx);
            MainWindowService::cancel_hover_preview(cx);
            crate::windows::sticky::StickyService::open(item_id, cx);
        },
    );

    let split_words_button = has_editable_text(item).then(|| {
        hover_action_button(
            ("hover-action-split-words", row_id as u64),
            "blocks",
            translator.translate("main.menu.split_words"),
            theme.muted_foreground,
            theme,
            move |_, _, cx| {
                cx.stop_propagation();
                PreviewWindowService::hide(cx);
                MainWindowService::cancel_hover_preview(cx);
                crate::windows::sticky::StickyService::open_split(item_id, cx);
            },
        )
    });

    let note_window = main_window.clone();
    let note_button = hover_action_button(
        ("hover-action-note", row_id as u64),
        "note",
        translator.translate(if item.note_text.is_empty() {
            "main.note.add"
        } else {
            "main.note.edit"
        }),
        if item.note_text.is_empty() {
            theme.muted_foreground
        } else {
            theme.primary
        },
        theme,
        move |_, _, cx| {
            cx.stop_propagation();
            PreviewWindowService::hide(cx);
            MainWindowService::cancel_hover_preview(cx);
            note_window.update(cx, |this, cx| this.edit_note(item_id, cx));
        },
    );

    let favorite_window = main_window.clone();
    let favorite_button = hover_action_button(
        ("hover-action-favorite", row_id as u64),
        if is_favorite { "star-filled" } else { "star" },
        favorite_tooltip,
        if is_favorite {
            theme.yellow
        } else {
            theme.muted_foreground
        },
        theme,
        move |_, window, cx| {
            cx.stop_propagation();
            if is_favorite {
                let owner_window = window.window_handle();
                if let Some(favorite_id) = favorite_id {
                    let favorite_window = favorite_window.clone();
                    cx.defer(move |cx| {
                        confirm_remove_from_favorites(
                            favorite_window,
                            owner_window,
                            favorite_id,
                            row_id,
                            cx,
                        );
                    });
                }
            } else {
                favorite_window.update(cx, |this, cx| this.add_to_favorites(item_id, cx));
            }
        },
    );

    let pin_window = main_window.clone();
    let pin_button = hover_action_button(
        ("hover-action-pin", row_id as u64),
        if is_pinned { "pinned-filled" } else { "pin" },
        if is_pinned {
            translator.translate("main.menu.unpin")
        } else {
            translator.translate("main.menu.pin")
        },
        if is_pinned {
            theme.blue
        } else {
            theme.muted_foreground
        },
        theme,
        move |_, _, cx| {
            cx.stop_propagation();
            pin_window.update(cx, |this, cx| {
                this.set_item_pinned(row_id, favorite_id, !is_pinned, cx)
            });
        },
    );

    // 收藏列表中的项没有删除操作，只保留收藏按钮。
    let delete_button = (!is_favorites_tab).then(|| {
        let delete_window = main_window.clone();
        hover_action_button(
            ("hover-action-delete", row_id as u64),
            "trash",
            delete_tooltip,
            theme.danger,
            theme,
            move |_, _, cx| {
                cx.stop_propagation();
                delete_window.update(cx, |this, cx| this.delete_item(row_id, cx));
            },
        )
    });

    let buttons = [
        (ItemDisplayField::Edit, edit_button),
        (ItemDisplayField::PinToScreen, Some(pin_to_screen_button)),
        (ItemDisplayField::SplitWords, split_words_button),
        (ItemDisplayField::Note, Some(note_button)),
        (ItemDisplayField::PastePlain, paste_plain_button),
        (ItemDisplayField::OpenDefault, default_open_button),
        (ItemDisplayField::OpenBrowser, browser_button),
        (ItemDisplayField::Favorite, Some(favorite_button)),
        (ItemDisplayField::Pin, Some(pin_button)),
        (ItemDisplayField::Delete, delete_button),
    ]
    .into_iter()
    .filter(|(field, _)| fields.contains(field))
    .filter_map(|(_, button)| button)
    .collect::<Vec<_>>();
    div()
        .size_full()
        .flex()
        .items_center()
        .children(buttons)
        .into_any_element()
}

fn hover_action_button(
    id: impl Into<ElementId>,
    icon_name: &'static str,
    tooltip: impl Into<SharedString>,
    icon_color: gpui::Hsla,
    theme: ThemeColor,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let tooltip = tooltip.into();
    let id = id.into();
    let icon_group = format!("clipboard-hover-action-icon-{id:?}-{icon_name}");
    div()
        .id(id)
        .group(icon_group.clone())
        .size(ui_rem(20.0))
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .cursor_pointer()
        .rounded_sm()
        .border_1()
        .border_color(gpui::transparent_black())
        .hover(|style| style.bg(theme.secondary_active).border_color(theme.border))
        .child(hover_icon(icon_group, icon_name, 13.0, icon_color))
        .managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(on_click)
        .into_any_element()
}

fn can_open_with_default(item: &ClipboardListItem) -> bool {
    item.all_format_options.iter().any(|preview| {
        preview.is_restorable && matches!(preview.role(), FormatRole::FileList | FormatRole::Image)
    })
}

fn has_plain_text_links(item: &ClipboardListItem) -> bool {
    item.all_format_options.iter().any(|preview| {
        preview.is_restorable
            && preview.role() == FormatRole::PlainText
            && preview.content_kind == ContentKind::Link
    })
}

fn has_editable_text(item: &ClipboardListItem) -> bool {
    item.all_format_options
        .iter()
        .any(|preview| preview.is_restorable && preview.role() == FormatRole::PlainText)
}

fn open_browser_links_from_button(
    main_window: Entity<MainWindow>,
    item_id: i64,
    click_position: Point<Pixels>,
    window: &Window,
    cx: &mut App,
) {
    let links = main_window
        .update(cx, |this, _| {
            this.item_plain_text(item_id)
                .ok()
                .flatten()
                .map(|text| extract_links(&text))
        })
        .unwrap_or_default();
    let Some(first_link) = links.first() else {
        return;
    };
    if links.len() == 1 {
        cx.open_url(first_link);
        return;
    }

    let Some(origin) = logical_to_physical_desktop(window, click_position) else {
        tracing::error!("无法确定链接下拉菜单位置，未打开链接选项");
        return;
    };
    let scale_factor = window.scale_factor().max(1.0);
    let converter = crate::platform::window::CoordinateConverter::new(scale_factor);
    let dropdown_items = links
        .iter()
        .enumerate()
        .map(|(index, link)| {
            DropdownItem::option(
                DropdownItemId::new(format!("{OPEN_LINK_ACTION_PREFIX}{index}")),
                truncate_link_label(link),
            )
        })
        .chain(std::iter::once(DropdownItem::option(
            DropdownItemId::new(OPEN_ALL_LINKS_ACTION),
            i18n::translator(cx).translate("main.menu.open_all_links"),
        )))
        .collect();
    let menu = DropdownModel::new(dropdown_items);
    let links = Rc::new(links);
    let anchor = DropdownAnchor::new(
        origin.x,
        origin.y,
        converter.logical_to_physical(20.0),
        converter.logical_to_physical(20.0),
        scale_factor,
    );
    MenuService::open_dropdown_menu(
        menu,
        anchor,
        move |action, cx| {
            if action.as_str() == OPEN_ALL_LINKS_ACTION {
                for link in links.iter() {
                    cx.open_url(link);
                }
                return;
            }
            if let Some(index) = action
                .as_str()
                .strip_prefix(OPEN_LINK_ACTION_PREFIX)
                .and_then(|value| value.parse::<usize>().ok())
                && let Some(link) = links.get(index)
            {
                cx.open_url(link);
            }
        },
        cx,
    );
}

fn render_selection_indicator(
    row_id: HistoryItemId,
    selection_number: Option<usize>,
    list_item_style: ListItemStyle,
    status_inset: Point<Pixels>,
    theme: ThemeColor,
    selection_window: Option<Entity<MainWindow>>,
    hover_allowed: bool,
) -> AnyElement {
    let group_name = format!("clipboard-row-hover-{row_id}");
    let mut indicator = div()
        .absolute()
        .top(status_inset.y)
        .left(status_inset.x)
        .w_auto()
        .min_w(ui_rem(13.0))
        .h(ui_rem(13.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_br(px(6.0))
        .border_r_1()
        .border_b_1()
        .border_color(theme.list_active_border)
        .bg(theme.background);
    if list_item_style == ListItemStyle::Card {
        indicator = indicator.rounded_tl(px(6.0));
    }
    if let Some(number) = selection_number {
        indicator = indicator
            .px(px(1.0))
            .bg(theme.primary)
            .text_size(ui_rem(9.0))
            .text_color(theme.primary_foreground)
            .child(number.to_string());
    } else {
        indicator = indicator.invisible();
        if hover_allowed {
            indicator = indicator.group_hover(group_name, |style| style.visible());
        }
    }
    if let Some(selection_window) = selection_window {
        let mut indicator = indicator
            .id(("clipboard-selection", row_id as u64))
            .cursor_pointer()
            .on_click(move |event: &ClickEvent, _, cx| {
                if !event.standard_click() {
                    return;
                }
                cx.stop_propagation();
                selection_window.update(cx, |this, cx| {
                    this.select_list_item_with_modifiers(row_id, event.modifiers());
                    cx.notify();
                });
            });
        if selection_number.is_none() {
            indicator =
                indicator.managed_tooltip(|window, cx| Tooltip::new("点击选中").build(window, cx));
        }
        return indicator.into_any_element();
    }
    indicator.into_any_element()
}

fn image_meta_byte_length(
    format_kind: FormatKind,
    source: Option<&ImagePreviewSource>,
    loaded_byte_length: Option<u64>,
) -> Option<u64> {
    if format_kind == FormatKind::FileList {
        // 文件列表原始数据是路径，体积必须使用实际解码的图片文件大小。
        return loaded_byte_length;
    }
    loaded_byte_length.or_else(|| match source? {
        ImagePreviewSource::Inline { bytes } => Some(bytes.len() as u64),
        ImagePreviewSource::External {
            byte_length, dib, ..
        } => Some(dib.as_ref().map_or(*byte_length, |r| r.length)),
    })
}

fn fit_search_excerpt(
    hit: &mut Arc<SearchExcerpt>,
    lines: usize,
    width: Pixels,
    font_size: Pixels,
    window: &Window,
) {
    let Some(first) = hit.highlights.first() else {
        return;
    };
    // 关键词前文超出可见行数时，只裁掉刚好会遮住关键词的前缀。
    if first.start == 0
        || measure_text_lines(&hit.text[..first.end], width, font_size, lines + 1, window) <= lines
    {
        return;
    }
    let boundaries = hit
        .text
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= first.start)
        .collect::<Vec<_>>();
    let mut low = 1;
    let mut high = boundaries.len() - 1;
    while low < high {
        let middle = (low + high) / 2;
        let start = boundaries[middle];
        let text = format!("…{}", &hit.text[start..first.end]);
        if measure_text_lines(&text, width, font_size, lines + 1, window) <= lines {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    let start = boundaries[low];
    let hit = Arc::make_mut(hit);
    hit.text.replace_range(..start, "…");
    for range in &mut hit.highlights {
        range.start = range.start - start + '…'.len_utf8();
        range.end = range.end - start + '…'.len_utf8();
    }
}

fn show_preview_excerpt(
    hit: &SearchExcerpt,
    note_only: bool,
    display_preview: Option<&FormatPreview>,
) -> bool {
    if hit.note {
        return note_only;
    }
    // 文件摘要可能是截断的路径或旧版文件数据，不能替代文件卡片和纯图片 HTML。
    !display_preview.is_some_and(|preview| {
        preview.format_kind == FormatKind::FileList || is_image_only_html(preview)
    })
}

fn preview_color(preview: Option<&FormatPreview>) -> Option<gpui::Rgba> {
    let preview = preview.filter(|preview| preview.role() == FormatRole::PlainText)?;
    let [r, g, b, a] = crate::domain::color::parse_color_code(&preview.text)?;
    // 列表查询可能截断文本，不能把长文本开头的色号当成完整颜色条目。
    if preview.text.graphemes(true).count() != preview.char_count {
        return None;
    }
    Some(gpui::Rgba { r, g, b, a })
}

fn color_swatch(color: gpui::Rgba, size: Pixels, border: gpui::Hsla) -> gpui::Div {
    let radius = px(4.0);
    div()
        .relative()
        .size(size)
        .flex_shrink_0()
        .rounded(radius)
        .bg(gpui::rgb(0xffffff))
        .when(color.a < 1.0, |this| {
            this.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(size / 2.0)
                    .rounded_tl(radius)
                    .bg(gpui::rgb(0xbfbfbf)),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .right_0()
                    .size(size / 2.0)
                    .rounded_br(radius)
                    .bg(gpui::rgb(0xbfbfbf)),
            )
        })
        .child(div().absolute().inset_0().rounded(radius).bg(color))
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(radius)
                .border_1()
                .border_color(border),
        )
}

fn render_item_surface<T>(
    item: &ClipboardListItem,
    selected: bool,
    selection_number: Option<usize>,
    metrics: ListItemMetrics,
    list_item_style: ListItemStyle,
    display_previews: &[FormatPreview],
    html_images: &HashMap<PathBuf, Arc<RenderImage>>,
    image: Option<LoadedImagePreview>,
    source_app_icon: Option<Arc<RenderImage>>,
    file_list: Option<Entity<FileListView>>,
    tags: &[Tag],
    width: Option<Pixels>,
    drag_preview: bool,
    hover_actions: Option<(AnyElement, usize)>,
    selection_window: Option<Entity<MainWindow>>,
    hover_allowed: bool,
    cx: &mut Context<T>,
) -> gpui::Div {
    let translator = i18n::translator(cx);
    let appearance = config_runtime::appearance_config(cx);
    let display = appearance.item_display;
    let display_preview = display_previews.first();
    let row_hover_group = format!("clipboard-row-hover-{}", item.history_id);
    let excerpt = item.search_excerpt.as_deref();
    let note_only = metrics.shows_only_note(&item.note_text) && excerpt.is_none_or(|e| e.note);
    let show_note_header =
        !item.note_text.is_empty() && !note_only && !metrics.shows_only_note(&item.note_text);
    let content_metrics = if show_note_header {
        metrics.with_preview_height(
            (metrics.preview_height - metrics.preview_line_height).max(metrics.preview_line_height),
            metrics.preview_line_count.saturating_sub(1).max(1),
        )
    } else {
        metrics
    };
    let shortcut_number = item
        .shortcut
        .strip_prefix("Ctrl+")
        .unwrap_or_default()
        .to_owned();
    let length = if let Some(file_list) = file_list.as_ref() {
        file_list_meta_label(&translator, file_list.read(cx).path_count())
    } else if display_preview.is_some_and(|preview| preview.content_kind == ContentKind::Image) {
        image_meta_label(
            &translator,
            display_preview.and_then(|preview| preview.image_dimensions),
        )
    } else {
        translator.translate_with_args(
            "main.preview.char_count",
            &[(
                "count",
                display_preview
                    .map(|preview| preview.char_count)
                    .unwrap_or(item.preview_char_count)
                    .to_string(),
            )],
        )
    };
    let image_size = display_preview
        .filter(|preview| {
            preview.content_kind == ContentKind::Image
                && matches!(preview.role(), FormatRole::Image | FormatRole::FileList)
        })
        .filter(|_| display.enabled(ItemDisplayField::ImageSize))
        .map(|preview| {
            let bytes = image_meta_byte_length(
                preview.format_kind,
                preview.image_source.as_ref(),
                image.as_ref().and_then(|loaded| loaded.byte_length),
            );
            i18n::file_size(&translator, bytes, false)
        });
    let theme = cx.theme().colors;
    let info_bar_background = if drag_preview {
        gpui::transparent_black()
    } else if !metrics.horizontal {
        let mut background = theme.popover;
        background.a = 1.0;
        crate::window_material::overlay_surface_color(cx, background)
    } else {
        theme.popover
    };
    let (hover_actions, action_count) = hover_actions
        .map(|(actions, count)| (Some(actions), count))
        .unwrap_or((None, 0));
    let show_source = display.toolbar_visibility != ItemRegionVisibility::Hidden
        && display.enabled(ItemDisplayField::Source);
    let show_shortcut = display.toolbar_visibility != ItemRegionVisibility::Hidden
        && display.enabled(ItemDisplayField::Shortcut)
        && !shortcut_number.is_empty();
    let identity_count = usize::from(show_source) + usize::from(show_shortcut);
    let has_toolbar = action_count + identity_count > 0;
    let mut identity = div()
        .id(("clipboard-identity", item.history_id as u64))
        .h_full()
        .when(!display.toolbar_visibility.is_visible(false), |this| {
            this.w_0()
        })
        .flex_none()
        .flex()
        .items_center()
        .overflow_hidden()
        .when(show_source, |this| {
            this.child(source_application_icon(
                item,
                source_app_icon,
                theme,
                &translator,
                metrics.horizontal,
            ))
        })
        .when(show_shortcut, |this| {
            this.child(
                div()
                    .h_full()
                    .min_w(ui_rem(20.0))
                    .px(ui_rem(4.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(theme.primary)
                    .child(shortcut_number),
            )
        });
    if hover_allowed && display.toolbar_visibility == ItemRegionVisibility::Hover {
        identity = identity.group_hover(row_hover_group.clone(), |style| style.w_auto());
    }
    let mut info_bar = div()
        .absolute()
        .top_0()
        .right_0()
        .h(ui_rem(20.0))
        .flex_none()
        .max_w_full()
        .flex()
        .items_center()
        .overflow_hidden()
        .px_1()
        .bg(info_bar_background)
        .when(!drag_preview && !metrics.horizontal, |this| {
            crate::window_material::blur_overlay(this, cx)
        })
        .rounded_bl(px(6.0))
        .children(hover_actions)
        .when(identity_count > 0, |this| this.child(identity));
    let toolbar_visible = (identity_count > 0 && display.toolbar_visibility.is_visible(false))
        || (action_count > 0 && display.actions_visibility.is_visible(false));
    if !toolbar_visible {
        // 保留子控件的绘制和悬停监听，确保收起的控件能在下一帧重新布局。
        info_bar = info_bar.opacity(0.0);
        if hover_allowed
            && ((identity_count > 0 && display.toolbar_visibility == ItemRegionVisibility::Hover)
                || (action_count > 0 && display.actions_visibility == ItemRegionVisibility::Hover))
        {
            info_bar = info_bar.group_hover(row_hover_group.clone(), |style| style.opacity(1.0));
        }
    }
    if list_item_style == ListItemStyle::Card {
        info_bar = info_bar.rounded_tr(px(CARD_RADIUS));
    }
    let mut info_bar = has_toolbar.then_some(info_bar);

    let mut preview = div()
        .flex_none()
        .min_h_0()
        .min_w_0()
        .h(content_metrics.preview_height)
        .w_full()
        .overflow_hidden()
        .text_color(cx.theme().foreground);
    let highlighted = |excerpt: &SearchExcerpt| {
        gpui::StyledText::new(excerpt.text.clone()).with_highlights(
            excerpt.highlights.iter().cloned().map(|range| {
                (
                    range,
                    gpui::HighlightStyle {
                        color: Some(theme.primary_foreground),
                        background_color: Some(theme.primary),
                        ..Default::default()
                    },
                )
            }),
        )
    };
    let render_pane = |preview: &FormatPreview, image: Option<LoadedImagePreview>| -> gpui::Div {
        if let Some(loaded) = image {
            return div()
                .flex_none()
                .min_w_0()
                .h_full()
                .min_h_0()
                .overflow_hidden()
                .when(metrics.horizontal, |view| {
                    view.flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .bg(theme.background)
                })
                .child(
                    img(loaded.image)
                        .h(content_metrics.preview_height)
                        .w_auto()
                        .max_w_full()
                        .max_h(content_metrics.preview_height)
                        .min_w_0()
                        .min_h_0()
                        .object_fit(ObjectFit::Contain),
                );
        }
        let pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .overflow_hidden();
        if preview.role() == FormatRole::Html
            && let Some(html) = preview.html_content.as_deref()
        {
            let html_background = if drag_preview {
                gpui::transparent_black()
            } else {
                theme.background
            };
            return pane
                .bg(html_background)
                .child(html_preview::render_with_images_and_max_lines(
                    html,
                    metrics.preview_font_size,
                    metrics.preview_line_height,
                    translator.translate("main.format.image_html"),
                    html_images,
                    None,
                    // 自适应行高按固定的图片上限估算高度，渲染时必须使用同一上限。
                    if metrics.height == ListItemHeight::Adaptive {
                        ADAPTIVE_IMAGE_PREVIEW_LINES
                    } else {
                        content_metrics.preview_line_count
                    },
                    appearance
                        .adaptive_html_text_color
                        .then_some(html_preview::HtmlColors {
                            background: theme.background,
                            foreground: theme.foreground,
                        }),
                ));
        }
        if preview.role() == FormatRole::PlainText
            && preview.text.trim() == preview.text
            && let Some(color) = preview_color(Some(preview))
        {
            return pane.child(
                div()
                    .w_full()
                    .h(metrics.preview_line_height)
                    .flex()
                    .items_center()
                    .gap(metrics.rem_size * 0.375)
                    .child(color_swatch(
                        color,
                        metrics.preview_line_height,
                        theme.border,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.preview_font_size)
                            .line_height(metrics.preview_line_height)
                            .text_color(if show_note_header {
                                theme.muted_foreground
                            } else {
                                theme.foreground
                            })
                            .child(preview.text.clone()),
                    ),
            );
        }
        pane.text_size(metrics.preview_font_size)
            .line_height(metrics.preview_line_height)
            .line_clamp(content_metrics.preview_line_count)
            .text_color(if show_note_header {
                theme.muted_foreground
            } else {
                theme.foreground
            })
            .child(
                if preview.format_kind == FormatKind::FileList && preview.text.starts_with("files:")
                {
                    context_menu::format_label(preview, &translator)
                } else {
                    preview.text.clone()
                },
            )
    };
    if display_previews.len() <= 1
        && let Some(hit) =
            excerpt.filter(|hit| show_preview_excerpt(hit, note_only, display_preview))
    {
        preview = preview
            .text_size(metrics.preview_font_size)
            .line_height(metrics.preview_line_height)
            .line_clamp(content_metrics.preview_line_count)
            .child(highlighted(hit));
    } else if note_only {
        preview = preview.flex().items_start().child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_size(metrics.preview_font_size)
                .line_height(metrics.preview_line_height)
                .line_clamp(metrics.preview_line_count)
                .child(item.note_text.clone()),
        );
    } else if let Some(file_list) = file_list {
        if show_note_header && metrics.height != ListItemHeight::Adaptive {
            preview = preview
                .text_size(metrics.preview_font_size)
                .line_height(metrics.preview_line_height)
                .line_clamp(content_metrics.preview_line_count)
                .text_color(theme.muted_foreground)
                .child(file_list.read(cx).preview_summary());
        } else {
            preview = preview.child(file_list);
        }
    } else if display_previews.len() > 1 {
        let gap = px(SIMULTANEOUS_PREVIEW_GAP_PX);
        let image_preview_index = display_previews.iter().position(|preview| {
            preview.content_kind == ContentKind::Image && preview.image_source.is_some()
        });
        let mut panes = div()
            .w_full()
            .h(content_metrics.preview_height)
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_row()
            .items_start()
            .gap(gap)
            .overflow_hidden();
        for (index, preview) in display_previews.iter().enumerate() {
            let pane_image = (image_preview_index == Some(index))
                .then(|| image.clone())
                .flatten();
            panes = panes.child(render_pane(preview, pane_image));
        }
        preview = preview.child(panes);
    } else if let Some(loaded) = image {
        preview = preview.child(
            div()
                .w_full()
                .h(content_metrics.preview_height)
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .when(metrics.horizontal, |view| {
                    view.flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .bg(theme.background)
                })
                .child(
                    img(loaded.image)
                        .h(content_metrics.preview_height)
                        .max_w_full()
                        .max_h(content_metrics.preview_height)
                        .min_w_0()
                        .min_h_0()
                        .object_fit(ObjectFit::Contain),
                ),
        );
    } else if let Some(html_preview) = display_preview
        && html_preview.role() == FormatRole::Html
        && let Some(html) = html_preview.html_content.as_deref()
    {
        let html_background = if drag_preview {
            gpui::transparent_black()
        } else {
            theme.background
        };
        preview =
            preview
                .bg(html_background)
                .child(html_preview::render_with_images_and_max_lines(
                    html,
                    metrics.preview_font_size,
                    metrics.preview_line_height,
                    translator.translate("main.format.image_html"),
                    html_images,
                    None,
                    // 自适应行高按固定的图片上限估算高度，渲染时必须使用同一上限。
                    if metrics.height == ListItemHeight::Adaptive {
                        ADAPTIVE_IMAGE_PREVIEW_LINES
                    } else {
                        content_metrics.preview_line_count
                    },
                    appearance
                        .adaptive_html_text_color
                        .then_some(html_preview::HtmlColors {
                            background: theme.background,
                            foreground: theme.foreground,
                        }),
                ));
    } else if let Some(color_preview) = display_preview
        && color_preview.text.trim() == color_preview.text
        && let Some(color) = preview_color(Some(color_preview))
    {
        preview = preview.child(
            div()
                .w_full()
                .h(metrics.preview_line_height)
                .flex()
                .items_center()
                .gap(metrics.rem_size * 0.375)
                .child(color_swatch(
                    color,
                    metrics.preview_line_height,
                    theme.border,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.preview_font_size)
                        .line_height(metrics.preview_line_height)
                        .text_color(if show_note_header {
                            theme.muted_foreground
                        } else {
                            theme.foreground
                        })
                        .child(color_preview.text.clone()),
                ),
        );
    } else {
        preview = preview
            .text_size(metrics.preview_font_size)
            .line_height(metrics.preview_line_height)
            .line_clamp(content_metrics.preview_line_count)
            .text_color(if show_note_header {
                theme.muted_foreground
            } else {
                theme.foreground
            })
            .child(
                display_preview
                    .map(|preview| {
                        if preview.format_kind == FormatKind::FileList
                            && preview.text.starts_with("files:")
                        {
                            context_menu::format_label(preview, &translator)
                        } else {
                            preview.text.clone()
                        }
                    })
                    .unwrap_or_else(|| item.preview_text.clone()),
            );
    }

    let meta_row = div()
        .h(metrics.meta_row_height * metrics.info_row_progress)
        .opacity(metrics.info_row_progress)
        .w_full()
        .min_w_0()
        .flex_none()
        .flex()
        .items_center()
        .gap(ui_rem(6.0))
        .text_size(metrics.meta_font_size)
        .line_height(metrics.meta_row_height)
        .text_color(cx.theme().muted_foreground)
        .overflow_hidden()
        .whitespace_nowrap()
        .when(display.enabled(ItemDisplayField::Time), |this| {
            this.child(div().flex_shrink_0().child(i18n::list_item_time(
                &translator,
                item.last_seen_at,
                appearance.list_time_format,
            )))
        })
        .when(display.enabled(ItemDisplayField::Length), |this| {
            this.child(div().min_w_0().truncate().child(length))
        })
        .children(image_size.map(|label| div().flex_shrink_0().child(label)));
    let mut meta_row = Some(meta_row);
    let mut row = div()
        .h(metrics.content_height)
        .flex_none()
        .relative()
        .flex()
        .flex_col()
        .group(row_hover_group.clone())
        .cursor_pointer();
    row = if let Some(width) = width {
        row.w(width)
    } else {
        row.w_full()
    };
    row = row.px(ui_rem(10.0)).py(metrics.vertical_padding);
    if metrics.horizontal {
        let surface_theme = crate::window_material::excluded_window_theme(cx);
        let mut background = surface_theme.background;
        let material = crate::window_material::supported_material(
            config_runtime::appearance_config(cx).window_material,
        );
        background.a = if material == WindowMaterial::Disabled {
            1.0
        } else {
            0.5
        };
        row = row.bg(background);
        if has_toolbar {
            row = row.child(
                div()
                    .w_full()
                    .h(metrics.rem_size * 1.5)
                    .mb(metrics.rem_size * 0.5)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px(ui_rem(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .when(
                                display.toolbar_visibility == ItemRegionVisibility::Hover,
                                |this| {
                                    this.invisible().when(hover_allowed, |this| {
                                        this.group_hover(row_hover_group.clone(), |style| {
                                            style.visible()
                                        })
                                    })
                                },
                            )
                            .child(if show_source {
                                if item.source_device_name.is_some() {
                                    i18n::clipboard_source(
                                        &translator,
                                        item.source_app_name.as_deref(),
                                        item.source_device_name.as_deref(),
                                    )
                                } else {
                                    item.source_app_name.clone().unwrap_or_default()
                                }
                            } else {
                                String::new()
                            }),
                    )
                    .children(info_bar.take().map(|bar| {
                        bar.relative()
                            .h_full()
                            .border_0()
                            .rounded_none()
                            .bg(gpui::transparent_black())
                    })),
            );
        }
    }
    if metrics.show_meta && !metrics.horizontal {
        row = row.children(meta_row.take());
    }
    if show_note_header {
        let header = div()
            .w_full()
            .h(metrics.preview_line_height)
            .flex_none()
            .flex()
            .items_start()
            .text_size(metrics.preview_font_size)
            .line_height(metrics.preview_line_height)
            .font_weight(gpui::FontWeight::MEDIUM)
            .child(if let Some(hit) = excerpt.filter(|e| e.note) {
                div().flex_1().min_w_0().truncate().child(highlighted(hit))
            } else {
                div().flex_1().min_w_0().truncate().child(
                    item.note_text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            });
        row = row.child(header);
    }
    row = row.child(preview);
    row = row.children(render_tag_row(item, tags, metrics, theme, hover_allowed));
    if metrics.horizontal && metrics.show_meta {
        row = row.children(meta_row.take().map(|mut meta| {
            if item.paste_count > 0 {
                meta = meta.child(div().flex_shrink_0().child(translator.translate_with_args(
                    "main.preview.info.paste_count_value",
                    &[("count", item.paste_count.to_string())],
                )));
            }
            meta.mt(metrics.rem_size * 0.25 * metrics.info_row_progress)
        }));
    }
    let status_inset = if item_status_colors(
        item.is_pinned,
        item.paste_count,
        config_runtime::item_status_borders(cx),
        theme,
        metrics.horizontal,
    )
    .is_some()
    {
        // 卡片的绝对定位已包含普通边框占位，只补偿状态边框额外增厚的部分。
        let inset = px(match list_item_style {
            ListItemStyle::Card => STATUS_BORDER_WIDTH - CARD_BORDER_WIDTH,
            ListItemStyle::Seamless => STATUS_BORDER_WIDTH + 1.0,
        });
        if metrics.horizontal {
            point(px(0.0), inset)
        } else {
            point(inset, px(0.0))
        }
    } else {
        Point::default()
    };
    row = row
        .children(info_bar)
        .child(
            // 用于在预绘制阶段取得整行边界，滚动时鼠标不移动也能同步选中项。
            div().absolute().top_0().left_0().right_0().bottom_0(),
        )
        .child(render_selection_indicator(
            item.history_id,
            selection_number,
            list_item_style,
            status_inset,
            theme,
            selection_window.clone(),
            hover_allowed,
        ));

    if selected && !drag_preview {
        row = row.bg(theme.list_active);
    } else if !metrics.horizontal && list_item_style == ListItemStyle::Card && !drag_preview {
        row = row.bg(theme.foreground.opacity(0.035));
    }
    let item_border_color = theme.border.opacity(0.35);
    row = match list_item_style {
        ListItemStyle::Seamless if metrics.horizontal => {
            row.border_r_1().border_color(item_border_color)
        }
        ListItemStyle::Seamless => row.border_b_1().border_color(item_border_color),
        ListItemStyle::Card => row
            .overflow_hidden()
            .rounded(px(CARD_RADIUS))
            .border(px(CARD_BORDER_WIDTH))
            .border_color(gpui::transparent_black()),
    };
    if !drag_preview && hover_allowed && !selected {
        let hover_color = if metrics.horizontal {
            let surface_theme = crate::window_material::excluded_window_theme(cx);
            let mut color = surface_theme.background;
            color.a = 1.0;
            color
        } else {
            theme.list_hover
        };
        if crate::config_runtime::animation_enabled(cx, crate::config::AnimationKind::ListItemHover)
        {
            row = row.group_hover(
                format!("clipboard-item-hover-{}", item.history_id),
                move |this| this.bg(hover_color),
            );
        } else {
            row = row.hover(move |this| this.bg(hover_color));
        }
    }
    if selected && list_item_style == ListItemStyle::Seamless {
        row = row.child(
            div()
                .absolute()
                .top_0()
                .left(px(1.5))
                .right(px(1.5))
                .bottom_0()
                .border(px(1.5))
                .border_color(cx.theme().list_active_border),
        );
    }
    if selected && !drag_preview {
        if let Some(main_window) = selection_window {
            row = row.child(render_tag_item_drop_overlay(
                item.item_id,
                &item.tag_ids,
                theme,
                main_window,
                cx,
            ));
        }
    }
    row
}

fn render_item_border(
    list_item_style: ListItemStyle,
    status_colors: Option<[gpui::Hsla; 2]>,
    border_color: gpui::Hsla,
    horizontal: bool,
) -> Option<AnyElement> {
    if list_item_style == ListItemStyle::Card {
        return Some(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    if let Some([first, second]) = status_colors
                        && first != second
                    {
                        let axis = if horizontal {
                            gpui::Axis::Horizontal
                        } else {
                            gpui::Axis::Vertical
                        };
                        let scale = window.scale_factor();
                        // 分色位置对齐物理像素，两个区域共用同一个完整描边轮廓。
                        let split = px((f32::from(
                            bounds.origin.along(axis) + bounds.size.along(axis) / 2.0,
                        ) * scale)
                            .round()
                            / scale);
                        let end = bounds.bottom_right();
                        let regions = [
                            (
                                first,
                                gpui::Bounds::from_corners(
                                    bounds.origin,
                                    end.apply_along(axis, |_| split),
                                ),
                            ),
                            (
                                second,
                                gpui::Bounds::from_corners(
                                    bounds.origin.apply_along(axis, |_| split),
                                    end,
                                ),
                            ),
                        ];
                        for (status_color, region) in regions {
                            window.with_content_mask(
                                Some(gpui::ContentMask { bounds: region }),
                                |window| {
                                    paint_card_border(
                                        window,
                                        bounds,
                                        border_color,
                                        Some(status_color),
                                        horizontal,
                                    );
                                },
                            );
                        }
                    } else {
                        paint_card_border(
                            window,
                            bounds,
                            border_color,
                            status_colors.map(|colors| colors[0]),
                            horizontal,
                        );
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        );
    }

    let [first, second] = status_colors?;
    let color = if first == second {
        first.into()
    } else {
        linear_gradient(
            if horizontal { 90.0 } else { 180.0 },
            linear_color_stop(first, 0.49),
            linear_color_stop(second, 0.51),
        )
    };

    let mut border = div().absolute().top_0().left_0().bg(color);
    border = if horizontal {
        border.right_0().h(px(3.))
    } else {
        border.bottom_0().w(px(3.))
    };
    if list_item_style == ListItemStyle::Seamless {
        border = if horizontal {
            border.top(px(1.0))
        } else {
            border.left(px(1.0))
        };
    }
    Some(border.into_any_element())
}

fn paint_card_border(
    window: &mut Window,
    bounds: gpui::Bounds<Pixels>,
    border_color: gpui::Hsla,
    status_color: Option<gpui::Hsla>,
    horizontal: bool,
) {
    let quad = card_border_quad(bounds, border_color, status_color, horizontal);
    window.paint_quad(quad.clone().border_color(border_color));
    if let Some(status_color) = status_color {
        // 官方边框只接受纯色，在圆角范围内分段裁剪，使状态色沿边缘逐渐消失。
        let radius = f32::from(quad.corner_radii.top_left);
        let end = radius + 2.;
        let mut start = 0.;
        while start < end {
            let next = if start == 0. {
                STATUS_BORDER_WIDTH
            } else {
                (start + 1.).min(end)
            };
            let mut clip = bounds;
            if horizontal {
                clip.origin.y += px(start);
                clip.size.height = px(next - start);
            } else {
                clip.origin.x += px(start);
                clip.size.width = px(next - start);
            }
            let color = status_color.opacity(status_border_opacity(start, radius));
            window.with_content_mask(Some(gpui::ContentMask { bounds: clip }), |window| {
                window.paint_quad(quad.clone().border_color(color));
            });
            start = next;
        }
    }
}

fn status_border_opacity(distance: f32, radius: f32) -> f32 {
    ((radius + 2. - distance) / (radius + 2. - STATUS_BORDER_WIDTH).max(1.)).clamp(0., 1.)
}

fn card_border_quad(
    bounds: gpui::Bounds<Pixels>,
    border_color: gpui::Hsla,
    status_color: Option<gpui::Hsla>,
    horizontal: bool,
) -> gpui::PaintQuad {
    let radius = px(CARD_RADIUS)
        .min(bounds.size.width / 2.0)
        .min(bounds.size.height / 2.0);
    let mut widths = gpui::Edges::all(px(CARD_BORDER_WIDTH));
    if status_color.is_some() {
        if horizontal {
            widths.top = px(STATUS_BORDER_WIDTH);
        } else {
            widths.left = px(STATUS_BORDER_WIDTH);
        }
    }
    let color = status_color.unwrap_or(border_color);
    gpui::quad(
        bounds,
        radius,
        gpui::transparent_black(),
        widths,
        color,
        gpui::BorderStyle::Solid,
    )
}

fn item_status_colors(
    is_pinned: bool,
    paste_count: u64,
    (pinned_border, pasted_border): (bool, bool),
    theme: ThemeColor,
    horizontal: bool,
) -> Option<[gpui::Hsla; 2]> {
    match (is_pinned && pinned_border, paste_count > 0 && pasted_border) {
        (true, true) => Some(if horizontal {
            [theme.yellow, theme.blue]
        } else {
            [theme.blue, theme.yellow]
        }),
        (true, false) => Some([theme.blue; 2]),
        (false, true) => Some([theme.yellow; 2]),
        (false, false) => None,
    }
}

fn render_drag_preview(
    drag: &ListItemDrag,
    html_images: &HashMap<PathBuf, Arc<RenderImage>>,
    shortcut: &str,
    cx: &mut Context<ListItemDragPreview>,
) -> AnyElement {
    let Some(preview_size) = drag.preview_size.get() else {
        return div().into_any_element();
    };
    let theme = crate::window_material::excluded_window_theme(cx);
    let preview_background =
        gpui::Hsla::opacity(&theme.background, DRAG_PREVIEW_BACKGROUND_OPACITY);
    let mut item = drag.item.clone();
    item.shortcut = shortcut.to_owned();
    let row_width = if drag.list_item_style == ListItemStyle::Card {
        let inset = if drag.metrics.horizontal {
            f32::from(drag.metrics.horizontal_card_inset)
        } else {
            CARD_HORIZONTAL_INSET
        };
        px((f32::from(preview_size.width) - inset * 2.0).max(1.0))
    } else {
        preview_size.width
    };
    let surface = render_item_surface(
        &item,
        drag.selected,
        drag.selection_number,
        drag.metrics,
        drag.list_item_style,
        &drag.display_previews,
        html_images,
        drag.image.clone(),
        drag.source_app_icon.clone(),
        drag.file_list.clone(),
        &drag.tags,
        Some(row_width),
        true,
        None,
        None,
        false,
        cx,
    );
    let surface = if drag.list_item_style == ListItemStyle::Card {
        surface.bg(preview_background)
    } else {
        surface
    };
    let row = div()
        .relative()
        .h(drag.metrics.content_height)
        .w(row_width)
        .flex_none()
        .child(surface)
        .children(render_item_border(
            drag.list_item_style,
            item_status_colors(
                item.is_pinned,
                item.paste_count,
                crate::config_runtime::item_status_borders(cx),
                theme,
                drag.metrics.horizontal,
            ),
            if drag.selected {
                theme.list_active_border
            } else {
                theme.border
            },
            drag.metrics.horizontal,
        ));
    let card_inset_x = if drag.metrics.horizontal {
        drag.metrics.horizontal_card_inset
    } else {
        px(CARD_HORIZONTAL_INSET)
    };
    let front = if drag.list_item_style == ListItemStyle::Card {
        div()
            .h(preview_size.height)
            .w(preview_size.width)
            .flex_none()
            .px(card_inset_x)
            .py(drag.metrics.card_vertical_inset)
            .child(row)
    } else {
        div()
            .relative()
            .h(preview_size.height)
            .w(preview_size.width)
            .bg(preview_background)
            .child(row)
    };

    let stack_count = drag.stack_count.get();
    if stack_count <= 1 {
        return front.into_any_element();
    }

    // 多选时在当前项后方叠放错位卡片并显示数量，避免平铺多项干扰视线。
    let (card_origin, card_size, radius) = if drag.list_item_style == ListItemStyle::Card {
        (
            point(card_inset_x, drag.metrics.card_vertical_inset),
            size(row_width, drag.metrics.content_height),
            px(CARD_RADIUS),
        )
    } else {
        (point(px(0.0), px(0.0)), preview_size, px(0.0))
    };
    let layer_count = (stack_count - 1).min(DRAG_STACK_MAX_LAYERS);
    let stack_offset = px(drag_stack_offset(stack_count));
    let layer = |offset: Pixels| {
        div()
            .absolute()
            .left(card_origin.x + offset)
            .top(card_origin.y + offset)
            .w(card_size.width)
            .h(card_size.height)
            .rounded(radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
    };
    let badge = div()
        .absolute()
        .top(card_origin.y + px(4.0))
        .right(stack_offset + preview_size.width - card_origin.x - card_size.width + px(4.0))
        .min_w(ui_rem(18.0))
        .h(ui_rem(18.0))
        .px(ui_rem(5.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.primary)
        .text_size(ui_rem(11.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.primary_foreground)
        .child(stack_count.to_string());
    div()
        .relative()
        .w(preview_size.width + stack_offset)
        .h(preview_size.height + stack_offset)
        .children(
            (1..=layer_count)
                .rev()
                .map(|depth| layer(px(depth as f32 * DRAG_STACK_STEP))),
        )
        // 当前项的背景是半透明的，垫一层不透明底色，避免透出后方卡片的边框。
        .child(layer(px(0.0)).border_0())
        .child(div().absolute().top_0().left_0().child(front))
        .child(badge)
        .into_any_element()
}

#[cfg(target_os = "windows")]
fn drag_preview_bounds(
    window: &Window,
    cx: &mut App,
    cursor_offset: Point<Pixels>,
    preview_size: Size<Pixels>,
) -> Option<(Bounds<Pixels>, Option<gpui::DisplayId>, Point<f32>)> {
    let mouse_position = window.mouse_position();
    let window_origin = crate::platform::window::logical_client_origin_on_desktop(window)?;
    let scale_factor = window.scale_factor().max(1.0);
    let converter = crate::platform::window::CoordinateConverter::new(scale_factor);
    let cursor_offset_physical = point(
        converter.logical_to_physical(f32::from(cursor_offset.x)),
        converter.logical_to_physical(f32::from(cursor_offset.y)),
    );
    let bounds = Bounds::new(
        point(
            px(f32::from(window_origin.x) + f32::from(mouse_position.x)
                - f32::from(cursor_offset.x)),
            px(f32::from(window_origin.y) + f32::from(mouse_position.y)
                - f32::from(cursor_offset.y)),
        ),
        preview_size,
    );
    let display_id = window.display(cx).map(|display| display.id());
    Some((bounds, display_id, cursor_offset_physical))
}

fn row_preview_source(item: &ClipboardListItem, active_tab: TabId) -> PreviewSource {
    if active_tab == TabId::Favorites
        && let Some(id) = item.favorite_id
    {
        return PreviewSource::Favorite(id);
    }
    PreviewSource::History(item.history_id)
}

#[derive(Clone)]
pub(in crate::windows::main) struct SpacePreview {
    pane: gpui::WeakEntity<MainWindow>,
    pub(in crate::windows::main) source: PreviewSource,
    bounds: gpui::Bounds<Pixels>,
    item: ClipboardListItem,
    priority: ClipboardDisplayPriority,
}

impl SpacePreview {
    fn allowed(window: &Window, cx: &App) -> bool {
        let service = cx.global::<MainWindowService>();
        config_runtime::preview_trigger(cx) == PreviewTrigger::Space
            && MainWindowService::is_logically_visible(cx)
            && service.blocking_operation.is_none()
            && window.is_window_hovered()
            && !cx.has_active_drag()
            && !MenuService::has_open_menu(cx)
            && window.focused(cx).is_none_or(|focus| {
                service
                    .main_view
                    .as_ref()
                    .is_some_and(|main| main.read(cx).focus_handle == focus)
            })
    }

    pub(in crate::windows::main) fn show(self, toggle: bool, window: &Window, cx: &mut App) {
        if !Self::allowed(window, cx) {
            return;
        }
        let _ = self.pane.update(cx, |main, cx| {
            if main.preview_hover_source == Some(self.source) {
                if toggle {
                    main.hide_hover_preview(self.source, cx);
                }
            } else if let Some(anchor) = PreviewAnchor::from_bounds(window, self.bounds) {
                main.show_hover_preview(
                    self.item,
                    self.source,
                    anchor,
                    PreviewRect::from_window(window),
                    self.priority,
                    cx,
                );
            }
        });
    }
}

// 在所有行完成绘制后同步快捷键，滚动、焦点变化或条目被移除时也会重新判断。
pub(in crate::windows::main) fn space_preview_listener() -> impl IntoElement {
    canvas(
        |_, _, cx| cx.global_mut::<MainWindowService>().space_preview.take(),
        |_, previous, window, cx| {
            let current = cx.global::<MainWindowService>().space_preview.as_ref();
            let enabled = current.is_some() && SpacePreview::allowed(window, cx);
            let changed = match (&previous, current) {
                (Some(old), Some(new)) => old.source != new.source || old.pane != new.pane,
                _ => previous.is_some() || current.is_some(),
            };
            if changed && let Some(previous) = previous {
                cx.defer(move |cx| {
                    let _ = previous
                        .pane
                        .update(cx, |main, cx| main.hide_hover_preview(previous.source, cx));
                });
            }
            crate::hotkey::sync_space_preview(enabled, cx);
            if changed && enabled && crate::hotkey::space_preview_pressed(cx) {
                // 等上一条预览关闭后再读取最新命中项，长按期间系统不会重复发送按下事件。
                window.defer(cx, |window, cx| {
                    if crate::hotkey::space_preview_pressed(cx)
                        && let Some(target) = cx.global::<MainWindowService>().space_preview.clone()
                    {
                        target.show(false, window, cx);
                    }
                });
            }
        },
    )
    .absolute()
}

fn handle_row_hover(
    this: &mut MainWindow,
    hovered: bool,
    row_id: HistoryItemId,
    preview_anchor: &Cell<Option<PreviewAnchor>>,
    preview_item: &ClipboardListItem,
    preview_source: PreviewSource,
    preview_priority: ClipboardDisplayPriority,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) {
    if hovered {
        if this.can_follow_mouse_hover() && this.selected_item_id != Some(row_id) {
            this.select_item(row_id);
            cx.notify();
        }
        if config_runtime::preview_trigger(cx) != PreviewTrigger::Hover {
            return;
        }
        if this.preview_hover_source == Some(preview_source) {
            return;
        }
        if let Some(anchor) = preview_anchor.get() {
            this.show_hover_preview(
                preview_item.clone(),
                preview_source,
                anchor,
                PreviewRect::from_window(window),
                preview_priority,
                cx,
            );
        } else {
            this.begin_hover_preview(preview_source, cx);
        }
    } else {
        this.hide_hover_preview(preview_source, cx);
    }
}

fn with_row_hover(
    row: gpui::Stateful<gpui::Div>,
    row_id: HistoryItemId,
    preview_anchor: Rc<Cell<Option<PreviewAnchor>>>,
    preview_item: ClipboardListItem,
    preview_source: PreviewSource,
    preview_priority: ClipboardDisplayPriority,
    cx: &mut Context<MainWindow>,
) -> gpui::Stateful<gpui::Div> {
    let hover_anchor = preview_anchor.clone();
    let hover_item = preview_item.clone();
    let main_window = cx.entity().downgrade();
    row.on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
        if !*hovered || (window.is_window_hovered() && MenuService::hover_animation_allowed(cx)) {
            handle_row_hover(
                this,
                *hovered,
                row_id,
                &hover_anchor,
                &hover_item,
                preview_source,
                preview_priority,
                window,
                cx,
            );
        }
    }))
    .on_mouse_move_all(move |event, phase, hitbox, window, cx| {
        if phase != gpui::DispatchPhase::Capture
            || event.pressed_button.is_some()
            || cx.has_active_drag()
            || !window.is_window_hovered()
        {
            return;
        }
        let hovered = hitbox.is_hovered(window);
        let Some(main_window) = main_window.upgrade() else {
            return;
        };
        let is_current_source = main_window.read(cx).preview_hover_source == Some(preview_source);
        if hovered == is_current_source
            || !MenuService::hover_animation_allowed(cx)
            || config_runtime::preview_trigger(cx) != PreviewTrigger::Hover
        {
            return;
        }
        let _ = main_window.update(cx, |this, cx| {
            // 按当前命中结果恢复预览，不依赖 GPUI 是否再次发出悬停状态变化。
            if hovered {
                handle_row_hover(
                    this,
                    true,
                    row_id,
                    &preview_anchor,
                    &preview_item,
                    preview_source,
                    preview_priority,
                    window,
                    cx,
                );
            } else {
                this.hide_hover_preview(preview_source, cx);
            }
        });
    })
}

/// 鼠标点击行时执行操作所需的条目信息，左键与中键共用。
#[derive(Clone)]
struct RowMouseTarget {
    main_window: gpui::Entity<MainWindow>,
    row_id: HistoryItemId,
    item_id: ClipboardItemId,
    favorite_id: Option<i64>,
    is_pinned: bool,
}

fn run_row_mouse_behavior(
    this: &mut MainWindow,
    behavior: ClipboardMouseBehavior,
    click_count: usize,
    target: &RowMouseTarget,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) {
    if !this.multi_selected_item_ids.is_empty() {
        this.select_list_item_with_modifiers(target.row_id, Default::default());
        cx.notify();
        return;
    }
    if !behavior.matches_click_count(click_count) {
        return;
    }
    let action = behavior.action();
    // 切换选中状态本身就是修改选中集合，不能先单选当前项。
    if action != ClipboardMouseAction::SelectItem {
        this.select_item(target.row_id);
    }
    match action {
        ClipboardMouseAction::Paste => this.paste_item(target.item_id, cx),
        ClipboardMouseAction::PlainTextPaste => {
            this.paste_selected_item_as_plain_text(false, cx);
        }
        ClipboardMouseAction::Copy => this.copy_item(target.item_id, cx),
        ClipboardMouseAction::SelectItem => {
            this.select_list_item_with_modifiers(target.row_id, Default::default());
        }
        ClipboardMouseAction::PinItem => {
            this.set_item_pinned(target.row_id, target.favorite_id, !target.is_pinned, cx);
        }
        ClipboardMouseAction::FavoriteItem => {
            if let Some(favorite_id) = target.favorite_id {
                let main_window = target.main_window.clone();
                let owner_window = window.window_handle();
                let row_id = target.row_id;
                cx.defer(move |cx| {
                    confirm_remove_from_favorites(
                        main_window,
                        owner_window,
                        favorite_id,
                        row_id,
                        cx,
                    );
                });
            } else {
                this.add_to_favorites(target.item_id, cx);
            }
        }
    }
    cx.notify();
}

fn render_row(
    mut item: ClipboardListItem,
    can_reorder: bool,
    selected_item_id: Option<HistoryItemId>,
    selection_number: Option<usize>,
    multi_selection_active: bool,
    metrics: ListItemMetrics,
    list_item_style: ListItemStyle,
    display_priority: ClipboardDisplayPriority,
    preview_priority: ClipboardDisplayPriority,
    display_previews: Vec<FormatPreview>,
    html_images: &HashMap<PathBuf, Arc<RenderImage>>,
    image: Option<LoadedImagePreview>,
    source_app_icon: Option<Arc<RenderImage>>,
    file_list: Option<gpui::Entity<FileListView>>,
    active_tab: TabId,
    tags: &[Tag],
    reorder_animation: Option<(u64, Pixels)>,
    load_animation: Option<ListItemLoadAnimation>,
    load_offset: Pixels,
    hover_allowed: bool,
    window: &Window,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let list_item_load_enabled =
        crate::config_runtime::animation_enabled(cx, crate::config::AnimationKind::ListItemLoad);
    let list_item_reorder_enabled =
        crate::config_runtime::animation_enabled(cx, crate::config::AnimationKind::ListItemReorder);
    let focused = Some(item.history_id) == selected_item_id;
    let selected = focused || selection_number.is_some();
    let drag_image = image.clone();
    let drag_source_app_icon = source_app_icon.clone();
    let drag_file_list = file_list.clone();
    let drag_display_previews = display_previews.clone();
    let row_id = item.history_id;
    let hover_group = format!("clipboard-item-hover-{row_id}");
    let row_group = if list_item_style == ListItemStyle::Card {
        format!("clipboard-row-hit-area-{row_id}")
    } else {
        hover_group.clone()
    };
    let main_window = cx.entity();
    let hover_actions =
        render_hover_actions(&item, active_tab, hover_allowed, multi_selection_active, cx);
    if display_previews.len() <= 1
        && let Some(hit) = &mut item.search_excerpt
        && (hit.note || show_preview_excerpt(hit, false, display_previews.first()))
    {
        let has_header = !item.note_text.is_empty() && !metrics.shows_only_note(&item.note_text);
        let lines = if hit.note && has_header {
            1
        } else {
            metrics
                .preview_line_count
                .saturating_sub(usize::from(has_header))
                .max(1)
        };
        let width = if metrics.horizontal {
            available_preview_width_with_card_inset(
                load_offset,
                list_item_style,
                metrics.rem_size,
                metrics.horizontal_card_inset,
            )
        } else {
            available_preview_width(load_offset, list_item_style, metrics.rem_size)
        };
        fit_search_excerpt(hit, lines, width, metrics.preview_font_size, window);
    }
    let mut row = render_item_surface(
        &item,
        selected,
        selection_number,
        metrics,
        list_item_style,
        &display_previews,
        html_images,
        image,
        source_app_icon,
        file_list,
        tags,
        None,
        false,
        hover_actions,
        Some(main_window.clone()),
        hover_allowed,
        cx,
    );
    let target_is_pinned = item.is_pinned;
    let preview_anchor = Rc::new(Cell::new(None));
    let preview_item = item.clone();
    let preview_source = row_preview_source(&item, active_tab);

    if !focused && hover_allowed {
        let selection_window = main_window.clone();
        row = row.on_children_prepainted(move |children_bounds, window, _| {
            if !window.is_window_hovered() {
                return;
            }
            if !children_bounds
                .iter()
                .any(|bounds| bounds.contains(&window.mouse_position()))
            {
                return;
            }

            let hitboxes = children_bounds
                .into_iter()
                .map(|bounds| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal))
                .collect::<Vec<_>>();
            let selection_window = selection_window.clone();
            window.on_next_frame(move |window, cx| {
                // 完整帧生成后再检查命中框，让标签面板等遮挡层的 occlude 生效。
                if !window.is_window_hovered()
                    || !hitboxes.iter().any(|hitbox| hitbox.is_hovered(window))
                    || !MenuService::hover_animation_allowed(cx)
                {
                    return;
                }
                let _ = selection_window.update(cx, |this, cx| {
                    if this.selected_item_id != Some(row_id) && this.can_follow_mouse_hover() {
                        this.select_item(row_id);
                        cx.notify();
                    }
                });
            });
        });
    }

    let item_id = item.item_id;
    let favorite_id = item.favorite_id;
    let item_tag_ids = Rc::new(RefCell::new(item.tag_ids.clone()));
    // 右键菜单在 on_mouse_down 中现场构建：此时才能取到完整纯文本来解析链接。
    let menu_item = item.clone();
    let menu_tags = tags.to_vec();
    let mut row = row.id(("clipboard-row", row_id as u64));
    let tag_ids_for_drop_style = item_tag_ids.borrow().clone();
    let tag_ids_for_drop_check = item_tag_ids.borrow().clone();
    row = row
        .drag_over::<TagDrag>(move |this, drag, _, cx| {
            if !tag_ids_for_drop_style.contains(&drag.tag_id) {
                this.bg(cx.theme().drop_target)
            } else {
                this
            }
        })
        .can_drop(move |dragged, _, _| {
            if let Some(drag) = dragged.downcast_ref::<ListItemDrag>() {
                return can_reorder
                    && drag.source_tab == active_tab
                    && !drag.is_multi()
                    && drag.is_pinned == target_is_pinned;
            }
            dragged
                .downcast_ref::<TagDrag>()
                .is_some_and(|drag| !tag_ids_for_drop_check.contains(&drag.tag_id))
        })
        .on_drop(cx.listener(move |this, drag: &TagDrag, _, cx| {
            #[cfg(target_os = "windows")]
            DragPreviewService::hide(cx);
            #[cfg(target_os = "windows")]
            ExternalDragService::cancel(cx);
            cx.stop_propagation();
            if this.cancel_tag_reorder_preview() {
                cx.notify();
            }
            this.add_to_tag(item_id, drag.tag_id, cx);
        }));
    let preview_size = Rc::new(Cell::new(None));
    if can_reorder {
        let drag_data = ListItemDrag {
            source_tab: active_tab,
            history_id: row_id,
            is_pinned: target_is_pinned,
            selected,
            selection_number,
            item: item.clone(),
            metrics,
            list_item_style,
            display_previews: drag_display_previews,
            image: drag_image,
            source_app_icon: drag_source_app_icon,
            file_list: drag_file_list,
            tags: tags.to_vec(),
            preview_size: preview_size.clone(),
            stack_count: Rc::new(Cell::new(1)),
        };
        let drag_window = main_window.clone();
        if list_item_style == ListItemStyle::Seamless {
            let preview_size = preview_size.clone();
            row = row.on_prepaint_bounds(move |prepaint, _, _| {
                preview_size.set(Some(prepaint.size));
            });
        }
        row = row
            .on_drag(
                drag_data,
                move |drag: &ListItemDrag, cursor_offset, window, cx| {
                    cx.stop_propagation();
                    PreviewWindowService::hide(cx);
                    let html_images = drag_window.read(cx).loaded_html_images.clone();
                    // 从多选集合中的一项开始拖拽时，整组作为一次外部拖拽，不做列表内重排。
                    let multi_selected = &drag_window.read(cx).multi_selected_item_ids;
                    let stack_count =
                        if multi_selected.len() > 1 && multi_selected.contains(&drag.history_id) {
                            multi_selected.len()
                        } else {
                            1
                        };
                    drag.stack_count.set(stack_count);
                    if !drag.is_multi() {
                        drag_window.update(cx, |this, cx| {
                            this.begin_reorder_drag(drag.history_id);
                            cx.notify();
                        });
                    }
                    #[cfg(target_os = "windows")]
                    let Some(preview_size) = drag.preview_size.get() else {
                        return cx.new(|_| ListItemDragPreview {
                            drag: drag.clone(),
                            html_images,
                            render_preview: true,
                        });
                    };
                    #[cfg(target_os = "windows")]
                    let Some((initial_bounds, display_id, cursor_offset_physical)) =
                        drag_preview_bounds(window, cx, cursor_offset, {
                            let stack_offset = px(drag_stack_offset(stack_count));
                            size(
                                preview_size.width + stack_offset,
                                preview_size.height + stack_offset,
                            )
                        })
                    else {
                        return cx.new(|_| ListItemDragPreview {
                            drag: drag.clone(),
                            html_images,
                            render_preview: true,
                        });
                    };
                    #[cfg(target_os = "windows")]
                    {
                        let popup_preview = cx.new(|_| ListItemDragPreview {
                            drag: drag.clone(),
                            html_images: html_images.clone(),
                            render_preview: true,
                        });
                        let source_window = window.window_handle();
                        if let Err(error) = DragPreviewService::start_with_callbacks(
                            source_window,
                            popup_preview,
                            initial_bounds,
                            display_id,
                            cursor_offset_physical,
                            drag.metrics.rem_size,
                            reorder::callbacks(
                                &drag_window,
                                drag,
                                crate::platform::window::physical_client_bounds(window).ok(),
                            ),
                            cx,
                        ) {
                            tracing::error!("启动拖拽预览失败：{error}");
                            return cx.new(|_| ListItemDragPreview {
                                drag: drag.clone(),
                                html_images,
                                render_preview: true,
                            });
                        }
                        if drag.is_multi() {
                            match drag_window.read(cx).load_multi_drag_payloads() {
                                Ok((payloads, image_files)) => {
                                    if let Err(error) = ExternalDragService::begin_with_files(
                                        source_window,
                                        payloads,
                                        image_files,
                                        cx,
                                    ) {
                                        tracing::error!("准备多选外部拖拽失败：{error}");
                                    }
                                }
                                Err(error) => {
                                    tracing::error!("读取多选外部拖拽内容失败：{error}");
                                    let translator = i18n::translator(cx);
                                    crate::windows::notification::NotificationService::show_message(
                                        translator.translate("main.multi_selection.drag"),
                                        format!(
                                            "{}：{error}",
                                            translator
                                                .translate("main.multi_selection.drag_failed")
                                        ),
                                        crate::windows::notification::NotificationLevel::Error,
                                        cx,
                                    );
                                }
                            }
                        } else {
                            match drag_window.read(cx).load_drag_payloads(drag.item.item_id) {
                                Ok(payloads) => {
                                    if let Err(error) =
                                        ExternalDragService::begin(source_window, payloads, cx)
                                    {
                                        tracing::error!("准备外部拖拽失败：{error}");
                                    }
                                }
                                Err(error) => tracing::error!("读取外部拖拽内容失败：{error}"),
                            }
                        }
                    }
                    cx.new(|_| ListItemDragPreview {
                        drag: drag.clone(),
                        html_images,
                        render_preview: cfg!(not(target_os = "windows")),
                    })
                },
            )
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<ListItemDrag>, window, cx| {
                    let Some(drag) = event.dragged_item().downcast_ref::<ListItemDrag>() else {
                        return;
                    };
                    if drag.source_tab != this.active_tab || drag.is_multi() {
                        return;
                    }
                    if !event.bounds.contains(&window.mouse_position()) {
                        this.clear_list_drag_hover(row_id);
                        return;
                    }
                    reorder::hover(
                        this,
                        drag,
                        row_id,
                        target_is_pinned,
                        window.mouse_position(),
                        cx,
                    );
                },
            ))
            .on_drop(cx.listener(move |this, drag: &ListItemDrag, window, cx| {
                // 快速拖放可能只有 Drop。已有预览时以蓝框为准。
                if this.list_drop_target.is_none()
                    && this.active_tab == drag.source_tab
                    && this.is_list_drag_source(drag.history_id)
                {
                    reorder::hover(
                        this,
                        drag,
                        row_id,
                        target_is_pinned,
                        window.mouse_position(),
                        cx,
                    );
                }
                reorder::drop_item(this, drag, window, cx);
            }));
    }
    let menu_window = main_window.clone();
    let middle_click_target = RowMouseTarget {
        main_window: main_window.clone(),
        row_id,
        item_id,
        favorite_id,
        is_pinned: target_is_pinned,
    };
    let left_click_target = middle_click_target.clone();
    let row = row
        .on_scroll(cx.listener(move |_, event, window, cx| {
            PreviewWindowService::handle_wheel(preview_source, event, window, cx);
        }))
        .on_aux_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            if !event.is_middle_click() {
                return;
            }
            cx.stop_propagation();
            let behavior = config_runtime::clipboard_config(cx).mouse_middle_behavior;
            run_row_mouse_behavior(
                this,
                behavior,
                event.click_count(),
                &middle_click_target,
                window,
                cx,
            );
        }))
        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
            let behavior = config_runtime::clipboard_config(cx).mouse_left_behavior;
            if !event.standard_click() {
                return;
            }
            let modifiers = event.modifiers();
            if modifiers.control || modifiers.shift {
                this.select_list_item_with_modifiers(row_id, modifiers);
                cx.notify();
                return;
            }
            run_row_mouse_behavior(
                this,
                behavior,
                event.click_count(),
                &left_click_target,
                window,
                cx,
            );
        }))
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            PreviewWindowService::hide(cx);
            let Some(anchor) = logical_to_physical_desktop(window, event.position) else {
                tracing::error!("无法确定菜单位置，未打开剪贴板菜单");
                return;
            };

            let position =
                crate::windows::menu::MenuPosition::new(anchor.x, anchor.y, window.scale_factor());
            let owner_window = window.window_handle();
            if !menu_window.read(cx).multi_selected_item_ids.is_empty() {
                menu_window.update(cx, |this, cx| {
                    this.open_multi_selection_menu(position, Some(owner_window), cx);
                });
                return;
            }
            menu_window.update(cx, |this, _| this.select_item(row_id));
            // 只有捕获时已标记为链接的纯文本内容，才读取完整原文解析链接。
            // 普通文本不触发原始大文本读取，避免右键菜单出现延迟。
            let can_open_in_browser = menu_item.all_format_options.iter().any(|preview| {
                preview.is_restorable
                    && preview.role() == FormatRole::PlainText
                    && preview.content_kind == ContentKind::Link
            });
            let links = if can_open_in_browser {
                menu_window
                    .update(cx, |this, _| {
                        this.item_plain_text(item_id)
                            .ok()
                            .flatten()
                            .map(|text| extract_links(&text))
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let translator = i18n::translator(cx);
            let search_engines = config_runtime::clipboard_config(cx).search_engines_or_default();
            let last_search_engine_template = crate::state_runtime::state(cx)
                .main_window
                .last_search_engine_template;
            let (mut context_menu, format_actions) = if active_tab == TabId::Favorites {
                favorite_item_context_menu(
                    &menu_item,
                    &menu_tags,
                    &translator,
                    display_priority,
                    &search_engines,
                    last_search_engine_template.as_deref(),
                    &links,
                )
            } else {
                history_item_context_menu(
                    &menu_item,
                    &menu_tags,
                    &translator,
                    display_priority,
                    &search_engines,
                    last_search_engine_template.as_deref(),
                    &links,
                )
            };
            {
                let mut items = context_menu.items().to_vec();
                items.push(crate::services::sync::ui::menu(cx));
                context_menu = MenuModel::new(items);
            }
            let text_file_paths = plain_text_file_paths(&menu_item);
            let browser_links = Rc::new(links);
            if active_tab == TabId::Favorites {
                let format_actions = format_actions.clone();
                let item_tag_ids = item_tag_ids.clone();
                let main_window = menu_window.clone();
                let browser_links = browser_links.clone();
                MenuService::open_context_menu(
                    context_menu.clone(),
                    position,
                    move |action, cx| {
                        if crate::services::sync::ui::perform(action.as_str(), item_id, true, cx) {
                            return;
                        }
                        if let Some(index) = action
                            .as_str()
                            .strip_prefix(OPEN_LINK_ACTION_PREFIX)
                            .and_then(|value| value.parse::<usize>().ok())
                        {
                            if let Some(link) = browser_links.get(index) {
                                cx.open_url(link);
                            }
                            return;
                        }
                        if action.as_str() == OPEN_ALL_LINKS_ACTION {
                            for link in browser_links.iter() {
                                cx.open_url(link);
                            }
                            return;
                        }
                        if action.as_str() == PIN_TO_SCREEN_ACTION {
                            crate::windows::sticky::StickyService::open(item_id, cx);
                            return;
                        }
                        if action.as_str() == SPLIT_WORDS_ACTION {
                            crate::windows::sticky::StickyService::open_split(item_id, cx);
                            return;
                        }
                        if action.as_str() == "remove-from-favorites" {
                            if let Some(favorite_id) = favorite_id {
                                confirm_remove_from_favorites(
                                    main_window.clone(),
                                    owner_window,
                                    favorite_id,
                                    row_id,
                                    cx,
                                );
                            }
                            return;
                        }
                        main_window.update(cx, |this, cx| {
                            if action.as_str() == "toggle-pin" {
                                this.set_item_pinned(row_id, favorite_id, !menu_item.is_pinned, cx);
                            } else if action.as_str() == EDIT_ITEM_ACTION {
                                this.edit_item(item_id, cx);
                            } else if action.as_str() == EDIT_NOTE_ACTION {
                                this.edit_note(item_id, cx);
                            } else if action.as_str() == "paste" {
                                this.paste_item(item_id, cx);
                            } else if action.as_str() == "copy" {
                                this.copy_item(item_id, cx);
                            } else if action.as_str() == "add-to-queue" {
                                crate::services::paste_queue::QueueService::add_items(
                                    this.paste_service.clone(),
                                    vec![item_id],
                                    cx,
                                );
                            } else if action.as_str() == OPEN_WITH_DEFAULT_ACTION {
                                this.open_item_with_default(item_id, cx);
                            } else if let Some(index) = action
                                .as_str()
                                .strip_prefix(OPEN_TEXT_PATH_ACTION_PREFIX)
                                .and_then(|value| value.parse::<usize>().ok())
                            {
                                if let Some(path) = text_file_paths.get(index) {
                                    this.open_file_path(path.clone(), cx);
                                }
                            } else if action.as_str() == OPEN_CONTAINING_FOLDER_ACTION {
                                this.open_item_containing_folder(item_id, cx);
                            } else if let Some(index) = action
                                .as_str()
                                .strip_prefix("search-engine-")
                                .and_then(|value| value.parse::<usize>().ok())
                            {
                                this.search_item(item_id, index, cx);
                            } else if let Some(tag_id) = parse_toggle_tag_action(action.as_str()) {
                                let is_selected = item_tag_ids.borrow().contains(&tag_id);
                                if is_selected {
                                    this.remove_from_tag(item_id, tag_id, row_id, cx);
                                    item_tag_ids.borrow_mut().retain(|id| *id != tag_id);
                                } else {
                                    this.add_to_tag(item_id, tag_id, cx);
                                    item_tag_ids.borrow_mut().push(tag_id);
                                }
                            } else if let Some(index) = action
                                .as_str()
                                .strip_prefix("paste-format-")
                                .and_then(|value| value.parse::<usize>().ok())
                                && let Some(format) = format_actions.get(index)
                            {
                                this.paste_item_format(
                                    item_id,
                                    format.format_namespace.clone(),
                                    format.format_key.clone(),
                                    cx,
                                );
                            }
                        });
                    },
                    cx,
                );
            } else {
                let format_actions = format_actions.clone();
                let item_tag_ids = item_tag_ids.clone();
                let main_window = menu_window.clone();
                let browser_links = browser_links.clone();
                MenuService::open_context_menu(
                    context_menu.clone(),
                    position,
                    move |action, cx| {
                        if crate::services::sync::ui::perform(action.as_str(), item_id, false, cx) {
                            return;
                        }
                        if let Some(index) = action
                            .as_str()
                            .strip_prefix(OPEN_LINK_ACTION_PREFIX)
                            .and_then(|value| value.parse::<usize>().ok())
                        {
                            if let Some(link) = browser_links.get(index) {
                                cx.open_url(link);
                            }
                            return;
                        }
                        if action.as_str() == OPEN_ALL_LINKS_ACTION {
                            for link in browser_links.iter() {
                                cx.open_url(link);
                            }
                            return;
                        }
                        if action.as_str() == PIN_TO_SCREEN_ACTION {
                            crate::windows::sticky::StickyService::open(item_id, cx);
                            return;
                        }
                        if action.as_str() == SPLIT_WORDS_ACTION {
                            crate::windows::sticky::StickyService::open_split(item_id, cx);
                            return;
                        }
                        if action.as_str() == "remove-from-favorites" {
                            if let Some(favorite_id) = favorite_id {
                                confirm_remove_from_favorites(
                                    main_window.clone(),
                                    owner_window,
                                    favorite_id,
                                    row_id,
                                    cx,
                                );
                            }
                            return;
                        }
                        main_window.update(cx, |this, cx| {
                            if action.as_str() == "toggle-pin" {
                                this.set_item_pinned(row_id, favorite_id, !menu_item.is_pinned, cx);
                            } else if action.as_str() == ADD_TO_FAVORITES_ACTION {
                                this.add_to_favorites(item_id, cx);
                            } else if action.as_str() == EDIT_ITEM_ACTION {
                                this.edit_item(item_id, cx);
                            } else if action.as_str() == EDIT_NOTE_ACTION {
                                this.edit_note(item_id, cx);
                            } else if let Some(tag_id) = parse_toggle_tag_action(action.as_str()) {
                                let is_selected = item_tag_ids.borrow().contains(&tag_id);
                                if is_selected {
                                    this.remove_from_tag(item_id, tag_id, row_id, cx);
                                    item_tag_ids.borrow_mut().retain(|id| *id != tag_id);
                                } else {
                                    this.add_to_tag(item_id, tag_id, cx);
                                    item_tag_ids.borrow_mut().push(tag_id);
                                }
                            } else if action.as_str() == "paste" {
                                this.paste_item(item_id, cx);
                            } else if action.as_str() == "copy" {
                                this.copy_item(item_id, cx);
                            } else if action.as_str() == "add-to-queue" {
                                crate::services::paste_queue::QueueService::add_items(
                                    this.paste_service.clone(),
                                    vec![item_id],
                                    cx,
                                );
                            } else if action.as_str() == OPEN_WITH_DEFAULT_ACTION {
                                this.open_item_with_default(item_id, cx);
                            } else if let Some(index) = action
                                .as_str()
                                .strip_prefix(OPEN_TEXT_PATH_ACTION_PREFIX)
                                .and_then(|value| value.parse::<usize>().ok())
                            {
                                if let Some(path) = text_file_paths.get(index) {
                                    this.open_file_path(path.clone(), cx);
                                }
                            } else if action.as_str() == OPEN_CONTAINING_FOLDER_ACTION {
                                this.open_item_containing_folder(item_id, cx);
                            } else if let Some(index) = action
                                .as_str()
                                .strip_prefix("search-engine-")
                                .and_then(|value| value.parse::<usize>().ok())
                            {
                                this.search_item(item_id, index, cx);
                            } else if action.as_str() == "delete" {
                                this.delete_item(row_id, cx);
                            } else if let Some(index) = action
                                .as_str()
                                .strip_prefix("paste-format-")
                                .and_then(|value| value.parse::<usize>().ok())
                                && let Some(format) = format_actions.get(index)
                            {
                                this.paste_item_format(
                                    item_id,
                                    format.format_namespace.clone(),
                                    format.format_key.clone(),
                                    cx,
                                );
                            }
                        });
                    },
                    cx,
                );
            }
        });

    let mut row = div()
        .id(("clipboard-row-motion", row_id as u64))
        .relative()
        .h(metrics.content_height)
        .w_full()
        .flex_none()
        .child(row)
        .children(render_item_border(
            list_item_style,
            item_status_colors(
                item.is_pinned,
                item.paste_count,
                crate::config_runtime::item_status_borders(cx),
                cx.theme().colors,
                metrics.horizontal,
            ),
            if selected {
                cx.theme().list_active_border
            } else {
                cx.theme().border.opacity(0.24)
            },
            metrics.horizontal,
        ));
    if hover_allowed
        && crate::config_runtime::animation_enabled(cx, crate::config::AnimationKind::ListItemHover)
    {
        row = row
            .animate_layout(|style, window, cx| {
                let target = if style.inset.top == ui_rem(-2.).into() {
                    -2.
                } else {
                    0.
                };
                style.inset.top =
                    ui_rem(crate::ui::hover_transition(target, 160, window, cx)).into();
            })
            .group_hover(hover_group.clone(), |this| this.top(ui_rem(-2.0)));
    }

    let mut row = div()
        .id(("clipboard-row-hit-area", row_id as u64))
        .relative()
        .h(metrics.content_height)
        .w_full()
        .flex_none()
        .group(row_group)
        .when(list_item_style == ListItemStyle::Seamless, |row| {
            with_row_hover(
                row,
                row_id,
                preview_anchor.clone(),
                preview_item.clone(),
                preview_source,
                preview_priority,
                cx,
            )
        })
        .child(row);
    if can_reorder {
        row = crate::windows::main::window_drag::exclude_from_window_drag(row, main_window.clone());
    }
    let preview_anchor_for_prepaint = preview_anchor.clone();
    let row = row.child(
        canvas(
            move |bounds, window, cx| {
                if let Some(anchor) = PreviewAnchor::from_bounds(window, bounds) {
                    preview_anchor_for_prepaint.set(Some(anchor));
                    PreviewWindowService::update_anchor(preview_source, anchor, cx);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full(),
    );
    let row = with_reorder_animation(
        row.into_any_element(),
        row_id,
        reorder_animation,
        list_item_reorder_enabled,
        metrics.horizontal,
    );
    if list_item_style == ListItemStyle::Card || metrics.horizontal {
        let mut card = div()
            .id(("clipboard-card", row_id as u64))
            .h(metrics.row_height)
            .w_full()
            .flex_none()
            .when(list_item_style == ListItemStyle::Card, |this| {
                this.px(if metrics.horizontal {
                    metrics.horizontal_card_inset
                } else {
                    px(CARD_HORIZONTAL_INSET)
                })
            })
            .py(metrics.card_vertical_inset)
            .group(hover_group)
            .map(|card| {
                with_row_hover(
                    card,
                    row_id,
                    preview_anchor,
                    preview_item,
                    preview_source,
                    preview_priority,
                    cx,
                )
            })
            .child(row);
        if can_reorder {
            let preview_size = preview_size.clone();
            card = gpui_component::ElementExt::on_prepaint(card, move |bounds, _, _| {
                preview_size.set(Some(bounds.size));
            });
        }
        with_load_animation(
            card.into_any_element(),
            row_id,
            load_animation,
            load_offset,
            list_item_load_enabled,
        )
    } else {
        with_load_animation(
            row.into_any_element(),
            row_id,
            load_animation,
            load_offset,
            list_item_load_enabled,
        )
    }
}

fn render_tag_item_drop_overlay(
    item_id: ClipboardItemId,
    item_tag_ids: &[i64],
    theme: ThemeColor,
    main_window: Entity<MainWindow>,
    cx: &App,
) -> AnyElement {
    let mut overlay = crate::window_material::blur_overlay(div(), cx)
        .absolute()
        .inset_0()
        .invisible()
        .flex()
        .items_center()
        .justify_center()
        .px(ui_rem(8.0))
        .bg(gpui::Hsla::opacity(&theme.popover, 0.78))
        .text_size(ui_rem(13.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.foreground)
        .child("松开以添加标签");
    let item_tag_ids_for_style = item_tag_ids.to_vec();
    let item_tag_ids_for_drop = item_tag_ids.to_vec();
    overlay = overlay
        .drag_over::<TagDrag>(move |this, drag, _, _| {
            if !item_tag_ids_for_style.contains(&drag.tag_id) {
                this.visible()
            } else {
                this
            }
        })
        .can_drop(move |dragged, _, _| {
            dragged
                .downcast_ref::<TagDrag>()
                .is_some_and(|drag| !item_tag_ids_for_drop.contains(&drag.tag_id))
        })
        .on_drop(move |drag: &TagDrag, _, cx| {
            #[cfg(target_os = "windows")]
            crate::platform::drag_preview::DragPreviewService::hide(cx);
            cx.stop_propagation();
            let _ = main_window.update(cx, |this, cx| {
                if this.cancel_tag_reorder_preview() {
                    cx.notify();
                }
                this.add_to_tag(item_id, drag.tag_id, cx);
            });
        });
    overlay.into_any_element()
}

fn with_reorder_animation(
    row: AnyElement,
    row_id: HistoryItemId,
    reorder_animation: Option<(u64, Pixels)>,
    animations_enabled: bool,
    horizontal: bool,
) -> AnyElement {
    let Some((generation, offset)) = reorder_animation.filter(|_| animations_enabled) else {
        return row;
    };

    let animation_id = ElementId::NamedChild(
        Arc::new(ElementId::NamedInteger(
            "clipboard-row-reorder".into(),
            row_id as u64,
        )),
        SharedString::from(generation.to_string()),
    );
    OffsetElement {
        element: Some(row),
        offset: point(px(0.0), px(0.0)),
    }
    .with_animation(
        animation_id,
        Animation::new(LIST_REORDER_ANIMATION_DURATION).with_easing(gpui::ease_in_out),
        move |mut this, delta| {
            let offset = px(f32::from(offset) * (1.0 - delta));
            this.offset = if horizontal {
                point(offset, px(0.0))
            } else {
                point(px(0.0), offset)
            };
            this
        },
    )
    .into_any_element()
}

fn with_load_animation(
    row: AnyElement,
    row_id: HistoryItemId,
    load_animation: Option<ListItemLoadAnimation>,
    load_offset: Pixels,
    animations_enabled: bool,
) -> AnyElement {
    let Some(load_animation) = load_animation.filter(|_| animations_enabled) else {
        return row;
    };

    let animation_id = ElementId::NamedChild(
        Arc::new(ElementId::NamedInteger(
            "clipboard-row-load".into(),
            row_id as u64,
        )),
        SharedString::from(format!(
            "{}-{}",
            load_animation.generation, load_animation.order
        )),
    );
    let initial_offset = -load_offset;
    let element = OffsetElement {
        element: Some(row),
        offset: point(initial_offset, px(0.0)),
    };
    let delay = (LIST_ITEM_LOAD_ANIMATION_DELAY * load_animation.order as u32)
        .min(LIST_ITEM_LOAD_ANIMATION_MAX_DELAY);
    let slide_animation =
        Animation::new(LIST_ITEM_LOAD_ANIMATION_DURATION).with_easing(gpui::ease_out_quint());

    if delay.is_zero() {
        element
            .with_animation(animation_id, slide_animation, move |mut this, delta| {
                this.offset = point(px(f32::from(initial_offset) * (1.0 - delta)), px(0.0));
                this
            })
            .into_any_element()
    } else {
        element
            .with_animations(
                animation_id,
                vec![Animation::new(delay), slide_animation],
                move |mut this, animation_index, delta| {
                    if animation_index > 0 {
                        this.offset = point(px(f32::from(initial_offset) * (1.0 - delta)), px(0.0));
                    }
                    this
                },
            )
            .into_any_element()
    }
}

struct OffsetElement {
    element: Option<AnyElement>,
    offset: Point<Pixels>,
}

impl Element for OffsetElement {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut element = self.element.take().expect("列表动画元素只能布局一次");
        let layout_id = element.request_layout(window, cx);
        (layout_id, element)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_offset(self.offset, |window| {
            element.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: gpui::Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        element.paint(window, cx);
    }
}

fn render_loading_row(
    index: usize,
    metrics: ListItemMetrics,
    list_item_style: ListItemStyle,
    theme: ThemeColor,
    translator: &Translator,
) -> AnyElement {
    let mut row = div()
        .id(("clipboard-loading-row", index as u64))
        .h(metrics.content_height)
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .px(ui_rem(10.0))
        .text_size(metrics.preview_font_size)
        .line_height(metrics.preview_line_height)
        .text_color(theme.muted_foreground)
        .child(translator.translate("main.list.loading_row"));
    if list_item_style == ListItemStyle::Card {
        row = row
            .overflow_hidden()
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(theme.border);
    }

    if list_item_style == ListItemStyle::Card || metrics.horizontal {
        div()
            .h(metrics.row_height)
            .w_full()
            .flex_none()
            .when(list_item_style == ListItemStyle::Card, |this| {
                this.px(if metrics.horizontal {
                    metrics.horizontal_card_inset
                } else {
                    px(CARD_HORIZONTAL_INSET)
                })
            })
            .py(metrics.card_vertical_inset)
            .child(row)
            .into_any_element()
    } else {
        row.into_any_element()
    }
}

fn render_placeholder_row(
    metrics: ListItemMetrics,
    list_item_style: ListItemStyle,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let surface = div()
        .border(px(CARD_BORDER_WIDTH))
        .border_color(cx.theme().list_active_border)
        .rounded(px(CARD_RADIUS))
        .on_drop(cx.listener(reorder::drop_item))
        .h(metrics.content_height)
        .w_full()
        .flex_none();
    if list_item_style == ListItemStyle::Card || metrics.horizontal {
        div()
            .h(metrics.row_height)
            .w_full()
            .flex_none()
            .when(list_item_style == ListItemStyle::Card, |this| {
                this.px(if metrics.horizontal {
                    metrics.horizontal_card_inset
                } else {
                    px(CARD_HORIZONTAL_INSET)
                })
            })
            .py(metrics.card_vertical_inset)
            .child(surface)
            .into_any_element()
    } else {
        surface.into_any_element()
    }
}

#[cfg(test)]
pub(in crate::windows::main) mod tests {
    use super::{
        ADAPTIVE_IMAGE_PREVIEW_LINES, ListItemMetrics, estimate_text_lines, file_list_meta_label,
        image_meta_byte_length, image_meta_label, resolve_row_height,
    };
    use crate::config::{CardItemGap, ListItemHeight, ListItemStyle};
    use crate::domain::clipboard::ImageDimensions;
    use crate::i18n::{Locale, Translator};
    use gpui::px;
    use std::collections::HashMap;

    #[cfg(target_os = "windows")]
    pub(in crate::windows::main) fn active_drag_callbacks(
        owner: &gpui::Entity<super::MainWindow>,
        bounds: crate::platform::window::PhysicalClientBounds,
        cx: &gpui::App,
    ) -> crate::platform::drag_preview::DragCallbacks {
        let drag = cx
            .active_drag()
            .unwrap()
            .value
            .downcast_ref::<super::ListItemDrag>()
            .unwrap();
        super::reorder::callbacks(owner, drag, Some(bounds))
    }

    #[test]
    fn card_border_normal_and_selected_colors_are_solid() {
        let bounds = gpui::Bounds::new(
            gpui::point(px(12.0), px(24.0)),
            gpui::size(px(320.0), px(80.0)),
        );
        let normal_color = gpui::Hsla::from(gpui::rgb(0x808080));
        let selected_color = gpui::Hsla::from(gpui::rgb(0x4080ff));
        let normal = super::card_border_quad(bounds, normal_color, None, false);
        for color in [normal_color, selected_color] {
            let quad = super::card_border_quad(bounds, color, None, false);
            assert_eq!(quad.bounds, normal.bounds);
            assert_eq!(quad.corner_radii, normal.corner_radii);
            assert!(quad.background.is_transparent());
            assert_eq!(quad.border_widths, gpui::Edges::all(px(1.5)));
            assert_eq!(quad.border_color, color);
        }
    }

    #[test]
    fn card_border_corner_transition_keeps_a_fixed_pixel_length() {
        let normal_color = gpui::Hsla::from(gpui::rgb(0x4080ff));
        let status_color = gpui::Hsla::from(gpui::rgb(0xf0a000));
        for (width, height) in [(320.0, 80.0), (640.0, 160.0)] {
            for horizontal in [false, true] {
                let bounds = gpui::Bounds::new(
                    gpui::point(px(0.0), px(0.0)),
                    gpui::size(px(width), px(height)),
                );
                let normal = super::card_border_quad(bounds, normal_color, None, horizontal);
                let status =
                    super::card_border_quad(bounds, normal_color, Some(status_color), horizontal);
                assert_eq!(status.bounds, normal.bounds);
                assert_eq!(status.corner_radii, normal.corner_radii);
                assert_eq!(
                    status.border_widths.left,
                    px(if horizontal { 1.5 } else { 3.0 })
                );
                assert_eq!(
                    status.border_widths.top,
                    px(if horizontal { 3.0 } else { 1.5 })
                );
                assert_eq!(status.border_color, status_color);
                let radius = f32::from(status.corner_radii.top_left);
                assert_eq!(super::status_border_opacity(3., radius), 1.);
                assert_eq!(super::status_border_opacity(10., radius), 0.);
            }
        }
    }

    #[test]
    fn card_border_fade_preserves_the_status_color() {
        let color = gpui::Hsla::from(gpui::rgb(0xe48100));
        let faded = color.opacity(super::status_border_opacity(6.5, 8.));
        assert_eq!(faded, color.alpha(0.5));
    }

    #[test]
    fn color_preview_requires_complete_plain_text() {
        use crate::domain::capture::FormatKind;
        use crate::domain::clipboard::{ContentKind, FormatPreview};

        let mut preview = FormatPreview {
            format_namespace: "mime".into(),
            format_key: "text/plain".into(),
            format_name: "纯文本".into(),
            format_order: 0,
            format_kind: FormatKind::Text,
            text: "#00aeeb".into(),
            char_count: 7,
            content_kind: ContentKind::Text,
            html_content: None,
            image_source: None,
            image_dimensions: None,
            is_restorable: true,
        };
        assert!(super::preview_color(Some(&preview)).is_some());
        preview.char_count = 400;
        assert!(super::preview_color(Some(&preview)).is_none());
        preview.char_count = 7;
        preview.format_kind = FormatKind::Html;
        preview.format_key = "text/html".into();
        assert!(super::preview_color(Some(&preview)).is_none());
        assert!(super::preview_color(None).is_none());
    }

    #[test]
    fn lazy_action_width_matches_available_buttons_and_display_settings() {
        use crate::config::{ItemDisplayConfig, ItemDisplayField::*};
        use crate::domain::capture::FormatKind;
        use crate::domain::clipboard::{ClipboardListItem, ContentKind, FormatPreview};
        use crate::windows::main::tabs::TabId;
        let mut item = ClipboardListItem {
            search_excerpt: None,
            history_id: 1,
            item_id: 1,
            favorite_id: None,
            tag_ids: Vec::new(),
            note_text: String::new(),
            preview_text: "链接".into(),
            preview_char_count: 2,
            preview_options: Vec::new(),
            all_format_options: vec![FormatPreview {
                format_namespace: "mime".into(),
                format_key: "text/plain".into(),
                format_name: "纯文本".into(),
                format_order: 0,
                format_kind: FormatKind::Text,
                text: "https://example.com".into(),
                char_count: 19,
                content_kind: ContentKind::Link,
                html_content: None,
                image_source: None,
                image_dimensions: None,
                is_restorable: true,
            }],
            content_kind: ContentKind::Link,
            paste_count: 0,
            is_pinned: false,
            sort_order: 1,
            last_seen_at: 0,
            shortcut: String::new(),
            source_app_name: None,
            source_device_name: None,
            source_app_icon: None,
            is_selected: false,
        };
        let mut display = ItemDisplayConfig::default();
        assert_eq!(
            super::hover_action_fields(&item, TabId::Clipboard, &display),
            vec![Edit, Note, PastePlain, OpenBrowser, Favorite, Pin, Delete]
        );
        display.set_enabled(Note, false);
        assert_eq!(
            super::hover_action_fields(&item, TabId::Favorites, &display),
            vec![Edit, PastePlain, OpenBrowser, Favorite, Pin]
        );
        item.all_format_options[0].is_restorable = false;
        assert_eq!(
            super::hover_action_fields(&item, TabId::Clipboard, &display),
            vec![Favorite, Pin, Delete]
        );
        display.fields.clear();
        assert!(super::hover_action_fields(&item, TabId::Clipboard, &display).is_empty());
    }

    #[test]
    fn file_list_meta_label_includes_file_count() {
        let translator = Translator::builtin(Locale::zh_cn());

        assert_eq!(file_list_meta_label(&translator, 5), "5 文件");
    }

    #[test]
    fn image_meta_label_includes_dimensions() {
        let translator = Translator::builtin(Locale::zh_cn());

        assert_eq!(
            image_meta_label(
                &translator,
                Some(ImageDimensions {
                    width: 1024,
                    height: 1024,
                }),
            ),
            "1024 x 1024"
        );
        assert_eq!(image_meta_label(&translator, None), "图片");
    }

    #[gpui::test]
    fn search_keeps_short_paths_until_the_match_would_be_clipped(cx: &mut gpui::TestAppContext) {
        cx.add_empty_window().update(|window, _| {
            let path = r"C:\Users\Documents\wechat_files\wxid_222\msg\222";
            let mut hit = super::Arc::new(super::SearchExcerpt {
                text: path.into(),
                highlights: path.match_indices("222").map(|(i, _)| i..i + 3).collect(),
                note: false,
            });
            let mut tail_hit = super::Arc::new(super::SearchExcerpt {
                text: format!("{}23423423", "日志上下文".repeat(58)),
                highlights: vec!["日志上下文".repeat(58).len().."日志上下文".repeat(58).len() + 8],
                note: false,
            });
            super::fit_search_excerpt(&mut tail_hit, 3, px(420.), px(16.), window);
            assert!(tail_hit.text.chars().count() > 40);
            assert!(tail_hit.text.chars().count() < 300);
            let highlight = tail_hit.highlights[0].clone();
            assert_eq!(&tail_hit.text[highlight.clone()], "23423423");
            assert!(
                super::measure_text_lines(
                    &tail_hit.text[..highlight.end],
                    px(420.),
                    px(16.),
                    4,
                    window,
                ) <= 3
            );

            super::fit_search_excerpt(&mut hit, 4, px(420.), px(16.), window);
            assert_eq!(hit.text, path);
            super::fit_search_excerpt(&mut hit, 1, px(100.), px(16.), window);
            assert!(hit.text.starts_with("…"));
            assert!(hit.highlights[0].start > "…".len());
            for range in &hit.highlights {
                assert_eq!(&hit.text[range.clone()], "222");
            }
        });
    }

    #[test]
    fn search_keeps_file_and_html_image_previews_for_filename_hits() {
        use super::{ContentKind, FormatKind, FormatPreview, SearchExcerpt, show_preview_excerpt};

        let hit = SearchExcerpt {
            text: "…Grass_edited2222.png".into(),
            highlights: vec![15..19],
            note: false,
        };
        let mut preview = FormatPreview {
            format_namespace: "windows".into(),
            format_key: "CF_HDROP".into(),
            format_name: "CF_HDROP".into(),
            format_order: 0,
            format_kind: FormatKind::FileList,
            text: r#"files:{"files":[{"name":"Grass_edited2222.png"}]}"#.into(),
            char_count: 0,
            content_kind: ContentKind::Image,
            html_content: None,
            image_source: None,
            image_dimensions: None,
            is_restorable: true,
        };
        assert!(!show_preview_excerpt(&hit, false, Some(&preview)));
        preview.content_kind = ContentKind::FileList;
        assert!(!show_preview_excerpt(&hit, false, Some(&preview)));
        preview.format_kind = FormatKind::Html;
        preview.format_key = "registered:HTML Format".into();
        preview.content_kind = ContentKind::Image;
        assert!(!show_preview_excerpt(&hit, false, Some(&preview)));
        preview.content_kind = ContentKind::Mixed;
        assert!(show_preview_excerpt(&hit, false, Some(&preview)));
    }

    #[test]
    fn image_size_uses_raw_payload_or_actual_image_file_bytes() {
        use crate::domain::{capture::FormatKind, clipboard::ImagePreviewSource};

        let inline = ImagePreviewSource::Inline {
            bytes: vec![0; 1234].into(),
        };
        let external = ImagePreviewSource::External {
            dib: None,
            sha256: [0; 32],
            byte_length: 5678,
            relative_path: "图片.raw".into(),
        };
        for (source, expected) in [(&inline, 1234), (&external, 5678)] {
            assert_eq!(
                image_meta_byte_length(FormatKind::Image, Some(source), None),
                Some(expected)
            );
            assert_eq!(
                image_meta_byte_length(FormatKind::FileList, Some(source), None),
                None
            );
            assert_eq!(
                image_meta_byte_length(FormatKind::FileList, Some(source), Some(8192)),
                Some(8192)
            );
        }
        assert_eq!(image_meta_byte_length(FormatKind::Image, None, None), None);
        let translator = Translator::builtin(Locale::zh_cn());
        assert_eq!(
            crate::i18n::file_size(&translator, Some(8192), false),
            "8.0 KB"
        );
    }

    #[test]
    fn fixed_height_presets_use_the_requested_line_count() {
        let large = ListItemMetrics::from_rem_size(
            px(16.0),
            ListItemStyle::Seamless,
            CardItemGap::Eight,
            ListItemHeight::Large,
            8,
        );
        let small = ListItemMetrics::from_rem_size(
            px(16.0),
            ListItemStyle::Seamless,
            CardItemGap::Eight,
            ListItemHeight::Small,
            8,
        );

        assert_eq!(large.preview_line_count, 4);
        assert!(large.show_meta);
        assert_eq!(small.preview_line_count, 2);
        assert!(!small.show_meta);
    }

    #[test]
    fn adaptive_text_lines_are_limited_by_the_configured_maximum() {
        let lines = estimate_text_lines(
            "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz",
            px(100.0),
            px(10.0),
            2,
        );

        assert_eq!(lines, 2);
    }

    #[test]
    fn shaped_text_line_count_includes_automatic_wraps() {
        assert_eq!(super::shaped_line_count([2, 0], 8), 4);
        assert_eq!(super::shaped_line_count([20], 8), 8);
    }

    #[test]
    fn adaptive_row_height_survives_content_cache_cleanup() {
        let mut heights = HashMap::new();
        assert_eq!(
            resolve_row_height(Some(12), Some(px(72.0)), px(240.0), &mut heights),
            px(72.0)
        );
        assert_eq!(
            resolve_row_height(Some(12), None, px(240.0), &mut heights),
            px(72.0)
        );
    }

    #[test]
    fn unmeasured_row_height_uses_placeholder() {
        let mut heights = HashMap::new();
        assert_eq!(
            resolve_row_height(Some(12), None, px(160.0), &mut heights),
            px(160.0)
        );
        assert!(heights.is_empty());
    }

    #[test]
    fn adaptive_row_height_cache_follows_history_id_after_prepend() {
        let mut heights = HashMap::new();
        resolve_row_height(Some(12), Some(px(72.0)), px(240.0), &mut heights);

        assert_eq!(
            resolve_row_height(Some(12), None, px(240.0), &mut heights),
            px(72.0)
        );
        assert_eq!(
            resolve_row_height(Some(99), None, px(240.0), &mut heights),
            px(240.0)
        );
    }

    #[test]
    fn adaptive_metrics_use_a_stable_placeholder_line_count() {
        let metrics = ListItemMetrics::from_rem_size(
            px(16.0),
            ListItemStyle::Card,
            CardItemGap::Eight,
            ListItemHeight::Adaptive,
            8,
        );

        assert_eq!(metrics.preview_line_count, 3);
        assert_eq!(metrics.card_vertical_inset, px(4.0));
    }

    #[test]
    fn adaptive_resource_height_uses_the_large_row_preview_height() {
        let metrics = ListItemMetrics::from_rem_size(
            px(16.0),
            ListItemStyle::Seamless,
            CardItemGap::Eight,
            ListItemHeight::Adaptive,
            20,
        );

        assert_eq!(metrics.resource_preview_height(), px(70.0));
        assert_eq!(metrics.preview_line_count, 3);
    }

    #[test]
    fn adaptive_image_preview_uses_its_intrinsic_aspect_ratio() {
        let metrics = ListItemMetrics::from_rem_size(
            px(16.0),
            ListItemStyle::Seamless,
            CardItemGap::Eight,
            ListItemHeight::Adaptive,
            20,
        );
        let image_metrics = metrics.with_adaptive_image_dimensions(
            ImageDimensions {
                width: 4,
                height: 1,
            },
            px(400.0),
        );

        assert_eq!(image_metrics.preview_height, px(100.0));
        assert_eq!(image_metrics.preview_line_count, 6);
    }

    #[test]
    fn adaptive_image_preview_caps_tall_images_without_changing_their_width() {
        let metrics = ListItemMetrics::from_rem_size(
            px(16.0),
            ListItemStyle::Seamless,
            CardItemGap::Eight,
            ListItemHeight::Adaptive,
            20,
        );
        let image_metrics = metrics.with_adaptive_image_dimensions(
            ImageDimensions {
                width: 1,
                height: 4,
            },
            px(400.0),
        );

        assert_eq!(image_metrics.preview_height, px(140.0));
        assert_eq!(
            image_metrics.preview_line_count,
            ADAPTIVE_IMAGE_PREVIEW_LINES
        );
    }
}

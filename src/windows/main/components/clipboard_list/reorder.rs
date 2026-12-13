use super::*;
use gpui::Axis;

#[cfg(target_os = "windows")]
use crate::platform::{
    drag_preview::{DragCallbacks, DragEnd},
    window::{CoordinateConverter, PhysicalClientBounds},
};

pub(super) fn drop_item(
    main: &mut MainWindow,
    drag: &ListItemDrag,
    _: &mut Window,
    cx: &mut Context<MainWindow>,
) {
    if main.active_tab != drag.source_tab
        || (!drag.is_multi() && !main.is_list_drag_source(drag.history_id))
    {
        return;
    }
    cx.stop_propagation();
    release(main, cx);
}

pub(super) fn release(main: &mut MainWindow, cx: &mut Context<MainWindow>) {
    #[cfg(target_os = "windows")]
    {
        DragPreviewService::hide(cx);
        ExternalDragService::cancel(cx);
    }
    if main.list_drag_source_id.is_some() {
        main.commit_reorder_preview(cx);
    }
}

fn preview(
    main: &mut MainWindow,
    source_id: HistoryItemId,
    target_id: HistoryItemId,
    metrics: ListItemMetrics,
    cx: &mut Context<MainWindow>,
) -> bool {
    if source_id == target_id {
        return false;
    }
    let extent = if metrics.horizontal {
        metrics.horizontal_item_width()
    } else {
        metrics.row_height
    };
    let offsets = main
        .list_reorder_animation
        .as_ref()
        .map(current_reorder_animation_offsets)
        .unwrap_or_default();
    if main.set_reorder_target(
        ListDropTarget {
            source_id,
            target_id,
        },
        extent,
        &offsets,
    ) {
        cx.notify();
        return true;
    }
    false
}

fn list_position(handle: &VirtualListScrollHandle, pointer: Pixels, axis: Axis) -> Pixels {
    pointer - handle.bounds().origin.along(axis) - handle.offset().along(axis)
}

pub(super) fn hover(
    main: &mut MainWindow,
    drag: &ListItemDrag,
    row: HistoryItemId,
    pinned: bool,
    pointer: Point<Pixels>,
    cx: &mut Context<MainWindow>,
) {
    let Some(&current) = main.list_order_positions.get(&drag.history_id) else {
        return;
    };
    // 换位动画可能暂时覆盖占位行。鼠标仍在蓝框内时，保留已经显示的落点。
    let handle = &main.list_scroll_handle;
    if main.list_drop_target.is_some()
        && let (Some(start), Some(end)) =
            (handle.item_offset(current), handle.item_offset(current + 1))
    {
        let axis = if drag.metrics.horizontal {
            Axis::Horizontal
        } else {
            Axis::Vertical
        };
        if (start..end).contains(&list_position(handle, pointer.along(axis), axis)) {
            return;
        }
    }
    let target = if pinned == drag.is_pinned {
        row
    } else if drag.is_pinned {
        main.list_order_ids[current..]
            .iter()
            .copied()
            .take_while(|id| main.loaded_items.get(id).is_some_and(|item| item.is_pinned))
            .last()
            .unwrap_or(drag.history_id)
    } else {
        return;
    };
    if main.list_hovered_item_id != Some(row)
        && preview(main, drag.history_id, target, drag.metrics, cx)
    {
        main.list_hovered_item_id = Some(row);
    }
}

#[cfg(target_os = "windows")]
pub(super) fn callbacks(
    owner: &Entity<MainWindow>,
    drag: &ListItemDrag,
    bounds: Option<PhysicalClientBounds>,
    scale: f32,
) -> DragCallbacks {
    if drag.is_multi() {
        return DragCallbacks::new(|_, _| {});
    }
    let source = drag.history_id;
    let tab = drag.source_tab;
    let metrics = drag.metrics;
    let converter = CoordinateConverter::new(scale);
    let (axis, padding, inset) = if metrics.horizontal {
        (Axis::Horizontal, px(0.), metrics.horizontal_card_inset)
    } else {
        (
            Axis::Vertical,
            metrics.card_vertical_inset,
            metrics.card_vertical_inset,
        )
    };
    let weak = owner.downgrade();
    let mut slots = None;
    let mut last = None;
    let on_move = move |screen: Point<f32>, cx: &mut App| {
        let Some(bounds) = bounds else { return };
        if bounds.contains(screen) {
            slots = None;
            last = None;
            return;
        }
        let pos = converter
            .physical_point_to_logical(screen - point(bounds.left as f32, bounds.top as f32));
        let pointer = px(pos.along(axis));
        if last.replace(pointer) == Some(pointer) {
            return;
        }
        let _ = weak.update(cx, |main, cx| {
            if main.active_tab != tab
                || !main.is_list_drag_source(source)
                || main.list_reorder_commit_pending
            {
                return;
            }
            let Some(&current) = main.list_order_positions.get(&source) else {
                return;
            };
            // 离开窗口后没有行级离开事件，回窗时允许再次命中刚刚让位的条目。
            main.list_hovered_item_id = None;
            let position = list_position(&main.list_scroll_handle, pointer, axis) - padding;
            let range =
                slots.get_or_insert_with(|| DropSlots::visible(main, current, axis, padding));
            let Some(index) = range.index_at(position, inset) else {
                return;
            };
            let Some(&target) = main.list_order_ids.get(index) else {
                return;
            };
            preview(main, source, target, metrics, cx);
        });
    };
    let weak = owner.downgrade();
    DragCallbacks::new(move |end, cx| {
        cx.defer(move |cx| {
            let _ = weak.update(cx, |main, cx| {
                if main.active_tab != tab
                    || !main.is_list_drag_source(source)
                    || main.list_reorder_commit_pending
                {
                    return;
                }
                match end {
                    DragEnd::Released(_) => main.commit_reorder_preview(cx),
                    DragEnd::Cancelled => {
                        if main.cancel_reorder_preview() {
                            cx.notify();
                        }
                    }
                }
            });
        });
    })
    .on_move(on_move)
}

/// 固定出窗时同一分区的可见行分界，避免不同高度的条目换位后落点来回跳动。
#[cfg(target_os = "windows")]
struct DropSlots {
    first: usize,
    boundaries: Vec<Pixels>,
}

#[cfg(target_os = "windows")]
impl DropSlots {
    fn visible(main: &MainWindow, current: usize, axis: Axis, padding: Pixels) -> Self {
        let handle = &main.list_scroll_handle;
        let offset = handle.offset().along(axis) + padding;
        let limit = handle.bounds().size.along(axis);
        let pinned = |index: usize| {
            main.list_order_ids
                .get(index)
                .and_then(|id| main.loaded_items.get(id))
                .map(|item| item.is_pinned)
        };
        let group = pinned(current);
        let mut first = current;
        while first > 0
            && pinned(first - 1) == group
            && handle
                .item_offset(first)
                .is_some_and(|start| start + offset > px(0.))
        {
            first -= 1;
        }
        let boundaries = (first + 1..main.list_order_ids.len())
            .take_while(|&i| pinned(i) == group)
            .map_while(|i| handle.item_offset(i))
            .take_while(|&start| start + offset < limit)
            .collect();
        Self { first, boundaries }
    }

    // 与窗内的卡片命中范围一致，间隙中不换行，越界时停在分区首尾。
    fn index_at(&self, position: Pixels, inset: Pixels) -> Option<usize> {
        let slot = self.boundaries.partition_point(|&start| start <= position);
        if (slot > 0 && position < self.boundaries[slot - 1] + inset)
            || (slot < self.boundaries.len() && position >= self.boundaries[slot] - inset)
        {
            return None;
        }
        Some(self.first + slot)
    }
}

use super::*;
use gpui::Axis;

#[cfg(target_os = "windows")]
use crate::platform::{
    drag_preview::{DragCallbacks, DragEnd},
    window::PhysicalClientBounds,
};

pub(super) fn drop_item(
    main: &mut MainWindow,
    drag: &ListItemDrag,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) {
    if main.active_tab != drag.source_tab
        || (!drag.is_multi() && !main.is_list_drag_source(drag.history_id))
    {
        return;
    }
    cx.stop_propagation();
    release(main, window, cx);
}

pub(super) fn release(main: &mut MainWindow, window: &Window, cx: &mut Context<MainWindow>) {
    #[cfg(target_os = "windows")]
    {
        DragPreviewService::hide(cx);
        ExternalDragService::cancel(cx);
    }
    if main.list_drag_source_id.is_some() {
        let inside = Bounds::new(Point::default(), window.viewport_size())
            .contains(&window.mouse_position());
        finish(main, inside, cx);
    }
}

fn finish(main: &mut MainWindow, inside: bool, cx: &mut Context<MainWindow>) {
    if inside {
        main.commit_reorder_preview(cx);
    } else if main.cancel_reorder_preview() {
        cx.notify();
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
) -> DragCallbacks {
    if drag.is_multi() {
        return DragCallbacks::new(|_, _| {});
    }
    let source = drag.history_id;
    let tab = drag.source_tab;
    let weak = owner.downgrade();
    let on_move = move |screen: Point<f32>, cx: &mut App| {
        if bounds.is_none_or(|bounds| bounds.contains(screen)) {
            return;
        }
        let _ = weak.update(cx, |main, cx| {
            if main.active_tab == tab
                && main.is_list_drag_source(source)
                && !main.list_reorder_commit_pending
                && main.list_drop_target.is_some()
            {
                main.reset_reorder_preview();
                cx.notify();
            }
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
                let inside = matches!(end, DragEnd::Released(Some(position))
                    if bounds.is_some_and(|bounds| bounds.contains(position)));
                finish(main, inside, cx);
            });
        });
    })
    .on_move(on_move)
}

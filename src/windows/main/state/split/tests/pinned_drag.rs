use super::*;

#[derive(Clone, Copy, PartialEq)]
enum PinnedRelease {
    LastPin,
    PastPins,
    Outside,
    OtherWindowFirst,
    Original,
    #[cfg(target_os = "windows")]
    OutsideFlick,
    #[cfg(target_os = "windows")]
    OutsideFirst,
}

#[cfg(target_os = "windows")]
const SOURCE_BOUNDS: crate::platform::window::PhysicalClientBounds =
    crate::platform::window::PhysicalClientBounds {
        left: -1900,
        top: 150,
        right: -180,
        bottom: 1270,
    };

#[cfg(target_os = "windows")]
fn outside_pointer(y: gpui::Pixels) -> gpui::Point<f32> {
    gpui::point(-70., SOURCE_BOUNDS.top as f32 + 2. * f32::from(y))
}

fn drag_first_pin(cx: &mut gpui::TestAppContext, release: PinnedRelease) {
    use gpui::{MouseButton::Left, VisualTestContext, point};

    let fixture = Fixture::new(cx);
    let rows = || {
        fixture
            .history
            .query(&HistoryQuery::default())
            .unwrap()
            .into_iter()
            .map(|row| (row.history_id, row.is_pinned, row.sort_order))
            .collect::<Vec<_>>()
    };
    let initial = rows();
    let ordinary = fixture
        .main
        .read_with(cx, |main, _| main.custom_text_service.clone())
        .create_manual_text("保留在置顶区下方")
        .unwrap();
    for (id, _, _) in initial {
        assert!(fixture.history.set_pinned(id, true).unwrap());
    }
    fixture.main.update(cx, |main, cx| main.refresh_history(cx));
    cx.run_until_parked();
    let before = rows();
    let first = before[0].0;
    let expected = if release == PinnedRelease::Original {
        [first, before[1].0, before[2].0, ordinary]
    } else {
        [before[1].0, before[2].0, first, ordinary]
    };
    let other = (release == PinnedRelease::OtherWindowFirst)
        .then(|| cx.open_window(gpui::size(px(80.), px(80.)), |_, _| gpui::Empty));
    let window = fixture.open_window(cx);
    let [pane, _] = fixture.panes(cx);
    let (start, mut end) = pane.read_with(cx, |pane, _| {
        let handle = &pane.list_scroll_handle;
        let bounds = handle.bounds();
        let center = |i| {
            let y = (handle.item_offset(i).unwrap() + handle.item_offset(i + 1).unwrap()) * 0.5;
            point(bounds.center().x, bounds.origin.y + handle.offset().y + y)
        };
        let target_index = match release {
            PinnedRelease::Original => 0,
            PinnedRelease::PastPins => 3,
            _ => 2,
        };
        (center(0), center(target_index))
    });
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_move(start, None, Modifiers::default());
    visual.simulate_mouse_down(start, Left, Modifiers::default());
    visual.simulate_mouse_move(
        start + point(px(8.), px(0.)),
        Some(Left),
        Modifiers::default(),
    );
    pane.read_with(cx, |pane, cx| {
        assert!(cx.has_active_drag() && pane.is_list_drag_source(first));
    });
    match release {
        #[cfg(target_os = "windows")]
        PinnedRelease::OutsideFlick | PinnedRelease::OutsideFirst => {
            use crate::platform::drag_preview::DragEnd;
            use crate::windows::main::components::clipboard_list::tests::active_drag_callbacks;
            // 测试窗口没有 HWND，提供物理坐标以模拟先出窗、再向下移动。
            visual.simulate_mouse_move(point(px(915.), start.y), Some(Left), Modifiers::default());
            let callbacks = cx.update(|cx| active_drag_callbacks(&pane, SOURCE_BOUNDS, 2., cx));
            cx.update(|cx| callbacks.track(outside_pointer(start.y), cx));
            pane.read_with(cx, |pane, _| assert_eq!(pane.list_order_ids[0], first));
            // 快速松手时，指针的最后位置只会出现在释放事件中。
            if release == PinnedRelease::OutsideFirst {
                cx.update(|cx| callbacks.track(outside_pointer(end.y), cx));
                pane.read_with(cx, |pane, _| assert_eq!(pane.list_order_ids, expected));
            }
            assert_eq!(rows(), before, "预览期间不应写入排序");
            cx.update_window(window, |_, window, cx| {
                cx.stop_active_drag(window);
                callbacks.finish(DragEnd::Released(Some(outside_pointer(end.y))), cx);
            })
            .unwrap();
        }
        _ => {
            visual.simulate_mouse_move(end, Some(Left), Modifiers::default());
            draw_window(window, cx);
            if release == PinnedRelease::Outside {
                end.x = px(1000.);
                visual.simulate_mouse_move(end, Some(Left), Modifiers::default());
                draw_window(window, cx);
            }
            pane.read_with(cx, |pane, _| assert_eq!(pane.list_order_ids, expected));
            assert_eq!(rows(), before, "预览期间不应写入排序");
            if let Some(other) = other {
                let mut popup = VisualTestContext::from_window(other.into(), cx);
                popup.simulate_mouse_up(point(px(20.), px(20.)), Left, Modifiers::default());
                assert!(!cx.update(|cx| cx.has_active_drag()));
            }
            visual.simulate_mouse_up(end, Left, Modifiers::default());
        }
    }
    cx.run_until_parked();
    pane.read_with(cx, |pane, cx| {
        assert!(!cx.has_active_drag());
        assert!(pane.list_drag_source_id.is_none() && pane.list_drop_target.is_none());
        assert!(!pane.list_reorder_commit_pending);
        assert_eq!(pane.list_order_ids, expected);
    });
    let after = rows();
    assert_eq!(after.iter().map(|row| row.0).collect::<Vec<_>>(), expected);
    assert!(after[..3].iter().all(|row| row.1) && !after[3].1);
    if release == PinnedRelease::Original {
        assert_eq!(after, before);
    }
}

#[gpui::test]
fn pinned_drag_commits_first_pin_at_the_end(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::LastPin);
}

#[gpui::test]
fn pinned_drag_over_regular_history_stops_at_last_pin(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::PastPins);
}

#[gpui::test]
fn pinned_drag_keeps_preview_on_release_outside_window(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::Outside);
}

#[gpui::test]
fn pinned_drag_commits_when_another_window_gets_mouse_up_first(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::OtherWindowFirst);
}

#[gpui::test]
fn pinned_drag_released_in_place_keeps_original_order(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::Original);
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn pinned_drag_leaves_window_before_moving_down(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::OutsideFirst);
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn pinned_drag_uses_release_position_between_frames(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::OutsideFlick);
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn pinned_drag_outside_matches_inside_on_each_source_frame(cx: &mut gpui::TestAppContext) {
    use crate::platform::drag_preview::DragEnd;
    use crate::windows::main::components::clipboard_list::tests::active_drag_callbacks;
    use gpui::{MouseButton::Left, point};
    use std::{cell::Cell, rc::Rc};

    let fixture = Fixture::new(cx);
    for row in fixture.history.query(&HistoryQuery::default()).unwrap() {
        assert!(fixture.history.set_pinned(row.history_id, true).unwrap());
    }
    fixture.main.update(cx, |main, cx| main.refresh_history(cx));
    cx.run_until_parked();
    let window = fixture.open_window(cx);
    let [pane, _] = fixture.panes(cx);
    let (before, start, mut path) = pane.read_with(cx, |main, _| {
        let handle = &main.list_scroll_handle;
        let origin = handle.bounds().origin.y + handle.offset().y;
        let gap = main
            .list_layout_cache
            .as_ref()
            .unwrap()
            .key
            .card_item_gap
            .pixels()
            / 2.;
        let mut path = Vec::new();
        for i in 0..3 {
            let y = origin + handle.item_offset(i).unwrap();
            if i > 0 {
                path.extend((-7..=7).map(|d| y + px(gap + d as f32)));
            }
            path.push(
                y + (handle.item_offset(i + 1).unwrap() - handle.item_offset(i).unwrap()) * 0.5,
            );
        }
        (
            main.list_order_ids.clone(),
            point(handle.bounds().center().x, path[0]),
            path,
        )
    });
    let bottom = path.len() - 1;
    path.extend(path.clone().into_iter().rev());
    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    let mut inside = Vec::new();
    for outside in [false, true] {
        visual.simulate_mouse_move(start, None, Modifiers::default());
        visual.simulate_mouse_down(start, Left, Modifiers::default());
        visual.simulate_mouse_move(
            start + point(px(8.), px(0.)),
            Some(Left),
            Modifiers::default(),
        );
        draw_window(window, cx);
        let callbacks = cx.update(|cx| active_drag_callbacks(&pane, SOURCE_BOUNDS, 2., cx));
        let pointer = Rc::new(Cell::new(outside_pointer(start.y)));
        if outside {
            visual.simulate_mouse_move(point(px(915.), start.y), Some(Left), Modifiers::default());
            let sample = pointer.clone();
            cx.update(|cx| callbacks.observe(window, move || Some(sample.get()), cx));
        }
        for (step, &y) in path.iter().enumerate() {
            if outside {
                pointer.set(outside_pointer(y));
            } else {
                visual.simulate_mouse_move(point(start.x, y), Some(Left), Modifiers::default());
            }
            // 官方 GPUI 动画读取测试调度器的时钟，模拟帧本身不会推进时间。
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update_window(window, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap();
            cx.update_window(window, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })
            .unwrap();
            let index = pane.read_with(cx, |main, _| main.list_order_positions[&before[0]]);
            if outside {
                assert_eq!(index, inside[step], "第 {step} 帧，鼠标高度 {y:?}");
            } else {
                inside.push(index);
            }
        }
        assert_eq!(inside[bottom], 2);
        assert_eq!(inside.last(), Some(&0));
        // 取消发生在已换位的状态，验证恢复原序。
        cx.update(|cx| callbacks.track(outside_pointer(path[bottom]), cx));
        pane.read_with(cx, |main, _| {
            assert_eq!(main.list_order_positions[&before[0]], 2)
        });
        cx.update_window(window, |_, window, cx| {
            cx.stop_active_drag(window);
            callbacks.finish(DragEnd::Cancelled, cx);
        })
        .unwrap();
        cx.run_until_parked();
        visual.simulate_mouse_up(start, Left, Modifiers::default());
        draw_window(window, cx);
        pane.read_with(cx, |main, _| assert_eq!(main.list_order_ids, before));
    }
}

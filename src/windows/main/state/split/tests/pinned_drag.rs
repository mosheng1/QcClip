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
    #[cfg(target_os = "windows")]
    Reenter,
    #[cfg(target_os = "windows")]
    Cancel,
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
    let original = [first, before[1].0, before[2].0, ordinary];
    let reordered = [before[1].0, before[2].0, first, ordinary];
    let expected = match release {
        PinnedRelease::Original | PinnedRelease::Outside => original,
        #[cfg(target_os = "windows")]
        PinnedRelease::OutsideFirst | PinnedRelease::OutsideFlick | PinnedRelease::Cancel => {
            original
        }
        _ => reordered,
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
        PinnedRelease::OutsideFirst => {}
        _ => {
            visual.simulate_mouse_move(end, Some(Left), Modifiers::default());
            draw_window(window, cx);
            let preview = if start == end { original } else { reordered };
            pane.read_with(cx, |pane, _| assert_eq!(pane.list_order_ids, preview));
        }
    }
    assert_eq!(rows(), before, "预览期间不应写入排序");
    match release {
        #[cfg(target_os = "windows")]
        PinnedRelease::OutsideFlick
        | PinnedRelease::OutsideFirst
        | PinnedRelease::Reenter
        | PinnedRelease::Cancel => {
            use crate::platform::drag_preview::DragEnd;
            use crate::windows::main::components::clipboard_list::tests::active_drag_callbacks;
            let callbacks = cx.update(|cx| active_drag_callbacks(&pane, SOURCE_BOUNDS, cx));
            // 快速出窗松手时，可能只有释放事件携带窗外坐标。
            if matches!(
                release,
                PinnedRelease::OutsideFirst | PinnedRelease::Reenter
            ) {
                visual.simulate_mouse_move(
                    point(px(915.), start.y),
                    Some(Left),
                    Modifiers::default(),
                );
                cx.update(|cx| callbacks.track(outside_pointer(start.y), cx));
                cx.update(|cx| callbacks.track(outside_pointer(end.y), cx));
                pane.read_with(cx, |pane, _| {
                    assert_eq!(pane.list_order_ids, original);
                    assert!(pane.is_list_drag_source(first) && pane.list_drop_target.is_none());
                });
            }
            assert_eq!(rows(), before, "预览期间不应写入排序");
            if release == PinnedRelease::Reenter {
                draw_window(window, cx);
                visual.simulate_mouse_move(end, Some(Left), Modifiers::default());
                visual.simulate_mouse_up(end, Left, Modifiers::default());
            } else {
                cx.update_window(window, |_, window, cx| {
                    cx.stop_active_drag(window);
                    let outcome = if release == PinnedRelease::Cancel {
                        DragEnd::Cancelled
                    } else {
                        DragEnd::Released(Some(outside_pointer(end.y)))
                    };
                    callbacks.finish(outcome, cx);
                })
                .unwrap();
            }
        }
        _ => {
            if release == PinnedRelease::Outside {
                end.x = px(1000.);
                visual.simulate_mouse_move(end, Some(Left), Modifiers::default());
                draw_window(window, cx);
            }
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
    if expected == original {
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
fn pinned_drag_discards_preview_on_release_outside_window(cx: &mut gpui::TestAppContext) {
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
fn pinned_drag_moving_outside_keeps_original_order(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::OutsideFirst);
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn pinned_drag_released_outside_between_frames_discards_preview(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::OutsideFlick);
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn pinned_drag_can_reorder_after_reentering_window(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::Reenter);
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn pinned_drag_cancel_restores_original_order(cx: &mut gpui::TestAppContext) {
    drag_first_pin(cx, PinnedRelease::Cancel);
}

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{App, BorrowAppContext as _, Context, SpringConfig, SpringState, Window};

use crate::platform::window::BorderlessPopup;

use super::{layout::MenuRect, service::MenuService};

const MENU_ENTRANCE_DURATION: Duration = Duration::from_millis(260);
const SUBMENU_ENTRANCE_DURATION: Duration = Duration::from_millis(220);
// 约 42% 时展开到目标大小，58% 时达到回弹峰值。
const MENU_SPRING: SpringConfig = SpringConfig::new(50.0, 9.0, 1.0);
const MAX_OVERSHOOT: f32 = 14.0;
// 按物理像素判断，避免高 DPI 放大收尾误差。
const SETTLE_DISTANCE_PX: f32 = 2.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MenuEntranceDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy)]
struct MenuFrame {
    bounds: MenuRect,
    opacity: f32,
    settled: bool,
}

impl MenuFrame {
    fn settled(bounds: MenuRect) -> Self {
        Self {
            bounds,
            opacity: 1.0,
            settled: true,
        }
    }
}

/// 原生窗口的展开和内容淡入由同一帧驱动。
#[derive(Default)]
pub(super) struct MenuPopupEntrance {
    target_bounds: Cell<Option<MenuRect>>,
    frame: Rc<Cell<Option<MenuFrame>>>,
}

impl MenuPopupEntrance {
    // 原生窗口只在首次布局时定位，后续重绘沿用同一尺寸，避免内容与窗口分离。
    pub(super) fn target_bounds(&self) -> Option<MenuRect> {
        self.target_bounds.get()
    }

    pub(super) fn current_bounds(&self) -> Option<MenuRect> {
        self.frame.get().map(|frame| frame.bounds)
    }

    pub(super) fn content_opacity(&self) -> f32 {
        self.frame.get().map_or(1.0, |frame| frame.opacity)
    }

    pub(super) fn update_window<V: 'static>(
        &self,
        popup: BorderlessPopup,
        generation: u64,
        level: usize,
        target_bounds: MenuRect,
        initial_bounds: MenuRect,
        screen: MenuRect,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> MenuRect {
        let target = native_bounds(target_bounds);
        self.target_bounds.set(Some(target));
        let animate = cfg!(windows)
            && !cx.reduce_motion()
            && crate::config_runtime::animation_enabled(
                cx,
                crate::config::AnimationKind::MenuPopup,
            );
        let frame = self.frame.clone();
        window.defer(cx, move |window, cx| {
            set_service_bounds(cx, generation, level, target);
            if animate {
                // 在隐藏状态直接定位到展开起点，不先创建整块菜单大小的可见框架。
                let first =
                    entrance_frame(initial_bounds, target, screen, 0.0, window.scale_factor());
                let bounds = first.bounds;
                if popup.prepare_to_physical_bounds(
                    window,
                    cx,
                    bounds.x,
                    bounds.y,
                    bounds.width,
                    bounds.height,
                ) {
                    let duration = entrance_duration(bounds, target, window.scale_factor(), level);
                    frame.set(Some(first));
                    popup.set_visible(window, true);
                    animate_bounds(
                        window,
                        popup,
                        initial_bounds,
                        target,
                        screen,
                        duration,
                        Instant::now(),
                        frame,
                    );
                    return;
                }
            }
            show_complete(popup, window, cx, target, &frame);
        });
        target
    }
}

fn entrance_duration(first: MenuRect, target: MenuRect, scale: f32, level: usize) -> Duration {
    // 取移动最远的角，按逻辑像素计算，兼顾从点击位置展开和只向单侧展开的菜单。
    let dx = (first.x - target.x)
        .abs()
        .max((first.right() - target.right()).abs());
    let dy = (first.y - target.y)
        .abs()
        .max((first.bottom() - target.bottom()).abs());
    let distance = dx.hypot(dy) / scale;
    // 常规菜单（约 200 × 250）沿用原节奏，行程越长，时长增长越缓。
    let factor = (0.4 + 0.6 * (distance / 275.0).sqrt()).clamp(0.77, 1.19);
    let base = if level == 0 {
        MENU_ENTRANCE_DURATION
    } else {
        SUBMENU_ENTRANCE_DURATION
    };
    base.mul_f32(factor)
}

fn animate_bounds(
    window: &Window,
    popup: BorderlessPopup,
    initial: MenuRect,
    target: MenuRect,
    screen: MenuRect,
    duration: Duration,
    start: Instant,
    frame: Rc<Cell<Option<MenuFrame>>>,
) {
    // GPUI 在绘制前执行回调，避免定时器在两次绘制之间提前移动窗口。
    window.on_next_frame(move |window, cx| {
        let progress = (start.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.0);
        let next = entrance_frame(initial, target, screen, progress, window.scale_factor());
        let previous = frame.replace(Some(next));
        let bounds = next.bounds;
        if previous.is_none_or(|last| last.bounds != bounds) {
            if !popup.set_animation_bounds(
                window,
                cx,
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
            ) {
                show_complete(popup, window, cx, target, &frame);
                return;
            }
        } else if previous.is_some_and(|last| last.opacity != next.opacity) {
            window.refresh();
        }
        if !next.settled {
            animate_bounds(
                window, popup, initial, target, screen, duration, start, frame,
            );
        }
    });
}

fn show_complete(
    popup: BorderlessPopup,
    window: &mut Window,
    cx: &mut App,
    bounds: MenuRect,
    frame: &Cell<Option<MenuFrame>>,
) {
    frame.set(Some(MenuFrame::settled(bounds)));
    if !popup.resize_to_physical_bounds(window, cx, bounds.x, bounds.y, bounds.width, bounds.height)
    {
        popup.set_visible(window, true);
        window.refresh();
    }
}

fn entrance_frame(
    initial: MenuRect,
    target: MenuRect,
    screen: MenuRect,
    progress: f32,
    scale: f32,
) -> MenuFrame {
    if progress >= 1.0 {
        return MenuFrame::settled(target);
    }
    let start = SpringState {
        position: 0.14,
        velocity: 0.0,
    };
    let spring = MENU_SPRING.step(start, 1.0, progress);
    if spring.velocity < 0.0 && spring.position <= 1.0 {
        return MenuFrame::settled(target);
    }
    let reveal = spring.position;
    // 在限幅后平滑收尾，避免长菜单在峰值附近停留过久，最后一帧才收回几像素。
    let rebound = smoothstep(((1.0 - progress) / 0.44).min(1.0));
    // 每条边按实际可用空间限制过冲，贴边只收敛该方向，其他方向仍可回弹。
    let edge = |from: f32, to: f32, room: f32| {
        let offset = (from - to) * (1.0 - reveal);
        if reveal <= 1.0 {
            return (to + offset).round();
        }
        let limit = (room - 1.0).clamp(0.0, MAX_OVERSHOOT * scale);
        if limit == 0.0 {
            return to;
        }
        (to + limit * (offset / limit).tanh() * rebound).round()
    };
    // 先取整四条边，再求宽高，避免向左、向上展开时锚定边来回跳动一个像素。
    let left = edge(initial.x, target.x, target.x - screen.x);
    let top = edge(initial.y, target.y, target.y - screen.y);
    let right = edge(
        initial.right(),
        target.right(),
        screen.right() - target.right(),
    );
    let bottom = edge(
        initial.bottom(),
        target.bottom(),
        screen.bottom() - target.bottom(),
    );
    // 只在回程合并最后的微小位移，避免某条边在取整后停留数帧再单独缩回。
    if spring.velocity < 0.0
        && (left - target.x).abs() <= SETTLE_DISTANCE_PX
        && (top - target.y).abs() <= SETTLE_DISTANCE_PX
        && (right - target.right()).abs() <= SETTLE_DISTANCE_PX
        && (bottom - target.bottom()).abs() <= SETTLE_DISTANCE_PX
    {
        return MenuFrame::settled(target);
    }
    // 向上或向左展开时只在最后一小段随窗口滑入，越过目标后不再降低透明度。
    let travel = (initial.x - target.x)
        .abs()
        .max((initial.y - target.y).abs())
        * (1.0 - reveal).max(0.0)
        / scale;
    let fade = (progress * 2.0).min(1.0 - travel / 18.0).max(0.0);
    MenuFrame {
        bounds: MenuRect::new(left, top, right - left, bottom - top),
        opacity: smoothstep(fade),
        settled: false,
    }
}

fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn set_service_bounds(cx: &mut App, generation: u64, level: usize, bounds: MenuRect) {
    cx.update_global::<MenuService, _>(|service, _| {
        service.set_window_bounds(generation, level, bounds);
    });
}

fn native_bounds(bounds: MenuRect) -> MenuRect {
    MenuRect::new(
        bounds.x.round(),
        bounds.y.round(),
        bounds.width.round().max(1.0),
        bounds.height.round().max(1.0),
    )
}

pub(super) fn vertical_entrance_direction(
    anchor_y: f32,
    target_bounds: MenuRect,
) -> MenuEntranceDirection {
    if target_bounds.y >= anchor_y {
        MenuEntranceDirection::Down
    } else {
        MenuEntranceDirection::Up
    }
}

pub(super) fn animated_content_bounds(
    target_bounds: MenuRect,
    direction: MenuEntranceDirection,
    progress: f32,
) -> MenuRect {
    let progress = progress.clamp(0.0, 1.0);
    match direction {
        MenuEntranceDirection::Down => MenuRect::new(
            target_bounds.x,
            target_bounds.y,
            target_bounds.width,
            animated_size(target_bounds.height, progress),
        ),
        MenuEntranceDirection::Up => {
            let height = animated_size(target_bounds.height, progress);
            MenuRect::new(
                target_bounds.x,
                target_bounds.bottom() - height,
                target_bounds.width,
                height,
            )
        }
        MenuEntranceDirection::Right => MenuRect::new(
            target_bounds.x,
            target_bounds.y,
            animated_size(target_bounds.width, progress),
            target_bounds.height,
        ),
        MenuEntranceDirection::Left => {
            let width = animated_size(target_bounds.width, progress);
            MenuRect::new(
                target_bounds.right() - width,
                target_bounds.y,
                width,
                target_bounds.height,
            )
        }
    }
}

pub(super) fn submenu_content_bounds(
    target_bounds: MenuRect,
    item_bounds: MenuRect,
    direction: MenuEntranceDirection,
    progress: f32,
) -> MenuRect {
    let progress = progress.clamp(0.0, 1.0);
    let (start_left, start_right) = match direction {
        MenuEntranceDirection::Right => (item_bounds.right() - 1.0, item_bounds.right()),
        MenuEntranceDirection::Left => (item_bounds.x, item_bounds.x + 1.0),
        MenuEntranceDirection::Up | MenuEntranceDirection::Down => {
            (item_bounds.x, item_bounds.right())
        }
    };
    let left = interpolate(start_left, target_bounds.x, progress);
    let right = interpolate(start_right, target_bounds.right(), progress);
    let top = interpolate(item_bounds.y, target_bounds.y, progress);
    let bottom = interpolate(item_bounds.bottom(), target_bounds.bottom(), progress);
    MenuRect::new(left, top, right - left, bottom - top)
}

pub(super) fn point_anchored_content_bounds(
    target_bounds: MenuRect,
    anchor_x: f32,
    anchor_y: f32,
    progress: f32,
) -> MenuRect {
    let progress = progress.clamp(0.0, 1.0);
    let (left, right) =
        point_anchored_axis(target_bounds.x, target_bounds.right(), anchor_x, progress);
    let (top, bottom) =
        point_anchored_axis(target_bounds.y, target_bounds.bottom(), anchor_y, progress);
    MenuRect::new(left, top, right - left, bottom - top)
}

fn animated_size(target_size: f32, progress: f32) -> f32 {
    (target_size * progress).max(1.0)
}

fn interpolate(start: f32, end: f32, progress: f32) -> f32 {
    start + (end - start) * progress
}

fn point_anchored_axis(
    target_start: f32,
    target_end: f32,
    anchor: f32,
    progress: f32,
) -> (f32, f32) {
    let anchor = anchor.clamp(target_start, target_end);
    let start = interpolate(anchor, target_start, progress);
    let end = interpolate(anchor, target_end, progress);
    if end - start >= 1.0 || target_end - target_start <= 1.0 {
        return (start, end);
    }
    let start = (anchor - 0.5).clamp(target_start, target_end - 1.0);
    (start, start + 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_tracks_travel_independent_of_direction_and_dpi() {
        let target = MenuRect::new(0.0, 0.0, 200.0, 300.0);
        let short = entrance_duration(MenuRect::new(0.0, 0.0, 200.0, 200.0), target, 1.0, 0);
        let normal = entrance_duration(MenuRect::new(0.0, 0.0, 200.0, 25.0), target, 1.0, 0);
        let upward = entrance_duration(
            MenuRect::new(0.0, 550.0, 400.0, 50.0),
            MenuRect::new(0.0, 0.0, 400.0, 600.0),
            2.0,
            0,
        );
        let long = entrance_duration(
            MenuRect::new(0.0, 0.0, 200.0, 25.0),
            MenuRect::new(0.0, 0.0, 200.0, 600.0),
            1.0,
            0,
        );
        assert!(short < normal && normal < long);
        assert_eq!(normal, upward);
    }

    #[test]
    fn spring_finishes_both_edges_together_on_return() {
        let screen = MenuRect::new(0.0, 0.0, 2560.0, 1440.0);
        let target = MenuRect::new(200.0, 160.0, 301.0, 374.0);
        let initial = MenuRect::new(target.x, target.y, 1.0, 1.0);
        // 实测回程在 223ms 时宽高还差 1、2 像素，不能等下一次重绘再收缩。
        let progress =
            Duration::from_millis(223).as_secs_f32() / MENU_ENTRANCE_DURATION.as_secs_f32();
        let frame = entrance_frame(initial, target, screen, progress, 1.5);
        assert_eq!(frame.bounds, target);
        assert!(frame.settled);
    }

    #[test]
    fn spring_rebounds_without_dimming_or_moving_anchor() {
        let screen = MenuRect::new(0.0, 0.0, 1920.0, 1080.0);
        let target = MenuRect::new(400.0, 6.0, 240.0, 800.0);
        let initial = MenuRect::new(target.right() - 1.0, target.bottom() - 1.0, 1.0, 1.0);
        let mut opacity = 0.0;
        let mut overshot = false;
        for step in 0..100 {
            let frame = entrance_frame(initial, target, screen, step as f32 / 100.0, 1.0);
            assert_eq!(frame.bounds.right(), target.right());
            assert_eq!(frame.bounds.bottom(), target.bottom());
            assert!(frame.bounds.x > 0.0 && frame.bounds.y > 0.0);
            assert!(frame.opacity >= opacity);
            opacity = frame.opacity;
            overshot |= frame.bounds.x <= target.x - 8.0 && frame.bounds.y < target.y;
        }
        assert!(overshot);
        let last = entrance_frame(initial, target, screen, 1.0, 1.0);
        assert!(last.settled);
        assert_eq!(last.bounds, target);
        assert_eq!(last.opacity, 1.0);
    }
}

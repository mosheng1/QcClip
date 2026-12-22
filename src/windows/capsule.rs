//! 顶部胶囊只管理同一窗口的尺寸、定位和绘制，内容与交互由使用方提供。
use crate::{
    config::AnimationKind,
    config_runtime,
    platform::window::{self, BorderlessPopup, DisplayPlacement, PhysicalDisplayBounds as Area},
};
use gpui::{App, Bounds, Pixels, SpringConfig, SpringState, Window, point, px, size};
use std::{cell::Cell, rc::Rc, time::Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    Minimal,
    Compact,
    Expanded,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Frame {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

fn place(area: Area, scale: f32, width: f32, height: f32) -> Frame {
    let gap = (10. * scale)
        .round()
        .min(area.height / 4.)
        .min(area.width / 4.);
    let width = (width * scale)
        .round()
        .clamp(1., (area.width - gap * 2.).max(1.));
    let height = (height * scale)
        .round()
        .clamp(1., (area.height - gap).max(1.));
    Frame {
        x: (area.x + (area.width - width) / 2.).round(),
        y: area.y.round(),
        width,
        height,
    }
}

#[derive(Clone, Copy)]
struct Motion {
    width: SpringState,
    height: SpringState,
}
impl Motion {
    fn new((width, height): (f32, f32)) -> Self {
        Self {
            width: SpringState {
                position: width,
                velocity: 0.,
            },
            height: SpringState {
                position: height,
                velocity: 0.,
            },
        }
    }
    fn advance(&mut self, target: (f32, f32), dt: f32) -> bool {
        const SPRING: SpringConfig = SpringConfig::new(820., 44., 1.);
        for (axis, end) in [(&mut self.width, target.0), (&mut self.height, target.1)] {
            *axis = SPRING.step(*axis, end, dt);
            if (axis.position - end).abs() < 0.15 && axis.velocity.abs() < 6. {
                *axis = SpringState {
                    position: end,
                    velocity: 0.,
                };
            }
        }
        self.width.position == target.0
            && self.height.position == target.1
            && self.width.velocity == 0.
            && self.height.velocity == 0.
    }
}

pub(crate) struct Capsule {
    pub form: Form,
    motion: Rc<Cell<Motion>>,
    generation: Rc<Cell<u64>>,
    display_id: Option<gpui::DisplayId>,
}
fn animations_enabled(cx: &App) -> bool {
    !cx.reduce_motion() && config_runtime::animation_enabled(cx, AnimationKind::WindowVisibility)
}

impl Capsule {
    pub fn new(form: Form, target: (f32, f32), cx: &App) -> Self {
        // 从顶边短条展开，避免首次创建时窗口已是目标大小而跳过入场动画。
        let initial = if animations_enabled(cx) {
            (48., 6.)
        } else {
            target
        };
        Self {
            form,
            motion: Rc::new(Cell::new(Motion::new(initial))),
            generation: Rc::default(),
            display_id: None,
        }
    }
    pub fn initial_bounds(&self, area: DisplayPlacement, cx: &App) -> Bounds<Pixels> {
        let s = area.scale_factor;
        let m = self.motion.get();
        let f = place(
            area.bounds,
            s * crate::ui::scale::theme_scale(cx),
            m.width.position,
            m.height.position,
        );
        Bounds::new(
            point(px(f.x / s), px(f.y / s)),
            size(px(f.width / s), px(f.height / s)),
        )
    }

    pub fn show(
        &mut self,
        form: Form,
        target: (f32, f32),
        area: DisplayPlacement,
        w: &mut Window,
        cx: &mut App,
    ) {
        self.form = form;
        let _ = window::set_window_rendering_enabled(w, true);
        let scale = area.scale_factor * crate::ui::scale::theme_scale(cx);
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let transition = Transition {
            motion: self.motion.clone(),
            generation: self.generation.clone(),
            id: generation,
            target,
            area: area.bounds,
            scale,
            form,
        };
        let current = self.motion.get();
        let animate = animations_enabled(cx)
            && (current.width.position != target.0 || current.height.position != target.1);
        if animate {
            // 首帧先在目标屏定位并同步 DPI，再继续该屏上的尺寸动画。
            if self.display_id != Some(area.display_id) {
                let f = transition.frame();
                BorderlessPopup.resize_to_physical_bounds(w, cx, f.x, f.y, f.width, f.height);
            }
            transition.schedule(w, Instant::now());
        } else {
            self.motion.set(Motion::new(target));
            let f = transition.frame();
            BorderlessPopup.resize_to_physical_bounds(w, cx, f.x, f.y, f.width, f.height);
            transition.settle(w);
        }
        self.display_id = Some(area.display_id);
        w.refresh();
    }
}

struct Transition {
    motion: Rc<Cell<Motion>>,
    generation: Rc<Cell<u64>>,
    id: u64,
    target: (f32, f32),
    area: Area,
    scale: f32,
    form: Form,
}
impl Transition {
    fn frame(&self) -> Frame {
        let m = self.motion.get();
        place(self.area, self.scale, m.width.position, m.height.position)
    }
    fn schedule(self, w: &Window, last: Instant) {
        w.on_next_frame(move |w, cx| {
            if self.generation.get() != self.id {
                return;
            }
            let now = Instant::now();
            let previous = self.frame();
            // 转向时沿用两个轴的当前位置和速度，不从上一个预设大小重新起跳。
            let mut m = self.motion.get();
            let done = m.advance(
                self.target,
                now.duration_since(last).as_secs_f32().min(0.04),
            );
            self.motion.set(m);
            let f = self.frame();
            if previous != f
                && !BorderlessPopup.set_animation_bounds(w, cx, f.x, f.y, f.width, f.height)
            {
                self.motion.set(Motion::new(self.target));
                let f = self.frame();
                BorderlessPopup.resize_to_physical_bounds(w, cx, f.x, f.y, f.width, f.height);
                self.settle(w);
            } else if done {
                self.settle(w);
            } else {
                self.schedule(w, now);
            }
        });
    }
    fn settle(self, w: &Window) {
        if self.form != Form::Minimal {
            return;
        }
        // 帧回调先于绘制执行，等静态画面提交后再停绘，避免覆盖新的展开请求。
        w.on_next_frame(move |w, _| {
            w.on_next_frame(move |w, _| {
                if self.generation.get() == self.id {
                    let _ = window::set_window_rendering_enabled(w, false);
                }
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_resize_keeps_the_top_center_and_settles() {
        let area = Area {
            x: -1920.,
            y: -300.,
            width: 1920.,
            height: 1080.,
        };
        let mut m = Motion::new((112., 32.));
        for _ in 0..4 {
            m.advance((376., 360.), 1. / 60.);
        }
        let mid = m.width.position;
        assert!(mid > 112. && mid < 376.);
        m.advance((112., 32.), 0.001);
        assert!(m.width.position > mid, "转向的第一帧应保留原有速度");
        for _ in 0..60 {
            let done = m.advance((112., 32.), 1. / 60.);
            let f = place(area, 1.5, m.width.position, m.height.position);
            assert_eq!(f.y, area.y);
            assert!((f.x + f.width / 2. + 960.).abs() <= 0.5);
            if done {
                assert_eq!((f.width, f.height), (168., 48.));
                return;
            }
        }
        panic!("弹簧未停止");
    }
    #[test]
    fn small_work_area_limits_both_dimensions() {
        let area = Area {
            x: 0.,
            y: 40.,
            width: 600.,
            height: 440.,
        };
        let f = place(area, 2., 376., 360.);
        assert_eq!((f.x, f.y, f.width, f.height), (20., 40., 560., 420.));
    }
}

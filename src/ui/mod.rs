pub mod common;
pub(crate) mod fonts;
pub mod html;
pub mod icon;
pub mod scale;
pub mod single_select;
pub mod smooth_scroll;
pub mod theme;

pub use common::{divider, titlebar_button};
pub use icon::{hover_icon, hover_icon_path, icon};
pub use single_select::{SingleSelectOption, single_select, single_select_grid};

/// 每个带 ID 的悬停控件独立采样，过渡期间由 Kit 请求下一帧。
pub(crate) fn hover_transition(
    target: f32,
    millis: u64,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> f32 {
    use gpui::base::motion::{Transition, transition};
    transition(
        "hover",
        target,
        Transition::new(std::time::Duration::from_millis(millis)).ease(gpui::ease_in_out),
        window,
        cx,
    )
}

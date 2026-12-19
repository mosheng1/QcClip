#![cfg(windows)]
use gpui_kit::{
    AppContext, Bounds, Context, ImageId, IntoElement, ParentElement, Render, Styled, Window,
    WindowBounds, WindowOptions, application, canvas, div, point, px, rgb, size,
};
struct Sample {
    radius: f32,
    offset: f32,
    cached: bool,
}
impl Render for Sample {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let radius = self.radius;
        let mut overlay = div()
            .absolute()
            .left(px(self.offset))
            .top(px(10.))
            .w(px(80.))
            .h(px(80.))
            .rounded(px(12.));
        overlay.style().backdrop_blur = Some(px(radius));
        let mut root = div().size_full().bg(rgb(0)).child(
            div()
                .absolute()
                .left(px(60.))
                .top_0()
                .bottom_0()
                .w(px(100.))
                .bg(rgb(0xffffff)),
        );
        if self.cached {
            root = root.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        window.paint_image_blur(bounds, ImageId(37), px(radius))
                    },
                )
                .absolute()
                .inset_0(),
            );
        } else {
            root = root.child(overlay);
        }
        root.child(
            div()
                .absolute()
                .left(px(56.))
                .top(px(20.))
                .w(px(8.))
                .h(px(8.))
                .bg(rgb(0xff0000)),
        )
    }
}
#[test]
#[ignore = "需要 Windows D3D11 桌面"]
fn gpu_blur_pixels() {
    let done = std::rc::Rc::new(std::cell::Cell::new((false, 0)));
    let ok = done.clone();
    application().run(move |cx| {
        let win = cx
            .open_window_sync(
                WindowOptions {
                    show: false,
                    focus: false,
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(100.), px(100.)),
                        size(px(240.), px(180.)),
                    ))),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_| Sample {
                        radius: 8.,
                        offset: 20.,
                        cached: false,
                    })
                },
            )
            .unwrap();
        win.update(cx, |_, window, _| window.resize(size(px(260.), px(200.))))
            .unwrap();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            cx.update(|cx| {
                // 黑白分界位于横坐标 60，检查浮层移开后、半径变化前后及红色前景。
                let mut values = vec![];
                let mut jump = 0;
                for (cached, offset, radius) in [
                    (false, 20., 8.),
                    (false, 90., 8.),
                    (true, 20., 4.),
                    (true, 20., 4.),
                    (true, 20., 16.),
                    (true, 20., 48.),
                ] {
                    win.update(cx, |view, _, cx| {
                        *view = Sample {
                            radius,
                            offset,
                            cached,
                        };
                        cx.notify();
                    })
                    .unwrap();
                    let pair = cx
                        .update_window(win.into(), |_, window, cx| {
                            window.draw(cx).clear(cx);
                            let img = window.render_to_image().unwrap();
                            let scale = window.scale_factor();
                            let pixel = |x: f32, y: f32| {
                                img.get_pixel((x * scale) as u32, (y * scale) as u32).0
                            };
                            if radius == 48. {
                                // 大半径模糊后的黑白边界应连续过渡，不应出现周期性台阶。
                                jump = (30..90)
                                    .map(|x| {
                                        pixel(x as f32, 50.)[0]
                                            .abs_diff(pixel(x as f32 + 4., 50.)[0])
                                    })
                                    .max()
                                    .unwrap();
                            }
                            (pixel(54., 50.), pixel(60., 24.))
                        })
                        .unwrap();
                    values.push(pair);
                }
                win.update(cx, |_, window, _| check_window_corner_mask(window))
                    .unwrap();
                ok.set((
                    values[0].0[0] > 0
                        && values[1].0[0] == 0
                        && values[2] == values[3]
                        && values[4].0[0] > values[2].0[0]
                        && values.iter().all(|v| v.1 == [255, 0, 0, 255]),
                    jump,
                ));
                cx.quit();
            });
        })
        .detach();
    });
    let (passed, jump) = done.get();
    assert!(passed);
    eprintln!("48px 模糊在 4px 内的最大亮度跳变为 {jump}");
    assert!(jump <= 13);
}

// 直接设置旧系统使用的物理像素半径，在 Windows 11 上也能验证最终帧。
fn check_window_corner_mask(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::{HANDLE, HWND},
        UI::WindowsAndMessaging::{RemovePropW, SetPropW},
    };

    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).unwrap().as_raw()
    else {
        panic!("无法获取测试窗口句柄");
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    let prop = windows::core::w!("GpuiWindowCornerRadius");
    // SAFETY: 仅在本线程的隐藏测试窗口上存取整数半径。
    unsafe { SetPropW(hwnd, prop, Some(HANDLE(16usize as *mut _))).unwrap() };
    let masked = window.render_to_image().unwrap();
    unsafe { RemovePropW(hwnd, prop).unwrap() };
    let original = window.render_to_image().unwrap();
    let (w, h) = masked.dimensions();
    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
        assert_eq!(original.get_pixel(x, y)[3], 255);
        assert_eq!(masked.get_pixel(x, y).0, [0; 4], "圆角坐标 ({x}, {y})");
    }
    assert!((0..16).any(|i| (1..255).contains(&masked.get_pixel(i, i)[3])));
    assert_eq!(masked.get_pixel(w / 2, 0), original.get_pixel(w / 2, 0));
    assert_eq!(
        masked.get_pixel(w / 2, h / 2),
        original.get_pixel(w / 2, h / 2)
    );
}

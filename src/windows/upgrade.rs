use crate::services::data_management::{
    upgrade::{self, Status},
    upgrade_backup,
};
use crate::ui::icon::{icon, icon_badge};
use gpui::{
    App, AppContext, Context, FontWeight, Render, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, size,
};
use gpui_component::{
    ActiveTheme, Root, Sizable, ThemeColor,
    alert::Alert,
    button::{Button, ButtonVariants},
    h_flex,
    progress::Progress,
    spinner::Spinner,
    v_flex,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct Upgrade {
    root: PathBuf,
    launch: Option<Box<dyn FnOnce(&mut App)>>,
    phase: Phase,
    message: String,
    progress: Option<(u64, u64)>,
    cancel: Arc<AtomicBool>,
    backup: Option<PathBuf>,
}
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Confirm,
    Choosing,
    Backup,
    Upgrade,
    Retry,
    Finished,
}

enum Event {
    Progress(&'static str, u64, u64),
    Finished(Result<String, String>),
}

pub(crate) fn start(root: PathBuf, launch: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    let resume = match upgrade::status(&root) {
        Ok(Status::Ready) => return launch(cx),
        Ok(Status::Confirm) => false,
        Ok(Status::Resume) => true,
        Err(e) => {
            failed(format!("无法检查数据版本：{e}"), cx);
            return;
        }
    };
    let result = cx.open_window_sync(
        WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(560.), px(330.)), cx)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("QcClip 数据升级".into()),
                ..Default::default()
            }),
            is_resizable: false,
            ..Default::default()
        },
        move |window, cx| {
            let view = cx.new(|cx| {
                let mut view = Upgrade {
                    root,
                    launch: Some(Box::new(launch)),
                    phase: Phase::Confirm,
                    message: String::new(),
                    progress: None,
                    cancel: Arc::default(),
                    backup: None,
                };
                if resume {
                    view.begin(None, window, cx);
                }
                view
            });
            let weak = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                if let Some(view) = weak.upgrade() {
                    match view.read(cx).phase {
                        Phase::Confirm | Phase::Retry => cx.quit(),
                        Phase::Backup => view.read(cx).cancel.store(true, Ordering::Relaxed),
                        _ => {}
                    }
                }
                false
            });
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    match result {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            cx.activate(true);
        }
        Err(e) => failed(format!("无法显示数据升级窗口：{e}"), cx),
    }
}
fn failed(message: String, cx: &mut App) {
    rfd::MessageDialog::new()
        .set_title("QcClip 启动失败")
        .set_description(message)
        .set_level(rfd::MessageLevel::Error)
        .show();
    cx.quit();
}

impl Upgrade {
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.phase = Phase::Choosing;
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let file = rfd::AsyncFileDialog::new()
                .set_title("保存升级前备份")
                .set_file_name(format!(
                    "QcClip-升级前备份-{}.zip",
                    chrono::Local::now().format("%Y%m%d-%H%M%S")
                ))
                .add_filter("ZIP", &["zip"])
                .save_file()
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                if let Some(file) = file {
                    view.begin(Some(file.path().to_owned()), window, cx);
                } else {
                    view.phase = Phase::Confirm;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn begin(&mut self, target: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let backing_up = target.is_some();
        self.phase = if backing_up {
            Phase::Backup
        } else {
            Phase::Upgrade
        };
        self.message = if backing_up {
            "正在准备备份…"
        } else {
            "正在准备升级…"
        }
        .into();
        self.progress = None;
        self.cancel = Arc::default();
        let cancel = self.cancel.clone();
        let root = self.root.clone();
        let (sender, receiver) = async_channel::unbounded();
        let destination = target.clone();
        cx.background_executor()
            .spawn(async move {
                let start = Instant::now();
                let mut last = None;
                let mut send = |phase: &'static str, done, total| {
                    if last.is_none_or(|(previous, time): (&str, Instant)| {
                        previous != phase || time.elapsed() >= Duration::from_millis(80)
                    }) || done == total
                    {
                        last = Some((phase, Instant::now()));
                        let _ = sender.try_send(Event::Progress(phase, done, total));
                    }
                };
                let result = if let Some(path) = destination {
                    upgrade_backup::create(&root, &path, |phase, done, total| {
                        send(phase, done, total);
                        !cancel.load(Ordering::Relaxed)
                    })
                    .map(|_| String::new())
                } else {
                    upgrade::run(&root, send)
                        .map(|s| format!("{s}\n升级用时 {:.1} 秒", start.elapsed().as_secs_f32()))
                };
                let _ = sender.try_send(Event::Finished(result.map_err(|e| e.to_string())));
            })
            .detach();
        cx.spawn_in(window, async move |view, cx| {
            loop {
                let event = receiver
                    .recv()
                    .await
                    .unwrap_or_else(|_| Event::Finished(Err("处理任务意外中断，请重试。".into())));
                let completed = matches!(event, Event::Finished(Ok(_))) && !backing_up;
                let finished = matches!(event, Event::Finished(_));
                if view
                    .update_in(cx, |view, window, cx| {
                        match event {
                            Event::Progress(title, done, total) => {
                                if !view.cancel.load(Ordering::Relaxed) {
                                    view.message = title.into();
                                }
                                view.progress = (total > 0).then_some((done, total));
                            }
                            Event::Finished(result) => {
                                view.progress = None;
                                if backing_up && view.cancel.load(Ordering::Relaxed) {
                                    view.phase = Phase::Confirm;
                                    view.message = "已取消，尚未升级。".into();
                                } else {
                                    match result {
                                        Ok(_) if backing_up => {
                                            view.backup = target.clone();
                                            view.begin(None, window, cx);
                                        }
                                        Ok(summary) => {
                                            view.phase = Phase::Finished;
                                            view.message = summary;
                                        }
                                        Err(error) => {
                                            view.phase = if backing_up {
                                                Phase::Confirm
                                            } else {
                                                Phase::Retry
                                            };
                                            view.message = format!("操作未完成：{error}");
                                        }
                                    }
                                }
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                if completed {
                    cx.background_executor()
                        .timer(Duration::from_millis(1800))
                        .await;
                    let _ = view.update_in(cx, |view, window, cx| {
                        if let Some(launch) = view.launch.take() {
                            // 退出升级窗口的更新回调后，先创建主窗口，避免关闭最后一个窗口触发退出。
                            let handle = window.window_handle();
                            cx.defer(move |cx| {
                                launch(cx);
                                let _ = handle.update(cx, |_, window, _| window.remove_window());
                            });
                        }
                    });
                }
                if finished {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
}

impl Upgrade {
    fn details(&self, colors: ThemeColor) -> gpui::AnyElement {
        let muted = colors.muted_foreground;
        let panel = v_flex()
            .w_full()
            .flex_none()
            .gap_3()
            .p_4()
            .rounded(px(12.))
            .border_1()
            .border_color(colors.border)
            .bg(colors.secondary.opacity(0.35));
        match self.phase {
            Phase::Confirm | Phase::Choosing => {
                let mut details = v_flex().gap_3().w_full().flex_none();
                if !self.message.is_empty() {
                    let feedback = if self.cancel.load(Ordering::Relaxed) {
                        Alert::info("cancelled", self.message.clone())
                    } else {
                        Alert::error("backup-error", self.message.clone())
                    };
                    details = details.child(feedback.small());
                }
                details
                    .child(
                        Alert::warning(
                            "compatibility",
                            "如需回退，请按 ZIP 内的说明恢复。备份只包含升级前的数据。",
                        )
                        .icon(icon("exclamation-circle", 18., colors.warning))
                        .title("升级后，旧版无法直接打开这些数据")
                        .text_color(colors.foreground)
                        .rounded(px(12.)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .text_color(muted)
                            .child(icon("info-circle", 15., muted))
                            .child("备份未加密，请保存在数据目录以外的可信位置。"),
                    )
                    .into_any_element()
            }
            Phase::Backup | Phase::Upgrade => {
                let percent = self
                    .progress
                    .map(|(done, total)| done as f64 * 100. / total as f64);
                let mut status = h_flex()
                    .w_full()
                    .gap_2()
                    .font_weight(FontWeight::MEDIUM)
                    .child(div().flex_1().child(self.message.clone()));
                if let Some(value) = percent {
                    status = status.child(
                        div()
                            .text_color(colors.primary)
                            .child(format!("{}%", value.floor() as u64)),
                    );
                }
                panel
                    .child(status)
                    .child(
                        Progress::new("upgrade-progress")
                            .color(colors.primary)
                            .accessibility_label(self.message.clone())
                            .loading(percent.is_none())
                            .value(percent.unwrap_or_default() as f32),
                    )
                    .when_some(
                        self.progress.filter(|_| self.phase == Phase::Upgrade),
                        |panel, (done, total)| {
                            panel.child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("已处理 {done} / {total} 个格式")),
                            )
                        },
                    )
                    .into_any_element()
            }
            Phase::Retry => Alert::error("upgrade-error", self.message.clone())
                .text_color(colors.foreground)
                .rounded(px(12.))
                .into_any_element(),
            Phase::Finished => panel
                .child(self.message.clone())
                .child(
                    Progress::new("complete")
                        .color(colors.success)
                        .value(100.)
                        .accessibility_label("数据升级完成"),
                )
                .into_any_element(),
        }
    }
}

impl Render for Upgrade {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let phase = self.phase;
        let (symbol, tint, title, subtitle) = match phase {
            Phase::Confirm | Phase::Choosing => (
                "stack-2",
                colors.primary,
                "升级剪贴板数据",
                "减少重复存储，加快长文本搜索。升级期间暂停记录剪贴板。",
            ),
            Phase::Backup => (
                "device-floppy",
                colors.primary,
                "备份现有数据",
                "备份校验通过后，QcClip 会自动开始升级。",
            ),
            Phase::Upgrade => (
                "stack-2",
                colors.primary,
                "正在升级数据",
                "剪贴板记录已暂停，升级完成后会自动恢复。",
            ),
            Phase::Retry => (
                "exclamation-circle",
                colors.danger,
                "升级未完成",
                "请处理下方问题后重试，也可以退出后再继续。",
            ),
            Phase::Finished => (
                "clipboard-check",
                colors.success,
                "数据升级完成",
                "已完成数据检查，剪贴板记录即将恢复。",
            ),
        };
        let header = h_flex()
            .gap_3()
            .flex_none()
            .child(icon_badge(symbol, tint))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child(subtitle),
                    ),
            );
        let details = v_flex()
            .id("upgrade-details")
            .flex_1()
            .min_h_0()
            .gap_3()
            .overflow_y_scroll()
            .text_sm()
            .child(self.details(colors))
            .when_some(self.backup.as_ref(), |v, path| {
                v.child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(icon("shield-check", 16., colors.success))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(format!("备份已保存至 {}", path.display())),
                        ),
                )
            });
        let buttons =
            h_flex()
                .w_full()
                .flex_none()
                .items_center()
                .px_6()
                .h(px(64.))
                .border_t_1()
                .border_color(colors.border)
                .bg(colors.secondary.opacity(0.25))
                .gap_2()
                .when(matches!(phase, Phase::Confirm | Phase::Retry), |v| {
                    let label = if phase == Phase::Confirm {
                        "暂不升级并退出"
                    } else {
                        "退出"
                    };
                    v.child(
                        Button::new("exit")
                            .ghost()
                            .small()
                            .label(label)
                            .on_click(|_, _, cx| cx.quit()),
                    )
                })
                .when(
                    matches!(
                        phase,
                        Phase::Backup | Phase::Upgrade | Phase::Finished | Phase::Choosing
                    ),
                    |v| {
                        let hint = match phase {
                            Phase::Choosing => "请选择备份位置…",
                            Phase::Backup => "校验完成前可以取消备份",
                            Phase::Finished => "正在启动 QcClip…",
                            _ => "请保持应用运行，完成后将自动进入 QcClip",
                        };
                        v.child(Spinner::new().small()).child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(hint),
                        )
                    },
                )
                .child(div().flex_1())
                .when(phase == Phase::Confirm, |v| {
                    v.child(
                        Button::new("direct").outline().label("直接升级").on_click(
                            cx.listener(|view, _, window, cx| view.begin(None, window, cx)),
                        ),
                    )
                    .child(
                        Button::new("backup")
                            .primary()
                            .icon(icon("shield-check", 16., colors.primary_foreground))
                            .label("备份后升级（推荐）")
                            .on_click(cx.listener(|view, _, window, cx| view.choose(window, cx))),
                    )
                })
                .when(phase == Phase::Backup, |v| {
                    v.child(Button::new("cancel").outline().label("取消备份").on_click(
                        cx.listener(|view, _, _, cx| {
                            view.cancel.store(true, Ordering::Relaxed);
                            view.message = "正在取消备份…".into();
                            cx.notify();
                        }),
                    ))
                })
                .when(phase == Phase::Retry, |v| {
                    v.child(
                        Button::new("retry")
                            .primary()
                            .icon(icon("refresh", 16., colors.primary_foreground))
                            .label("重试")
                            .on_click(
                                cx.listener(|view, _, window, cx| view.begin(None, window, cx)),
                            ),
                    )
                });
        v_flex()
            .size_full()
            .when(cfg!(windows), |view| view.font_family("Microsoft YaHei UI"))
            .bg(colors.background)
            .text_color(colors.foreground)
            .child(
                v_flex()
                    .min_h_0()
                    .flex_1()
                    .p_6()
                    .gap_5()
                    .child(header)
                    .child(details),
            )
            .child(buttons)
    }
}

#[cfg(test)]
#[gpui::test]
fn resumes_upgrade_before_launching_main(cx: &mut gpui::TestAppContext) {
    use crate::services::database::Database;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("qcclip.sqlite3");
    assert_eq!(upgrade::status(root).unwrap(), Status::Ready);
    assert!(!path.exists());
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../services/database/schema.sql"))
        .unwrap();
    old.execute_batch(include_str!("../services/database/sync.sql"))
        .unwrap();
    old.execute_batch("PRAGMA user_version=2").unwrap();
    assert_eq!(upgrade::status(root).unwrap(), Status::Confirm);
    assert_eq!(
        old.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        2
    );
    drop(old);
    drop(Database::open(&path).unwrap());
    assert_eq!(upgrade::status(root).unwrap(), Status::Resume);
    let launched = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = launched.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
        start(root.to_owned(), move |_| flag.set(true), cx);
    });
    assert!(!launched.get());
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert!(launched.get());
    assert_eq!(upgrade::status(root).unwrap(), Status::Ready);
    assert!(cx.windows().is_empty());
}

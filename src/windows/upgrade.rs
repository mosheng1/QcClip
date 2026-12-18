use crate::services::data_management::{
    upgrade::{self, Status},
    upgrade_backup,
};
use gpui::{
    App, AppContext, Context, Render, Window, WindowBounds, WindowOptions, div, prelude::*, px,
    size,
};
use gpui_component::{
    ActiveTheme, Root,
    button::{Button, ButtonVariants},
    h_flex, v_flex,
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
            window_bounds: Some(WindowBounds::centered(None, size(px(560.), px(338.)), cx)),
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
                        .map(|s| format!("{s} 用时 {:.1} 秒。", start.elapsed().as_secs_f32()))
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
                                view.message = title.into();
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
                            launch(cx);
                            // 等主窗口创建后再关闭升级窗口，避免最后一个窗口关闭触发退出。
                            let handle = window.window_handle();
                            cx.defer(move |cx| {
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

impl Render for Upgrade {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let phase = self.phase;
        let title = match phase {
            Phase::Confirm | Phase::Choosing => "需要升级剪贴板数据",
            Phase::Backup => "正在备份升级前的数据",
            Phase::Upgrade => "正在升级数据",
            Phase::Retry => "数据升级未完成",
            Phase::Finished => "升级完成，即将进入 QcClip",
        };
        let details = v_flex()
            .id("upgrade-details").gap_3().flex_1().min_h_0().overflow_y_scroll().text_sm()
            .when(matches!(phase,Phase::Confirm|Phase::Choosing), |v| {
                v.child("升级将减少重复存储并优化搜索。升级期间暂停记录剪贴板内容。")
                    .child(div().p_3().rounded_md().bg(colors.muted)
                        .child("升级后旧版无法直接打开数据。建议先备份，按 ZIP 内的回退说明可恢复到升级前的状态，之后新增的内容不在备份中。"))
                    .child(div().text_color(colors.muted_foreground)
                        .child("备份未加密，请保存在数据目录以外的可信位置。"))
            })
            .when(!self.message.is_empty(),|v|v.child(self.message.clone()))
            .when_some(self.progress,|v,(done,total)| {
                let fraction=(done as f32/total as f32).min(1.);
                let label = if phase==Phase::Upgrade {
                    format!("{done} / {total} 个格式   ·   {:.0}%",fraction*100.)
                } else {format!("{:.0}%",fraction*100.)};
                let bar=div().h(px(7.)).rounded_md().bg(colors.border)
                    .child(div().h_full().rounded_md().bg(colors.primary).w(gpui::relative(fraction)));
                v.child(bar).child(label)
            })
            .when(matches!(phase,Phase::Upgrade|Phase::Backup)&&self.progress.is_none(),|v| {
                v.child(gpui_component::spinner::Spinner::new())
            })
            .when_some(self.backup.as_ref(),|v,path| {
                v.child(div().text_color(colors.muted_foreground).child(format!("备份已保存至 {}",path.display())))
            });
        let buttons = h_flex()
            .justify_end()
            .gap_2()
            .when(matches!(phase, Phase::Confirm | Phase::Retry), |v| {
                let label = if phase == Phase::Confirm {
                    "暂不升级并退出"
                } else {
                    "退出"
                };
                v.child(
                    Button::new("exit")
                        .label(label)
                        .on_click(|_, _, cx| cx.quit()),
                )
            })
            .when(phase == Phase::Confirm, |v| {
                v.child(
                    Button::new("direct")
                        .label("直接升级")
                        .on_click(cx.listener(|view, _, window, cx| view.begin(None, window, cx))),
                )
                .child(
                    Button::new("backup")
                        .primary()
                        .label("备份后升级（推荐）")
                        .on_click(cx.listener(|view, _, window, cx| view.choose(window, cx))),
                )
            })
            .when(phase == Phase::Backup, |v| {
                v.child(
                    Button::new("cancel")
                        .label("取消备份")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.cancel.store(true, Ordering::Relaxed);
                            view.message = "正在取消备份…".into();
                            cx.notify();
                        })),
                )
            })
            .when(phase == Phase::Retry, |v| {
                v.child(
                    Button::new("retry")
                        .primary()
                        .label("重试")
                        .on_click(cx.listener(|view, _, window, cx| view.begin(None, window, cx))),
                )
            });
        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .bg(colors.background)
            .text_color(colors.foreground)
            .child(div().text_xl().child(title))
            .child(details)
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

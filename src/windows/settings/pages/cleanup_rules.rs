use super::super::{
    SettingsPage, SettingsWindowService, SettingsWindowView, components, open_settings_window,
};
use crate::{
    config::cleanup::{Condition, Field, Op, Rule, Unit},
    config_runtime, i18n,
    services::{data_management::DataManagementService, database::CleanupPreview},
    ui::{SingleSelectOption, icon::icon, scale::ui_rem, single_select},
    windows::{
        main::MainWindowService,
        menu::{DropdownItem, DropdownItemId},
        notification::{NotificationLevel, NotificationService},
    },
};
use gpui::{AnyElement, App, Context, Entity, PromptButton, PromptLevel, Window, div, prelude::*};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    switch::Switch,
    v_flex,
};
use std::sync::Arc;

mod editor;
use editor::{Draft, kind_label, summary};

fn tr(cx: &App, key: &str) -> String {
    i18n::translator(cx).translate(key)
}
fn count(cx: &App, key: &str, n: usize) -> String {
    i18n::translator(cx).translate_with_args(key, &[("count", n.to_string())])
}

pub(super) fn controls(
    view: &SettingsWindowView,
    cx: &mut Context<SettingsWindowView>,
) -> AnyElement {
    let host = cx.entity();
    let rules = config_runtime::cleanup_rules(cx);
    let Some(rule) = rules
        .iter()
        .find(|r| Some(&r.id) == view.cleanup_selection.as_ref())
        .or(rules.first())
    else {
        return Button::new("new-cleanup")
            .secondary()
            .small()
            .disabled(view.data_busy)
            .icon(icon("plus", 15., cx.theme().foreground))
            .label(tr(cx, "cleanup.new"))
            .on_click(move |_, window, cx| open(host.clone(), Start::New, window, cx))
            .into_any_element();
    };
    let rule = rule.clone();
    let translator = i18n::translator(cx);
    let options = rules
        .iter()
        .map(|r| {
            DropdownItem::option(
                DropdownItemId::new(r.id.clone()),
                r.display_name(&translator),
            )
            .selected(r.id == rule.id)
        })
        .collect();
    let select = components::settings_dropdown(
        "cleanup-select",
        rule.id.clone(),
        options,
        move |id, cx| {
            host.update(cx, |v, cx| {
                v.cleanup_selection = Some(id.as_str().to_string());
                cx.notify();
            })
        },
        cx,
    );
    let host = cx.entity();
    let manage = cx.entity();
    h_flex()
        .gap_1()
        .flex_wrap()
        .justify_end()
        .child(select)
        .child(
            Button::new("cleanup-run")
                .secondary()
                .small()
                .disabled(view.data_busy)
                .label(tr(cx, "cleanup.run"))
                .on_click(move |_, w, cx| open(host.clone(), Start::Scan(rule.clone()), w, cx)),
        )
        .child(
            Button::new("cleanup-manage")
                .ghost()
                .small()
                .disabled(view.data_busy)
                .icon(icon("settings", 16., cx.theme().foreground))
                .tooltip(tr(cx, "cleanup.manage"))
                .accessibility_label(tr(cx, "cleanup.manage"))
                .on_click(move |_, w, cx| open(manage.clone(), Start::Manage, w, cx)),
        )
        .into_any_element()
}

pub(crate) fn open_cleanup_rules(preview: Option<Arc<CleanupPreview>>, cx: &mut App) {
    open_settings_window(cx);
    let settings = cx.global::<SettingsWindowService>();
    let (Some(window), Some(view)) = (settings.window, settings.view.clone()) else {
        return;
    };
    let _ = window.update(cx, |_, w, cx| {
        if w.has_active_sheet(cx) {
            NotificationService::show_message(
                tr(cx, "cleanup.title"),
                tr(cx, "cleanup.busy"),
                NotificationLevel::Info,
                cx,
            );
            return;
        }
        view.update(cx, |v, cx| {
            v.active_page = SettingsPage::DataManagement;
            v.clear_search_highlight();
            cx.notify();
        });
        open(view, preview.map_or(Start::Manage, Start::Details), w, cx);
    });
}

fn protection(preview: &CleanupPreview, cx: &App) -> String {
    let mut labels = Vec::new();
    for (enabled, key, n) in [
        (preview.rule.keep_pinned, "cleanup.pinned", preview.pinned),
        (
            preview.rule.keep_favorites,
            "cleanup.favorites",
            preview.favorites,
        ),
        (preview.rule.keep_tagged, "cleanup.tagged", preview.tagged),
        (preview.rule.keep_noted, "cleanup.noted", preview.noted),
    ] {
        if enabled {
            labels.push(count(cx, key, n));
        }
    }
    if labels.is_empty() {
        return tr(cx, "cleanup.no_protection");
    }
    format!(
        "{} {}",
        count(cx, "cleanup.protected", preview.protected),
        labels.join(" · ")
    )
}

fn details(preview: &CleanupPreview, cx: &App) -> String {
    format!(
        "{}\n{}\n{}",
        summary(&preview.rule, cx),
        protection(preview, cx),
        count(cx, "cleanup.confirm", preview.rows.len())
    )
}

pub(crate) fn run_menu_rule(id: &str, cx: &mut App) {
    let Some(rule) = config_runtime::cleanup_rules(cx)
        .iter()
        .find(|r| r.id == id && r.show_in_menu)
        .cloned()
    else {
        return;
    };
    let Some(window) = MainWindowService::window_handle(cx) else {
        return;
    };
    if !MainWindowService::begin_blocking_operation("cleanup.scanning", cx) {
        return;
    }
    let service = cx.global::<DataManagementService>().clone();
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { service.preview_cleanup(&rule) })
            .await;
        cx.update(MainWindowService::finish_blocking_operation);
        let preview = match result {
            Ok(p) if !p.rows.is_empty() => Arc::new(p),
            other => {
                cx.update(|cx| {
                    let (key, level) = if let Err(e) = other {
                        tracing::error!("预览清理规则失败：{e}");
                        ("cleanup.error", NotificationLevel::Error)
                    } else {
                        ("cleanup.empty", NotificationLevel::Info)
                    };
                    NotificationService::show_message(
                        tr(cx, "cleanup.title"),
                        tr(cx, key),
                        level,
                        cx,
                    );
                });
                return;
            }
        };
        let Ok(answer) = window.update(cx, |_, w, cx| {
            w.prompt(
                PromptLevel::Warning,
                &preview.rule.display_name(&i18n::translator(cx)),
                Some(&details(&preview, cx)),
                &[
                    PromptButton::cancel(tr(cx, "main.form.cancel")),
                    PromptButton::new(tr(cx, "cleanup.details")),
                    PromptButton::ok(count(cx, "cleanup.remove", preview.rows.len())),
                ],
                cx,
            )
        }) else {
            return;
        };
        match answer.await {
            Ok(1) => cx.update(|cx| open_cleanup_rules(Some(preview), cx)),
            Ok(2) => cx.update(|cx| apply(preview, cx)),
            _ => {}
        }
    })
    .detach();
}

fn apply(preview: Arc<CleanupPreview>, cx: &mut App) {
    if !config_runtime::cleanup_rules(cx).contains(&preview.rule) {
        NotificationService::show_message(
            tr(cx, "cleanup.title"),
            tr(cx, "cleanup.changed"),
            NotificationLevel::Info,
            cx,
        );
        return;
    }
    if !MainWindowService::begin_blocking_operation("cleanup.title", cx) {
        return;
    }
    let service = cx.global::<DataManagementService>().clone();
    let bulk = preview.is_bulk();
    if bulk {
        crate::windows::preview::PreviewWindowService::destroy(cx);
        MainWindowService::stop_clipboard_listener(cx);
    }
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { service.apply_cleanup(&preview) })
            .await;
        cx.update(|cx| {
            if bulk {
                MainWindowService::restart_clipboard_listener(cx);
            }
            MainWindowService::finish_blocking_operation(cx);
            let (message, level) = match result {
                Ok(n) => {
                    MainWindowService::refresh_history(cx);
                    if let Some(view) = cx.global::<SettingsWindowService>().view.clone() {
                        view.update(cx, |v, cx| {
                            v.data_stats = None;
                            v.data_stats_policy = None;
                            v.data_stats_loading = false;
                            v.refresh_data_stats(cx);
                            cx.notify();
                        });
                    }
                    (count(cx, "cleanup.success", n), NotificationLevel::Success)
                }
                Err(e) => {
                    tracing::error!("按规则清理历史失败：{e}");
                    (tr(cx, "cleanup.error"), NotificationLevel::Error)
                }
            };
            NotificationService::show_message(tr(cx, "cleanup.title"), message, level, cx);
        });
    })
    .detach();
}

enum Start {
    Manage,
    New,
    Scan(Rule),
    Details(Arc<CleanupPreview>),
}

struct Panel {
    host: Entity<SettingsWindowView>,
    draft: Option<Draft>,
    preview: Option<Arc<CleanupPreview>>,
    can_delete: bool,
    scanning: bool,
    error: Option<String>,
    sources: Vec<String>,
    tags: Vec<String>,
    list_scroll: gpui::ScrollHandle,
}

fn open(host: Entity<SettingsWindowView>, start: Start, window: &mut Window, cx: &mut App) {
    if host.read(cx).data_busy {
        return;
    }
    let panel = create_panel(host, start, window, cx);
    show(panel, window, cx);
}

fn create_panel(
    host: Entity<SettingsWindowView>,
    start: Start,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Panel> {
    cx.new(|cx| {
        let mut p = Panel {
            host,
            draft: None,
            preview: None,
            can_delete: false,
            scanning: false,
            error: None,
            sources: vec![],
            tags: vec![],
            list_scroll: gpui::ScrollHandle::new(),
        };
        match start {
            Start::Manage => {}
            Start::New => p.edit(Rule::default(), window, cx),
            Start::Scan(rule) => p.scan(rule, true, cx),
            Start::Details(result) => {
                p.preview = Some(result);
                p.can_delete = true;
            }
        }
        p
    })
}

fn show(panel: Entity<Panel>, w: &mut Window, cx: &mut App) {
    w.open_sheet(cx, move |sheet, _, cx| {
        let p = panel.read(cx);
        let title = if p.preview.is_some() || p.scanning {
            "cleanup.preview"
        } else if let Some(d) = &p.draft {
            if !config_runtime::cleanup_rules(cx)
                .iter()
                .any(|r| r.id == d.original.id)
            {
                "cleanup.new"
            } else {
                "cleanup.edit"
            }
        } else {
            "cleanup.rules"
        };
        let mut header = h_flex().gap_2();
        if !p.scanning && (p.preview.is_some() || p.draft.is_some()) {
            let back = panel.clone();
            header = header.child(
                Button::new("cleanup-back")
                    .small()
                    .ghost()
                    .icon(icon("arrow-left", 16., cx.theme().foreground))
                    .accessibility_label(tr(cx, "cleanup.back"))
                    .on_click(move |_, w, cx| back.update(cx, |p, cx| p.back(w, cx))),
            );
        }
        let close = panel.clone();
        components::form_sheet(sheet, cx)
            .title(header.child(tr(cx, title)))
            .overlay_closable(p.draft.is_none())
            .child(panel.clone())
            .on_close(move |_, w, cx| {
                if close.read(cx).dirty(cx) {
                    // Sheet 先关闭再通知，保留原实体，取消放弃时恢复全部输入。
                    let panel = close.clone();
                    let handle = w.window_handle();
                    let answer = confirm(w, "cleanup.discard", cx);
                    cx.spawn(async move |cx| {
                        if !answer.await {
                            let _ = handle.update(cx, |_, w, cx| show(panel, w, cx));
                        }
                    })
                    .detach();
                }
            })
    });
}

fn confirm(w: &mut Window, key: &str, cx: &mut App) -> impl Future<Output = bool> + use<> {
    let answer = w.prompt(
        PromptLevel::Warning,
        &tr(cx, key),
        None,
        &[
            PromptButton::cancel(tr(cx, "main.form.cancel")),
            PromptButton::ok(tr(cx, "main.form.confirm")),
        ],
        cx,
    );
    async move { matches!(answer.await, Ok(1)) }
}

impl Panel {
    fn dirty(&self, cx: &App) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|d| d.snapshot(cx) != d.original)
    }

    fn back(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.preview.take().is_none() {
            if self.dirty(cx) {
                let answer = confirm(w, "cleanup.discard", cx);
                cx.spawn(async move |this, cx| {
                    if answer.await {
                        let _ = this.update(cx, |p, cx| {
                            p.draft = None;
                            p.error = None;
                            cx.notify();
                        });
                    }
                })
                .detach();
                return;
            }
            self.draft = None;
        }
        self.error = None;
        cx.notify();
    }

    fn persist(&mut self, rules: Vec<Rule>, cx: &mut Context<Self>) -> bool {
        self.error = None;
        if let Err(e) = config_runtime::set_cleanup_rules(rules, cx) {
            tracing::error!("保存清理规则失败：{e}");
            self.error = Some(tr(cx, "cleanup.save_error"));
        }
        cx.notify();
        self.error.is_none()
    }

    fn scan(&mut self, rule: Rule, can_delete: bool, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.error = None;
        self.can_delete = can_delete;
        let service = cx.global::<DataManagementService>().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { service.preview_cleanup(&rule) })
                .await;
            let _ = this.update(cx, |p, cx| {
                p.scanning = false;
                match result {
                    Ok(preview) => p.preview = Some(Arc::new(preview)),
                    Err(e) => {
                        tracing::error!("预览清理规则失败：{e}");
                        p.error = Some(tr(cx, "cleanup.error"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove(&mut self, rule: Rule, w: &mut Window, cx: &mut Context<Self>) {
        let answer = confirm(w, "cleanup.delete_confirm", cx);
        cx.spawn(async move |this, cx| {
            if answer.await {
                let _ = this.update(cx, |p, cx| {
                    let mut rules = config_runtime::cleanup_rules(cx).to_vec();
                    rules.retain(|r| r != &rule);
                    p.persist(rules, cx);
                });
            }
        })
        .detach();
    }
}

#[derive(Clone)]
struct RuleDrag(String);
impl Render for RuleDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .bg(cx.theme().background)
            .rounded_md()
            .p_2()
            .text_sm()
            .child(self.0.clone())
    }
}

fn thumbnail(id: i64, w: &mut Window, cx: &mut App) -> impl IntoElement {
    let state = w.use_keyed_state(
        format!("cleanup-image-{id}"),
        cx,
        |_, cx: &mut Context<Option<Arc<gpui::RenderImage>>>| {
            let service = cx.global::<DataManagementService>().clone();
            cx.on_release(|state, cx| {
                if let Some(image) = state.take() {
                    cx.drop_image(image, None);
                }
            })
            .detach();
            cx.spawn(async move |this, cx| {
                let image = cx
                    .background_spawn(async move { service.cleanup_thumbnail(id) })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    *state = image;
                    cx.notify();
                });
            })
            .detach();
            None
        },
    );
    div()
        .size(ui_rem(44.))
        .flex_none()
        .rounded_md()
        .overflow_hidden()
        .bg(cx.theme().secondary)
        .when_some(state.read(cx).clone(), |d, image| {
            d.child(
                gpui::img(image)
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain),
            )
        })
}

impl Panel {
    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let rules = config_runtime::cleanup_rules(cx);
        let mut list = v_flex()
            .id("rule-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.list_scroll);
        let translator = i18n::translator(cx);
        for (index, rule) in rules.iter().enumerate() {
            let name = rule.display_name(&translator);
            let drag_name = name.clone();
            let drag = div()
                .id(("rule-drag", index))
                .cursor_grab()
                .child(icon("grip-vertical", 16., theme.muted_foreground))
                .on_drag(RuleDrag(rule.id.clone()), move |_, _, _, cx| {
                    cx.new(|_| RuleDrag(drag_name.clone()))
                });
            let edit = rule.clone();
            let title = v_flex()
                .id(("rule-title", index))
                .flex_1()
                .min_w_0()
                .gap_1()
                .cursor_pointer()
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().truncate().text_sm().child(name))
                        .when(rule.is_builtin(), |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(tr(cx, "cleanup.builtin")),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(summary(rule, cx)),
                )
                .on_click(cx.listener(move |p, _, w, cx| {
                    if edit.is_builtin() {
                        p.scan(edit.clone(), false, cx);
                    } else {
                        p.edit(edit.clone(), w, cx);
                    }
                }));
            let pin = Button::new(("pin-rule", index))
                .ghost()
                .small()
                .tooltip(tr(cx, "cleanup.pin"))
                .accessibility_label(tr(cx, "cleanup.pin"))
                .icon(if rule.show_in_menu {
                    icon("pinned-filled", 16., theme.primary)
                } else {
                    icon("pin", 16., theme.muted_foreground)
                })
                .on_click(cx.listener(move |p, _, _, cx| {
                    let mut rules = config_runtime::cleanup_rules(cx).to_vec();
                    if let Some(rule) = rules.get_mut(index) {
                        rule.show_in_menu = !rule.show_in_menu;
                        p.persist(rules, cx);
                    }
                }));
            let edit = rule.clone();
            let pencil = Button::new(("edit-rule", index))
                .small()
                .ghost()
                .icon(icon("edit", 16., theme.foreground))
                .tooltip(tr(cx, "cleanup.edit"))
                .accessibility_label(tr(cx, "cleanup.edit"))
                .on_click(cx.listener(move |p, _, w, cx| p.edit(edit.clone(), w, cx)));
            let panel = cx.entity();
            let item = rule.clone();
            let menu = Button::new(("more-rule", index))
                .small()
                .ghost()
                .icon(icon("dots", 16., theme.foreground))
                .accessibility_label(tr(cx, "cleanup.more"))
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |mut menu, _, cx| {
                    for key in [
                        "cleanup.preview",
                        "cleanup.run",
                        "cleanup.copy",
                        "cleanup.delete",
                    ] {
                        if key == "cleanup.delete" && item.is_builtin() {
                            continue;
                        }
                        let rule = item.clone();
                        let panel = panel.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr(cx, key))
                                .when(key == "cleanup.delete", |i| i.danger())
                                .on_click(move |_, w, cx| {
                                    panel.update(cx, |p, cx| match key {
                                        "cleanup.delete" => p.remove(rule.clone(), w, cx),
                                        "cleanup.copy" => {
                                            let mut copy = rule.clone();
                                            copy.id = uuid::Uuid::new_v4().to_string();
                                            copy.name = format!(
                                                "{} ({})",
                                                rule.display_name(&i18n::translator(cx)),
                                                tr(cx, "cleanup.copy_suffix")
                                            );
                                            p.edit(copy, w, cx);
                                        }
                                        _ => p.scan(rule.clone(), key == "cleanup.run", cx),
                                    });
                                }),
                        );
                    }
                    menu
                });
            list = list.child(
                h_flex()
                    .id(("cleanup-rule", index))
                    .w_full()
                    .flex_none()
                    .py_3()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .drag_over::<RuleDrag>(move |s, _, _, _| s.bg(theme.secondary_hover))
                    .on_drop(cx.listener(move |p, drag: &RuleDrag, _, cx| {
                        let mut rules = config_runtime::cleanup_rules(cx).to_vec();
                        if let Some(from) = rules.iter().position(|r| r.id == drag.0)
                            && from != index
                            && index < rules.len()
                        {
                            let item = rules.remove(from);
                            rules.insert(index, item);
                            p.persist(rules, cx);
                        }
                    }))
                    .child(drag)
                    .child(title)
                    .child(pin)
                    .when(!rule.is_builtin(), |row| row.child(pencil))
                    .child(menu),
            );
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .child(count(cx, "cleanup.total", rules.len())),
                    )
                    .child(
                        Button::new("new-rule")
                            .primary()
                            .small()
                            .label(tr(cx, "cleanup.new"))
                            .on_click(cx.listener(|p, _, w, cx| p.edit(Rule::default(), w, cx))),
                    ),
            )
            .child(list.vertical_scrollbar(&self.list_scroll))
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(tr(cx, "cleanup.hint")),
            )
            .into_any_element()
    }

    fn results(&self, preview: Arc<CleanupPreview>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let mut body = v_flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                div()
                    .truncate()
                    .child(preview.rule.display_name(&i18n::translator(cx))),
            )
            .child(div().text_sm().truncate().child(summary(&preview.rule, cx)))
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(protection(&preview, cx)),
            );
        if preview.rows.is_empty() {
            body = body.child(tr(cx, "cleanup.empty"));
        } else {
            let key = if self.can_delete {
                "cleanup.confirm"
            } else {
                "cleanup.matches"
            };
            body = body.child(div().text_sm().child(count(cx, key, preview.rows.len())));
            let data = preview.clone();
            body = body.child(
                gpui::uniform_list("cleanup-results", data.rows.len(), move |range, w, cx| {
                    range
                        .map(|i| {
                            let row = &data.rows[i];
                            let time = chrono::DateTime::from_timestamp_millis(row.time)
                                .map(|d| {
                                    d.with_timezone(&chrono::Local)
                                        .format("%Y-%m-%d %H:%M")
                                        .to_string()
                                })
                                .unwrap_or_default();
                            let source = if row.source.is_empty() {
                                tr(cx, "main.source.unknown")
                            } else {
                                row.source.clone()
                            };
                            h_flex()
                                .h(ui_rem(60.))
                                .w_full()
                                .gap_2()
                                .border_b_1()
                                .border_color(theme.border)
                                .when(row.has_image, |r| r.child(thumbnail(row.item_id, w, cx)))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_sm()
                                                .truncate()
                                                .child(row.text.replace(['\r', '\n'], " ")),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .text_color(theme.muted_foreground)
                                                .child(format!(
                                                    "{} · {source} · {time}",
                                                    kind_label(&row.kind, cx)
                                                )),
                                        ),
                                )
                        })
                        .collect()
                })
                .w_full()
                .flex_1()
                .min_h_0(),
            );
        }
        let mut actions = components::sheet_actions().child(
            Button::new("return-rule")
                .secondary()
                .label(tr(
                    cx,
                    if self.draft.is_some() {
                        "cleanup.return_edit"
                    } else {
                        "cleanup.back"
                    },
                ))
                .on_click(cx.listener(|p, _, w, cx| p.back(w, cx))),
        );
        if self.can_delete && !preview.rows.is_empty() {
            actions = actions.child(
                Button::new("confirm-rule")
                    .danger()
                    .label(count(cx, "cleanup.remove", preview.rows.len()))
                    .on_click(move |_, w, cx| {
                        w.close_sheet(cx);
                        apply(preview.clone(), cx);
                    }),
            );
        }
        body.child(actions).into_any_element()
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if self.scanning {
            div()
                .text_sm()
                .child(tr(cx, "cleanup.scanning"))
                .into_any_element()
        } else if let Some(preview) = &self.preview {
            self.results(preview.clone(), cx)
        } else if let Some(draft) = &self.draft {
            draft.form(self, cx)
        } else {
            self.list(cx)
        };
        components::sheet_form()
            .child(body)
            .when_some(self.error.clone(), |root, error| {
                root.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
    }
}

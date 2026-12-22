use crate::{
    config::{QueueCommand as Cmd, QueueDisplay},
    config_runtime,
    domain::capture::CapturedClipboard,
    hotkey, i18n,
    platform::{
        clipboard,
        window::{self, DisplayPlacement},
    },
    services::{
        focus,
        paste_queue::{Queue, QueueService},
    },
    ui::{icon, scale::ui_rem},
    windows::{
        capsule::{Capsule, Form},
        menu::{MenuActionId, MenuItem, MenuModel, MenuPosition, MenuService},
    },
};
use gpui::{
    AnyElement, App, Context, Entity, Global, MouseButton, Point, ScrollHandle, Subscription, Task,
    Window, WindowHandle, div, point, prelude::*,
};
use gpui_component::{
    ActiveTheme as _, Root,
    input::{InputEvent, Textarea, TextareaState},
    kbd::Kbd,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use std::{sync::Arc, time::Duration};

#[derive(Default)]
pub(crate) struct QueueWindow {
    panel: Option<(WindowHandle<Root>, Entity<Panel>)>,
    timer: Option<Task<()>>,
}
impl Global for QueueWindow {}
struct Panel {
    capsule: Capsule,
    pinned: bool,
    hover: bool,
    scroll: ScrollHandle,
    editor: Option<Edit>,
    confirm: bool,
}
struct Edit {
    index: usize,
    input: Entity<TextareaState>,
    _subscription: Subscription,
    _activation: Subscription,
}
fn order_icon(reverse: bool) -> &'static str {
    if reverse {
        "sort-descending"
    } else {
        "sort-ascending"
    }
}

fn dimensions(form: Form, cx: &App) -> (f32, f32) {
    let q = &cx.global::<QueueService>().queue;
    let count = q.items.len();
    match form {
        Form::Minimal => {
            let extra_digits = count.max(1).ilog10() as f32;
            let marker = config_runtime::paste_queue_config(cx).loop_paste
                || (count > 0 && q.position == count);
            (
                72. + 16. * extra_digits + if marker { 18. } else { 0. },
                28.,
            )
        }
        Form::Compact => (312., 44.),
        Form::Expanded => (376., 130. + count.clamp(3, 6) as f32 * 38.),
    }
}

struct QueueDrag {
    source: usize,
    item: Arc<CapturedClipboard>,
}
impl QueueDrag {
    fn active(cx: &App) -> Option<&Self> {
        cx.active_drag()?.value.downcast_ref::<Self>()
    }
    fn target(&self, q: &Queue, scroll: &ScrollHandle, w: &Window) -> Option<usize> {
        let pointer = w.mouse_position();
        if !scroll.bounds().contains(&pointer)
            || !Arc::ptr_eq(q.items.get(self.source)?, &self.item)
        {
            return None;
        }
        let y = pointer.y - scroll.offset().y;
        (0..q.items.len())
            .find(|&i| scroll.bounds_for_item(i).is_some_and(|r| y < r.bottom()))
            .or_else(|| q.items.len().checked_sub(1))
    }
}
struct DragPreview(Arc<CapturedClipboard>);
impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().colors;
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .w(ui_rem(236.))
            .h(ui_rem(32.))
            .rounded(ui_rem(5.))
            .border_1()
            .border_color(t.primary)
            .bg(t.background)
            .shadow_md()
            .text_size(ui_rem(13.))
            .text_color(t.foreground)
            .child(icon("grip-vertical", 15., t.primary))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(preview(&self.0, cx)),
            )
    }
}

impl QueueWindow {
    pub fn install(cx: &mut App) {
        cx.set_global(Self::default());
        cx.observe_displays(|_, cx| cx.defer(Self::relayout))
            .detach();
        cx.observe_global::<gpui_component::Theme>(|cx| cx.defer(Self::relayout))
            .detach();
    }
    fn relayout(cx: &mut App) {
        if let Some((h, v)) = cx.global::<Self>().panel.clone() {
            let _ = h.update(cx, |_, w, cx| {
                v.update(cx, |p, cx| p.layout(p.capsule.form, None, w, cx))
            });
        }
    }
    pub fn open(cx: &mut App) {
        cx.defer(|cx| Self::show_at_cursor(Form::Expanded, cx));
    }
    pub fn toggle(cx: &mut App) {
        cx.defer(|cx| {
            if let Some((_, v)) = &cx.global::<Self>().panel {
                let panel = v.read(cx);
                if panel.editor.is_some() {
                    return;
                }
                if panel.capsule.form == Form::Expanded {
                    Self::collapse(cx);
                    return;
                }
            }
            Self::show_at_cursor(Form::Expanded, cx)
        })
    }
    pub fn refresh(cx: &mut App) {
        if let Some((_, v)) = cx.global::<Self>().panel.clone() {
            v.update(cx, |_, cx| cx.notify());
        }
    }
    pub fn sync(cx: &mut App) {
        if cx.global::<QueueService>().queue.items.is_empty() {
            Self::close(cx);
            return;
        }
        if let Some((_, v)) = &cx.global::<Self>().panel
            && v.read(cx).capsule.form == Form::Expanded
        {
            Self::show_at_cursor(Form::Expanded, cx);
            return;
        }
        match config_runtime::paste_queue_config(cx).display {
            QueueDisplay::Silent => Self::close(cx),
            QueueDisplay::Capsule | QueueDisplay::Desktop => {
                Self::show_at_cursor(Form::Compact, cx);
                Self::delay(2000, cx);
            }
        }
    }
    pub fn outside(position: Point<f32>, cx: &mut App) {
        let Some((h, v)) = cx.global::<Self>().panel.clone() else {
            return;
        };
        let panel = v.read(cx);
        if panel.capsule.form == Form::Minimal
            || panel.pinned
            || QueueDrag::active(cx).is_some()
            || panel.editor.is_some()
            || MenuService::has_open_menu(cx)
        {
            return;
        }
        if h.update(cx, |_, w, _| {
            window::physical_client_bounds(w).is_ok_and(|r| r.contains(position))
        })
        .unwrap_or(false)
        {
            return;
        }
        Self::collapse(cx);
    }
    fn collapses_to_capsule(cx: &App) -> bool {
        config_runtime::paste_queue_config(cx).display == QueueDisplay::Capsule
            && !cx.global::<QueueService>().queue.items.is_empty()
    }
    fn collapse(cx: &mut App) {
        if Self::collapses_to_capsule(cx) {
            Self::show(Form::Minimal, None, cx);
        } else {
            Self::close(cx);
        }
    }
    fn close(cx: &mut App) {
        let state = cx.global_mut::<Self>();
        state.timer = None;
        if let Some((h, v)) = state.panel.take() {
            if v.read(cx).editor.is_some() {
                QueueService::set_editing(false, cx);
            }
            let _ = h.update(cx, |_, w, _| {
                let _ = focus::restore_previous_focus_for(w);
                w.remove_window()
            });
        }
    }
    fn delay(ms: u64, cx: &mut App) {
        let timer = cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            cx.update(|cx| {
                let Some((_, v)) = &cx.global::<Self>().panel else {
                    return;
                };
                let panel = v.read(cx);
                match (panel.capsule.form, panel.hover) {
                    (Form::Minimal, true) => Self::show(Form::Compact, None, cx),
                    (Form::Compact, false) => Self::collapse(cx),
                    _ => {}
                }
            });
        });
        cx.global_mut::<Self>().timer = Some(timer);
    }
    fn show_at_cursor(form: Form, cx: &mut App) {
        // 固定或正在交互的面板只更新内容，避免在操作中途换屏。
        if let Some((_, v)) = &cx.global::<Self>().panel {
            let panel = v.read(cx);
            if panel.pinned
                || panel.editor.is_some()
                || QueueDrag::active(cx).is_some()
                || (panel.capsule.form == Form::Expanded && MenuService::has_open_menu(cx))
            {
                Self::relayout(cx);
                return;
            }
        }
        let area = window::physical_cursor_position()
            .and_then(|pos| window::work_area_for_physical_point(cx, pos));
        Self::show(form, area, cx);
    }
    fn show(form: Form, mut area: Option<DisplayPlacement>, cx: &mut App) {
        cx.global_mut::<Self>().timer = None;
        if cx.global::<Self>().panel.is_none() {
            area = area.or_else(|| window::work_area_for_physical_point(cx, point(0., 0.)));
            let Some(area) = area else {
                return;
            };
            let capsule = Capsule::new(form, dimensions(form, cx), cx);
            let initial = capsule.initial_bounds(area, cx);
            let view = cx.new(|_| Panel {
                capsule,
                pinned: false,
                hover: false,
                scroll: ScrollHandle::new(),
                editor: None,
                confirm: false,
            });
            let child = view.clone();
            let handle = window::open_borderless_popup(
                cx,
                initial,
                Some(area.display_id),
                move |w, cx, _| cx.new(|cx| Root::new(child, w, cx).bg(gpui::transparent_black())),
            );
            match handle {
                Ok(h) => cx.global_mut::<Self>().panel = Some((h, view)),
                Err(e) => {
                    QueueService::error(e, cx);
                    return;
                }
            }
        }
        if let Some((h, v)) = cx.global::<Self>().panel.clone() {
            let _ = h.update(cx, |_, w, cx| {
                v.update(cx, |panel, cx| {
                    if panel.editor.is_some() {
                        return;
                    }
                    if form != Form::Expanded {
                        panel.pinned = false;
                        panel.confirm = false;
                    }
                    panel.layout(form, area, w, cx);
                })
            });
        }
    }
}
impl Panel {
    fn layout(
        &mut self,
        form: Form,
        target: Option<DisplayPlacement>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let area = if let Some(target) = target {
            target
        } else {
            let Ok((bounds, display_id)) = window::window_work_area(w, cx) else {
                return;
            };
            DisplayPlacement {
                bounds,
                display_id,
                display_key: None,
                scale_factor: w.scale_factor(),
            }
        };
        self.capsule.show(form, dimensions(form, cx), area, w, cx);
        cx.notify();
    }
    fn edit(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx
            .global::<QueueService>()
            .queue
            .items
            .get(i)
            .and_then(|v| clipboard::captured_plain_text(v))
        else {
            return;
        };
        if let Err(e) = focus::focus_input_window(w) {
            QueueService::error(e, cx);
            return;
        }
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .default_value(text)
                .soft_wrap(true)
                .context_menu(false)
        });
        let sub = cx.subscribe_in(&input, w, |_, _, event, w, _| {
            if matches!(event, InputEvent::Blur) {
                let _ = focus::restore_previous_focus_for(w);
            }
        });
        let activation = cx.observe_window_activation(w, |_, w, cx| {
            if !w.is_window_active() {
                w.blur(cx);
                let _ = focus::clear_previous_focus_for(w);
            }
        });
        input.update(cx, |s, cx| s.focus(w, cx));
        QueueService::set_editing(true, cx);
        self.editor = Some(Edit {
            index: i,
            input,
            _subscription: sub,
            _activation: activation,
        });
        cx.notify();
    }
    fn end_edit(&mut self, save: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.editor else {
            return;
        };
        if save
            && let Err(e) =
                QueueService::edit(edit.index, edit.input.read(cx).value().to_string(), cx)
        {
            QueueService::error(e, cx);
            return;
        }
        self.editor = None;
        QueueService::set_editing(false, cx);
        let _ = focus::restore_previous_focus_for(w);
        cx.notify();
    }
    fn menu(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        let t = i18n::translator(cx);
        let Some(item) = cx.global::<QueueService>().queue.items.get(i).cloned() else {
            return;
        };
        let mut options = vec!["queue.select", "queue.copy", "queue.history"];
        if clipboard::captured_text_prefix(&item, 1).is_some() {
            options.push("queue.edit")
        };
        options.push("queue.remove");
        let items = options
            .into_iter()
            .map(|key| MenuItem::action(MenuActionId::new(key), t.translate(key)))
            .collect();
        let view = cx.entity().downgrade();
        let handle = w.window_handle();
        let Some(pos) = window::physical_cursor_position() else {
            return;
        };
        MenuService::open_context_menu(
            MenuModel::new(items),
            MenuPosition::new(pos.x, pos.y, w.scale_factor()),
            move |a, cx| {
                let Some(view) = view.upgrade() else { return };
                let s = cx.global::<QueueService>();
                if s.busy
                    || !s
                        .queue
                        .items
                        .get(i)
                        .is_some_and(|it| Arc::ptr_eq(it, &item))
                {
                    return;
                }
                match a.as_str() {
                    "queue.copy" => QueueService::copy(item.clone(), cx),
                    "queue.history" => QueueService::save(item.clone(), cx),
                    "queue.remove" => QueueService::move_item(i, None, cx),
                    "queue.select" => {
                        let p = s.queue.position;
                        if i >= p {
                            QueueService::move_item(i, Some(p), cx)
                        } else {
                            cx.global_mut::<QueueService>().queue.position = i;
                            QueueService::changed(cx)
                        }
                    }
                    "queue.edit" => {
                        let _ = handle.update(cx, |_, w, cx| {
                            view.update(cx, |this, cx| this.edit(i, w, cx))
                        });
                    }
                    _ => {}
                }
            },
            cx,
        )
    }
    fn tooltip(
        id: &'static str,
        command: Option<Cmd>,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
        move |w, cx| {
            let binding = command.and_then(|cmd| {
                config_runtime::shortcuts_config(cx)
                    .paste_queue
                    .get(&cmd)
                    .map(|key| Kbd::new(hotkey::binding_to_keystroke(key)))
            });
            Tooltip::new(i18n::translator(cx).translate(id))
                .key_binding(binding)
                .build(w, cx)
        }
    }
    fn button(
        &self,
        id: &'static str,
        command: Option<Cmd>,
        name: &'static str,
        enabled: bool,
        cx: &Context<Self>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let t = cx.theme().colors;
        div()
            .id(id)
            .size(ui_rem(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(ui_rem(4.))
            .child(icon(
                name,
                16.,
                if enabled {
                    t.foreground
                } else {
                    t.muted_foreground.opacity(0.45)
                },
            ))
            .managed_tooltip(Self::tooltip(id, command))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(t.secondary))
                    .on_click(cx.listener(move |p, _, w, cx| click(p, w, cx)))
            })
            .into_any_element()
    }
    fn list(&self, w: &Window, looping: bool, cx: &Context<Self>) -> AnyElement {
        let q = &cx.global::<QueueService>().queue;
        // 预览只重排快照引用，松手后才提交队列和粘贴进度。
        let drag = QueueDrag::active(cx);
        let target = drag.and_then(|d| d.target(q, &self.scroll, w));
        let mut reordered;
        let q = if let (Some(drag), Some(to)) = (drag, target)
            && drag.source != to
        {
            reordered = q.clone();
            reordered.move_item(drag.source, Some(to));
            &reordered
        } else {
            q
        };
        let next_index = q.target(Cmd::Next, looping);
        let t = cx.theme().colors;
        let tr = i18n::translator(cx);
        let mut list = div()
            .id("queue-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_drop(cx.listener(|this, drag: &QueueDrag, w, cx| {
                let q = &cx.global::<QueueService>().queue;
                if let Some(to) = drag.target(q, &this.scroll, w)
                    && drag.source != to
                {
                    QueueService::move_item(drag.source, Some(to), cx);
                }
            }))
            .py_1()
            .px_2();
        if q.items.is_empty() {
            return list
                .child(
                    div()
                        .p_4()
                        .text_color(t.muted_foreground)
                        .child(tr.translate("queue.empty")),
                )
                .into_any_element();
        }
        for i in 0..q.items.len() {
            let next = Some(i) == next_index;
            if target == Some(i) {
                list = list.child(
                    div().h(ui_rem(38.)).flex_none().py_0p5().child(
                        div()
                            .size_full()
                            .rounded(ui_rem(4.))
                            .border_1()
                            .border_color(t.primary)
                            .bg(t.primary.opacity(0.08)),
                    ),
                );
                continue;
            }
            let label = preview(&q.items[i], cx);
            let grip = format!("queue-grip-{i}");
            let row = div()
                .id(("item", i))
                .h(ui_rem(38.))
                .flex_none()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .rounded(ui_rem(4.))
                .when(next, |r| {
                    r.bg(t.primary.opacity(0.12)).text_color(t.primary)
                })
                .when(!next && i < q.position, |r| {
                    r.text_color(t.muted_foreground)
                })
                .hover(|s| s.bg(t.secondary))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |p, _, w, cx| p.menu(i, w, cx)),
                )
                .child(
                    div()
                        .id(("grip", i))
                        .group(grip.clone())
                        .relative()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(ui_rem(26.))
                        .h(ui_rem(22.))
                        .rounded(ui_rem(4.))
                        .bg(if next {
                            t.primary.opacity(0.12)
                        } else {
                            t.secondary
                        })
                        .text_size(ui_rem(11.))
                        .text_color(if next { t.primary } else { t.muted_foreground })
                        .cursor_grab()
                        .on_drag(
                            QueueDrag {
                                source: i,
                                item: q.items[i].clone(),
                            },
                            |drag, _, _, cx| cx.new(|_| DragPreview(drag.item.clone())),
                        )
                        .child(
                            div()
                                .group_hover(grip.clone(), |s| s.invisible())
                                .child((i + 1).to_string()),
                        )
                        .child(
                            div()
                                .absolute()
                                .invisible()
                                .group_hover(grip, |s| s.visible())
                                .child(icon("grip-vertical", 15., t.primary)),
                        ),
                )
                .child(
                    div()
                        .id(("value", i))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .child(div().w_full().truncate().child(label))
                        .on_click(move |_, _, cx| QueueService::paste(i, cx)),
                )
                .when(next, |r| {
                    r.child(
                        div()
                            .flex_none()
                            .px_1()
                            .rounded(ui_rem(3.))
                            .bg(t.primary.opacity(0.12))
                            .text_size(ui_rem(11.))
                            .child(tr.translate("queue.next")),
                    )
                })
                .child(
                    div()
                        .id(("more", i))
                        .cursor_pointer()
                        .px_1()
                        .child(icon("dots", 16., t.muted_foreground))
                        .on_click(cx.listener(move |p, _, w, cx| p.menu(i, w, cx))),
                );
            list = list.child(row)
        }
        list.into_any_element()
    }
}
fn preview(item: &CapturedClipboard, cx: &App) -> String {
    let t = i18n::translator(cx);
    if !config_runtime::paste_queue_config(cx).show_preview {
        return t.translate("queue.item");
    }
    let text = clipboard::captured_text_prefix(item, 320)
        .or_else(|| {
            item.preview_candidate
                .as_ref()
                .map(|s| s.chars().take(160).collect())
        })
        .unwrap_or_else(|| {
            use crate::domain::capture::FormatKind;
            t.translate(
                if item
                    .formats
                    .iter()
                    .any(|f| f.format_kind == FormatKind::FileList)
                {
                    "main.format.file"
                } else if item
                    .formats
                    .iter()
                    .any(|f| f.format_kind == FormatKind::Image)
                {
                    "main.format.image"
                } else {
                    "queue.item"
                },
            )
        });
    text.chars()
        .take(160)
        .collect::<String>()
        .replace(['\r', '\n'], " ")
}
impl Render for Panel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        w.set_rem_size(crate::ui::scale::standalone_rem_size(16., cx));
        let content = self.content(w, cx);
        crate::window_material::with_background(content, w, cx)
    }
}
impl Panel {
    fn content(&self, w: &Window, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme().colors;
        let tr = i18n::translator(cx);
        let s = cx.global::<QueueService>();
        let q = &s.queue;
        let n = q.items.len();
        let p = q.position;
        let looping = config_runtime::paste_queue_config(cx).loop_paste;
        let next_index = q.target(Cmd::Next, looping);
        let width = f32::from(w.viewport_size().width) / crate::ui::scale::window_scale(w);
        let height = f32::from(w.viewport_size().height) / crate::ui::scale::window_scale(w);
        let summary = height < 80. || width < 276.;
        let mut body = div()
            .id("queue-panel")
            .size_full()
            .bg(t.background)
            .overflow_hidden()
            .flex()
            .flex_col()
            .text_color(t.foreground)
            .text_size(ui_rem(13.))
            .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                this.hover = *inside;
                cx.global_mut::<QueueWindow>().timer = None;
                if !*inside {
                    this.confirm = false;
                }
                match (this.capsule.form, *inside) {
                    (Form::Minimal, true) => QueueWindow::delay(160, cx),
                    (Form::Compact, false) => QueueWindow::delay(550, cx),
                    _ => {}
                }
            }));
        let status = div()
            .flex_none()
            .flex()
            .gap_1()
            .items_center()
            .when(summary, |row| {
                row.child(icon(order_icon(q.reverse), 16., t.primary))
            })
            .child(format!("{p}/{n}"))
            .when(looping || (p == n && n > 0), |row| {
                row.child(icon(
                    if looping { "repeat" } else { "check" },
                    14.,
                    t.primary,
                ))
            });
        let progress = div()
            .flex_none()
            .h(ui_rem(2.))
            .bg(t.primary)
            .w(gpui::relative(p as f32 / n.max(1) as f32));
        // 窗口变窄时先收起操作区，避免按钮在动画途中互相挤压。
        if summary {
            let reveal = ((width - 128.) / 158.).clamp(0., 1.);
            let row = div()
                .id("queue-summary")
                .w_full()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .px_2()
                .gap_2()
                .cursor_pointer()
                .opacity(((height - 10.) / 16.).clamp(0., 1.))
                .child(status)
                .when(reveal > 0., |row| {
                    let label = next_index
                        .map(|i| preview(&q.items[i], cx))
                        .unwrap_or_else(|| tr.translate("queue.done"));
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .opacity(reveal)
                            .overflow_hidden()
                            .border_l_1()
                            .border_color(t.border)
                            .pl_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(next_index.is_some(), |line| {
                                line.child(
                                    div()
                                        .flex_none()
                                        .text_size(ui_rem(11.))
                                        .text_color(t.muted_foreground)
                                        .child(tr.translate("queue.next")),
                                )
                            })
                            .child(div().min_w_0().flex_1().truncate().child(label)),
                    )
                    .child(div().opacity(reveal).child(icon(
                        "chevron-down",
                        14.,
                        t.muted_foreground,
                    )))
                })
                .on_click(|_, _, cx| QueueWindow::open(cx));
            return body.child(row).child(progress);
        }
        let collapses = QueueWindow::collapses_to_capsule(cx);
        let head = div()
            .h(ui_rem(42.))
            .flex_none()
            .flex()
            .items_center()
            .px_2()
            .gap_1()
            .child(
                div()
                    .pl_1()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(tr.translate("settings.page.paste_queue")),
            )
            .child(status)
            .child(self.button(
                "queue.pin",
                None,
                if self.pinned { "pinned-filled" } else { "pin" },
                true,
                cx,
                |this, _, cx| {
                    this.pinned = !this.pinned;
                    cx.notify()
                },
            ))
            .child(self.button(
                "queue.fold",
                collapses.then_some(Cmd::Toggle),
                "chevron-up",
                self.editor.is_none(),
                cx,
                |_, _, cx| {
                    cx.defer(|cx| {
                        QueueWindow::show(Form::Compact, None, cx);
                        QueueWindow::delay(2000, cx);
                    });
                },
            ))
            .child(self.button(
                "queue.hide",
                (!collapses).then_some(Cmd::Toggle),
                "x",
                self.editor.is_none(),
                cx,
                |_, _, cx| cx.defer(QueueWindow::close),
            ));
        body = body.child(head);
        if let Some(edit) = &self.editor {
            body = body
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .p_2()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, w, cx| {
                                if let Some(e) = &this.editor
                                    && focus::focus_input_window(w).is_ok()
                                {
                                    e.input.update(cx, |s, cx| s.focus(w, cx))
                                }
                            }),
                        )
                        .child(Textarea::new(&edit.input).size_full()),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_3()
                        .p_2()
                        .child(
                            div()
                                .id("cancel")
                                .cursor_pointer()
                                .child(tr.translate("queue.cancel"))
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.end_edit(false, w, cx)),
                                ),
                        )
                        .child(
                            div()
                                .id("save")
                                .cursor_pointer()
                                .text_color(t.primary)
                                .child(tr.translate("queue.save"))
                                .on_click(cx.listener(|this, _, w, cx| this.end_edit(true, w, cx))),
                        ),
                );
        } else {
            let action = |cmd: Cmd, name| {
                self.button(
                    cmd.label(),
                    Some(cmd),
                    name,
                    cmd.available(p, n, looping) && !s.busy,
                    cx,
                    move |_, _, cx| QueueService::run(cmd, cx),
                )
            };
            body = body
                .child(
                    div()
                        .flex()
                        .items_center()
                        .px_3()
                        .h(ui_rem(34.))
                        .flex_none()
                        .border_t_1()
                        .border_color(t.border)
                        .child(
                            div()
                                .id("order")
                                .managed_tooltip(Self::tooltip(
                                    Cmd::Reverse.label(),
                                    Some(Cmd::Reverse),
                                ))
                                .flex()
                                .items_center()
                                .gap_1()
                                .cursor_pointer()
                                .flex_1()
                                .text_color(t.primary)
                                .child(icon(order_icon(q.reverse), 15., t.primary))
                                .child(tr.translate(if q.reverse {
                                    "queue.lifo"
                                } else {
                                    "queue.fifo"
                                }))
                                .on_click(|_, _, cx| QueueService::run(Cmd::Reverse, cx)),
                        )
                        .child(action(Cmd::Swap, "switch-vertical"))
                        .child(action(Cmd::Clipboard, "plus")),
                )
                .child(self.list(w, looping, cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .h(ui_rem(44.))
                        .flex_none()
                        .border_t_1()
                        .border_color(t.border)
                        .child(action(Cmd::Reset, "refresh"))
                        .child(action(Cmd::Previous, "arrow-left"))
                        .child(action(Cmd::Next, "arrow-right"))
                        .child(action(Cmd::Repeat, "clipboard"))
                        .child(if self.confirm {
                            div()
                                .id("confirm")
                                .managed_tooltip(Self::tooltip("queue.confirm", Some(Cmd::Clear)))
                                .cursor_pointer()
                                .text_color(t.danger)
                                .child(tr.translate("queue.confirm"))
                                .on_click(|_, _, cx| QueueService::run(Cmd::Clear, cx))
                                .into_any_element()
                        } else {
                            self.button(
                                Cmd::Clear.label(),
                                Some(Cmd::Clear),
                                "trash",
                                n > 0,
                                cx,
                                |this, _, cx| {
                                    this.confirm = true;
                                    cx.notify()
                                },
                            )
                        }),
                );
        }
        body.child(progress)
    }
}

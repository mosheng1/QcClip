use super::*;
use hotkey::RegistrationStatus;

impl Target {
    pub(in crate::windows::settings) fn label(self) -> &'static str {
        match self {
            Self::ToggleMainWindow => "settings.shortcuts.toggle_main_window",
            Self::OpenSettings => "settings.shortcuts.open_settings",
            Self::OpenPage(page) => page.label_key(),
            Self::ToggleClipboardMonitor => "settings.shortcuts.toggle_clipboard_monitor",
            Self::ToggleFormattedPaste => "settings.shortcuts.toggle_formatted_paste",
            Self::UploadLatest => "settings.shortcuts.upload_latest",
            Self::PullLatest => "settings.shortcuts.pull_latest",
            Self::PlainTextPaste => "settings.shortcuts.plain_text_paste",
            Self::QuickPaste => "settings.shortcuts.quick_paste",
            Self::AddFavorite => "settings.shortcuts.add_favorite",
            Self::Queue(cmd) => cmd.label(),
            Self::Session(id) => id.label_key(),
        }
    }

    pub(super) fn binding(self, config: &ShortcutsConfig) -> Option<&ShortcutBinding> {
        match self {
            Self::ToggleMainWindow => config.toggle_main_window.as_ref(),
            Self::OpenSettings => config.open_settings.as_ref(),
            Self::OpenPage(page) => {
                config
                    .page_shortcuts()
                    .into_iter()
                    .find(|(p, _)| *p == page)?
                    .1
            }
            Self::ToggleClipboardMonitor => config.toggle_clipboard_monitor.as_ref(),
            Self::ToggleFormattedPaste => config.toggle_formatted_paste.as_ref(),
            Self::UploadLatest => config.upload_latest.as_ref(),
            Self::PullLatest => config.pull_latest.as_ref(),
            Self::PlainTextPaste => config.plain_text_paste.as_ref(),
            Self::QuickPaste => config.quick_paste.as_ref(),
            Self::AddFavorite => config.add_favorite.as_ref(),
            Self::Queue(cmd) => config.paste_queue.get(&cmd),
            Self::Session(id) => config.session(id).binding.as_ref(),
        }
    }

    pub(super) fn set(self, config: &mut ShortcutsConfig, binding: Option<ShortcutBinding>) {
        match self {
            Self::ToggleMainWindow => config.toggle_main_window = binding,
            Self::OpenSettings => config.open_settings = binding,
            Self::OpenPage(page) => config.set_page_shortcut(page, binding),
            Self::ToggleClipboardMonitor => config.toggle_clipboard_monitor = binding,
            Self::ToggleFormattedPaste => config.toggle_formatted_paste = binding,
            Self::UploadLatest => config.upload_latest = binding,
            Self::PullLatest => config.pull_latest = binding,
            Self::PlainTextPaste => config.plain_text_paste = binding,
            Self::QuickPaste => config.quick_paste = binding,
            Self::AddFavorite => config.add_favorite = binding,
            Self::Queue(cmd) => {
                if let Some(key) = binding {
                    config.paste_queue.insert(cmd, key);
                } else {
                    config.paste_queue.remove(&cmd);
                }
            }
            Self::Session(id) => config.session_mut(id).binding = binding,
        }
    }

    fn status(self, cx: &App) -> RegistrationStatus {
        match self {
            Self::ToggleMainWindow => hotkey::registration_status(cx),
            Self::OpenSettings => hotkey::settings_registration_status(cx),
            Self::OpenPage(page) => hotkey::page_registration_status(page, cx),
            Self::ToggleClipboardMonitor => hotkey::clipboard_monitor_registration_status(cx),
            Self::ToggleFormattedPaste => hotkey::formatted_paste_registration_status(cx),
            Self::UploadLatest => hotkey::upload_latest_registration_status(cx),
            Self::PullLatest => hotkey::pull_latest_registration_status(cx),
            Self::PlainTextPaste => hotkey::plain_text_paste_registration_status(cx),
            Self::QuickPaste => hotkey::quick_paste_registration_status(cx),
            Self::AddFavorite => hotkey::add_favorite_registration_status(cx),
            Self::Queue(cmd) => hotkey::queue_status(cmd, cx),
            Self::Session(id) => hotkey::session_registration_status(id, cx),
        }
    }
}

pub(super) fn issue_message(
    error: &ShortcutError,
    key: &str,
    t: &i18n::Translator,
) -> (String, Option<&'static str>) {
    let label = match *error {
        ShortcutError::Conflict(a, b) => {
            if key != a && key != b {
                return (
                    t.translate_with_args(
                        "settings.shortcuts.duplicate",
                        &[("first", t.translate(a)), ("second", t.translate(b))],
                    ),
                    Some(a),
                );
            }
            let other = if key == a { b } else { a };
            return (
                t.translate_with_args(
                    "settings.shortcuts.conflict",
                    &[("name", t.translate(other))],
                ),
                Some(other),
            );
        }
        ShortcutError::Unsupported => "settings.shortcuts.unsupported",
        ShortcutError::FavoriteCopy => "settings.shortcuts.favorite_reserved",
        ShortcutError::QueueReserved => "settings.shortcuts.queue_reserved",
        ShortcutError::Save => "settings.shortcuts.write_error",
        ShortcutError::Registration => "settings.shortcuts.registration_error",
    };
    (t.translate(label), None)
}

impl SettingsWindowView {
    pub(in crate::windows::settings) fn cancel_shortcut_recording(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.recording_target.take().is_none() {
            return;
        }
        let result = hotkey::cancel_toggle_main_window_recording(cx);
        self.shortcut_result(result, cx);
    }

    pub(super) fn shortcut_result(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        let error = result.err().map(|error| {
            tracing::error!(%error, "应用快捷键设置失败");
            i18n::translator(cx).translate("settings.shortcuts.save_error")
        });
        self.shortcut_error = notify_settings_error(SettingsPage::Shortcuts, error, cx);
        cx.notify();
    }

    fn start_recording(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = hotkey::begin_toggle_main_window_recording(cx) {
            self.shortcut_result(Err(error), cx);
            return;
        }
        self.recording_target = Some(target);
        self.recording_modifiers = window.modifiers();
        self.shortcut_issue = None;
        self.shortcut_error = None;
        window.focus(&self.recording_focus_handle, cx);
        cx.notify();
    }

    pub(super) fn record_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.recording_target else {
            return;
        };
        window.prevent_default();
        cx.stop_propagation();
        let stroke = &event.keystroke;
        if event.is_held || hotkey::is_modifier_key(&stroke.key) {
            return;
        }
        if stroke.key == "escape" && !stroke.modifiers.modified() {
            self.cancel_shortcut_recording(cx);
            return;
        }
        match hotkey::shortcut_binding_from_keystroke(stroke) {
            Ok(binding) => self.apply_binding(target, Some(binding), window, cx),
            Err(_) => {
                self.cancel_shortcut_recording(cx);
                self.shortcut_issue = Some((target.label(), ShortcutError::Unsupported));
            }
        }
    }

    pub(super) fn save_bindings(
        &mut self,
        key: &'static str,
        config: ShortcutsConfig,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_issue = None;
        self.shortcut_error = None;
        match hotkey::save_shortcuts(config, cx) {
            Ok(()) => self.recording_target = None,
            Err(ShortcutError::Registration) => {
                self.recording_target = None;
                self.shortcut_error =
                    Some(i18n::translator(cx).translate("settings.shortcuts.registration_error"));
            }
            Err(error) => {
                self.cancel_shortcut_recording(cx);
                self.shortcut_issue = Some((key, error));
            }
        }
        cx.notify();
    }

    pub(super) fn apply_binding(
        &mut self,
        target: Target,
        binding: Option<ShortcutBinding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut config = config_runtime::shortcuts_config(cx);
        target.set(&mut config, binding);
        #[cfg(target_os = "windows")]
        if target == Target::ToggleMainWindow
            && config
                .toggle_main_window
                .as_ref()
                .is_some_and(hotkey::is_win_v_binding)
            && !crate::services::system::win_v_hotkey::is_win_v_hotkey_disabled()
        {
            self.cancel_shortcut_recording(cx);
            if let Err(error) = hotkey::validate_shortcuts_config(&config) {
                self.shortcut_issue = Some((target.label(), error));
                cx.notify();
                return;
            }
            let t = i18n::translator(cx);
            let answer = window.prompt(
                gpui::PromptLevel::Warning,
                &t.translate("settings.shortcuts.win_v_replace.title"),
                Some(&t.translate("settings.shortcuts.win_v_replace.detail")),
                &[
                    gpui::PromptButton::cancel(
                        t.translate("settings.shortcuts.win_v_replace.cancel"),
                    ),
                    gpui::PromptButton::ok(t.translate("settings.shortcuts.win_v_replace.confirm")),
                ],
                cx,
            );
            cx.spawn(async move |view, cx| {
                if answer.await.ok() != Some(1) {
                    return;
                }
                let result = cx
                    .background_spawn(async {
                        crate::services::system::win_v_hotkey::disable_win_v_hotkey()
                    })
                    .await;
                let _ = view.update(cx, |view, cx| {
                    if let Err(error) = result {
                        tracing::error!(%error, "替换系统 Win+V 失败");
                        view.shortcut_error = notify_settings_error(
                            SettingsPage::Shortcuts,
                            Some(t.translate("settings.shortcuts.win_v_replace.error")),
                            cx,
                        );
                        cx.notify();
                        return;
                    }
                    let mut latest = config_runtime::shortcuts_config(cx);
                    latest.toggle_main_window = config.toggle_main_window;
                    view.save_bindings(target.label(), latest, cx);
                });
            })
            .detach();
            return;
        }
        self.save_bindings(target.label(), config, cx);
    }

    pub(in crate::windows::settings) fn reveal_shortcut(
        &mut self,
        title_key: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.select_search_result(
            SearchTarget {
                page: SettingsPage::Shortcuts,
                title_key,
                title: i18n::translator(cx).translate(title_key),
                description: String::new(),
                ratio: 0.,
            },
            cx,
        );
    }

    pub(super) fn issue_row(
        &self,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (source, error) = self.shortcut_issue.as_ref()?;
        if *source != key {
            return None;
        }
        let t = i18n::translator(cx);
        let (message, other) = issue_message(error, key, &t);
        let view = cx.entity();
        Some(
            h_flex()
                .w_full()
                .px_4()
                .pb_2()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(div().min_w_0().flex_1().child(message))
                .when_some(other, |row, title_key| {
                    row.child(
                        Button::new("settings-shortcuts-conflict")
                            .debug_selector(|| "shortcut-conflict-link".into())
                            .link()
                            .xsmall()
                            .label(t.translate("settings.shortcuts.view"))
                            .on_click(move |_, _, cx| {
                                view.update(cx, |v, cx| {
                                    v.reveal_shortcut(title_key, cx);
                                });
                            }),
                    )
                })
                .into_any_element(),
        )
    }
}

impl SettingsWindowView {
    pub(super) fn shortcut_row(
        &self,
        target: Target,
        config: &ShortcutsConfig,
        defaults: &ShortcutsConfig,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let t = i18n::translator(cx);
        let key = target.label();
        let title = t.translate(key);
        let binding = target.binding(config);
        let default = target.binding(defaults);
        let recording = self.recording_target == Some(target);
        let status = target.status(cx);
        let failed = status == RegistrationStatus::Failed && !recording;
        let issue = self.issue_row(key, cx);
        let inactive = matches!(
            status,
            RegistrationStatus::Disabled | RegistrationStatus::Inactive
        );
        let content = if recording {
            let mut parts = hotkey::modifier_parts(self.recording_modifiers);
            let preview = if parts.is_empty() {
                t.translate("settings.shortcuts.recorder.recording")
            } else {
                parts.push("…".to_owned());
                parts.join("+")
            };
            div().text_color(theme.primary).child(preview)
        } else if let Some(binding) = binding {
            div()
                .text_color(theme.foreground)
                .child(hotkey::format_shortcut_binding(binding))
        } else {
            div()
                .text_color(theme.muted_foreground)
                .child(t.translate("settings.shortcuts.recorder.unassigned"))
        };
        let hint = t.translate(if recording {
            "settings.shortcuts.cancel_hint"
        } else if binding.is_none() {
            "settings.shortcuts.recorder.unassigned"
        } else if !hotkey::global_hotkeys_enabled(cx) {
            "settings.shortcuts.paused"
        } else if failed {
            "settings.shortcuts.status.failed.tooltip"
        } else if inactive && matches!(target, Target::Queue(_)) {
            "settings.shortcuts.queue_inactive"
        } else if inactive {
            "settings.shortcuts.status.inactive.tooltip"
        } else {
            "settings.shortcuts.edit"
        });
        let recorder = h_flex()
            .id(format!("settings-shortcut-{key}-recorder"))
            .debug_selector(|| key.to_owned())
            .focusable()
            .tab_stop(true)
            .aria_label(title.clone())
            .cursor_pointer()
            .w(ui_rem(RECORDER_WIDTH))
            .min_h(ui_rem(32.))
            .py_1()
            .px_2()
            .text_sm()
            .bg(theme.background)
            .rounded(ui_rem(8.))
            .border_1()
            .border_color(if recording {
                theme.primary
            } else if failed || issue.is_some() {
                theme.danger
            } else {
                theme.input.opacity(0.32)
            })
            .hover(|s| s.bg(theme.accent).border_color(theme.primary))
            .focus_visible(|s| s.border_color(theme.primary))
            .managed_tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .child(div().w_4().flex_none().when(!recording, |slot| {
                if failed || issue.is_some() {
                    slot.child(icon("exclamation-circle", 14., theme.danger))
                } else if binding.is_none() {
                    slot
                } else if status == RegistrationStatus::Registered {
                    slot.child(icon("check", 14., theme.success))
                } else {
                    slot.child(icon("player-pause", 14., theme.muted_foreground))
                }
            }))
            .child(content.flex_1().min_w_0().text_center().text_ellipsis())
            .child(div().w_4().flex_none());
        let recorder = if recording {
            recorder
                .track_focus(&self.recording_focus_handle)
                .on_mouse_down_out(cx.listener(|view, _, _, cx| view.cancel_shortcut_recording(cx)))
        } else {
            recorder
                .on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.start_recording(target, window, cx)
                    }),
                )
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                        window.prevent_default();
                        cx.stop_propagation();
                        view.start_recording(target, window, cx);
                    }
                }))
        };
        let mut actions = h_flex()
            .w(ui_rem(ACTIONS_WIDTH))
            .gap_1()
            .flex_none()
            .justify_end();
        if recording {
            actions = actions.child(
                Button::new("settings-shortcut-cancel")
                    .ghost()
                    .xsmall()
                    .label("Esc")
                    .tooltip(t.translate("settings.shortcuts.cancel_hint"))
                    .on_click(cx.listener(|v, _, _, cx| v.cancel_shortcut_recording(cx))),
            );
        } else {
            let reset_hint = t.translate("settings.shortcuts.action.reset.tooltip");
            for (action, name, tooltip, value, disabled) in [
                (
                    "clear",
                    "x",
                    t.translate("settings.shortcuts.action.clear.tooltip"),
                    None,
                    binding.is_none(),
                ),
                (
                    "reset",
                    "refresh",
                    default
                        .map(|b| format!("{reset_hint} ({})", hotkey::format_shortcut_binding(b)))
                        .unwrap_or(reset_hint),
                    default.cloned(),
                    binding == default,
                ),
            ] {
                actions = actions.child(
                    Button::new(format!("settings-shortcut-{key}-{action}"))
                        .when(target == Target::ToggleMainWindow, |b| {
                            b.debug_selector(move || format!("shortcut-main-{action}"))
                        })
                        .ghost()
                        .small()
                        .icon(icon(
                            name,
                            15.,
                            if disabled {
                                theme.muted_foreground.opacity(0.5)
                            } else {
                                theme.foreground
                            },
                        ))
                        .tooltip(tooltip)
                        .disabled(disabled)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.apply_binding(target, value.clone(), window, cx)
                        })),
                );
            }
        }
        let mut controls = h_flex().gap_2().child(recorder).child(actions);
        if let Target::Session(id) = target {
            controls =
                controls.child(self.scope_checkbox(id, config.session(id).only_in_window, cx));
        } else if target == Target::AddFavorite {
            controls = controls.child(self.favorite_option(config, cx));
        }
        let row = h_flex()
            .id(format!("shortcut-row-{key}"))
            .w_full()
            .min_w_0()
            .flex_wrap()
            .min_h(ui_rem(46.))
            .gap_2()
            .px_4()
            .py_1()
            .hover(|s| s.bg(theme.accent.opacity(0.5)))
            .child(
                div()
                    .min_w(ui_rem(106.))
                    .flex_1()
                    .text_sm()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(title.clone()),
            )
            .child(controls);
        let block = v_flex()
            .w_full()
            .flex_none()
            .child(row)
            .when(failed && issue.is_none(), |s| {
                s.child(
                    div()
                        .px_4()
                        .pb_2()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(t.translate("settings.shortcuts.status.failed.tooltip")),
                )
            })
            .when_some(issue, |s, issue| s.child(issue));
        self.highlight_element(theme, title, block)
    }
}

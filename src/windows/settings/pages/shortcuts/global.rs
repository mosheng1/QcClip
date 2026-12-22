use super::*;
use Target::*;

pub(super) const GROUPS: &[Group] = &[
    ("settings.shortcuts.window_section", &[ToggleMainWindow]),
    (
        "settings.shortcuts.pages",
        &[
            OpenSettings,
            OpenPage(MainWindowPage::Clipboard),
            OpenPage(MainWindowPage::Favorites),
            OpenPage(MainWindowPage::Emoji),
            OpenPage(MainWindowPage::Symbols),
            OpenPage(MainWindowPage::Gallery),
        ],
    ),
    (
        "settings.shortcuts.clipboard",
        &[
            ToggleClipboardMonitor,
            ToggleFormattedPaste,
            PlainTextPaste,
            QuickPaste,
            AddFavorite,
        ],
    ),
    ("settings.page.sync", &[UploadLatest, PullLatest]),
];

impl SettingsWindowView {
    pub(super) fn favorite_option(
        &self,
        config: &ShortcutsConfig,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let t = i18n::translator(cx);
        let view = cx.entity();
        Checkbox::new("settings-shortcut-add-favorite-open-editor-on-empty")
            .debug_selector(|| "shortcut-favorite-option".into())
            .checked(config.add_favorite_open_editor_on_empty)
            .accessibility_label(
                t.translate("settings.shortcuts.add_favorite_open_editor_on_empty"),
            )
            .tooltip(t.translate("settings.shortcuts.add_favorite_open_editor_on_empty.tooltip"))
            .on_click(move |checked, _, cx| {
                let result = hotkey::set_add_favorite_open_editor_on_empty(*checked, cx);
                view.update(cx, |view, cx| view.shortcut_result(result, cx));
            })
    }

    pub(super) fn window_triggers(
        &self,
        config: &ShortcutsConfig,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let t = i18n::translator(cx);
        let mut presets = h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .gap_1()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(t.translate("settings.shortcuts.common_presets"));
        for (i, binding) in [
            ShortcutBinding::toggle_main_window_default(),
            ShortcutBinding {
                control: true,
                alt: true,
                shift: false,
                platform: false,
                key: "v".into(),
            },
            ShortcutBinding {
                control: false,
                alt: false,
                shift: false,
                platform: true,
                key: "v".into(),
            },
            ShortcutBinding {
                control: false,
                alt: false,
                shift: false,
                platform: false,
                key: "f1".into(),
            },
        ]
        .into_iter()
        .enumerate()
        {
            let active = config.toggle_main_window.as_ref() == Some(&binding);
            let view = cx.entity();
            presets = presets.child(
                Button::new(("settings-shortcut-preset", i))
                    .ghost()
                    .xsmall()
                    .compact()
                    .when(active, |b| {
                        b.bg(theme.primary.opacity(0.12)).text_color(theme.primary)
                    })
                    .label(hotkey::format_shortcut_binding(&binding))
                    .disabled(self.recording_target.is_some())
                    .on_click(move |_, window, cx| {
                        view.update(cx, |v, cx| {
                            v.apply_binding(ToggleMainWindow, Some(binding.clone()), window, cx)
                        })
                    }),
            );
        }
        let mut preset_row = h_flex().w_full().px_4().pb_2().gap_2().child(presets);
        if crate::services::system::win_v_hotkey::is_win_v_hotkey_disabled() {
            preset_row = preset_row.child(div().flex_none().child(restore_system_win_v_button(
                cx.entity(),
                t.translate("settings.shortcuts.save_error"),
                t.clone(),
                self.recording_target.is_some(),
            )));
        }
        let mut content = v_flex().w_full().flex_none().child(preset_row);
        if cfg!(target_os = "windows") {
            let mut active = Vec::new();
            if config.double_tap.enabled {
                if let Some((_, _, key)) = double_tap_keys()
                    .iter()
                    .find(|(key, _, _)| *key == config.double_tap.key)
                {
                    active.push(t.translate_with_args(
                        "settings.shortcuts.tap_summary",
                        &[("key", t.translate(key))],
                    ));
                }
            }
            if config.middle_mouse.enabled {
                let middle = t.translate("settings.shortcuts.middle_mouse.button");
                active.push(match config.middle_mouse.modifier {
                    Some(m) => format!("{} + {middle}", t.translate(m.label_key())),
                    None => middle,
                });
            }
            let expanded = self.window_triggers_expanded;
            content = content.child(
                h_flex()
                    .id("settings-more-window-triggers")
                    .mx_4()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .text_sm()
                    .child(t.translate("settings.shortcuts.more_triggers"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_right()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(active.join(" · ")),
                    )
                    .child(icon(
                        if expanded {
                            "chevron-up"
                        } else {
                            "chevron-down"
                        },
                        14.,
                        theme.muted_foreground,
                    ))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.window_triggers_expanded = !view.window_triggers_expanded;
                        cx.notify();
                    })),
            );
            if expanded {
                content = content
                    .child(self.double_tap_controls(cx))
                    .child(self.middle_mouse_controls(cx));
            }
        }
        content.into_any_element()
    }
}

impl SettingsWindowView {
    pub(in crate::windows::settings) fn save_double_tap(
        &mut self,
        config: crate::config::DoubleTapShortcutConfig,
        cx: &mut Context<Self>,
    ) {
        let error = hotkey::set_double_tap_config(config, cx)
            .err()
            .map(|error| {
                tracing::error!("保存双击按键呼出设置失败：{error}");
                i18n::translator(cx).translate("settings.shortcuts.save_error")
            });
        self.shortcut_error = notify_settings_error(SettingsPage::Shortcuts, error, cx);
        cx.notify();
    }

    fn double_tap_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = i18n::translator(cx);
        let config = config_runtime::shortcuts_config(cx).double_tap;
        let keys = double_tap_keys();
        let mut current = "ctrl";
        let items = keys
            .into_iter()
            .map(|(key, id, label)| {
                if config.key == key {
                    current = id;
                }
                DropdownItem::option(DropdownItemId::new(id), t.translate(label))
                    .selected(config.key == key)
            })
            .collect();
        let view = cx.entity();
        let selector = settings_dropdown(
            "settings-double-tap-key",
            current,
            items,
            move |id, cx| {
                let Some((key, _, _)) = keys.into_iter().find(|(_, code, _)| *code == id.as_str())
                else {
                    return;
                };
                let mut config = config_runtime::shortcuts_config(cx).double_tap;
                config.key = key;
                view.update(cx, |view, cx| view.save_double_tap(config, cx));
            },
            cx,
        );
        let view = cx.entity();
        let title = t.translate("settings.shortcuts.double_tap.enabled");
        let enabled = Switch::new("settings-double-tap-enabled")
            .large()
            .checked(config.enabled)
            .accessibility_label(title.clone())
            .tooltip(t.translate("settings.shortcuts.double_tap.description"))
            .on_click(move |checked, _, cx| {
                let mut config = config_runtime::shortcuts_config(cx).double_tap;
                config.enabled = *checked;
                view.update(cx, |view, cx| view.save_double_tap(config, cx));
            });
        self.trigger_controls(
            title,
            selector,
            enabled,
            config.enabled,
            t.translate("settings.shortcuts.double_tap.interval"),
            t.translate("settings.shortcuts.double_tap.description"),
            "150–600 ms",
            config.interval_ms,
            &self.double_tap_slider,
            cx,
        )
    }

    fn middle_mouse_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let translator = i18n::translator(cx);
        let config = config_runtime::shortcuts_config(cx).middle_mouse;
        let mut items = vec![
            DropdownItem::option(
                DropdownItemId::new("none"),
                translator.translate("settings.shortcuts.middle_mouse.none"),
            )
            .selected(config.modifier.is_none()),
        ];
        items.extend(QuickPasteShortcutModifier::ALL.into_iter().map(|modifier| {
            DropdownItem::option(
                DropdownItemId::new(modifier.code()),
                translator.translate(modifier.label_key()),
            )
            .selected(config.modifier == Some(modifier))
        }));
        let view = cx.entity();
        let modifier_view = view.clone();
        let selector = settings_fused_dropdown(
            "settings-shortcuts-middle-mouse",
            config
                .modifier
                .map(|modifier| modifier.code())
                .unwrap_or("none"),
            items,
            translator.translate("settings.shortcuts.middle_mouse.button"),
            Vec::new(),
            move |id, cx| {
                let modifier = if id.as_str() == "none" {
                    None
                } else {
                    let Some(modifier) = QuickPasteShortcutModifier::from_code(id.as_str()) else {
                        return;
                    };
                    Some(modifier)
                };
                let mut config = config_runtime::shortcuts_config(cx).middle_mouse;
                config.modifier = modifier;
                save_middle_mouse_config(&modifier_view, config, cx);
            },
            |_, _| {},
            !config.enabled,
            cx,
        );
        let enabled = Switch::new("settings-shortcuts-middle-mouse-enabled")
            .tooltip(translator.translate("settings.shortcuts.middle_mouse.description"))
            .large()
            .checked(config.enabled)
            .accessibility_label(translator.translate("settings.shortcuts.middle_mouse.enabled"))
            .on_click(move |checked, _, cx| {
                let mut config = config_runtime::shortcuts_config(cx).middle_mouse;
                config.enabled = *checked;
                save_middle_mouse_config(&view, config, cx);
            });
        let enabled_title = translator.translate("settings.shortcuts.middle_mouse.enabled");
        let threshold_title = translator.translate("settings.shortcuts.middle_mouse.threshold");
        let description = translator.translate("settings.shortcuts.middle_mouse.description");
        self.trigger_controls(
            enabled_title,
            selector,
            enabled,
            config.enabled,
            threshold_title,
            description,
            "10–1000 ms",
            config.hold_threshold_ms,
            &self.middle_mouse_threshold_slider,
            cx,
        )
    }

    fn trigger_controls(
        &self,
        enabled_title: String,
        selector: AnyElement,
        enabled: Switch,
        active: bool,
        threshold_title: String,
        description: String,
        range: &'static str,
        value: u16,
        slider: &Entity<SliderState>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap_2()
            .py_2()
            .child(
                self.highlight_element(
                    theme,
                    enabled_title.clone(),
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .min_h(ui_rem(36.0))
                        .flex_wrap()
                        .justify_between()
                        .gap_4()
                        .px_4()
                        .child(
                            div()
                                .min_w(ui_rem(180.0))
                                .flex_1()
                                .pl_2()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(enabled_title),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_2()
                                .child(selector)
                                .child(enabled),
                        ),
                ),
            )
            .when(
                active || self.highlighted_search.as_deref() == Some(threshold_title.as_str()),
                |this| {
                    this.child(
                        self.highlight_element(
                            theme,
                            threshold_title.clone(),
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .min_h(ui_rem(28.0))
                                .flex_wrap()
                                .justify_between()
                                .gap_4()
                                .px_4()
                                .child(
                                    h_flex()
                                        .id(format!("settings-trigger-{range}"))
                                        .min_w(ui_rem(180.0))
                                        .flex_1()
                                        .pl_2()
                                        .gap_2()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(threshold_title)
                                        .child(div().opacity(0.7).child(range))
                                        .managed_tooltip(move |window, cx| {
                                            Tooltip::new(description.clone()).build(window, cx)
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .w(ui_rem(248.0))
                                        .flex_shrink_0()
                                        .gap_3()
                                        .when(!active, |this| this.opacity(0.5))
                                        .child(Slider::new(slider).disabled(!active).flex_1())
                                        .child(
                                            div()
                                                .w(ui_rem(62.0))
                                                .text_xs()
                                                .text_right()
                                                .text_color(theme.muted_foreground)
                                                .child(format!("{} ms", value)),
                                        ),
                                ),
                        ),
                    )
                },
            )
            .into_any_element()
    }
}

fn save_middle_mouse_config(
    view: &Entity<SettingsWindowView>,
    config: crate::config::MiddleMouseShortcutConfig,
    cx: &mut gpui::App,
) {
    let error = hotkey::set_middle_mouse_config(config, cx)
        .err()
        .map(|error| {
            tracing::error!("保存鼠标中键呼出设置失败：{error}");
            i18n::translator(cx).translate("settings.shortcuts.save_error")
        });
    view.update(cx, |view, cx| {
        view.shortcut_error = notify_settings_error(SettingsPage::Shortcuts, error, cx);
        cx.notify();
    });
}

fn double_tap_keys() -> [(crate::config::DoubleTapKey, &'static str, &'static str); 9] {
    use crate::config::DoubleTapKey::*;
    [
        (
            Control,
            "ctrl",
            "settings.shortcuts.quick_paste_1_to_9.modifier.control",
        ),
        (
            ControlLeft,
            "left-ctrl",
            "settings.shortcuts.double_tap.left_ctrl",
        ),
        (
            ControlRight,
            "right-ctrl",
            "settings.shortcuts.double_tap.right_ctrl",
        ),
        (
            Shift,
            "shift",
            "settings.shortcuts.quick_paste_1_to_9.modifier.shift",
        ),
        (
            ShiftLeft,
            "left-shift",
            "settings.shortcuts.double_tap.left_shift",
        ),
        (
            ShiftRight,
            "right-shift",
            "settings.shortcuts.double_tap.right_shift",
        ),
        (
            Alt,
            "alt",
            "settings.shortcuts.quick_paste_1_to_9.modifier.alt",
        ),
        (
            AltLeft,
            "left-alt",
            "settings.shortcuts.double_tap.left_alt",
        ),
        (
            AltRight,
            "right-alt",
            "settings.shortcuts.double_tap.right_alt",
        ),
    ]
}

fn restore_system_win_v_button(
    view: Entity<SettingsWindowView>,
    save_error: String,
    translator: i18n::Translator,
    recording: bool,
) -> AnyElement {
    let restore_error = translator.translate("settings.shortcuts.win_v_restore.error");
    let save_error_for_restore = save_error.clone();
    Button::new("settings-shortcut-restore-system-win-v")
        .link()
        .xsmall()
        .compact()
        .label(translator.translate("settings.shortcuts.win_v_restore.button"))
        .disabled(recording)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let title = translator.translate("settings.shortcuts.win_v_restore.title");
            let detail = translator.translate("settings.shortcuts.win_v_restore.detail");
            let cancel = gpui::PromptButton::cancel(
                translator.translate("settings.shortcuts.win_v_restore.cancel"),
            );
            let confirm = gpui::PromptButton::ok(
                translator.translate("settings.shortcuts.win_v_restore.confirm"),
            );
            let answer = window.prompt(
                gpui::PromptLevel::Warning,
                &title,
                Some(&detail),
                &[cancel, confirm],
                cx,
            );
            let view = view.clone();
            let save_error = save_error_for_restore.clone();
            let restore_error = restore_error.clone();
            cx.spawn(async move |cx| {
                if answer.await.unwrap_or(0) != 1 {
                    return;
                }
                let reset_result = cx.update(hotkey::reset_toggle_main_window_shortcut);
                if let Err(error) = reset_result {
                    tracing::error!("恢复默认快捷键失败：{error}");
                    let _ = view.update(cx, |view, cx| {
                        view.shortcut_error = notify_settings_error(
                            SettingsPage::Shortcuts,
                            Some(save_error.clone()),
                            cx,
                        );
                        cx.notify();
                    });
                    return;
                }
                let result = cx
                    .background_spawn(async {
                        crate::services::system::win_v_hotkey::enable_win_v_hotkey()
                    })
                    .await;
                cx.update(|cx| {
                    let error = result.err().map(|error| {
                        tracing::error!("恢复系统 Win+V 失败：{error}");
                        restore_error.clone()
                    });
                    let _ = view.update(cx, |view, cx| {
                        view.shortcut_error =
                            notify_settings_error(SettingsPage::Shortcuts, error, cx);
                        view.recording_target = None;
                        cx.notify();
                    });
                });
            })
            .detach();
        })
        .into_any_element()
}

mod global;
mod paste;
mod recorder;
mod window;

use std::{cell::Cell, rc::Rc};

use super::super::{
    SearchTarget, SearchTargetSpec, SettingsPage, SettingsWindowView, ShortcutCategory,
    ShortcutRecordingTarget as Target,
    components::{
        compact_setting_row, settings_dropdown, settings_dropdown_anchor, settings_error_row,
        settings_fused_dropdown, settings_group, settings_page_header, settings_section_title,
    },
    notify_settings_error,
};
use crate::{
    config::{
        MainWindowPage, QueueCommand, QuickPasteShortcutConfig, QuickPasteShortcutKey,
        QuickPasteShortcutModifier, QuickPasteShortcutScope, SessionShortcutId, ShortcutBinding,
        ShortcutsConfig,
    },
    config_runtime,
    hotkey::{self, ShortcutError},
    i18n,
    ui::{icon::icon, scale::ui_rem},
    windows::menu::{DropdownItem, DropdownItemId, DropdownModel, MenuService},
};
use gpui::{AnyElement, App, Context, Entity, KeyDownEvent, Window, div, prelude::*};
use gpui_component::{
    ActiveTheme as _, Disableable as _, InteractiveElementExt as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    scroll::ScrollableElement as _,
    slider::{Slider, SliderState},
    switch::Switch,
    tab::{Tab, TabBar},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};

use recorder::issue_message;

const RECORDER_WIDTH: f32 = 200.;
const ACTIONS_WIDTH: f32 = 56.;
const INDEX: &str = "settings.shortcuts.quick_paste_1_to_9";
type Group = (&'static str, &'static [Target]);

impl ShortcutCategory {
    const ALL: [Self; 4] = [Self::Global, Self::Window, Self::NumberedPaste, Self::Queue];

    fn title(self) -> &'static str {
        match self {
            Self::Global => "settings.shortcuts.global_section",
            Self::Window => "settings.shortcuts.session_section",
            Self::NumberedPaste => "settings.shortcuts.numbered",
            Self::Queue => "settings.page.paste_queue",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Global => "settings.shortcuts.global_description",
            Self::Window => "settings.shortcuts.session_description",
            Self::NumberedPaste => "settings.shortcuts.paste_description",
            Self::Queue => "settings.shortcuts.queue_description",
        }
    }

    fn groups(self) -> &'static [Group] {
        match self {
            Self::Global => global::GROUPS,
            Self::Window => window::GROUPS,
            Self::NumberedPaste => &[],
            Self::Queue => paste::QUEUE_GROUPS,
        }
    }

    fn targets(self) -> impl Iterator<Item = Target> {
        self.groups()
            .iter()
            .flat_map(|(_, targets)| targets.iter().copied())
    }

    pub(in crate::windows::settings) fn for_key(key: &str) -> Self {
        if key == INDEX {
            return Self::NumberedPaste;
        }
        Self::ALL
            .into_iter()
            .find(|category| {
                category.title() == key || category.targets().any(|target| target.label() == key)
            })
            .unwrap_or(Self::Global)
    }

    pub(in crate::windows::settings) fn search_specs() -> impl Iterator<Item = SearchTargetSpec> {
        Self::ALL
            .into_iter()
            .flat_map(|category| {
                let title = if category == Self::NumberedPaste {
                    INDEX
                } else {
                    category.title()
                };
                std::iter::once((title, Some(category.description())))
                    .chain(category.targets().map(|target| (target.label(), None)))
            })
            .map(|(title_key, description_key)| SearchTargetSpec {
                page: SettingsPage::Shortcuts,
                title_key,
                description_key,
                ratio: 0.,
            })
    }

    fn reset(self, config: &mut ShortcutsConfig) {
        let defaults = ShortcutsConfig::default();
        for target in self.targets() {
            target.set(config, target.binding(&defaults).cloned());
        }
        match self {
            Self::Global => {
                config.double_tap = defaults.double_tap;
                config.middle_mouse = defaults.middle_mouse;
                config.add_favorite_open_editor_on_empty =
                    defaults.add_favorite_open_editor_on_empty;
            }
            Self::Window => {
                for id in SessionShortcutId::ALL {
                    config.session_mut(id).only_in_window = defaults.session(id).only_in_window;
                }
            }
            Self::NumberedPaste => config.quick_paste_1_to_9 = defaults.quick_paste_1_to_9,
            Self::Queue => {}
        }
    }
}

impl SettingsWindowView {
    pub(in crate::windows::settings) fn select_shortcut_category(
        &mut self,
        category: ShortcutCategory,
        cx: &mut Context<Self>,
    ) {
        self.cancel_shortcut_recording(cx);
        self.clear_search_highlight();
        self.shortcut_issue = None;
        self.shortcut_error = None;
        self.selected_shortcut_category = category;
        cx.notify();
    }

    pub(in crate::windows::settings) fn render_shortcuts(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let t = i18n::translator(cx);
        let category = self.selected_shortcut_category;
        let scroll = &self.shortcut_scroll_handles[category as usize];
        let shortcuts = config_runtime::shortcuts_config(cx);
        let defaults = ShortcutsConfig::default();
        let view = cx.entity();
        let tabs = TabBar::new("settings-shortcuts-category-tabs")
            .underline()
            .small()
            .selected_index(category as usize)
            .children(ShortcutCategory::ALL.map(|c| Tab::new().label(t.translate(c.title()))))
            .on_click(move |index, _, cx| {
                view.update(cx, |view, cx| {
                    view.select_shortcut_category(ShortcutCategory::ALL[*index], cx)
                })
            });
        let description = self.highlight_element(
            theme,
            t.translate(category.title()),
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(t.translate(category.description())),
        );
        let mut content = v_flex().w_full().flex_none().min_w_0();
        let scope_row = if category == ShortcutCategory::Window {
            Some(
                h_flex()
                    .w_full()
                    .flex_none()
                    .gap_2()
                    .child(div().min_w_0().flex_1().child(description))
                    .child(self.select_all_scopes(&shortcuts, cx)),
            )
        } else {
            content = content.child(description);
            None
        };
        for &(title, targets) in category.groups() {
            let mut group = settings_group(theme);
            for &target in targets {
                group = group.child(self.shortcut_row(target, &shortcuts, &defaults, cx));
                if target == Target::ToggleMainWindow {
                    group = group.child(self.window_triggers(&shortcuts, cx));
                }
            }
            content = content
                .child(settings_section_title(theme, t.translate(title)))
                .child(group);
        }
        if category == ShortcutCategory::NumberedPaste {
            content = content.child(self.index_shortcuts(shortcuts.quick_paste_1_to_9, cx));
        }
        if category == ShortcutCategory::Queue {
            content = content.child(div().pt_3().child(settings_group(theme).child(
                self.page_link_row(
                    theme,
                    SettingsPage::PasteQueue,
                    t.translate("settings.shortcuts.queue_link"),
                    cx,
                ),
            )));
        }
        v_flex()
            .id("settings-shortcuts-page")
            .size_full()
            .min_w_0()
            .min_h_0()
            .gap_2()
            .capture_key_down(cx.listener(Self::record_key))
            .on_modifiers_changed(cx.listener(
                |view, event: &gpui::ModifiersChangedEvent, _, cx| {
                    if view.recording_target.is_some() {
                        view.recording_modifiers = event.modifiers;
                        cx.notify();
                    }
                },
            ))
            .child(settings_page_header(
                theme,
                t.translate("settings.page.shortcuts"),
                t.translate("settings.shortcuts.description"),
                self.reset_menu(cx),
            ))
            .child(div().w_full().min_w_0().flex_none().child(tabs))
            .when(!hotkey::global_hotkeys_enabled(cx), |this| {
                let filtered =
                    crate::services::application_filter::ApplicationFilterService::hotkeys_blocked(
                        cx,
                    );
                this.child(
                    div()
                        .rounded_md()
                        .p_2()
                        .bg(theme.warning.opacity(0.12))
                        .text_sm()
                        .child(t.translate(if filtered {
                            "settings.shortcuts.filtered"
                        } else {
                            "settings.shortcuts.paused"
                        })),
                )
            })
            .children(scope_row)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .id(("settings-shortcuts-scroll", category as usize))
                            .size_full()
                            .min_h_0()
                            .track_scroll(scroll)
                            .overflow_y_scroll()
                            .lock_scroll_axis()
                            .child(content),
                    )
                    .vertical_scrollbar(scroll),
            )
            .when_some(self.shortcut_error.as_ref(), |this, error| {
                this.child(settings_error_row(theme, error))
            })
            .into_any_element()
    }

    fn reset_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = i18n::translator(cx);
        let view = cx.entity();
        let category = self.selected_shortcut_category;
        let actions = [
            (Some(category), "settings.shortcuts.reset_category"),
            (None, "settings.shortcuts.reset_all"),
        ];
        let menu = DropdownModel::new(
            actions
                .into_iter()
                .map(|(_, label)| {
                    DropdownItem::option(DropdownItemId::new(label), t.translate(label))
                })
                .collect(),
        );
        let bounds = Rc::new(Cell::new(None));
        let painted_bounds = bounds.clone();
        Button::new("settings-shortcuts-reset")
            .warning()
            .small()
            .label(t.translate("settings.shortcuts.reset"))
            .child(icon(
                "chevron-down",
                13.,
                cx.theme().button_warning_foreground,
            ))
            .on_prepaint_bounds(move |rect, _, _| painted_bounds.set(Some(rect)))
            .on_click(move |_, window, cx| {
                let Some(anchor) = bounds
                    .get()
                    .and_then(|rect| settings_dropdown_anchor(rect, window, cx))
                else {
                    return;
                };
                let parent = window.window_handle();
                let view = view.clone();
                MenuService::open_dropdown_menu(
                    menu.clone(),
                    anchor,
                    move |id, cx| {
                        let Some((scope, label)) =
                            actions.into_iter().find(|(_, key)| *key == id.as_str())
                        else {
                            return;
                        };
                        let _ = parent.update(cx, |_, window, cx| {
                            Self::confirm_reset(&view, scope, label, window, cx);
                        });
                    },
                    cx,
                );
            })
            .into_any_element()
    }

    fn confirm_reset(
        view: &Entity<Self>,
        scope: Option<ShortcutCategory>,
        label: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let t = i18n::translator(cx);
        let detail = match scope {
            Some(c) => t.translate_with_args(
                "settings.shortcuts.reset_category_detail",
                &[("category", t.translate(c.title()))],
            ),
            None => t.translate("settings.shortcuts.reset_all_detail"),
        };
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &t.translate(label),
            Some(&detail),
            &[
                gpui::PromptButton::cancel(t.translate("main.form.cancel")),
                gpui::PromptButton::ok(t.translate("settings.shortcuts.reset")),
            ],
            cx,
        );
        let view = view.downgrade();
        cx.spawn(async move |cx| {
            if answer.await.ok() != Some(1) {
                return;
            }
            let _ = view.update(cx, |view, cx| {
                view.cancel_shortcut_recording(cx);
                view.shortcut_issue = None;
                let config = scope.map(|category| {
                    let mut config = config_runtime::shortcuts_config(cx);
                    category.reset(&mut config);
                    config
                });
                let result = hotkey::reset_shortcuts(config, cx);
                let error = result
                    .err()
                    .map(|error| issue_message(&error, "", &i18n::translator(cx)).0);
                view.shortcut_error = notify_settings_error(SettingsPage::Shortcuts, error, cx);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_reset_preserves_other_bindings_and_checks_collisions() {
        let mut config = ShortcutsConfig::default();
        config.open_settings = config.paste_queue.remove(&QueueCommand::Next);
        config.quick_paste_1_to_9.enabled = true;
        let before = config.clone();
        ShortcutCategory::Queue.reset(&mut config);
        assert_eq!(config.open_settings, before.open_settings);
        assert_eq!(config.quick_paste_1_to_9, before.quick_paste_1_to_9);
        let error = hotkey::validate_shortcuts_config(&config).unwrap_err();
        let t = i18n::Translator::builtin(i18n::Locale::zh_cn());
        assert_eq!(
            issue_message(&error, QueueCommand::Next.label(), &t).1,
            Some(Target::OpenSettings.label())
        );
        assert_eq!(
            issue_message(&error, Target::OpenSettings.label(), &t).1,
            Some(QueueCommand::Next.label())
        );

        config.quick_paste = config.open_settings.take();
        let quick_paste = config.quick_paste.clone();
        ShortcutCategory::NumberedPaste.reset(&mut config);
        assert_eq!(config.quick_paste, quick_paste);
        assert_eq!(
            config.quick_paste_1_to_9,
            QuickPasteShortcutConfig::default()
        );
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn shortcut_search_recording_and_cancel(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.json");
        cx.update(|cx| {
            gpui_component::init(cx);
            i18n::install(i18n::Locale::zh_cn(), cx);
            config_runtime::ConfigRuntime::install(&file, cx);
            crate::state_runtime::StateRuntime::install(dir.path().join("state.json"), cx);
            crate::window_material::install(cx);
            cx.set_global(crate::windows::main::MainWindowService::default());
            cx.set_global(crate::windows::quick_paste::QuickPasteWindowService::default());
            hotkey::install_for_shortcut_test(cx);
        });
        let mut host = None;
        let window = cx.open_window(gpui::size(gpui::px(720.), gpui::px(500.)), |w, cx| {
            let view = cx.new(|cx| SettingsWindowView::new(w, cx));
            host = Some(view.clone());
            gpui_component::Root::new(view, w, cx)
        });
        let view = host.unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        for (key, category) in [
            (
                Target::Queue(QueueCommand::Next).label(),
                ShortcutCategory::Queue,
            ),
            (
                Target::Session(SessionShortcutId::FocusSearch).label(),
                ShortcutCategory::Window,
            ),
            (INDEX, ShortcutCategory::NumberedPaste),
            (Target::QuickPaste.label(), ShortcutCategory::Global),
            (Target::AddFavorite.label(), ShortcutCategory::Global),
            (Target::ToggleMainWindow.label(), ShortcutCategory::Global),
        ] {
            visual.update(|w, cx| {
                let t = i18n::translator(cx);
                let found = crate::windows::settings::search_targets(&t, &t.translate(key))
                    .into_iter()
                    .find(|s| s.page == SettingsPage::Shortcuts && s.title_key == key)
                    .unwrap();
                view.update(cx, |v, cx| {
                    v.select_search_result(found, cx);
                    assert_eq!(v.selected_shortcut_category, category);
                });
                w.draw(cx).clear(cx);
                w.simulate_next_frame(cx);
                w.draw(cx).clear(cx);
            });
            visual.run_until_parked();
            let bounds = visual.debug_bounds(key).unwrap();
            if category == ShortcutCategory::Window {
                let select_all = visual.debug_bounds("shortcut-select-all").unwrap();
                assert!(select_all.size.width >= gpui::px(60.), "{select_all:?}");
                for (x, checked) in [
                    (select_all.left() + gpui::px(16.), true),
                    (select_all.right() - gpui::px(16.), false),
                ] {
                    visual
                        .simulate_click(gpui::point(x, select_all.center().y), Default::default());
                    cx.update(|cx| {
                        let config = config_runtime::shortcuts_config(cx);
                        assert!(
                            SessionShortcutId::ALL
                                .into_iter()
                                .all(|id| config.session(id).only_in_window == checked)
                        );
                    });
                }
            } else if key == Target::AddFavorite.label() {
                let option = visual.debug_bounds("shortcut-favorite-option").unwrap();
                assert!((option.center().y - bounds.center().y).abs() <= gpui::px(0.5));
                assert!(option.left() > bounds.right());
            }
            let viewport = view.read_with(cx, |v, _| {
                v.shortcut_scroll_handles[category as usize].bounds()
            });
            assert!(
                bounds.left() >= viewport.left()
                    && bounds.right() <= viewport.right()
                    && bounds.top() >= viewport.top()
                    && bounds.bottom() <= viewport.bottom()
                    && bounds.bottom() <= gpui::px(500.),
                "{key}: {bounds:?}, {viewport:?}"
            );
        }
        let recorder = visual
            .debug_bounds(Target::ToggleMainWindow.label())
            .unwrap();
        let pos = recorder.center();
        let clear = visual.debug_bounds("shortcut-main-clear").unwrap().center();
        let reset = visual.debug_bounds("shortcut-main-reset").unwrap().center();
        visual.simulate_click(clear, Default::default());
        cx.update(|cx| {
            assert!(
                config_runtime::shortcuts_config(cx)
                    .toggle_main_window
                    .is_none()
            )
        });
        visual.simulate_click(reset, Default::default());
        cx.update(|cx| {
            assert_eq!(
                config_runtime::shortcuts_config(cx),
                ShortcutsConfig::default()
            )
        });
        visual.simulate_click(pos, Default::default());
        visual.simulate_click(pos, Default::default());
        view.read_with(cx, |v, _| {
            assert_eq!(v.recording_target, Some(Target::ToggleMainWindow))
        });
        let blank = gpui::point(recorder.left() - gpui::px(6.), pos.y);
        visual.simulate_click(blank, Default::default());
        view.read_with(cx, |v, _| assert!(v.recording_target.is_none()));
        visual.simulate_click(pos, Default::default());
        visual.simulate_modifiers_change(gpui::Modifiers {
            control: true,
            ..Default::default()
        });
        view.read_with(cx, |v, _| {
            assert!(
                v.recording_modifiers.control
                    && v.recording_target == Some(Target::ToggleMainWindow)
            )
        });
        visual.simulate_keystrokes("escape");
        view.read_with(cx, |v, _| assert!(v.recording_target.is_none()));
        visual.simulate_click(pos, Default::default());
        visual.simulate_keystrokes("ctrl-shift-v");
        view.read_with(cx, |v, cx| {
            assert!(matches!(
                v.shortcut_issue,
                Some((_, ShortcutError::Conflict(..)))
            ));
            assert_eq!(
                config_runtime::shortcuts_config(cx),
                ShortcutsConfig::default()
            );
        });

        let link = visual.debug_bounds("shortcut-conflict-link").unwrap();
        visual.simulate_click(link.center(), Default::default());
        view.read_with(cx, |v, _| {
            assert_eq!(v.selected_shortcut_category, ShortcutCategory::Queue)
        });
        visual.update(|w, cx| {
            w.simulate_next_frame(cx);
            w.draw(cx).clear(cx);
        });
        let next = visual.debug_bounds(QueueCommand::Next.label()).unwrap();
        visual.simulate_click(next.center(), Default::default());
        visual.simulate_keystrokes("ctrl-alt-f8");
        let updated = cx.update(|cx| config_runtime::shortcuts_config(cx));
        assert_eq!(updated.paste_queue[&QueueCommand::Next].key, "f8");
        for (answer, expected) in [("取消", updated), ("恢复默认", ShortcutsConfig::default())]
        {
            visual.update(|w, cx| {
                SettingsWindowView::confirm_reset(
                    &view,
                    Some(ShortcutCategory::Queue),
                    "settings.shortcuts.reset_category",
                    w,
                    cx,
                );
            });
            cx.simulate_prompt_answer(answer);
            visual.run_until_parked();
            cx.update(|cx| assert_eq!(config_runtime::shortcuts_config(cx), expected));
        }
    }
}

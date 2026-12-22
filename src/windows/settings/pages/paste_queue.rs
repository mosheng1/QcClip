use super::super::{
    SettingsPage, SettingsWindowView,
    components::{settings_group, settings_page_header, settings_section_title},
    notify_settings_error,
};
use crate::{
    config::{PasteQueueConfig, QueueDisplay},
    config_runtime, i18n,
    ui::{SingleSelectOption, single_select},
};
use gpui::{AnyElement, App, Context, prelude::*};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    switch::Switch,
    v_flex,
};

fn save(cfg: PasteQueueConfig, cx: &mut App) {
    if let Err(e) = config_runtime::set_paste_queue_config(cfg, cx) {
        notify_settings_error(SettingsPage::PasteQueue, Some(e.to_string()), cx);
    }
}
impl SettingsWindowView {
    pub(in crate::windows::settings) fn render_paste_queue(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let t = i18n::translator(cx);
        let cfg = config_runtime::paste_queue_config(cx);
        let reset = Button::new("queue-reset")
            .warning()
            .small()
            .label(t.translate("settings.action.reset_page"))
            .on_click(|_, _, cx| save(PasteQueueConfig::default(), cx));
        let animate = config_runtime::animation_enabled(
            cx,
            crate::config::AnimationKind::SingleSelectIndicator,
        );
        let selector = single_select(
            "queue-display",
            [
                (QueueDisplay::Capsule, "queue.capsule"),
                (QueueDisplay::Desktop, "queue.desktop"),
                (QueueDisplay::Silent, "queue.silent"),
            ]
            .into_iter()
            .map(|(v, key)| SingleSelectOption::new(v, t.translate(key))),
            cfg.display,
            move |display, cx| save(PasteQueueConfig { display, ..cfg }, cx),
            theme,
            animate,
        );
        let display = settings_group(theme).child(self.setting_row(
            theme,
            t.translate("queue.display"),
            Some(t.translate("queue.display.description").into()),
            selector,
        ));
        let toggle = |key: &'static str, value: bool, set: fn(&mut PasteQueueConfig, bool)| {
            self.setting_row(
                theme,
                t.translate(key),
                Some(t.translate(&format!("{key}.description")).into()),
                Switch::new(key)
                    .large()
                    .checked(value)
                    .disabled(key == "queue.keep_completed" && cfg.loop_paste)
                    .accessibility_label(t.translate(key))
                    .on_click(move |v, _, cx| {
                        let mut next = config_runtime::paste_queue_config(cx);
                        set(&mut next, *v);
                        save(next, cx)
                    }),
            )
        };
        let display = display.child(toggle("queue.show_preview", cfg.show_preview, |c, v| {
            c.show_preview = v
        }));
        let order = single_select(
            "queue-order",
            [
                SingleSelectOption::new(false, t.translate("queue.fifo")),
                SingleSelectOption::new(true, t.translate("queue.lifo")),
            ],
            cfg.reverse,
            move |reverse, cx| save(PasteQueueConfig { reverse, ..cfg }, cx),
            theme,
            animate,
        );
        let toggles: [(&str, bool, fn(&mut PasteQueueConfig, bool)); 5] = [
            ("queue.allow_duplicates", cfg.allow_duplicates, |c, v| {
                c.allow_duplicates = v
            }),
            ("queue.record_history", cfg.record_history, |c, v| {
                c.record_history = v
            }),
            ("queue.plain_text", cfg.plain_text, |c, v| c.plain_text = v),
            ("queue.loop_paste", cfg.loop_paste, |c, v| c.loop_paste = v),
            ("queue.keep_completed", cfg.retain_completed(), |c, v| {
                c.keep_completed = v
            }),
        ];
        let group = settings_group(theme)
            .child(self.setting_row(
                theme,
                t.translate("queue.reverse"),
                Some(t.translate("queue.reverse.description").into()),
                order,
            ))
            .children(
                toggles
                    .into_iter()
                    .map(|(key, value, set)| toggle(key, value, set)),
            );
        v_flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .child(settings_page_header(
                theme,
                t.translate("settings.page.paste_queue"),
                t.translate("queue.description"),
                gpui_component::h_flex()
                    .gap_2()
                    .child(
                        Button::new("open-queue")
                            .small()
                            .label(t.translate("queue.open"))
                            .on_click(|_, _, cx| {
                                crate::windows::paste_queue::QueueWindow::open(cx)
                            }),
                    )
                    .child(reset),
            ))
            .child(settings_section_title(
                theme,
                t.translate("queue.display_group"),
            ))
            .child(display)
            .child(settings_section_title(
                theme,
                t.translate("queue.behavior_group"),
            ))
            .child(group)
            .child(settings_section_title(
                theme,
                t.translate("settings.section.related_settings"),
            ))
            .child(settings_group(theme).child(self.page_link_row(
                theme,
                SettingsPage::Shortcuts,
                t.translate("queue.keys"),
                cx,
            )))
            .into_any_element()
    }
}

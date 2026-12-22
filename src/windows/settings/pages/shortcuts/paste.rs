use super::*;
use QueueCommand::*;
use Target::Queue;

pub(super) const QUEUE_GROUPS: &[Group] = &[
    (
        "settings.shortcuts.queue_controls",
        &[Queue(Toggle), Queue(Collect), Queue(Clipboard)],
    ),
    (
        "settings.shortcuts.queue_paste",
        &[Queue(Next), Queue(Previous), Queue(Repeat)],
    ),
    (
        "settings.shortcuts.queue_manage",
        &[Queue(Swap), Queue(Reverse), Queue(Reset), Queue(Clear)],
    ),
];

impl SettingsWindowView {
    fn change_index(
        &mut self,
        change: impl FnOnce(&mut QuickPasteShortcutConfig),
        cx: &mut Context<Self>,
    ) {
        let mut config = config_runtime::shortcuts_config(cx);
        change(&mut config.quick_paste_1_to_9);
        self.save_bindings(INDEX, config, cx);
    }

    pub(super) fn index_shortcuts(
        &self,
        config: QuickPasteShortcutConfig,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let t = i18n::translator(cx);
        let title = t.translate(INDEX);
        let view = cx.entity();
        let enabled = Switch::new("settings-shortcuts-quick-paste-1-to-9-enabled")
            .large()
            .checked(config.enabled)
            .accessibility_label(t.translate("settings.shortcuts.quick_paste_1_to_9.enabled"))
            .tooltip(t.translate("settings.shortcuts.quick_paste_1_to_9.enabled.tooltip"))
            .on_click(move |checked, _, cx| {
                view.update(cx, |v, cx| v.change_index(|c| c.enabled = *checked, cx))
            });
        let mut section = v_flex().w_full().flex_none().child(
            settings_section_title(theme, title.clone())
                .debug_selector(|| INDEX.into())
                .child(enabled),
        );
        let modifiers = QuickPasteShortcutModifier::ALL
            .into_iter()
            .map(|m| {
                DropdownItem::option(DropdownItemId::new(m.code()), t.translate(m.label_key()))
                    .selected(m == config.modifier)
            })
            .collect();
        let keys = QuickPasteShortcutKey::ALL
            .into_iter()
            .map(|k| {
                DropdownItem::option(DropdownItemId::new(k.code()), t.translate(k.label_key()))
                    .selected(k == config.key)
            })
            .collect();
        let modifier_view = cx.entity();
        let key_view = cx.entity();
        let selector = settings_fused_dropdown(
            "settings-shortcuts-quick-paste-1-to-9",
            config.modifier.code(),
            modifiers,
            config.key.code(),
            keys,
            move |id, cx| {
                if let Some(m) = QuickPasteShortcutModifier::from_code(id.as_str()) {
                    modifier_view.update(cx, |v, cx| v.change_index(|c| c.modifier = m, cx));
                }
            },
            move |id, cx| {
                if let Some(key) = QuickPasteShortcutKey::from_code(id.as_str()) {
                    key_view.update(cx, |v, cx| v.change_index(|c| c.key = key, cx));
                }
            },
            false,
            cx,
        );
        let view = cx.entity();
        let scope = settings_dropdown(
            "settings-shortcuts-quick-paste-scope",
            config.scope.label_key(),
            QuickPasteShortcutScope::ALL
                .into_iter()
                .map(|scope| {
                    DropdownItem::option(
                        DropdownItemId::new(scope.label_key()),
                        t.translate(scope.label_key()),
                    )
                    .selected(scope == config.scope)
                })
                .collect(),
            move |id, cx| {
                if let Some(scope) = QuickPasteShortcutScope::ALL
                    .into_iter()
                    .find(|scope| scope.label_key() == id.as_str())
                {
                    view.update(cx, |v, cx| v.change_index(|c| c.scope = scope, cx));
                }
            },
            cx,
        );
        let view = cx.entity();
        let pinned = t.translate("settings.shortcuts.quick_paste_1_to_9.include_pinned");
        let checkbox = Checkbox::new("settings-shortcuts-quick-paste-1-to-9-include-pinned")
            .checked(config.include_pinned)
            .accessibility_label(pinned.clone())
            .tooltip(t.translate("settings.shortcuts.quick_paste_1_to_9.include_pinned.tooltip"))
            .on_click(move |checked, _, cx| {
                view.update(cx, |v, cx| {
                    v.change_index(|c| c.include_pinned = *checked, cx)
                })
            });
        let mut group = settings_group(theme).child(compact_setting_row(
            theme,
            t.translate("settings.page.shortcuts"),
            selector,
        ));
        match hotkey::quick_paste_index_registration_status(cx) {
            hotkey::RegistrationStatus::Inactive => {
                group = group.child(
                    div()
                        .px_4()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(t.translate("settings.shortcuts.quick_paste_1_to_9.inactive")),
                )
            }
            hotkey::RegistrationStatus::Failed => {
                let failures = hotkey::quick_paste_index_registration_failures(cx);
                group = group.child(div().px_4().text_xs().text_color(theme.danger).child(
                    t.translate_with_args(
                        "settings.shortcuts.index_failed",
                        &[("keys", failures.join(", "))],
                    ),
                ));
            }
            _ => {}
        }
        section = section.child(
            group
                .child(compact_setting_row(
                    theme,
                    t.translate("settings.shortcuts.quick_paste_1_to_9.scope"),
                    scope,
                ))
                .child(compact_setting_row(theme, pinned, checkbox)),
        );
        if let Some(issue) = self.issue_row(INDEX, cx) {
            section = section.child(issue);
        }
        self.highlight_element(theme, title, section)
    }
}

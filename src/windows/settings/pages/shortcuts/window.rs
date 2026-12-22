use super::*;
use SessionShortcutId::*;
use Target::Session;

pub(super) const GROUPS: &[Group] = &[
    (
        "settings.shortcuts.navigation",
        &[
            Session(SelectPreviousItem),
            Session(SelectNextItem),
            Session(SelectFirstItem),
            Session(SelectLastItem),
        ],
    ),
    (
        "settings.shortcuts.tabs",
        &[Session(PreviousTab), Session(NextTab), Session(FocusSearch)],
    ),
    (
        "settings.shortcuts.items",
        &[
            Session(ExecutePaste),
            Session(ToggleFavorite),
            Session(TogglePinned),
            Session(PinToScreen),
            Session(SplitWords),
            Session(DeleteItem),
        ],
    ),
    (
        "settings.shortcuts.controls",
        &[Session(ToggleWindowFixed), Session(HideWindow)],
    ),
];

impl SettingsWindowView {
    pub(super) fn select_all_scopes(
        &self,
        shortcuts: &ShortcutsConfig,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let t = i18n::translator(cx);
        let count = SessionShortcutId::ALL
            .into_iter()
            .filter(|id| shortcuts.session(*id).only_in_window)
            .count();
        let all = count == SessionShortcutId::ALL.len();
        let view = cx.entity();
        let theme = cx.theme().colors;
        Checkbox::new("settings-session-shortcuts-select-all-scope")
            .debug_selector(|| "shortcut-select-all".into())
            .label(t.translate("settings.shortcuts.select_all"))
            .checked(all)
            .indeterminate(count > 0 && !all)
            .tooltip(t.translate("settings.shortcuts.only_in_window"))
            .flex_none()
            .flex_row_reverse()
            .min_w(ui_rem(72.))
            .gap_1p5()
            .mr_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(theme.input.opacity(0.32))
            .bg(theme.background)
            .cursor_pointer()
            .hover(|style| style.bg(theme.accent).border_color(theme.primary))
            .on_click(move |checked, _, cx| {
                let result = hotkey::set_all_session_shortcuts_only_in_window(*checked, cx);
                view.update(cx, |view, cx| view.shortcut_result(result, cx));
            })
    }

    pub(super) fn scope_checkbox(
        &self,
        id: SessionShortcutId,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let t = i18n::translator(cx);
        let view = cx.entity();
        Checkbox::new(format!("settings-shortcut-{}-only-in-window", id.code()))
            .checked(checked)
            .accessibility_label(format!(
                "{} · {}",
                t.translate(id.label_key()),
                t.translate("settings.shortcuts.only_in_window")
            ))
            .tooltip(t.translate("settings.shortcuts.only_in_window"))
            .on_click(move |checked, _, cx| {
                let result = hotkey::set_session_shortcut_only_in_window(id, *checked, cx);
                view.update(cx, |view, cx| view.shortcut_result(result, cx));
            })
    }
}

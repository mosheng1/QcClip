use super::super::components as sheet_ui;
use super::super::{SettingsWindowView, open_settings_directory};
use crate::{
    i18n,
    services::{
        data_management::{
            self, DataManagementService,
            package::{CloudPackage, ExportOptions, ImportMode, PackageJob, PackagePreview, Scope},
        },
        sync::SyncService,
    },
    ui::scale::ui_rem,
    windows::{
        main::MainWindowService,
        notification::{NotificationLevel, NotificationService},
    },
};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, Render, Window, div, prelude::*,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    radio::Radio,
    scroll::ScrollableElement as _,
    switch::Switch,
    v_flex,
};
use std::{path::PathBuf, sync::Arc};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PanelMode {
    Export,
    Import,
    Cloud,
}

struct PackagePanel {
    host: Entity<SettingsWindowView>,
    mode: PanelMode,
    options: ExportOptions,
    days: Entity<InputState>,
    password: Entity<InputState>,
    confirmation: Entity<InputState>,
    tags_open: bool,
    tag_search: Entity<InputState>,
    encrypted_source: bool,
    focus_password: bool,
    return_to_cloud: bool,
    work_label: &'static str,
    encrypt: bool,
    cloud_export: bool,
    cloud_available: bool,
    tags: Vec<(i64, String)>,
    files: Vec<CloudPackage>,
    loaded: bool,
    downloading: Option<String>,
    delete_pending: Option<String>,
    source: Option<PathBuf>,
    download: Option<tempfile::TempDir>,
    prepared: Option<Arc<PackagePreview>>,
    scope: Scope,
    replace: bool,
    replace_confirmed: bool,
    keep_backup: Option<bool>,
    job: Option<PackageJob>,
    summary: Option<String>,
    busy: bool,
    error: Option<String>,
    backup: Option<PathBuf>,
    clear_secret: bool,
}

pub(super) fn open(
    host: Entity<SettingsWindowView>,
    mode: PanelMode,
    window: &mut Window,
    cx: &mut App,
) {
    if host.read(cx).data_busy {
        return;
    }
    let panel = create_panel(host, mode, window, cx);
    panel.update(cx, |p, cx| {
        cx.subscribe(&p.password, |p, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. })
                && p.encrypted_source
                && !p.busy
                && p.prepared.is_none()
            {
                let panel = cx.entity();
                cx.defer(move |cx| inspect(panel, cx));
            }
        })
        .detach();
        for input in [&p.days, &p.password, &p.confirmation] {
            cx.subscribe(input, |p, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && p.error.take().is_some() {
                    cx.notify();
                }
            })
            .detach();
        }
        cx.subscribe(&p.tag_search, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
    });
    let content = panel.clone();
    window.open_sheet(cx, move |sheet, _, cx| {
        sheet
            .title(tr(
                cx,
                match content.read(cx).mode {
                    PanelMode::Export => "package.export",
                    PanelMode::Import => "package.import",
                    PanelMode::Cloud => "package.cloud",
                },
            ))
            .overlay_closable(!content.read(cx).busy)
            .map(|sheet| sheet_ui::form_sheet(sheet, cx))
            .on_close({
                let panel = content.clone();
                move |_, window, cx| {
                    panel.update(cx, |panel, cx| panel.clear_password(window, cx));
                }
            })
            .child(content.clone())
    });
    if mode == PanelMode::Cloud && panel.read(cx).cloud_available {
        refresh_cloud(panel, cx);
    }
}

fn create_panel(
    host: Entity<SettingsWindowView>,
    mode: PanelMode,
    window: &mut Window,
    cx: &mut App,
) -> Entity<PackagePanel> {
    let service = cx.global::<DataManagementService>().clone();
    let available = SyncService::snapshot(cx)
        .config
        .is_some_and(|c| !c.dav.url.trim().is_empty());
    let tags = match service.package_tags() {
        Ok(tags) => tags,
        Err(error) => {
            tracing::warn!("读取导出标签失败：{error}");
            Vec::new()
        }
    };
    cx.new(|cx| PackagePanel {
        host,
        mode,
        options: ExportOptions {
            scope: Scope {
                favorites: true,
                ..Default::default()
            },
            ..Default::default()
        },
        days: cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "package.all_history"))),
        password: cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr(cx, "package.password"))
        }),
        confirmation: cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr(cx, "package.password_confirm"))
        }),
        tags_open: false,
        tag_search: cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "package.search"))),
        encrypted_source: false,
        focus_password: false,
        return_to_cloud: false,
        work_label: "package.working",
        encrypt: false,
        cloud_export: false,
        cloud_available: available,
        tags,
        files: Vec::new(),
        loaded: false,
        downloading: None,
        delete_pending: None,
        source: None,
        download: None,
        prepared: None,
        scope: Scope::default(),
        replace: false,
        replace_confirmed: false,
        keep_backup: None,
        job: None,
        summary: None,
        busy: false,
        error: None,
        backup: None,
        clear_secret: false,
    })
}

impl PackagePanel {
    fn backup_requested(&self) -> bool {
        self.prepared.as_ref().is_some_and(|p| p.local_data)
            && self
                .keep_backup
                .unwrap_or(self.replace || self.scope.settings)
    }
    fn clear_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.password
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.confirmation
            .update(cx, |input, cx| input.set_value("", window, cx));
    }
    fn switch(&mut self, mode: PanelMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode || self.busy {
            return;
        }
        self.summary = None;
        self.return_to_cloud = self.mode == PanelMode::Cloud;
        self.mode = mode;
        self.encrypted_source = false;
        self.delete_pending = None;
        self.error = None;
        self.prepared = None;
        self.source = None;
        self.download = None;
        self.replace = false;
        self.replace_confirmed = false;
        self.keep_backup = None;
        self.clear_password(window, cx);
        cx.notify();
    }
    fn scope_controls(&self, export: bool, cx: &mut Context<Self>) -> AnyElement {
        let scope = if export {
            &self.options.scope
        } else {
            &self.scope
        };
        let available = self.prepared.as_ref().map(|p| &p.manifest.scope);
        let all = available.cloned().unwrap_or(Scope {
            history: true,
            favorites: true,
            gallery: true,
            settings: true,
        });
        let selected = scope.contains(&all);
        let select = cx.entity();
        let mut content = v_flex()
            .gap_3()
            .p_3()
            .rounded(ui_rem(12.0))
            .bg(cx.theme().title_bar)
            .child(
                h_flex()
                    .justify_between()
                    .child(heading(
                        if export {
                            "package.export_scope"
                        } else {
                            "package.import_scope"
                        },
                        cx,
                    ))
                    .child(
                        Button::new("scope-all")
                            .ghost()
                            .small()
                            .disabled(self.busy)
                            .label(tr(
                                cx,
                                if selected {
                                    "package.none"
                                } else {
                                    "package.all"
                                },
                            ))
                            .on_click(move |_, _, cx| {
                                select.update(cx, |p, cx| {
                                    let scope = if export {
                                        &mut p.options.scope
                                    } else {
                                        &mut p.scope
                                    };
                                    *scope = if selected {
                                        Scope::default()
                                    } else {
                                        all.clone()
                                    };
                                    p.replace_confirmed = false;
                                    p.keep_backup = None;
                                    cx.notify();
                                })
                            }),
                    ),
            );
        for (index, key, checked) in [
            (0, "package.favorites", scope.favorites),
            (1, "package.history", scope.history),
            (2, "package.gallery", scope.gallery),
            (3, "package.settings", scope.settings),
        ] {
            let present = available.is_none_or(|s| match index {
                0 => s.favorites,
                1 => s.history,
                2 => s.gallery,
                _ => s.settings,
            });
            if !export && !present {
                continue;
            }
            let panel = cx.entity();
            content = content.child(
                Checkbox::new(("package-scope", index as usize))
                    .label(match (&self.prepared, index) {
                        (Some(p), 0) => i18n::translator(cx).translate_with_args(
                            "package.favorite_count",
                            &[("count", p.manifest.favorite_count.to_string())],
                        ),
                        (Some(p), 1) => i18n::translator(cx).translate_with_args(
                            "package.history_count",
                            &[("count", p.manifest.history_count.to_string())],
                        ),
                        _ => tr(cx, key),
                    })
                    .checked(checked)
                    .disabled(self.busy)
                    .on_click(move |checked, _, cx| {
                        panel.update(cx, |panel, cx| {
                            let scope = if export {
                                &mut panel.options.scope
                            } else {
                                &mut panel.scope
                            };
                            match index {
                                0 => scope.favorites = *checked,
                                1 => scope.history = *checked,
                                2 => scope.gallery = *checked,
                                _ => scope.settings = *checked,
                            }
                            panel.replace_confirmed = false;
                            panel.keep_backup = None;
                            cx.notify();
                        });
                    }),
            );
            if !export && index == 3 && checked {
                content = content.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(tr(cx, "package.settings_help")),
                );
            }
        }
        content.into_any_element()
    }
    fn help(&self, key: &str, cx: &App) -> AnyElement {
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(tr(cx, key))
            .into_any_element()
    }
    fn export_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let panel = cx.entity();
        let cloud = cx.entity();
        let encrypt = cx.entity();
        let mut content = v_flex()
            .gap_4()
            .child(self.help("package.export_help", cx))
            .child(self.scope_controls(true, cx));
        if self.options.scope.history {
            let input = self.days.clone();
            let mut presets = h_flex().flex_wrap().gap_1();
            for days in [0, 7, 30, 90, 365] {
                let input = input.clone();
                let value = if days == 0 {
                    String::new()
                } else {
                    days.to_string()
                };
                let label = if days == 0 {
                    tr(cx, "package.all_days")
                } else {
                    i18n::translator(cx).translate_with_args(
                        "settings.data_management.recent_days",
                        &[("count", value.clone())],
                    )
                };
                presets = presets.child(
                    Button::new(("package-days", days as usize))
                        .secondary()
                        .small()
                        .disabled(self.busy)
                        .label(label)
                        .on_click(move |_, window, cx| {
                            input.update(cx, |input, cx| input.set_value(value.clone(), window, cx))
                        }),
                );
            }
            content = content.child(
                v_flex()
                    .gap_2()
                    .child(heading("package.history_days", cx))
                    .child(presets)
                    .child(Input::new(&self.days).small().disabled(self.busy))
                    .when(
                        self.error.as_ref() == Some(&tr(cx, "package.invalid_days")),
                        |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(tr(cx, "package.invalid_days")),
                            )
                        },
                    ),
            );
        }
        if self.options.scope.favorites && !self.tags.is_empty() {
            let toggle = panel.clone();
            let label = if self.options.favorite_tags.is_empty() {
                tr(cx, "package.all_tags")
            } else {
                i18n::translator(cx).translate_with_args(
                    "package.selected_tags",
                    &[("count", self.options.favorite_tags.len().to_string())],
                )
            };
            content = content.child(
                h_flex()
                    .justify_between()
                    .child(heading("package.tags", cx))
                    .child(
                        Button::new("toggle-tags")
                            .ghost()
                            .small()
                            .disabled(self.busy)
                            .label(label)
                            .icon(crate::ui::icon::icon(
                                if self.tags_open {
                                    "chevron-up"
                                } else {
                                    "chevron-down"
                                },
                                14.,
                                cx.theme().muted_foreground,
                            ))
                            .on_click(move |_, _, cx| {
                                toggle.update(cx, |p, cx| {
                                    p.tags_open = !p.tags_open;
                                    cx.notify();
                                })
                            }),
                    ),
            );
        }
        if self.options.scope.favorites && self.tags_open {
            let query = self.tag_search.read(cx).value().to_lowercase();
            let clear = panel.clone();
            content = content.child(
                h_flex()
                    .gap_2()
                    .child(Input::new(&self.tag_search).small().disabled(self.busy))
                    .child(
                        Button::new("tags-clear")
                            .ghost()
                            .small()
                            .disabled(self.busy)
                            .label(tr(cx, "package.clear_tags"))
                            .on_click(move |_, _, cx| {
                                clear.update(cx, |p, cx| {
                                    p.options.favorite_tags.clear();
                                    cx.notify();
                                })
                            }),
                    ),
            );
            let mut tags = h_flex().gap_3().flex_wrap();
            for (id, name) in &self.tags {
                if !name.to_lowercase().contains(query.trim()) {
                    continue;
                }
                let panel = panel.clone();
                let id = *id;
                tags = tags.child(
                    Checkbox::new(("package-tag", id as usize))
                        .label(name.clone())
                        .checked(self.options.favorite_tags.contains(&id))
                        .disabled(self.busy)
                        .on_click(move |checked, _, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.options.favorite_tags.retain(|tag| *tag != id);
                                if *checked {
                                    panel.options.favorite_tags.push(id);
                                }
                                cx.notify();
                            });
                        }),
                );
            }
            content = content.child(
                v_flex()
                    .gap_2()
                    .child(self.help("package.tags_help", cx))
                    .child(tags),
            );
        }
        content = content
            .child(self.help("package.file_references", cx))
            .child(heading("package.destination", cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("package-target-local")
                            .flex_1()
                            .secondary()
                            .small()
                            .selected(!self.cloud_export)
                            .disabled(self.busy)
                            .label(tr(cx, "package.local"))
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |panel, cx| {
                                    panel.cloud_export = false;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Button::new("package-target-cloud")
                            .flex_1()
                            .secondary()
                            .small()
                            .selected(self.cloud_export)
                            .disabled(self.busy)
                            .label(tr(cx, "package.webdav"))
                            .on_click(move |_, _, cx| {
                                cloud.update(cx, |panel, cx| {
                                    if !panel.cloud_export {
                                        panel.encrypt = true;
                                    }
                                    panel.cloud_export = true;
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(heading("package.encrypt", cx))
                    .child(
                        Switch::new("package-encrypt")
                            .large()
                            .accessibility_label(tr(cx, "package.encrypt"))
                            .checked(self.encrypt)
                            .disabled(self.busy)
                            .on_click(move |checked, _, cx| {
                                encrypt.update(cx, |panel, cx| {
                                    panel.encrypt = *checked;
                                    cx.notify();
                                });
                            }),
                    ),
            );
        if self.cloud_export && !self.cloud_available {
            content = content.child(self.help("package.configure_webdav", cx));
        }
        if self.encrypt {
            content = content
                .child(self.help("package.password_help", cx))
                .child(
                    Input::new(&self.password)
                        .mask_toggle()
                        .small()
                        .disabled(self.busy),
                )
                .child(
                    Input::new(&self.confirmation)
                        .mask_toggle()
                        .small()
                        .disabled(self.busy),
                )
                .when(
                    self.error.as_ref() == Some(&tr(cx, "package.password_mismatch")),
                    |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().danger)
                                .child(tr(cx, "package.password_mismatch")),
                        )
                    },
                );
        } else {
            content = content.child(self.help("package.unencrypted_help", cx));
        }
        content.into_any_element()
    }
    fn import_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let select = cx.entity();
        let mut content = v_flex().gap_4();
        if let Some(path) = &self.source {
            let change = cx.entity();
            content = content.child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .p_3()
                    .rounded(ui_rem(12.0))
                    .bg(cx.theme().title_bar)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(
                                        path.file_name()
                                            .unwrap_or_default()
                                            .to_string_lossy()
                                            .to_string(),
                                    ),
                            )
                            .child(self.help(
                                if self.download.is_some() {
                                    "package.source_cloud"
                                } else {
                                    "package.source_local"
                                },
                                cx,
                            )),
                    )
                    .child(
                        Button::new("package-change-file")
                            .ghost()
                            .small()
                            .flex_shrink_0()
                            .disabled(self.busy)
                            .label(tr(cx, "package.change_file"))
                            .on_click(move |_, _, cx| choose_local(change.clone(), cx)),
                    ),
            );
        } else {
            let cloud = cx.entity();
            content = content
                .child(self.help("package.import_help", cx))
                .child(
                    v_flex()
                        .items_center()
                        .gap_3()
                        .p_4()
                        .rounded(ui_rem(12.0))
                        .bg(cx.theme().title_bar)
                        .child(crate::ui::icon::icon(
                            "folder-open",
                            28.,
                            cx.theme().primary,
                        ))
                        .child(
                            Button::new("package-choose-file")
                                .secondary()
                                .small()
                                .disabled(self.busy)
                                .label(tr(cx, "package.choose_file"))
                                .on_click(move |_, _, cx| choose_local(select.clone(), cx)),
                        ),
                )
                .child(
                    Button::new("package-from-cloud")
                        .secondary()
                        .disabled(self.busy)
                        .label(tr(cx, "package.from_cloud"))
                        .on_click(move |_, window, cx| open_cloud(cloud.clone(), window, cx)),
                );
        }
        if let Some(prepared) = &self.prepared {
            let m = &prepared.manifest;
            let t = i18n::translator(cx);
            content = content
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format_time(m.created_at)),
                )
                .child(self.scope_controls(false, cx));
            content = content.child(heading("package.strategy", cx));
            for (replace, title, detail) in [
                (false, "package.merge", "package.merge_help"),
                (true, "package.replace", "package.replace_help"),
            ] {
                let panel = cx.entity();
                let active = self.replace == replace;
                let color = if replace {
                    cx.theme().danger
                } else {
                    cx.theme().primary
                };
                content = content.child(
                    v_flex()
                        .gap_2()
                        .rounded(ui_rem(12.0))
                        .p_3()
                        .bg(if active {
                            color.opacity(0.12)
                        } else {
                            cx.theme().title_bar
                        })
                        .child(
                            Radio::new(("package-mode", replace as usize))
                                .checked(active)
                                .label(t.translate(title))
                                .disabled(self.busy)
                                .on_click(move |_, _, cx| {
                                    panel.update(cx, |p, cx| {
                                        if p.replace != replace {
                                            p.replace = replace;
                                            p.replace_confirmed = false;
                                            p.keep_backup = None;
                                            cx.notify();
                                        }
                                    })
                                }),
                        )
                        .child(self.help(detail, cx)),
                );
            }
            if prepared.local_data {
                let backup = cx.entity();
                content = content.child(
                    Checkbox::new("package-keep-backup")
                        .label(t.translate("package.backup_option"))
                        .checked(self.backup_requested())
                        .disabled(self.busy)
                        .on_click(move |checked, _, cx| {
                            backup.update(cx, |p, cx| {
                                p.keep_backup = Some(*checked);
                                cx.notify();
                            });
                        }),
                );
            }
            if self.replace {
                let mut warning = v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().danger.opacity(0.08))
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(t.translate("package.affected"));
                for (selected, key) in scope_labels(&self.scope) {
                    if selected {
                        warning = warning.child(t.translate(key));
                    }
                }
                if m.filtered {
                    warning = warning.child(t.translate("package.filtered_help"));
                }
                content = content.child(warning);
                let confirm = cx.entity();
                content = content.child(self.help("package.metadata_help", cx)).child(
                    Checkbox::new("package-confirm-replace")
                        .label(t.translate("package.confirm_replace"))
                        .checked(self.replace_confirmed)
                        .disabled(self.busy)
                        .on_click(move |checked, _, cx| {
                            confirm.update(cx, |panel, cx| {
                                panel.replace_confirmed = *checked;
                                cx.notify();
                            });
                        }),
                );
            }
        } else if self.encrypted_source {
            content = content.child(self.help("package.unlock_help", cx)).child(
                Input::new(&self.password)
                    .mask_toggle()
                    .small()
                    .disabled(self.busy),
            );
        }
        content.into_any_element()
    }
    fn cloud_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let refresh = cx.entity();
        let mut content = v_flex().gap_3().child(self.help("package.cloud_help", cx));
        if !self.cloud_available {
            return content
                .child(self.help("package.configure_webdav", cx))
                .into_any_element();
        }
        content = content.child(
            h_flex()
                .justify_between()
                .child(heading("package.cloud", cx))
                .child(
                    Button::new("package-refresh")
                        .secondary()
                        .small()
                        .disabled(self.busy)
                        .icon(crate::ui::icon::icon(
                            "refresh",
                            16.,
                            cx.theme().muted_foreground,
                        ))
                        .tooltip(tr(cx, "package.refresh"))
                        .accessibility_label(tr(cx, "package.refresh"))
                        .on_click(move |_, _, cx| refresh_cloud(refresh.clone(), cx)),
                ),
        );
        if self.loaded && self.files.is_empty() {
            content = content.child(self.help("package.cloud_empty", cx));
        }
        for (index, file) in self.files.iter().enumerate() {
            let download = cx.entity();
            let delete = cx.entity();
            let cancel = cx.entity();
            let item = file.clone();
            let remove = file.clone();
            let pending = self.delete_pending.as_ref() == Some(&file.name);
            let mut row = h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_2()
                .p_3()
                .rounded(ui_rem(12.0))
                .bg(cx.theme().title_bar)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(ui_rem(150.))
                        .gap_1()
                        .child(div().text_sm().truncate().child(file.name.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "{} · {}",
                                    format_time(file.created_at),
                                    super::data_management::format_bytes(file.bytes)
                                )),
                        ),
                );
            let mut actions = h_flex().flex_wrap().gap_2().child(
                Button::new(("package-download", index))
                    .secondary()
                    .small()
                    .disabled(self.busy)
                    .loading(self.downloading.as_deref() == Some(file.name.as_str()))
                    .label(tr(cx, "package.download_preview"))
                    .on_click(move |_, _, cx| download_cloud(download.clone(), item.clone(), cx)),
            );
            if pending {
                actions = actions
                    .child(
                        Button::new(("package-delete-confirm", index))
                            .danger()
                            .small()
                            .disabled(self.busy)
                            .label(tr(cx, "package.delete_confirm"))
                            .on_click(move |_, _, cx| {
                                delete_cloud(delete.clone(), remove.clone(), cx)
                            }),
                    )
                    .child(
                        Button::new(("package-delete-cancel", index))
                            .ghost()
                            .small()
                            .disabled(self.busy)
                            .label(tr(cx, "package.cancel"))
                            .on_click(move |_, _, cx| {
                                cancel.update(cx, |panel, cx| {
                                    panel.delete_pending = None;
                                    cx.notify();
                                });
                            }),
                    );
            } else {
                actions = actions.child(
                    Button::new(("package-delete", index))
                        .ghost()
                        .small()
                        .disabled(self.busy)
                        .icon(crate::ui::icon::icon(
                            "trash",
                            15.,
                            cx.theme().muted_foreground,
                        ))
                        .tooltip(tr(cx, "package.delete"))
                        .accessibility_label(tr(cx, "package.delete"))
                        .on_click(move |_, _, cx| {
                            delete.update(cx, |panel, cx| {
                                panel.delete_pending = Some(remove.name.clone());
                                cx.notify();
                            });
                        }),
                );
            }
            row = row.child(actions);
            content = content.child(row);
        }
        content.into_any_element()
    }
}

impl Render for PackagePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.clear_secret {
            self.clear_password(window, cx);
            self.clear_secret = false;
        }
        if self.focus_password {
            self.focus_password = false;
            self.password
                .update(cx, |input, cx| input.focus(window, cx));
        }
        let body = match self.mode {
            PanelMode::Export => self.export_form(cx),
            PanelMode::Import => self.import_form(cx),
            PanelMode::Cloud => self.cloud_form(cx),
        };
        let mut content = v_flex()
            .id(match self.mode {
                PanelMode::Cloud => "cloud-content",
                PanelMode::Export => "export-content",
                PanelMode::Import => "import-content",
            })
            .flex_1()
            .min_h_0()
            .gap_4()
            .overflow_y_scrollbar()
            .child(body);
        if self.mode == PanelMode::Import
            && self.source.is_none()
            && let Some(backup) = &self.backup
        {
            let path = backup.parent().unwrap_or(backup).to_path_buf();
            content = content.child(
                Button::new("package-open-backup")
                    .secondary()
                    .small()
                    .label(tr(cx, "package.open_backup"))
                    .on_click(move |_, _, cx| {
                        open_settings_directory(path.clone(), "package.title", cx)
                    }),
            );
        }
        let mut root = sheet_ui::sheet_form();
        let panel = cx.entity();
        if self.return_to_cloud {
            root = root.child(
                h_flex().child(
                    Button::new("return-cloud")
                        .ghost()
                        .small()
                        .disabled(self.busy)
                        .label(tr(cx, "package.back_cloud"))
                        .on_click(move |_, window, cx| open_cloud(panel.clone(), window, cx)),
                ),
            );
        }
        root = root.child(content);
        let mut footer = v_flex().gap_2().flex_none();
        if let Some(error) = &self.error {
            footer = footer.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        let job = self.job.clone();
        let status = job.as_ref().map(PackageJob::progress).unwrap_or_default();
        if let Some(summary) = &self.summary {
            footer = footer.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(summary.clone()),
            );
        }
        if self.busy && status.total > 0 {
            footer = footer.child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            gpui_component::progress::Progress::new("package-progress")
                                .value(100. * status.done as f32 / status.total as f32),
                        ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .child(format!("{} / {}", status.done, status.total)),
                    ),
            );
        }
        let mut actions = sheet_ui::sheet_actions().child(
            Button::new("package-cancel")
                .secondary()
                .disabled(self.busy && (job.is_none() || status.committing || status.cancelled))
                .label(tr(cx, "package.cancel"))
                .on_click(move |_, window, cx| {
                    if let Some(job) = &job {
                        job.cancel();
                    } else {
                        window.close_sheet(cx);
                    }
                }),
        );
        if self.busy {
            actions = actions.child(
                Button::new("package-working")
                    .primary()
                    .loading(true)
                    .disabled(true)
                    .label(tr(
                        cx,
                        if status.cancelled {
                            "package.cancelling"
                        } else if status.label.is_empty() {
                            self.work_label
                        } else {
                            status.label
                        },
                    )),
            );
        } else if !self.cloud_available
            && (self.mode == PanelMode::Cloud
                || (self.mode == PanelMode::Export && self.cloud_export))
        {
            let host = self.host.clone();
            actions = actions.child(
                Button::new("package-configure-webdav")
                    .secondary()
                    .disabled(self.busy)
                    .label(tr(cx, "package.configure_webdav_action"))
                    .on_click(move |_, window, cx| {
                        window.close_sheet(cx);
                        host.update(cx, |view, cx| {
                            view.active_page = super::super::SettingsPage::Sync;
                            cx.notify();
                        });
                        super::sync::open_webdav(host.clone(), window, cx);
                    }),
            );
        } else if self.mode == PanelMode::Cloud {
            let upload = cx.entity();
            actions = actions.child(
                Button::new("cloud-export")
                    .primary()
                    .label(tr(cx, "package.upload"))
                    .on_click(move |_, window, cx| {
                        upload.update(cx, |p, cx| {
                            p.switch(PanelMode::Export, window, cx);
                            p.cloud_export = true;
                            p.encrypt = true;
                        })
                    }),
            );
        } else if self.mode == PanelMode::Export || self.prepared.is_some() || self.encrypted_source
        {
            let panel = cx.entity();
            let is_export = self.mode == PanelMode::Export;
            let ready = if is_export {
                self.options.scope.any()
            } else if self.prepared.is_some() {
                self.scope.any() && (!self.replace || self.replace_confirmed)
            } else {
                self.source.is_some()
            };
            let key = if is_export {
                if self.cloud_export {
                    "package.upload"
                } else {
                    "package.save"
                }
            } else if self.prepared.is_some() {
                if self.backup_requested() {
                    "package.apply_backup"
                } else {
                    "package.apply_direct"
                }
            } else {
                "package.unlock"
            };
            if is_export {
                let count = scope_labels(&self.options.scope)
                    .iter()
                    .filter(|(selected, _)| *selected)
                    .count();
                let summary = i18n::translator(cx).translate_with_args(
                    "package.summary",
                    &[
                        ("count", count.to_string()),
                        (
                            "target",
                            tr(
                                cx,
                                if self.cloud_export {
                                    "package.webdav"
                                } else {
                                    "package.local"
                                },
                            ),
                        ),
                        (
                            "security",
                            tr(
                                cx,
                                if self.encrypt {
                                    "package.encrypted"
                                } else {
                                    "package.plain"
                                },
                            ),
                        ),
                    ],
                );
                footer = footer.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(summary),
                );
            } else if self.prepared.is_some() {
                footer = footer.child(self.help(
                    if self.backup_requested() {
                        "package.backup_help"
                    } else {
                        "package.direct_help"
                    },
                    cx,
                ));
            }
            actions = actions.child(
                Button::new("package-primary")
                    .map(|button| {
                        if !is_export && self.replace && self.prepared.is_some() {
                            button.danger()
                        } else {
                            button.primary()
                        }
                    })
                    .disabled(!ready)
                    .label(tr(cx, key))
                    .on_click(move |_, _, cx| {
                        if is_export {
                            export(panel.clone(), cx);
                        } else if panel.read(cx).prepared.is_some() {
                            apply(panel.clone(), cx);
                        } else {
                            inspect(panel.clone(), cx);
                        }
                    }),
            );
        }
        root.child(footer.child(actions))
    }
}

fn heading(key: &str, cx: &App) -> gpui::Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(tr(cx, key))
}
fn scope_labels(scope: &Scope) -> [(bool, &'static str); 4] {
    [
        (scope.favorites, "package.favorites"),
        (scope.history, "package.history"),
        (scope.gallery, "package.gallery"),
        (scope.settings, "package.settings"),
    ]
}
fn open_cloud(panel: Entity<PackagePanel>, window: &mut Window, cx: &mut App) {
    panel.update(cx, |p, cx| p.switch(PanelMode::Cloud, window, cx));
    if panel.read(cx).cloud_available && !panel.read(cx).loaded {
        refresh_cloud(panel, cx);
    }
}
fn format_time(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp_millis(timestamp)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}
fn service(cx: &App) -> DataManagementService {
    cx.global::<DataManagementService>().clone()
}
fn track(panel: &Entity<PackagePanel>, cx: &mut App) -> PackageJob {
    let job = PackageJob::default();
    panel.update(cx, |p, cx| {
        p.job = Some(job.clone());
        p.summary = None;
        cx.notify();
    });
    let weak = panel.downgrade();
    let tracked = job.clone();
    cx.spawn(async move |cx| {
        let mut last = tracked.progress();
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let active = weak
                .update(cx, |panel, cx| {
                    if panel.job.as_ref().is_none_or(|j| !j.same(&tracked)) {
                        return false;
                    }
                    let next = tracked.progress();
                    if next != last {
                        last = next;
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !active {
                break;
            }
        }
    })
    .detach();
    job
}
fn begin(panel: &Entity<PackagePanel>, blocking: bool, label: &'static str, cx: &mut App) -> bool {
    if panel.read(cx).busy {
        return false;
    }
    if blocking && !MainWindowService::begin_blocking_operation("package.title", cx) {
        return false;
    }
    let host = panel.read(cx).host.clone();
    host.update(cx, |view, cx| {
        view.data_busy = true;
        cx.notify();
    });
    panel.update(cx, |panel, cx| {
        panel.summary = None;
        panel.work_label = label;
        panel.busy = true;
        panel.error = None;
        cx.notify();
    });
    true
}
fn finish(
    panel: &Entity<PackagePanel>,
    blocking: bool,
    result: Result<(), String>,
    success: Option<&str>,
    cx: &mut App,
) {
    let cancelled = panel
        .read(cx)
        .job
        .as_ref()
        .is_some_and(|job| job.progress().cancelled);
    let host = panel.read(cx).host.clone();
    host.update(cx, |view, cx| {
        view.data_busy = false;
        cx.notify();
    });
    panel.update(cx, |panel, cx| {
        if let Some(job) = panel.job.take() {
            let status = job.progress();
            if status.cancelled {
                panel.summary = Some(tr(cx, "package.cancelled"));
            } else if result.is_ok() && status.added + status.reused > 0 {
                panel.summary = Some(i18n::translator(cx).translate_with_args(
                    "package.import_counts",
                    &[
                        ("added", status.added.to_string()),
                        ("reused", status.reused.to_string()),
                        ("files", status.resources.to_string()),
                    ],
                ));
            }
        }
        panel.busy = false;
        panel.downloading = None;
        if result.is_ok() && success.is_some() {
            panel.clear_secret = true;
        }
        panel.error = result.err().filter(|_| !cancelled);
        cx.notify();
    });
    if blocking {
        MainWindowService::finish_blocking_operation(cx);
    }
    if cancelled {
        return;
    }
    if let Some(error) = &panel.read(cx).error {
        tracing::warn!("数据包操作失败：{error}");
        NotificationService::show_message(
            tr(cx, "package.title"),
            error.clone(),
            NotificationLevel::Error,
            cx,
        );
    } else if let Some(key) = success {
        NotificationService::show_message(
            tr(cx, "package.title"),
            tr(cx, key),
            NotificationLevel::Success,
            cx,
        );
    }
}
fn show_error(panel: &Entity<PackagePanel>, key: &str, cx: &mut App) {
    panel.update(cx, |panel, cx| {
        panel.error = Some(tr(cx, key));
        cx.notify();
    });
}
fn choose_local(panel: Entity<PackagePanel>, cx: &mut App) {
    if !begin(&panel, false, "package.choose_file", cx) {
        return;
    }
    let title = tr(cx, "package.choose_file");
    cx.spawn(async move |cx| {
        let file = rfd::AsyncFileDialog::new()
            .set_title(title)
            .add_filter("QcClip", &["qcclip-data"])
            .pick_file()
            .await;
        cx.update(|cx| {
            let selected = file.is_some();
            panel.update(cx, |panel, cx| {
                if let Some(file) = file {
                    panel.encrypted_source = false;
                    panel.replace = false;
                    panel.replace_confirmed = false;
                    panel.keep_backup = None;
                    panel.clear_secret = true;
                    panel.source = Some(file.path().to_path_buf());
                    panel.prepared = None;
                    panel.download = None;
                }
                cx.notify();
            });
            finish(&panel, false, Ok(()), None, cx);
            if selected {
                inspect(panel, cx);
            }
        });
    })
    .detach();
}
fn inspect(panel: Entity<PackagePanel>, cx: &mut App) {
    let Some(path) = panel.read(cx).source.clone() else {
        return;
    };
    let password = Zeroizing::new(if panel.read(cx).encrypted_source {
        panel.read(cx).password.read(cx).value().to_string()
    } else {
        String::new()
    });
    if panel.read(cx).encrypted_source && password.is_empty() {
        show_error(&panel, "package.unlock_help", cx);
        return;
    }
    let service = service(cx);
    if !begin(&panel, false, "package.reading", cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                if DataManagementService::package_is_encrypted(&path)? && password.is_empty() {
                    return Ok(None);
                }
                service
                    .preview_package(&path, (!password.is_empty()).then_some(password.as_str()))
                    .map(|p| Some(Arc::new(p)))
            })
            .await;
        cx.update(|cx| {
            let result = result
                .map(|prepared| {
                    panel.update(cx, |panel, cx| {
                        if let Some(prepared) = prepared {
                            panel.encrypted_source = false;
                            panel.scope = prepared.manifest.scope.clone();
                            panel.prepared = Some(prepared);
                            panel.clear_secret = true;
                            panel.replace = false;
                            panel.replace_confirmed = false;
                            panel.keep_backup = None;
                        } else {
                            panel.encrypted_source = true;
                            panel.focus_password = true;
                        }
                        cx.notify();
                    });
                })
                .map_err(|e: data_management::package::Error| e.to_string());
            finish(&panel, false, result, None, cx);
        });
    })
    .detach();
}
fn export(panel: Entity<PackagePanel>, cx: &mut App) {
    let state = panel.read(cx);
    let mut options = state.options.clone();
    if !options.scope.favorites {
        options.favorite_tags.clear();
    }
    if options.scope.history {
        let days = state.days.read(cx).value();
        if !days.trim().is_empty() {
            let Some(days) = days
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|d| (1..=36500).contains(d))
            else {
                show_error(&panel, "package.invalid_days", cx);
                return;
            };
            options.history_days = Some(days);
        }
    }
    let password = state
        .encrypt
        .then(|| Zeroizing::new(state.password.read(cx).value().to_string()));
    if let Some(password) = &password
        && (password.is_empty()
            || password.as_str() != state.confirmation.read(cx).value().as_ref())
    {
        show_error(&panel, "package.password_mismatch", cx);
        return;
    }
    let cloud = state.cloud_export;
    let client = if cloud {
        match SyncService::get(cx).and_then(|r| r.package_client()) {
            Ok(c) => Some(c),
            Err(error) => {
                panel.update(cx, |p, cx| {
                    p.error = Some(error.to_string());
                    cx.notify();
                });
                return;
            }
        }
    } else {
        None
    };
    let service = service(cx);
    let name = service.suggested_export_file_name();
    let title = tr(cx, "package.save");
    if !begin(
        &panel,
        false,
        if cloud {
            "package.uploading"
        } else {
            "package.packing"
        },
        cx,
    ) {
        return;
    }
    cx.spawn(async move |cx| {
        let temporary = if cloud {
            tempfile::tempdir().map(Some)
        } else {
            Ok(None)
        };
        let result = match temporary {
            Err(error) => Err(error.to_string()),
            Ok(temporary) => {
                let path = if let Some(dir) = &temporary {
                    Some(dir.path().join("export.qcclip-data"))
                } else {
                    rfd::AsyncFileDialog::new()
                        .set_title(title)
                        .set_file_name(name)
                        .add_filter("QcClip", &["qcclip-data"])
                        .save_file()
                        .await
                        .map(|f| f.path().to_path_buf())
                };
                if let Some(path) = path {
                    let job = cx.update(|cx| track(&panel, cx));
                    cx.background_executor()
                        .spawn(async move {
                            service.export_package(
                                &job,
                                &path,
                                &options,
                                password.as_ref().map(|p| p.as_str()),
                            )?;
                            if let Some(client) = client {
                                job.report("package.uploading", 0, 0)?;
                                CloudPackage::upload(&client, &path)?;
                            }
                            Ok::<_, data_management::package::Error>(())
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .map(|_| true)
                } else {
                    Ok(false)
                }
            }
        };
        cx.update(|cx| {
            let success = result.as_ref().ok().is_some_and(|done| *done);
            if success && cloud {
                panel.update(cx, |p, _| p.loaded = false);
            }
            finish(
                &panel,
                false,
                result.map(|_| ()),
                success.then_some(if cloud {
                    "package.upload_success"
                } else {
                    "package.export_success"
                }),
                cx,
            );
        });
    })
    .detach();
}
fn apply(panel: Entity<PackagePanel>, cx: &mut App) {
    let state = panel.read(cx);
    let Some(prepared) = state.prepared.clone() else {
        return;
    };
    if state.replace && !state.replace_confirmed {
        return;
    }
    let scope = state.scope.clone();
    let keep_backup = state.backup_requested();
    let mode = if state.replace {
        ImportMode::Replace
    } else {
        ImportMode::Merge
    };
    let service = service(cx);
    let root = service.data_root().to_path_buf();
    if !begin(&panel, false, "package.checking", cx) {
        return;
    }
    let job = track(&panel, cx);
    cx.spawn(async move |cx| {
        let inspecting = job.clone();
        let inspector = service.clone();
        let selected = scope.clone();
        let result = cx
            .background_executor()
            .spawn(async move { inspector.prepare_package(&inspecting, &prepared, &selected) })
            .await;
        let package = match result {
            Ok(package) => package,
            Err(e) => {
                cx.update(|cx| finish(&panel, false, Err(e.to_string()), None, cx));
                return;
            }
        };
        if !cx.update(|cx| {
            if !MainWindowService::begin_blocking_operation("package.title", cx) {
                finish(&panel, false, Ok(()), None, cx);
                return false;
            }
            panel.update(cx, |p, cx| {
                p.work_label = "package.importing";
                cx.notify();
            });
            crate::services::quick_favorite::QuickFavoriteService::suspend(cx);
            MainWindowService::stop_clipboard_listener(cx);
            true
        }) {
            return;
        }
        let result = cx
            .background_executor()
            .spawn(async move { service.import_package(&job, &package, &scope, mode, keep_backup) })
            .await;
        cx.update(|cx| {
            let result = match result {
                Ok((backup, guard)) => {
                    let reload = data_management::reload_runtime_after_import(&root, cx);
                    drop(guard);
                    data_management::refresh_after_import(reload, cx);
                    panel.update(cx, |panel, cx| {
                        panel.backup = backup;
                        panel.prepared = None;
                        panel.source = None;
                        panel.download = None;
                        cx.notify();
                    });
                    let host = panel.read(cx).host.clone();
                    host.update(cx, |view, cx| {
                        view.data_stats = None;
                        view.data_stats_policy = None;
                        view.data_stats_loading = false;
                        view.data_stats_request_id = view.data_stats_request_id.wrapping_add(1);
                        view.refresh_data_stats(cx);
                        cx.notify();
                    });
                    Ok(())
                }
                Err(error) => {
                    MainWindowService::restart_clipboard_listener(cx);
                    Err(error.to_string())
                }
            };
            crate::services::quick_favorite::QuickFavoriteService::resume(cx);
            finish(
                &panel,
                true,
                result,
                Some(if keep_backup {
                    "package.import_success"
                } else {
                    "package.direct_success"
                }),
                cx,
            );
        });
    })
    .detach();
}
fn refresh_cloud(panel: Entity<PackagePanel>, cx: &mut App) {
    let client = match SyncService::get(cx).and_then(|r| r.package_client()) {
        Ok(c) => c,
        Err(error) => {
            panel.update(cx, |p, cx| {
                p.error = Some(error.to_string());
                cx.notify();
            });
            return;
        }
    };
    if !begin(&panel, false, "package.refresh", cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { CloudPackage::list(&client) })
            .await;
        cx.update(|cx| {
            let result = result
                .map(|files| {
                    panel.update(cx, |p, cx| {
                        p.files = files;
                        p.loaded = true;
                        p.delete_pending = None;
                        cx.notify();
                    });
                })
                .map_err(|e| e.to_string());
            finish(&panel, false, result, None, cx);
        });
    })
    .detach();
}
fn download_cloud(panel: Entity<PackagePanel>, file: CloudPackage, cx: &mut App) {
    let client = match SyncService::get(cx).and_then(|r| r.package_client()) {
        Ok(c) => c,
        Err(error) => {
            panel.update(cx, |p, cx| {
                p.error = Some(error.to_string());
                cx.notify();
            });
            return;
        }
    };
    if !begin(&panel, false, "package.downloading", cx) {
        return;
    }
    panel.update(cx, |p, cx| {
        p.downloading = Some(file.name.clone());
        cx.notify();
    });
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                let dir = tempfile::tempdir()?;
                let path = dir.path().join(&file.name);
                file.download(&client, &path)?;
                Ok::<_, data_management::package::Error>((dir, path))
            })
            .await;
        let downloaded = result.is_ok();
        cx.update(|cx| {
            let result = result
                .map(|(dir, path)| {
                    panel.update(cx, |p, cx| {
                        p.download = Some(dir);
                        p.source = Some(path);
                        p.prepared = None;
                        p.mode = PanelMode::Import;
                        p.return_to_cloud = true;
                        p.delete_pending = None;
                        cx.notify();
                    });
                })
                .map_err(|e| e.to_string());
            finish(&panel, false, result, None, cx);
        });
        if downloaded {
            cx.update(|cx| inspect(panel, cx));
        }
    })
    .detach();
}
fn delete_cloud(panel: Entity<PackagePanel>, file: CloudPackage, cx: &mut App) {
    let client = match SyncService::get(cx).and_then(|r| r.package_client()) {
        Ok(c) => c,
        Err(error) => {
            panel.update(cx, |p, cx| {
                p.error = Some(error.to_string());
                cx.notify();
            });
            return;
        }
    };
    if !begin(&panel, false, "package.deleting", cx) {
        return;
    }
    cx.spawn(async move |cx| {
        let name = file.name.clone();
        let result = cx
            .background_executor()
            .spawn(async move { file.delete(&client) })
            .await;
        cx.update(|cx| {
            let result = result
                .map(|_| {
                    panel.update(cx, |p, cx| {
                        p.files.retain(|f| f.name != name);
                        p.delete_pending = None;
                        cx.notify();
                    });
                })
                .map_err(|e| e.to_string());
            finish(&panel, false, result, Some("package.delete_success"), cx);
        });
    })
    .detach();
}

fn tr(cx: &App, key: &str) -> String {
    i18n::translator(cx).translate(key)
}

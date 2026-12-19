use super::super::components as sheet_ui;
use super::super::{
    SettingsPage, notify_settings_error, notify_settings_status, open_settings_directory,
};
use crate::windows::notification::{NotificationLevel, NotificationService};
use gpui_component::tooltip::ManagedTooltipExt as _;
use std::{path::PathBuf, sync::Arc, time::Duration};

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Entity, FontWeight, div};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use super::super::SettingsWindowView;
use crate::services::{
    data_management::{DataManagementService, package::PackageJob},
    legacy_migration,
};

impl SettingsWindowView {
    pub(in crate::windows::settings) fn open_legacy_migration(
        &self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity();
        window.open_sheet(cx, move |sheet, _, cx| {
            let content = view.update(cx, |v, cx| v.render_legacy_migration(cx));
            sheet
                .title(crate::i18n::translator(cx).translate("migration.title"))
                .map(|sheet| sheet_ui::form_sheet(sheet, cx))
                .child(content)
        });
    }

    fn render_legacy_migration(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().colors;
        let translator = crate::i18n::translator(cx);
        let view = cx.entity();
        let detect_view = view.clone();
        let folder_view = view.clone();
        let zip_view = view.clone();
        let history_view = view.clone();
        let favorite_view = view.clone();
        let source_disabled =
            self.data_busy || !self.legacy_options.history && !self.legacy_options.favorites;
        let mut section = v_flex()
            .id("migration-content")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .w_full()
            .min_w_0()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(translator.translate("migration.scope")),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_4()
                    .flex_wrap()
                    .child(
                        Checkbox::new("legacy-history")
                            .label(translator.translate("migration.scope_history"))
                            .checked(self.legacy_options.history)
                            .disabled(self.data_busy)
                            .on_click(move |checked, _, cx| {
                                change_scope(history_view.clone(), true, *checked, cx);
                            }),
                    )
                    .child(
                        Checkbox::new("legacy-favorites")
                            .label(translator.translate("migration.scope_favorites"))
                            .checked(self.legacy_options.favorites)
                            .disabled(self.data_busy)
                            .on_click(move |checked, _, cx| {
                                change_scope(favorite_view.clone(), false, *checked, cx);
                            }),
                    ),
            )
            .child(
                v_flex()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(translator.translate("migration.source")),
                    )
                    .w_full()
                    .gap_2()
                    .child(
                        Button::new("legacy-detect")
                            .secondary()
                            .w_full()
                            .small()
                            .disabled(source_disabled)
                            .label(translator.translate("migration.detect"))
                            .on_click(move |_, _, cx| {
                                choose_source(detect_view.clone(), SourceChoice::Detect, cx)
                            }),
                    )
                    .child(
                        Button::new("legacy-folder")
                            .secondary()
                            .w_full()
                            .small()
                            .disabled(source_disabled)
                            .label(translator.translate("migration.folder"))
                            .on_click(move |_, _, cx| {
                                choose_source(folder_view.clone(), SourceChoice::Folder, cx)
                            }),
                    )
                    .child(
                        Button::new("legacy-zip")
                            .secondary()
                            .w_full()
                            .small()
                            .disabled(source_disabled)
                            .label(translator.translate("migration.zip"))
                            .on_click(move |_, _, cx| {
                                choose_source(zip_view.clone(), SourceChoice::Zip, cx)
                            }),
                    ),
            );
        if let Some(prepared) = &self.legacy_migration {
            let preview = &prepared.preview;
            section = section
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(prepared.source.display().to_string()),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_4()
                        .flex_wrap()
                        .child(translator.translate_with_args(
                            "migration.history",
                            &[("count", preview.history.to_string())],
                        ))
                        .child(translator.translate_with_args(
                            "migration.favorites",
                            &[("count", preview.favorites.to_string())],
                        )),
                )
                .child(div().text_sm().child(translator.translate_with_args(
                    "migration.summary",
                    &[
                        ("groups", preview.groups.to_string()),
                        ("duplicates", preview.duplicate_contents.to_string()),
                        ("imported", preview.already_imported.to_string()),
                        ("skipped", preview.skipped.to_string()),
                    ],
                )));
            if preview.warning_count > 0 {
                let mut warnings = v_flex()
                    .id("legacy-warnings")
                    .w_full()
                    .max_h(gpui::px(180.0))
                    .gap_1()
                    .text_xs()
                    .text_color(theme.warning)
                    .overflow_y_scrollbar()
                    .child(translator.translate_with_args(
                        "migration.warnings",
                        &[("count", preview.warning_count.to_string())],
                    ));
                for warning in &preview.warnings {
                    warnings = warnings.child(warning.clone());
                }
                section = section.child(warnings);
            }
            if self.legacy_progress.is_none() {
                if prepared.local_data {
                    let backup_view = view.clone();
                    section = section.child(
                        Checkbox::new("legacy-backup")
                            .label(translator.translate("migration.backup_option"))
                            .checked(self.legacy_keep_backup)
                            .disabled(self.data_busy)
                            .on_click(move |checked, _, cx| {
                                backup_view.update(cx, |v, cx| {
                                    v.legacy_keep_backup = *checked;
                                    cx.notify();
                                })
                            }),
                    );
                }
                section = section.child(div().text_xs().text_color(theme.muted_foreground).child(
                    translator.translate_with_args(
                        "migration.confirmation",
                        &[(
                            "count",
                            prepared.selected_count(self.legacy_options).to_string(),
                        )],
                    ),
                ));
            }
        }
        if let Some(report) = &self.legacy_report {
            section = section.child(
                div()
                    .w_full()
                    .text_sm()
                    .text_color(theme.success)
                    .child(migration_result_message(report, &translator)),
            );
            if let Some(path) = &report.backup {
                let backup = path.display().to_string();
                let tooltip = backup.clone();
                let folder = path.parent().map(std::path::Path::to_path_buf);
                let open_label = translator.translate("migration.open_backup");
                section = section.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .child(translator.translate("migration.backup")),
                        )
                        .child(
                            div()
                                .id("legacy-backup-path")
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(backup)
                                .managed_tooltip(move |window, cx| {
                                    Tooltip::new(tooltip.clone()).build(window, cx)
                                }),
                        )
                        .child(
                            Button::new("legacy-open-backup")
                                .ghost()
                                .small()
                                .icon(crate::ui::icon::icon(
                                    "folder-open",
                                    16.0,
                                    theme.muted_foreground,
                                ))
                                .accessibility_label(open_label.clone())
                                .tooltip(open_label)
                                .on_click(move |_, _, cx| {
                                    if let Some(folder) = folder.clone() {
                                        open_settings_directory(
                                            folder,
                                            "migration.open_backup",
                                            cx,
                                        );
                                    }
                                }),
                        ),
                );
            }
        }
        if let Some(error) = &self.legacy_error {
            section = section.child(
                div()
                    .w_full()
                    .text_sm()
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }
        let mut root = sheet_ui::sheet_form().child(section);
        if let Some(job) = self.legacy_progress.clone() {
            let status = job.progress();
            let label = if status.cancelled {
                "package.cancelling"
            } else if status.label.is_empty() {
                if self.legacy_migration.is_some() {
                    "migration.merging"
                } else {
                    "migration.analyzing"
                }
            } else {
                status.label
            };
            let mut footer = v_flex().gap_2().flex_none();
            if status.total > 0 {
                footer = footer.child(
                    h_flex()
                        .gap_2()
                        .child(
                            div().flex_1().child(
                                gpui_component::progress::Progress::new("legacy-progress")
                                    .value(100. * status.done as f32 / status.total as f32),
                            ),
                        )
                        .child(div().text_xs().child(translator.translate_with_args(
                            "migration.progress",
                            &[
                                ("done", status.done.to_string()),
                                ("total", status.total.to_string()),
                            ],
                        ))),
                );
            }
            root = root.child(
                footer.child(
                    sheet_ui::sheet_actions()
                        .child(
                            Button::new("legacy-stop")
                                .secondary()
                                .disabled(status.committing || status.cancelled)
                                .label(translator.translate("package.cancel"))
                                .on_click(move |_, _, cx| {
                                    job.cancel();
                                    view.update(cx, |_, cx| cx.notify());
                                }),
                        )
                        .child(
                            Button::new("legacy-working")
                                .primary()
                                .loading(true)
                                .disabled(true)
                                .label(translator.translate(label)),
                        ),
                ),
            );
        } else if self.legacy_migration.is_some() {
            let import_view = view.clone();
            let cancel_view = view.clone();
            root = root.child(
                sheet_ui::sheet_actions()
                    .child(
                        Button::new("legacy-dismiss")
                            .secondary()
                            .disabled(self.data_busy)
                            .label(translator.translate("migration.cancel"))
                            .on_click(move |_, window, cx| {
                                window.close_sheet(cx);
                                cancel_view.update(cx, |view, cx| {
                                    view.legacy_migration = None;
                                    view.legacy_source = None;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Button::new("legacy-confirm")
                            .primary()
                            .disabled(
                                self.data_busy
                                    || !self.legacy_options.history
                                        && !self.legacy_options.favorites,
                            )
                            .label(translator.translate(if self.legacy_keep_backup {
                                "migration.backup_confirm"
                            } else {
                                "migration.confirm"
                            }))
                            .on_click(move |_, _, cx| start_migration(import_view.clone(), cx)),
                    ),
            );
        }
        root.into_any_element()
    }
}

fn change_scope(view: Entity<SettingsWindowView>, history: bool, checked: bool, cx: &mut App) {
    if view.read(cx).data_busy {
        return;
    }
    let source = view.update(cx, |view, cx| {
        if history {
            view.legacy_options.history = checked;
        } else {
            view.legacy_options.favorites = checked;
        }
        view.legacy_migration = None;
        view.legacy_report = None;
        view.legacy_error = None;
        cx.notify();
        view.legacy_source.clone()
    });
    if let Some(source) = source {
        start_source_analysis(view, source, cx);
    }
}

fn migration_result_message(
    report: &legacy_migration::MigrationReport,
    translator: &crate::i18n::Translator,
) -> String {
    translator.translate_with_args(
        "migration.result",
        &[
            ("contents", report.added_contents.to_string()),
            ("merged", report.merged_contents.to_string()),
            ("history", report.added_history.to_string()),
            ("favorites", report.added_favorites.to_string()),
            ("tags", report.added_tags.to_string()),
            ("skipped", report.skipped.to_string()),
            ("icons", report.imported_icons.to_string()),
        ],
    )
}

enum SourceChoice {
    Detect,
    Folder,
    Zip,
}

fn choose_source(view: Entity<SettingsWindowView>, choice: SourceChoice, cx: &mut App) {
    if view.read(cx).data_busy {
        return;
    }
    let translator = crate::i18n::translator(cx);
    let dialog = rfd::AsyncFileDialog::new().set_title(translator.translate("migration.scope"));
    view.update(cx, |view, cx| {
        view.data_busy = true;
        view.legacy_error = None;
        cx.notify();
    });
    cx.spawn(async move |cx| {
        let source = match choice {
            SourceChoice::Detect => {
                cx.background_executor()
                    .spawn(async { legacy_migration::detect_source() })
                    .await
            }
            SourceChoice::Folder => dialog
                .pick_folder()
                .await
                .map(|file| file.path().to_path_buf()),
            SourceChoice::Zip => dialog
                .add_filter("ZIP", &["zip"])
                .pick_file()
                .await
                .map(|file| file.path().to_path_buf()),
        };
        view.update(cx, |view, cx| {
            view.data_busy = false;
            cx.notify();
        });
        if let Some(source) = source {
            cx.update(|cx| start_source_analysis(view.clone(), source, cx));
        } else {
            view.update(cx, |view, cx| {
                if matches!(choice, SourceChoice::Detect) {
                    view.legacy_error = notify_settings_status(
                        SettingsPage::DataManagement,
                        Some(translator.translate("migration.not_found")),
                        NotificationLevel::Warning,
                        cx,
                    );
                }
                cx.notify();
            });
        }
    })
    .detach();
}

fn notify_cancelled(cx: &mut App) {
    let t = crate::i18n::translator(cx);
    NotificationService::show_message(
        t.translate("migration.title"),
        t.translate("package.cancelled"),
        NotificationLevel::Info,
        cx,
    );
}

fn track(view: &Entity<SettingsWindowView>, cx: &mut App) -> PackageJob {
    let job = PackageJob::default();
    view.update(cx, |view, cx| {
        view.legacy_progress = Some(job.clone());
        view.data_busy = true;
        view.legacy_error = None;
        cx.notify();
    });
    let weak = view.downgrade();
    let tracked = job.clone();
    cx.spawn(async move |cx| {
        let mut last = tracked.progress();
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let active = weak
                .update(cx, |view, cx| {
                    if view
                        .legacy_progress
                        .as_ref()
                        .is_none_or(|p| !p.same(&tracked))
                    {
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

pub(in crate::windows::settings) fn start_source_analysis(
    view: Entity<SettingsWindowView>,
    source: PathBuf,
    cx: &mut App,
) {
    if view.read(cx).data_busy {
        return;
    }
    let options = view.read(cx).legacy_options;
    if !options.history && !options.favorites {
        return;
    }
    let root =
        cx.read_global::<DataManagementService, _>(|service, _| service.data_root().to_path_buf());
    let job = track(&view, cx);
    view.update(cx, |view, _| {
        view.legacy_source = Some(source.clone());
        view.legacy_migration = None;
        view.legacy_report = None;
    });
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { legacy_migration::prepare(&source, &root, options, &job) })
            .await;
        view.update(cx, |view, cx| {
            view.data_busy = false;
            let cancelled = view
                .legacy_progress
                .take()
                .is_some_and(|job| job.progress().cancelled);
            match result {
                Ok(_) if cancelled => notify_cancelled(cx),
                Ok(prepared) => {
                    let translator = crate::i18n::translator(cx);
                    let preview = &prepared.preview;
                    let mut message = translator.translate_with_args(
                        "migration.summary",
                        &[
                            ("groups", preview.groups.to_string()),
                            ("duplicates", preview.duplicate_contents.to_string()),
                            ("imported", preview.already_imported.to_string()),
                            ("skipped", preview.skipped.to_string()),
                        ],
                    );
                    let level = if preview.warning_count > 0 {
                        message.push('\n');
                        message.push_str(&translator.translate_with_args(
                            "migration.warnings",
                            &[("count", preview.warning_count.to_string())],
                        ));
                        NotificationLevel::Warning
                    } else {
                        NotificationLevel::Info
                    };
                    NotificationService::show_message(
                        translator.translate("migration.scope"),
                        message,
                        level,
                        cx,
                    );
                    view.legacy_keep_backup = prepared.local_data;
                    view.legacy_migration = Some(Arc::new(prepared));
                }
                Err(error) if error.is_cancelled() => notify_cancelled(cx),
                Err(error) => {
                    tracing::error!("分析旧版数据失败：{error}");
                    view.legacy_error = notify_settings_error(
                        SettingsPage::DataManagement,
                        Some(error.to_string()),
                        cx,
                    );
                }
            }
            cx.notify();
        });
    })
    .detach();
}

fn start_migration(view: Entity<SettingsWindowView>, cx: &mut App) {
    if view.read(cx).data_busy {
        return;
    }
    let Some(prepared) = view.read(cx).legacy_migration.clone() else {
        return;
    };
    let options = view.read(cx).legacy_options;
    let service = cx.read_global::<DataManagementService, _>(|service, _| service.clone());
    if !crate::windows::main::MainWindowService::begin_blocking_operation("migration.title", cx) {
        return;
    }
    let translator = crate::i18n::translator(cx);
    let keep_backup = view.read(cx).legacy_keep_backup;
    let progress = track(&view, cx);
    crate::services::quick_favorite::QuickFavoriteService::suspend(cx);
    crate::windows::main::MainWindowService::stop_clipboard_listener(cx);
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                legacy_migration::migrate(&prepared, options, &service, &progress, keep_backup)
            })
            .await;
        cx.update(|cx| {
            if result.is_ok() {
                crate::windows::main::MainWindowService::reload_after_data_import(cx);
            } else {
                crate::windows::main::MainWindowService::restart_clipboard_listener(cx);
            }
            crate::services::quick_favorite::QuickFavoriteService::resume(cx);
        });
        view.update(cx, |view, cx| {
            view.data_busy = false;
            view.legacy_progress = None;
            match result {
                Ok(report) => {
                    let level = if report.skipped > 0 {
                        NotificationLevel::Warning
                    } else {
                        NotificationLevel::Success
                    };
                    NotificationService::show_message(
                        translator.translate("migration.scope"),
                        migration_result_message(&report, &translator),
                        level,
                        cx,
                    );
                    view.legacy_report = Some(report);
                    view.legacy_migration = None;
                    view.data_stats_request_id = view.data_stats_request_id.wrapping_add(1);
                    view.data_stats_policy = None;
                    view.data_stats_loading = false;
                    view.data_stats = None;
                    view.refresh_data_stats(cx);
                }
                Err(error) if error.is_cancelled() => notify_cancelled(cx),
                Err(error) => {
                    tracing::error!("迁移旧版数据失败：{error}");
                    view.legacy_error = notify_settings_error(
                        SettingsPage::DataManagement,
                        Some(error.to_string()),
                        cx,
                    );
                }
            }
            cx.notify();
        });
        cx.update(crate::windows::main::MainWindowService::finish_blocking_operation);
    })
    .detach();
}

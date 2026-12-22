use super::*;

const FIELDS: [Field; 7] = [
    Field::Kind,
    Field::Time,
    Field::Text,
    Field::Note,
    Field::Source,
    Field::Pastes,
    Field::Tag,
];
const UNITS: [Unit; 3] = [Unit::Minutes, Unit::Hours, Unit::Days];

pub(super) fn kind_label(kind: &str, cx: &App) -> String {
    tr(
        cx,
        match kind {
            "text" => "settings.data_management.content_type_text",
            "image" => "settings.data_management.content_type_image",
            "mixed" => "cleanup.mixed",
            "file_list" => "settings.data_management.content_type_file",
            "link" => "settings.data_management.content_type_link",
            _ => "settings.data_management.content_type_other",
        },
    )
}

fn field_key(field: Field) -> &'static str {
    match field {
        Field::Kind => "cleanup.kind",
        Field::Time => "cleanup.time",
        Field::Text => "cleanup.text",
        Field::Note => "cleanup.note",
        Field::Source => "cleanup.source",
        Field::Pastes => "cleanup.pastes",
        Field::Tag => "cleanup.tag",
    }
}
fn unit_key(unit: Unit) -> &'static str {
    match unit {
        Unit::Minutes => "cleanup.minutes",
        Unit::Hours => "cleanup.hours",
        Unit::Days => "cleanup.days",
    }
}
fn op_key(op: Op) -> &'static str {
    match op {
        Op::In => "cleanup.in",
        Op::NotIn => "cleanup.not_in",
        Op::Untagged => "cleanup.untagged",
        Op::IsEmpty => "cleanup.is_empty",
        Op::IsNotEmpty => "cleanup.is_not_empty",
        Op::Older => "cleanup.older",
        Op::Recent => "cleanup.recent",
        Op::Contains => "cleanup.contains",
        Op::Excludes => "cleanup.excludes",
        Op::Equal => "cleanup.equal",
        Op::Starts => "cleanup.starts",
        Op::Ends => "cleanup.ends",
        Op::Regex => "cleanup.regex",
        Op::Greater => "cleanup.greater",
        Op::Less => "cleanup.less",
    }
}

fn value_label(c: &Condition, cx: &App) -> String {
    match c.field {
        Field::Kind => c
            .values
            .iter()
            .map(|v| kind_label(v, cx))
            .collect::<Vec<_>>()
            .join(", "),
        Field::Time => format!("{} {}", c.values.join(""), tr(cx, unit_key(c.unit))),
        _ if !c.op.needs_value() => String::new(),
        _ => c.values.join(", "),
    }
}

pub(super) fn summary(rule: &Rule, cx: &App) -> String {
    if rule.all_history {
        let mut labels = vec![tr(cx, "cleanup.all_history")];
        for (enabled, key) in [
            (rule.keep_pinned, "cleanup.keep_pinned"),
            (rule.keep_favorites, "cleanup.keep_favorites"),
            (rule.keep_tagged, "cleanup.keep_tagged"),
            (rule.keep_noted, "cleanup.keep_noted"),
        ] {
            if enabled {
                labels.push(tr(cx, key));
            }
        }
        return labels.join(" · ");
    }
    let join = format!(
        " {} ",
        tr(
            cx,
            if rule.match_all {
                "cleanup.and"
            } else {
                "cleanup.or"
            }
        )
    );
    rule.conditions
        .iter()
        .map(|c| {
            format!(
                "{} {} {}",
                tr(cx, field_key(c.field)),
                tr(cx, op_key(c.op)),
                value_label(c, cx)
            )
        })
        .collect::<Vec<_>>()
        .join(&join)
}

pub(super) struct Draft {
    pub original: Rule,
    rule: Rule,
    name: Entity<InputState>,
    inputs: Vec<Entity<InputState>>,
}

fn input(text: String, w: &mut Window, cx: &mut Context<Panel>) -> Entity<InputState> {
    let state = cx.new(|cx| InputState::new(w, cx).default_value(text));
    cx.subscribe(&state, |p, _, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            p.error = None;
            cx.notify();
        }
    })
    .detach();
    state
}

impl Panel {
    pub(super) fn edit(&mut self, mut rule: Rule, w: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let original = rule.clone();
        if rule.all_history {
            rule.conditions.push(Condition::new(Field::Kind));
        }
        let name = input(rule.name.clone(), w, cx);
        let inputs = rule
            .conditions
            .iter()
            .map(|c| input(c.values.first().cloned().unwrap_or_default(), w, cx))
            .collect();
        self.draft = Some(Draft {
            original,
            rule,
            name,
            inputs,
        });
        let service = cx.global::<DataManagementService>().clone();
        cx.spawn(async move |this, cx| {
            let (sources, tags) = cx
                .background_spawn(
                    async move { (service.cleanup_sources(), service.package_tags()) },
                )
                .await;
            let _ = this.update(cx, |p, cx| {
                if let (Ok(sources), Ok(tags)) = (sources, tags) {
                    p.sources = sources;
                    p.tags = tags.into_iter().map(|(_, name)| name).collect();
                } else {
                    p.error = Some(tr(cx, "cleanup.options_error"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn submit(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(d) = &self.draft else { return };
        let mut rule = d.snapshot(cx);
        rule.name = rule.name.trim().into();
        let mut rules = config_runtime::cleanup_rules(cx).to_vec();
        let translator = i18n::translator(cx);
        if !rule.valid()
            || rule.conditions.iter().any(|c| {
                c.field == Field::Tag
                    && c.op != Op::Untagged
                    && c.values.iter().any(|s| !self.tags.contains(s))
            })
        {
            self.error = Some(tr(cx, "cleanup.invalid"));
        } else if !save {
            self.scan(rule, false, cx);
        } else if rules
            .iter()
            .any(|r| r.id != rule.id && r.display_name(&translator) == rule.name)
        {
            self.error = Some(tr(cx, "cleanup.duplicate"));
        } else {
            let id = rule.id.clone();
            if let Some(existing) = rules.iter_mut().find(|r| r.id == rule.id) {
                *existing = rule;
            } else {
                rules.push(rule);
            }
            if self.persist(rules, cx) {
                self.host.update(cx, |v, cx| {
                    v.cleanup_selection = Some(id);
                    cx.notify();
                });
                self.draft = None;
            }
        }
        cx.notify();
    }
}

impl Draft {
    pub(super) fn snapshot(&self, cx: &App) -> Rule {
        let mut rule = self.rule.clone();
        rule.name = self.name.read(cx).value().to_string();
        if rule.all_history {
            rule.conditions.clear();
            return rule;
        }
        for (c, state) in rule.conditions.iter_mut().zip(&self.inputs) {
            if matches!(c.op, Op::IsEmpty | Op::IsNotEmpty) {
                c.values.clear();
            } else if matches!(
                c.field,
                Field::Text | Field::Note | Field::Pastes | Field::Time
            ) {
                c.values = vec![state.read(cx).value().to_string()];
            }
        }
        rule
    }

    pub(super) fn form(&self, panel: &Panel, cx: &mut Context<Panel>) -> AnyElement {
        let theme = cx.theme().colors;
        let handle = cx.entity();
        let mode = single_select(
            "cleanup-mode",
            [
                SingleSelectOption::new(Some(true), tr(cx, "cleanup.all")),
                SingleSelectOption::new(Some(false), tr(cx, "cleanup.any")),
                SingleSelectOption::new(None, tr(cx, "cleanup.all_history")),
            ],
            (!self.rule.all_history).then_some(self.rule.match_all),
            move |v, cx| {
                handle.update(cx, |p, cx| {
                    if let Some(d) = &mut p.draft {
                        d.rule.all_history = v.is_none();
                        d.rule.match_all = v.unwrap_or(true);
                        p.error = None;
                    }
                    cx.notify();
                })
            },
            theme,
            config_runtime::animation_enabled(
                cx,
                crate::config::AnimationKind::SingleSelectIndicator,
            ),
        );
        let mut form = v_flex()
            .w_full()
            .flex_none()
            .gap_3()
            .text_sm()
            .child(tr(cx, "cleanup.name"))
            .child(Input::new(&self.name))
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(tr(cx, "cleanup.conditions"))
                    .child(mode),
            );
        if !self.rule.all_history {
            for (index, c) in self.rule.conditions.iter().enumerate() {
                form = form.child(self.condition(index, c, panel, cx));
            }
            form = form.child(
                h_flex().child(
                    Button::new("add-condition")
                        .small()
                        .ghost()
                        .icon(icon("plus", 14., theme.foreground))
                        .label(tr(cx, "cleanup.add"))
                        .on_click(cx.listener(|p, _, w, cx| {
                            if let Some(d) = &mut p.draft {
                                d.rule.conditions.push(Condition::new(Field::Kind));
                                d.inputs.push(input(String::new(), w, cx));
                            }
                            p.error = None;
                            cx.notify();
                        })),
                ),
            );
        }
        form = form.child(
            div()
                .border_t_1()
                .border_color(theme.border)
                .pt_3()
                .child(tr(cx, "cleanup.protect")),
        );
        for (key, checked) in [
            ("cleanup.keep_pinned", self.rule.keep_pinned),
            ("cleanup.keep_favorites", self.rule.keep_favorites),
            ("cleanup.keep_tagged", self.rule.keep_tagged),
            ("cleanup.keep_noted", self.rule.keep_noted),
            ("cleanup.pin", self.rule.show_in_menu),
        ] {
            form = form.child(
                h_flex()
                    .justify_between()
                    .when(key == "cleanup.pin", |s| {
                        s.border_t_1().border_color(theme.border).pt_3()
                    })
                    .child(tr(cx, key))
                    .child(Switch::new(key).checked(checked).on_click(cx.listener(
                        move |p, value: &bool, _, cx| {
                            if let Some(d) = &mut p.draft {
                                match key {
                                    "cleanup.keep_pinned" => d.rule.keep_pinned = *value,
                                    "cleanup.keep_favorites" => d.rule.keep_favorites = *value,
                                    "cleanup.keep_tagged" => d.rule.keep_tagged = *value,
                                    "cleanup.keep_noted" => d.rule.keep_noted = *value,
                                    _ => d.rule.show_in_menu = *value,
                                }
                            }
                            cx.notify();
                        },
                    ))),
            );
        }
        let actions = components::sheet_actions()
            .child(
                Button::new("preview-rule")
                    .secondary()
                    .label(tr(cx, "cleanup.preview"))
                    .on_click(cx.listener(|p, _, _, cx| p.submit(false, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("cancel-rule")
                    .secondary()
                    .label(tr(cx, "main.form.cancel"))
                    .on_click(cx.listener(|p, _, w, cx| p.back(w, cx))),
            )
            .child(
                Button::new("save-rule")
                    .primary()
                    .label(tr(cx, "main.note.save"))
                    .on_click(cx.listener(|p, _, _, cx| p.submit(true, cx))),
            );
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                v_flex()
                    .id("rule-edit")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(form),
            )
            .child(actions)
            .into_any_element()
    }

    fn condition(
        &self,
        i: usize,
        c: &Condition,
        panel: &Panel,
        cx: &mut Context<Panel>,
    ) -> AnyElement {
        let theme = cx.theme().colors;
        let field = select(
            ("field", i),
            tr(cx, field_key(c.field)),
            FIELDS
                .iter()
                .map(|&f| (f, tr(cx, field_key(f)), f == c.field))
                .collect(),
            move |d, f, w, cx| {
                if d.rule.conditions[i].field == f {
                    return;
                }
                let next = Condition::new(f);
                d.inputs[i] = input(next.values.first().cloned().unwrap_or_default(), w, cx);
                d.rule.conditions[i] = next;
            },
            cx,
        );
        let op = select(
            ("op", i),
            tr(cx, op_key(c.op)),
            c.field
                .operators()
                .iter()
                .map(|&o| (o, tr(cx, op_key(o)), o == c.op))
                .collect(),
            move |d, o, _, _| d.rule.conditions[i].op = o,
            cx,
        );
        let mut row = h_flex().w_full().flex_wrap().gap_2().child(field).child(op);
        let mut block = v_flex()
            .flex_none()
            .gap_2()
            .rounded_md()
            .p_2()
            .border_1()
            .border_color(theme.border);
        let mut extra = None;
        match c.field {
            Field::Kind | Field::Source | Field::Tag if c.op != Op::Untagged => {
                let mut values = match c.field {
                    Field::Kind => ["text", "image", "file_list", "link"]
                        .map(String::from)
                        .to_vec(),
                    Field::Source => panel.sources.clone(),
                    _ => panel.tags.clone(),
                };
                for v in &c.values {
                    if !values.contains(v) {
                        values.push(v.clone());
                    }
                }
                let label = if values.is_empty() {
                    tr(cx, "cleanup.none")
                } else if c.values.is_empty() {
                    tr(cx, "cleanup.choose")
                } else {
                    value_label(c, cx)
                };
                let options = values
                    .into_iter()
                    .map(|v| {
                        let text = if c.field == Field::Kind {
                            kind_label(&v, cx)
                        } else {
                            v.clone()
                        };
                        let checked = c.values.contains(&v);
                        (v, text, checked)
                    })
                    .collect();
                let picker = select(
                    ("values", i),
                    label,
                    options,
                    move |d, v, _, _| {
                        let values = &mut d.rule.conditions[i].values;
                        if values.contains(&v) {
                            values.retain(|s| s != &v);
                        } else {
                            values.push(v);
                        }
                    },
                    cx,
                );
                if c.field == Field::Kind && c.values.len() < 2 {
                    row = row.child(picker);
                } else {
                    extra = Some(picker);
                }
            }
            Field::Text | Field::Note if c.op.needs_value() => {
                let value = self.inputs[i].read(cx).value();
                let mut part = v_flex().gap_2().child(Input::new(&self.inputs[i]));
                let mut options = h_flex().justify_between().child(
                    gpui_component::checkbox::Checkbox::new(("case", i))
                        .label(tr(cx, "cleanup.ignore_case"))
                        .checked(c.ignore_case)
                        .on_click(cx.listener(move |p, value: &bool, _, cx| {
                            if let Some(d) = &mut p.draft {
                                d.rule.conditions[i].ignore_case = *value;
                            }
                            cx.notify();
                        })),
                );
                if c.op == Op::Regex && !value.is_empty() {
                    let valid = regex::RegexBuilder::new(&value)
                        .case_insensitive(c.ignore_case)
                        .build()
                        .is_ok();
                    options = options.child(
                        div()
                            .text_xs()
                            .text_color(if valid {
                                theme.muted_foreground
                            } else {
                                theme.danger
                            })
                            .child(tr(
                                cx,
                                if valid {
                                    "cleanup.valid_regex"
                                } else {
                                    "cleanup.bad_regex"
                                },
                            )),
                    );
                }
                part = part.child(options);
                extra = Some(part.into_any_element());
            }
            Field::Time | Field::Pastes => {
                row = row.child(
                    div()
                        .w(ui_rem(76.))
                        .child(Input::new(&self.inputs[i]).small()),
                );
                if c.field == Field::Time {
                    row = row.child(select(
                        ("unit", i),
                        tr(cx, unit_key(c.unit)),
                        UNITS
                            .iter()
                            .map(|&u| (u, tr(cx, unit_key(u)), u == c.unit))
                            .collect(),
                        move |d, u, _, _| d.rule.conditions[i].unit = u,
                        cx,
                    ));
                }
            }
            _ => {}
        }
        row = row.child(div().flex_1()).child(
            Button::new(("remove-condition", i))
                .small()
                .ghost()
                .icon(icon("x", 14., theme.muted_foreground))
                .accessibility_label(tr(cx, "cleanup.remove_condition"))
                .tooltip(tr(cx, "cleanup.remove_condition"))
                .on_click(cx.listener(move |p, _, _, cx| {
                    if let Some(d) = &mut p.draft {
                        d.rule.conditions.remove(i);
                        d.inputs.remove(i);
                    }
                    p.error = None;
                    cx.notify();
                })),
        );
        block = block.child(row).children(extra);
        block.into_any_element()
    }
}

fn select<T: Clone + 'static>(
    id: (&'static str, usize),
    label: String,
    items: Vec<(T, String, bool)>,
    change: impl Fn(&mut Draft, T, &mut Window, &mut Context<Panel>) + Clone + 'static,
    cx: &Context<Panel>,
) -> AnyElement {
    let panel = cx.entity();
    let short = if label.chars().count() > 26 {
        format!("{}…", label.chars().take(25).collect::<String>())
    } else {
        label.clone()
    };
    Button::new(id)
        .small()
        .secondary()
        .disabled(items.is_empty())
        .tooltip(label)
        .label(short)
        .child(icon("chevron-down", 12., cx.theme().muted_foreground))
        .dropdown_menu(move |mut menu, _, _| {
            menu = menu.scrollable(true);
            for (value, name, checked) in &items {
                let panel = panel.clone();
                let value = value.clone();
                let change = change.clone();
                menu = menu.item(PopupMenuItem::new(name.clone()).checked(*checked).on_click(
                    move |_, w, cx| {
                        panel.update(cx, |p, cx| {
                            if let Some(d) = &mut p.draft {
                                change(d, value.clone(), w, cx);
                            }
                            p.error = None;
                            cx.notify();
                        })
                    },
                ));
            }
            menu
        })
        .into_any_element()
}

#[cfg(test)]
#[gpui::test]
fn cleanup_rule_draft_preview_and_save(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    let db = crate::services::database::Database::open(dir.path().join("qcclip.sqlite3")).unwrap();
    let blobs = crate::services::storage::RawBlobStore::new(dir.path()).unwrap();
    crate::services::capture::CaptureService::new(db, blobs)
        .store_captured_clipboard(
            &crate::services::capture::mock::MockClipboardSource::text("预览内容").capture(),
        )
        .unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        i18n::install(i18n::Locale::zh_cn(), cx);
        config_runtime::ConfigRuntime::install(&file, cx);
        crate::state_runtime::StateRuntime::install(dir.path().join("state.json"), cx);
        crate::window_material::install(cx);
        cx.set_global(DataManagementService::legacy_test_service(dir.path()));
    });
    let mut host = None;
    let window = cx.open_window(gpui::size(gpui::px(720.), gpui::px(500.)), |w, cx| {
        let view = cx.new(|cx| SettingsWindowView::new(w, cx));
        view.update(cx, |v, _| v.active_page = SettingsPage::DataManagement);
        host = Some(view.clone());
        gpui_component::Root::new(view, w, cx)
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    let panel = visual.update(|w, cx| {
        let panel = create_panel(host.unwrap(), Start::New, w, cx);
        show(panel.clone(), w, cx);
        panel.update(cx, |p, cx| {
            p.edit(
                Rule {
                    name: "临时文本".into(),
                    conditions: vec![
                        Condition::new(Field::Pastes),
                        Condition {
                            op: Op::IsEmpty,
                            values: vec![],
                            ..Condition::new(Field::Note)
                        },
                        Condition {
                            values: vec!["text".into()],
                            ..Condition::new(Field::Kind)
                        },
                    ],
                    ..Rule::default()
                },
                w,
                cx,
            );
        });
        w.draw(cx).clear(cx);
        panel
    });
    panel.update(cx, |p, cx| p.submit(false, cx));
    visual.run_until_parked();
    visual.update(|w, cx| {
        w.draw(cx).clear(cx);
        panel.update(cx, |p, cx| {
            assert!(p.preview.as_ref().is_some_and(|r| r.rows.len() == 1) && !p.can_delete);
            assert_eq!(
                config_runtime::cleanup_rules(cx),
                crate::config::cleanup::builtins()
            );
            p.back(w, cx);
            p.submit(true, cx);
        });
        w.draw(cx).clear(cx);
    });
    let rules = config_runtime::load_config(&file).cleanup_rules;
    assert_eq!(rules.len(), 3);
    let saved = rules.iter().find(|r| !r.is_builtin()).unwrap();
    assert_eq!(saved.name, "临时文本");
    assert_eq!(saved.conditions.len(), 3);
    assert_eq!(saved.conditions[1].op, Op::IsEmpty);
}

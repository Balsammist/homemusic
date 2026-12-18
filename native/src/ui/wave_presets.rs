use super::*;
use super::wave_tuning::{CHARACTERS, Choice, LANGUAGES, MOODS};

enum Action {
    Load,
    Create(Value),
    Update(String, Value),
    Delete(String),
}

#[derive(Clone)]
struct Advanced {
    novelty: gtk::Scale,
    new_artists: gtk::Scale,
    audio: gtk::Scale,
    session: gtk::Scale,
    gap: gtk::Scale,
    repeat: gtk::Scale,
    genres: gtk::Entry,
    strict_language: gtk::CheckButton,
    strict_genre: gtk::CheckButton,
}

impl Advanced {
    fn new() -> (Self, gtk::Expander, gtk::Button) {
        let panel = vbox(12);
        let scale = |group: &gtk::Box, title: &str, from, to, step, value| {
            let row = hbox(12);
            let name = aligned_label(title, "muted");
            name.set_width_chars(24);
            name.set_wrap(true);
            name.set_valign(gtk::Align::Center);
            row.append(&name);
            let input = gtk::Scale::with_range(gtk::Orientation::Horizontal, from, to, step);
            input.set_draw_value(true);
            input.set_value_pos(gtk::PositionType::Right);
            input.set_value(value);
            input.set_hexpand(true);
            input.update_property(&[gtk::accessible::Property::Label(title)]);
            row.append(&input);
            group.append(&row);
            input
        };
        let variety = settings_group(&panel, "Разнообразие");
        let novelty = scale(&variety, "Новые треки, %", 0., 100., 1., 50.);
        let new_artists = scale(&variety, "Новые исполнители, %", 0., 100., 1., 35.);
        let gap = scale(&variety, "Интервал между треками артиста", 2., 16., 1., 8.);
        let repeat = scale(&variety, "Дней до повтора", 0., 30., 1., 3.);

        let relevance = settings_group(&panel, "Подбор");
        let audio = scale(&relevance, "Звуковое сходство", 0., 2., 0.1, 1.);
        let session = scale(&relevance, "Влияние текущей сессии", 0., 2., 0.1, 1.);

        let filters = settings_group(&panel, "Язык и жанры");
        let genres = gtk::Entry::builder().placeholder_text("Жанры через запятую").build();
        genres.update_property(&[gtk::accessible::Property::Label("Жанры через запятую")]);
        let strict_genre = gtk::CheckButton::with_label("Только эти жанры");
        let strict_language = gtk::CheckButton::with_label("Строго соблюдать язык вокала");
        filters.append(&genres);
        filters.append(&strict_genre);
        filters.append(&strict_language);
        let apply = button("Применить", None, "tonal");
        apply.set_halign(gtk::Align::End);
        apply.set_widget_name("wave-apply");
        panel.append(&apply);
        panel.set_margin_top(8);
        let expander = gtk::Expander::builder().label("Дополнительные настройки").child(&panel).build();
        expander.add_css_class("wave-advanced");
        (Self { novelty, new_artists, audio, session, gap, repeat, genres, strict_genre, strict_language }, expander, apply)
    }

    fn load(&self, options: &Value) {
        let tuning = &options["tuning"];
        let list = |value: &Value| value.as_array().into_iter().flatten().filter_map(Value::as_str)
            .collect::<Vec<_>>().join(", ");
        self.novelty.set_value(tuning["novelty"].as_f64().map_or(50., |value| value * 100.));
        self.new_artists.set_value(tuning["new_artists"].as_f64().map_or(35., |value| value * 100.));
        self.audio.set_value(tuning["audio_weight"].as_f64().unwrap_or(1.));
        self.session.set_value(tuning["session_weight"].as_f64().unwrap_or(1.));
        self.gap.set_value(tuning["artist_gap"].as_f64().unwrap_or(8.));
        self.repeat.set_value(tuning["repeat_days"].as_f64().unwrap_or(3.));
        self.genres.set_text(&list(&tuning["genres"]));
        self.strict_genre.set_active(tuning["strict_genre"] == true);
        let policy = &options["language_policy"];
        self.strict_language.set_sensitive(matches!(policy["mode"].as_str(), Some("strict" | "auto"))
            && policy["languages"].as_array().is_some_and(|codes| codes.len() == 1));
        self.strict_language.set_active(policy["mode"] == "strict");
    }

    fn apply(&self, options: &mut Value) {
        let parse = |entry: &gtk::Entry| entry.text().split(',').map(str::trim).filter(|v| !v.is_empty())
            .map(str::to_owned).collect::<Vec<_>>();
        let percentage = |input: &gtk::Scale| input.value().round() / 100.;
        let genres = parse(&self.genres);
        options["tuning"] = json!({
            "novelty":percentage(&self.novelty),"new_artists":percentage(&self.new_artists),
            "audio_weight":self.audio.value(),"session_weight":self.session.value(),"artist_gap":self.gap.value() as u32,
            "repeat_days":self.repeat.value() as u32,
            "strict_genre":!genres.is_empty() && self.strict_genre.is_active(),"genres":genres
        });
        if self.strict_language.is_sensitive() {
            options["language_policy"]["mode"] = json!(if self.strict_language.is_active() { "strict" } else { "auto" });
        }
    }

    fn set_draft(&self, before: &Choice, next: &Choice, reset: bool) {
        let mut edited = before.options.clone();
        self.apply(&mut edited);
        let mut visible = next.options.clone();
        if !reset {
            if let Some(fields) = edited["tuning"].as_object() {
                for (key, value) in fields {
                    if *value != before.options["tuning"][key] && before.options["tuning"][key] == next.options["tuning"][key] {
                        visible["tuning"][key] = value.clone();
                    }
                }
            }
            if before.options["language_policy"] == next.options["language_policy"] {
                visible["language_policy"] = edited["language_policy"].clone();
            }
        }
        self.load(&visible);
    }
}

pub(super) fn trigger(ui: &Rc<Ui>) -> gtk::Button {
    let trigger = button("Настроить", Some("preferences-system-symbolic"), "wave-settings-trigger tonal");
    trigger.set_widget_name("wave-presets");
    let ui = Rc::downgrade(ui);
    trigger.connect_clicked(move |_| {
        if let Some(ui) = ui.upgrade() { open(&ui); }
    });
    trigger
}

fn aligned_label(name: &str, class: &str) -> gtk::Label {
    let text = label(name, class);
    text.set_halign(gtk::Align::Start);
    text
}

fn settings_group(body: &gtk::Box, title: &str) -> gtk::Box {
    let group = vbox(8);
    group.add_css_class("wave-settings-group");
    group.append(&aligned_label(title, "wave-control-label"));
    body.append(&group);
    group
}

fn chip_row(body: &gtk::Box) -> gtk::FlowBox {
    let row = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(8).column_spacing(8).row_spacing(8).build();
    row.set_activate_on_single_click(false);
    body.append(&row);
    row
}

fn chips(body: &gtk::Box, title: &str) -> gtk::FlowBox {
    body.append(&aligned_label(title, "wave-control-label"));
    chip_row(body)
}

fn fill_chips(row: &gtk::FlowBox, names: &[&str], choice: impl Fn(usize) + 'static) -> Vec<gtk::ToggleButton> {
    let choice = Rc::new(choice);
    names.iter().enumerate().map(|(index, title)| {
        let chip = gtk::ToggleButton::new();
        let face = gtk::Label::new(Some(title));
        face.set_valign(gtk::Align::Center);
        chip.set_child(Some(&face));
        set_action_label(chip.upcast_ref(), title);
        chip.add_css_class("wave-chip");
        let choice = choice.clone();
        chip.connect_clicked(move |_| choice(index));
        row.insert(&chip, -1);
        chip
    }).collect()
}

fn highlight(chips: &[gtk::ToggleButton], selected: Option<usize>) {
    for (index, chip) in chips.iter().enumerate() {
        chip.set_active(selected == Some(index));
    }
}

pub(super) fn open(ui: &Rc<Ui>) {
    let dialog = viewer::Reader::new(&ui.window, "Настроить «Мою волну»", (640, 660));
    let frame = vbox(0);
    frame.add_css_class("wave-tuning");
    let body = vbox(8);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_margin_top(16);
    body.set_margin_bottom(16);

    let header = hbox(8);
    let title = aligned_label("Настроить «Мою волну»", "section-title");
    title.set_hexpand(true);
    header.append(&title);
    let close = icon_button("window-close-symbolic", "Закрыть настройки волны", "flat");
    close.add_css_class("wave-dialog-close");
    close.set_widget_name("wave-close-settings");
    let window = dialog.clone();
    close.connect_clicked(move |_| window.close());
    header.append(&close);
    header.add_css_class("wave-dialog-header");
    frame.append(&header);
    let presets_block = vbox(8);
    presets_block.add_css_class("wave-settings-group");
    let presets_header = hbox(8);
    let presets_title = aligned_label("Пресеты", "wave-control-label");
    presets_title.set_hexpand(true);
    presets_header.append(&presets_title);
    let pencil = gtk::ToggleButton::new();
    pencil.set_child(Some(&symbol("document-edit-symbolic")));
    pencil.add_css_class("wave-presets-edit");
    set_action_label(pencil.upcast_ref(), "Управление пресетами");
    pencil.set_widget_name("wave-manage-presets");
    presets_header.append(&pencil);
    presets_block.append(&presets_header);
    let preset_chips = chip_row(&presets_block);
    let manage = vbox(8);
    manage.add_css_class("wave-preset-editor");
    presets_block.append(&manage);
    body.append(&presets_block);
    pencil.bind_property("active", &manage, "visible").sync_create().build();
    let character_chips = chips(&body, "Характер");
    let mood_chips = chips(&body, "Настроение");
    let language_chips = chips(&body, "Язык вокала");
    let (advanced, expander, apply) = Advanced::new();
    expander.set_widget_name("wave-advanced");
    advanced.novelty.set_widget_name("wave-novelty");
    advanced.new_artists.set_widget_name("wave-new-artists");
    advanced.strict_language.set_widget_name("wave-language-strict");
    body.append(&expander);

    let names = gtk::StringList::new(&["Нет сохранённых пресетов"]);
    let selector = gtk::DropDown::new(Some(names.clone()), None::<gtk::Expression>);
    selector.set_widget_name("wave-preset-choice");
    selector.set_sensitive(false);
    selector.update_property(&[gtk::accessible::Property::Label("Пользовательские пресеты")]);
    let name = gtk::Entry::builder().placeholder_text("Название пресета").max_length(80).build();
    name.set_widget_name("wave-preset-name");
    let create = button("Сохранить новый", None, "tonal");
    create.set_widget_name("wave-preset-save");
    let update = button("Обновить", None, "flat");
    update.set_widget_name("wave-preset-update");
    let rename = button("Переименовать", None, "flat");
    rename.set_widget_name("wave-preset-rename");
    let delete = button("Удалить", None, "flat");
    delete.set_widget_name("wave-preset-delete");
    let actions = hbox(4);
    for action in [&create, &update, &rename, &delete] {
        actions.append(action);
    }
    let manage_status = aligned_label("", "muted");
    manage_status.set_widget_name("wave-preset-status");
    manage_status.set_wrap(true);
    for widget in [selector.clone().upcast::<gtk::Widget>(), name.clone().upcast(),
                   actions.upcast(), manage_status.clone().upcast()] {
        manage.append(&widget);
    }
    let edit_name = name.downgrade();
    pencil.connect_toggled(move |pencil| {
        if pencil.is_active() && let Some(name) = edit_name.upgrade() {
            name.grab_focus();
        }
    });
    let footer = hbox(10);
    let reset = button("Сбросить", None, "flat");
    reset.set_widget_name("wave-reset");
    footer.append(&reset);
    let status = aligned_label("", "muted");
    status.set_wrap(true);
    status.set_max_width_chars(55);
    footer.append(&status);
    footer.add_css_class("wave-dialog-footer");
    let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never)
        .overlay_scrolling(false).max_content_height(630).propagate_natural_height(true)
        .min_content_width(440).child(&body).build();
    frame.append(&scroll);
    frame.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    frame.append(&footer);

    let applied = Rc::new(RefCell::new(ui.wave_tuning.selected()));
    let reset_draft = Rc::new(Cell::new(true));
    let change = {
        let ui = Rc::downgrade(ui);
        let reset_draft = reset_draft.clone();
        Rc::new(move |choice: Choice, reset: bool| {
            let Some(ui) = ui.upgrade() else { return };
            reset_draft.set(reset);
            ui.change_wave_settings(choice);
        })
    };
    let characters = {
        let applied = applied.clone();
        let change = change.clone();
        fill_chips(&character_chips, &CHARACTERS.map(|item| item.0), move |index| {
            let mut choice = applied.borrow().clone();
            let (_, novelty, new_artists) = CHARACTERS[index];
            choice.options["tuning"]["novelty"] = json!(novelty);
            choice.options["tuning"]["new_artists"] = json!(new_artists);
            choice.preset = None;
            change(choice, false);
        })
    };
    for (index, chip) in characters.iter().enumerate() { chip.set_widget_name(&format!("wave-character-{index}")); }
    let custom = gtk::Label::new(Some("Свой"));
    custom.set_widget_name("wave-character-custom");
    custom.add_css_class("wave-custom");
    character_chips.insert(&custom, -1);
    let moods = {
        let applied = applied.clone();
        let change = change.clone();
        fill_chips(&mood_chips, &MOODS.map(|item| item.0), move |index| {
            let mut choice = applied.borrow().clone();
            choice.options["mood"] = if index == 0 { Value::Null } else { json!(MOODS[index].1) };
            choice.preset = None;
            change(choice, false);
        })
    };
    for (index, chip) in moods.iter().enumerate() { chip.set_widget_name(&format!("wave-mood-{index}")); }
    let languages = {
        let applied = applied.clone();
        let change = change.clone();
        fill_chips(&language_chips, &LANGUAGES, move |index| {
            let mut choice = applied.borrow().clone();
            let strict = choice.options["language_policy"]["mode"] == "strict" && choice.language() != Some(3);
            choice.options["language_policy"] = match index {
                1 | 2 => json!({"mode":if strict { "strict" } else { "auto" },"languages":[(["ru","en"][index-1])]}),
                3 => json!({"mode":"strict","languages":[],"allow_instrumental":true}),
                _ => json!({"mode":"any","languages":[]}),
            };
            choice.preset = None;
            change(choice, false);
        })
    };
    for (index, chip) in languages.iter().enumerate() { chip.set_widget_name(&format!("wave-language-{index}")); }
    {
        let (advanced, applied, change) = (advanced.clone(), applied.clone(), change.clone());
        apply.connect_clicked(move |_| {
            let mut choice = applied.borrow().clone();
            advanced.apply(&mut choice.options);
            if choice.options != applied.borrow().options {
                choice.preset = None;
                change(choice, true);
            }
        });
    }
    {
        let change = change.clone();
        let advanced = advanced.clone();
        reset.connect_clicked(move |_| {
            let choice = Choice::new(json!({}));
            advanced.load(&choice.options);
            change(choice, true);
        });
    }

    let presets = Rc::new(RefCell::new(Vec::<Value>::new()));
    let builtins = Rc::new(RefCell::new(Vec::<(gtk::ToggleButton, String)>::new()));
    let refresh = {
        let (ui, applied, reset_draft) = (Rc::downgrade(ui), applied.clone(), reset_draft.clone());
        let builtins = builtins.clone();
        Rc::new(move || {
            let Some(ui) = ui.upgrade() else { return };
            let choice = ui.wave_tuning.selected();
            let previous = applied.replace(choice.clone());
            advanced.set_draft(&previous, &choice, reset_draft.replace(false));
            highlight(&characters, choice.character());
            custom.set_visible(choice.character().is_none());
            highlight(&moods, Some(MOODS.iter().position(|(_, key)| choice.options["mood"] == *key).unwrap_or(0)));
            highlight(&languages, choice.language());
            for (chip, id) in builtins.borrow().iter() {
                let active = choice.preset.as_ref().is_some_and(|preset| preset["id"] == id.as_str())
                    || (id == "for_me" && choice.options == Choice::new(json!({})).options);
                chip.set_active(active);
            }
            status.set_text(&ui.wave_tuning.status());
        })
    };
    let populate = {
        let selector = selector.clone();
        let (presets, builtins, preset_chips, change) = (presets.clone(), builtins.clone(), preset_chips.downgrade(), change.clone());
        Rc::new(move |list: &Value, selection: Option<String>| {
            let Some(preset_chips) = preset_chips.upgrade() else { return };
            while let Some(child) = preset_chips.first_child() { preset_chips.remove(&child); }
            let rows: Vec<_> = list.as_array().into_iter().flatten().filter(|row| {
                row["builtin"] != true
                    || !matches!(row["id"].as_str(), Some("calm" | "energetic" | "russian" | "english" | "instrumental"))
            }).cloned().collect();
            let labels: Vec<_> = rows.iter().map(|row| row["name"].as_str().unwrap_or("Пресет")).collect();
            let picked = rows.clone();
            let change = change.clone();
            let buttons = fill_chips(&preset_chips, &labels, move |index| change(Choice::from_preset(&picked[index]), true));
            builtins.replace(buttons.into_iter().zip(rows.iter().map(|row| text(row, "id"))).map(|(chip, id)| {
                chip.set_widget_name(&format!("wave-preset-{id}"));
                (chip, id)
            }).collect());
            let custom: Vec<_> = rows.into_iter().filter(|item| item["builtin"] != true).collect();
            let position = custom.iter().position(|row| row["id"].as_str() == selection.as_deref());
            let labels: Vec<_> = custom.iter().map(|row| text(row, "name")).collect();
            let labels: Vec<_> = labels.iter().map(String::as_str).collect();
            presets.replace(custom);
            let entries = if labels.is_empty() { &["Нет сохранённых пресетов"][..] } else { &labels };
            names.splice(0, names.n_items(), entries);
            selector.set_sensitive(!labels.is_empty());
            selector.set_selected(position.unwrap_or(0) as u32);
            selector.notify("selected");
        })
    };

    let fetch = {
        let (ui, manage, status) = (Rc::downgrade(ui), manage.downgrade(), manage_status.downgrade());
        let refresh = refresh.clone();
        Rc::new(move |action: Action| {
            let (Some(ui), Some(manage), Some(status)) = (ui.upgrade(), manage.upgrade(), status.upgrade()) else { return };
            manage.set_sensitive(false);
            let loading = matches!(action, Action::Load);
            let removed = match &action {
                Action::Delete(path) => path.rsplit('/').next().and_then(|last| last.split('?').next()).map(str::to_owned),
                _ => None,
            };
            let owner = Rc::downgrade(&ui);
            let api = ui.api.clone();
            let (send, receive) = async_channel::bounded(1);
            if !ui.net.run(move || {
                let result = match action {
                    Action::Load => Ok(Value::Null),
                    Action::Create(value) => api.post("/api/wave/presets", value),
                    Action::Update(path, value) => api.mutate("PUT", &path, value),
                    Action::Delete(path) => api.mutate("DELETE", &path, Value::Null),
                };
                let list = api.get_with_timeout("/api/wave/presets", Duration::from_secs(8));
                let _ = send.send_blocking((result, list));
            }) {
                manage.set_sensitive(true);
                status.set_text("Сеть занята. Попробуйте ещё раз.");
                return;
            }
            let (populate, refresh) = (populate.clone(), refresh.clone());
            glib::MainContext::default().spawn_local(async move {
                if let Ok((result, list)) = receive.recv().await {
                    if !loading && let (Some(ui), Ok(preset)) = (owner.upgrade(), &result) {
                        ui.reconcile_saved_preset(preset, removed.as_deref());
                    }
                    let selection = result.as_ref().ok().and_then(|v| v["id"].as_str()).map(str::to_owned);
                    if let Ok(list) = &list {
                        populate(list, selection);
                        refresh();
                    }
                    let message = result.err().or_else(|| list.err());
                    let feedback = message.as_deref().unwrap_or(if loading { "" } else { "Изменения сохранены" });
                    status.set_text(if feedback.starts_with("409:") {
                        "Пресет изменился на другом устройстве. Проверьте обновлённую версию."
                    } else { feedback });
                }
                manage.set_sensitive(true);
            });
        })
    };
    let weak = Rc::downgrade(ui);
    dialog.mount(&frame, &close, move || {
        if let Some(ui) = weak.upgrade() { ui.wave_tuning.refresh.take(); }
    });
    ui.wave_tuning.refresh.replace(Some(refresh.clone()));
    refresh();
    fetch(Action::Load);
    {
        let (presets, name) = (presets.clone(), name.clone());
        let actions = [update.downgrade(), rename.downgrade(), delete.downgrade()];
        selector.connect_selected_notify(move |s| {
            let rows = presets.borrow();
            let selected = rows.get(s.selected() as usize);
            name.set_text(selected.and_then(|row| row["name"].as_str()).unwrap_or(""));
            for action in actions.iter().filter_map(glib::WeakRef::upgrade) { action.set_sensitive(selected.is_some()); }
        });
        selector.notify("selected");
    }
    for (action, replace, name_only) in [(&create, false, false), (&update, true, false), (&rename, true, true)] {
        let (ui, fetch, name, selector, presets) = (Rc::downgrade(ui), fetch.clone(), name.clone(), selector.clone(), presets.clone());
        action.connect_clicked(move |_| {
            let name = name.text();
            if name.trim().is_empty() { return; }
            let Some(ui) = ui.upgrade() else { return };
            let rows = presets.borrow();
            let selected = rows.get(selector.selected() as usize);
            let options = if name_only {
                let Some(row) = selected else { return };
                row["options"].clone()
            } else {
                ui.wave_tuning.confirmed().options
            };
            let body = json!({"name":name.as_str(), "options":options});
            if !replace {
                fetch(Action::Create(body));
            } else if let Some(path) = selected.and_then(edit_path) {
                fetch(Action::Update(path, body));
            }
        });
    }
    delete.connect_clicked(move |_| {
        if let Some(path) = presets.borrow().get(selector.selected() as usize).and_then(edit_path) {
            fetch(Action::Delete(path));
        }
    });
}

fn edit_path(selected: &Value) -> Option<String> {
    Some(format!("/api/wave/presets/{}?revision={}", selected["id"].as_str()?, selected["revision"].as_u64()?))
}

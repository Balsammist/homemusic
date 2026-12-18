use super::*;

const MIN_ARTISTS: usize = 3;
const MAX_ARTISTS: usize = 5;

pub(super) struct Picker {
    pub(super) widget: gtk::Box,
    search: gtk::SearchEntry,
    chosen: gtk::FlowBox,
    suggestions: gtk::FlowBox,
    submit: gtk::Button,
    retry: gtk::Button,
    message: gtk::Label,
    picked: RefCell<Vec<(String, String)>>,
    buttons: RefCell<Vec<(String, gtk::ToggleButton)>>,
    syncing: Cell<bool>,
    saving: Cell<bool>,
    search_timer: RefCell<Option<glib::SourceId>>,
    search_revision: Cell<u64>,
    pub(super) mix_revision: Cell<u64>,
    pub(super) wave_needs_artists: Cell<bool>,
}

impl Picker {
    pub(super) fn new() -> Self {
        let widget = vbox(10);
        widget.set_widget_name("taste-picker");
        widget.add_css_class("taste-picker");
        widget.set_visible(false);
        widget.append(&label("Что вы слушаете?", "section-title"));
        let hint = label(
            "Выберите 3–5 исполнителей, чтобы настроить «Мою волну» и собрать первый «Микс дня».",
            "muted",
        );
        hint.set_wrap(true);
        widget.append(&hint);

        let actions = hbox(8);
        let search = gtk::SearchEntry::builder()
            .name("taste-search")
            .placeholder_text("Найти исполнителя")
            .hexpand(true)
            .build();
        let submit = gtk::Button::with_label("Выберите ещё 3");
        submit.set_widget_name("taste-submit");
        submit.add_css_class("primary");
        submit.set_sensitive(false);
        actions.append(&search);
        actions.append(&submit);
        widget.append(&actions);

        let chosen = flow();
        chosen.set_max_children_per_line(MAX_ARTISTS as u32);
        chosen.set_visible(false);
        widget.append(&chosen);

        let feedback = hbox(8);
        let message = label("", "muted");
        message.set_wrap(true);
        message.bind_property("label", &message, "visible")
            .transform_to(|_, value: String| Some(!value.is_empty()))
            .sync_create()
            .build();
        let retry = button("Повторить", None, "tonal");
        retry.set_widget_name("taste-retry");
        retry.set_visible(false);
        feedback.append(&message);
        feedback.append(&retry);
        message.bind_property("visible", &feedback, "visible").sync_create().build();
        widget.append(&feedback);

        let suggestions = flow();
        suggestions.set_homogeneous(true);
        suggestions.set_max_children_per_line(8);
        let results = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(155)
            .max_content_height(248)
            .propagate_natural_height(true)
            .overlay_scrolling(false)
            .child(&suggestions)
            .build();
        suggestions.bind_property("visible", &results, "visible").sync_create().build();
        suggestions.set_visible(false);
        widget.append(&results);
        Self {
            widget, search, chosen, suggestions, submit, retry, message,
            picked: RefCell::default(), buttons: RefCell::default(),
            syncing: Cell::new(false), saving: Cell::new(false),
            search_timer: RefCell::default(), search_revision: Cell::new(0),
            mix_revision: Cell::new(0),
            wave_needs_artists: Cell::new(false),
        }
    }

    pub(super) fn install(ui: &Rc<Ui>) {
        let weak = Rc::downgrade(ui);
        ui.taste.search.connect_changed(move |_| {
            if let Some(ui) = weak.upgrade() {
                if let Some(timer) = ui.taste.search_timer.borrow_mut().take() {
                    timer.remove();
                }
                let weak = Rc::downgrade(&ui);
                let timer = glib::timeout_add_local_once(Duration::from_millis(400), move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.taste.search_timer.borrow_mut().take();
                        ui.load_taste_suggestions();
                    }
                });
                ui.taste.search_timer.replace(Some(timer));
            }
        });
        let weak = Rc::downgrade(ui);
        ui.taste.retry.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.load_taste_suggestions();
            }
        });
        let weak = Rc::downgrade(ui);
        ui.taste.submit.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.save_taste();
            }
        });
    }

    fn message(&self, text: &str, error: bool) {
        self.message.set_text(text);
        if error {
            self.message.add_css_class("error");
        } else {
            self.message.remove_css_class("error");
        }
    }

    fn query(&self) -> String {
        self.search.text().trim().chars().take(100).collect()
    }

    fn sync_selection(&self, ui: &Rc<Ui>) {
        let picked = self.picked.borrow();
        self.syncing.set(true);
        for (reference, tile) in self.buttons.borrow().iter() {
            tile.set_active(picked.iter().any(|(selected, _)| selected == reference));
        }
        self.syncing.set(false);

        self.chosen.remove_all();
        for (reference, name) in picked.iter() {
            let chip = button(name, Some("window-close-symbolic"), "tonal");
            chip.set_widget_name(&format!("taste-picked-{reference}"));
            chip.set_tooltip_text(Some(&format!("Убрать {name}")));
            let reference = reference.clone();
            let weak = Rc::downgrade(ui);
            chip.connect_clicked(move |_| {
                if let Some(ui) = weak.upgrade() {
                    ui.taste.picked.borrow_mut().retain(|(selected, _)| *selected != reference);
                    ui.taste.sync_selection(&ui);
                }
            });
            self.chosen.insert(&chip, -1);
        }
        if self.message.text() == "Можно выбрать не больше 5 исполнителей" && picked.len() < MAX_ARTISTS {
            self.message("", false);
        }
        self.chosen.set_visible(!picked.is_empty());
        let left = MIN_ARTISTS.saturating_sub(picked.len());
        self.submit.set_label(&if self.saving.get() {
            "Сохраняем…".to_string()
        } else if left > 0 {
            format!("Выберите ещё {left}")
        } else {
            "Собрать микс".to_string()
        });
        self.submit.set_sensitive(left == 0 && !self.saving.get());
    }
}

impl Ui {
    pub(super) fn show_taste(self: &Rc<Self>, needed: bool) {
        if self.taste.widget.get_visible() == needed || self.taste.saving.get() {
            return;
        }
        self.taste.widget.set_visible(needed);
        if needed {
            self.load_taste_suggestions();
        }
    }

    fn load_taste_suggestions(self: &Rc<Self>) {
        let picker = &self.taste;
        if !picker.widget.get_visible() || picker.saving.get() {
            return;
        }
        let query = picker.query();
        let revision = picker.search_revision.get() + 1;
        picker.search_revision.set(revision);
        picker.suggestions.set_visible(false);
        picker.retry.set_visible(false);
        picker.message("Ищем исполнителей…", false);
        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.enrichment.run(move || {
            let result = api.query_with_timeout(
                "/api/taste/onboarding", &[("q", &query)], Duration::from_secs(20),
            );
            let _ = tx.send_blocking(Event::TasteSuggestions(revision, query, result));
        }) {
            picker.message("Поиск не запустился", true);
            picker.retry.set_visible(true);
        }
    }

    pub(super) fn taste_suggestions(self: &Rc<Self>, revision: u64, query: &str, result: Result<Value, String>) {
        let picker = &self.taste;
        if revision != picker.search_revision.get() || query != picker.query()
            || !picker.widget.get_visible() || picker.saving.get()
        {
            return;
        }
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                picker.message(&error, true);
                picker.retry.set_visible(true);
                return;
            }
        };
        picker.suggestions.remove_all();
        picker.buttons.borrow_mut().clear();
        let mut seen = HashSet::new();
        for artist in value["suggestions"].as_array().into_iter().flatten() {
            let reference = text(artist, "ref");
            let name = text(artist, "name");
            if !reference.starts_with("dz:") || name.is_empty() || !seen.insert(reference.clone()) {
                continue;
            }
            let tile = gtk::ToggleButton::new();
            tile.add_css_class("taste-artist");
            tile.set_widget_name(&format!("taste-artist-{reference}"));
            tile.set_tooltip_text(Some(&name));
            let content = vbox(6);
            let photo = gtk::Picture::new();
            photo.set_can_shrink(true);
            photo.set_content_fit(gtk::ContentFit::Cover);
            let photo_frame = cover_frame(&photo, 64);
            photo_frame.add_css_class("taste-photo");
            photo_frame.set_halign(gtk::Align::Center);
            content.append(&photo_frame);
            let title = label(&name, "track-title");
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            title.set_max_width_chars(12);
            title.set_halign(gtk::Align::Center);
            content.append(&title);
            tile.set_child(Some(&content));
            let cover = artist["picture_small_url"].as_str().filter(|url| !url.is_empty())
                .or_else(|| artist["picture_url"].as_str()).unwrap_or_default();
            self.load_cover(cover, &photo);
            picker.buttons.borrow_mut().push((reference.clone(), tile.clone()));
            let weak = Rc::downgrade(self);
            tile.connect_toggled(move |tile| {
                let Some(ui) = weak.upgrade() else { return };
                let picker = &ui.taste;
                if picker.syncing.get() {
                    return;
                }
                {
                    let mut picked = picker.picked.borrow_mut();
                    if !tile.is_active() {
                        picked.retain(|(selected, _)| *selected != reference);
                    } else if picked.len() < MAX_ARTISTS {
                        picked.push((reference.clone(), name.clone()));
                    } else {
                        picker.message("Можно выбрать не больше 5 исполнителей", false);
                    }
                }
                picker.sync_selection(&ui);
            });
            picker.suggestions.insert(&tile, -1);
        }
        let has_results = !picker.buttons.borrow().is_empty();
        picker.message(if has_results { "" } else { "Исполнители не найдены" }, false);
        picker.suggestions.set_visible(has_results);
        picker.sync_selection(self);
    }

    fn save_taste(self: &Rc<Self>) {
        let picker = &self.taste;
        let refs: Vec<_> = picker.picked.borrow().iter().map(|(reference, _)| reference.clone()).collect();
        if !(MIN_ARTISTS..=MAX_ARTISTS).contains(&refs.len()) || picker.saving.replace(true) {
            return;
        }
        picker.search.set_sensitive(false);
        picker.chosen.set_sensitive(false);
        picker.suggestions.set_sensitive(false);
        picker.retry.set_sensitive(false);
        picker.sync_selection(self);
        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.net.run(move || {
            let result = api.post("/api/taste/artists", json!({"artist_refs": refs}));
            let _ = tx.send_blocking(Event::TasteSaved(result));
        }) {
            self.taste_saved(Err("Запрос не отправлен. Повторите попытку".into()));
        }
    }

    pub(super) fn taste_saved(self: &Rc<Self>, result: Result<Value, String>) {
        let picker = &self.taste;
        picker.saving.set(false);
        picker.search.set_sensitive(true);
        picker.chosen.set_sensitive(true);
        picker.suggestions.set_sensitive(true);
        picker.retry.set_sensitive(true);
        match result {
            Ok(_) => {
                picker.mix_revision.set(picker.mix_revision.get() + 1);
                picker.wave_needs_artists.set(false);
                self.show_taste(false);
                picker.picked.borrow_mut().clear();
                if self.page.borrow().as_str() == "home" {
                    self.notice("Исполнители сохранены. Собираем ваш «Микс дня»", false);
                }
            }
            Err(error) => picker.message(&error, true),
        }
        picker.sync_selection(self);
    }
}

fn flow() -> gtk::FlowBox {
    gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(8)
        .row_spacing(8)
        .build()
}

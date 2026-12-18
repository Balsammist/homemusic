use super::*;
use std::io::Read;
use std::rc::Weak;

const SERVICE: &str = "/api/downloads/rutracker";

struct Panel {
    ui: Weak<Ui>,
    active: Cell<bool>,
    entry: gtk::SearchEntry,
    find: gtk::Button,
    options: gtk::Box,
    status: gtk::Label,
}

impl Ui {
    pub(super) fn open_rutracker(self: &Rc<Self>) {
        let reader = viewer::Reader::new(&self.window, "FLAC с RuTracker", (720, 540));
        let header = hbox(8);
        header.add_css_class("dialog-bar");
        let heading = label("FLAC с RuTracker", "section-title");
        heading.set_hexpand(true);
        header.append(&heading);
        reader.controls(&header);

        let body = vbox(12);
        body.append(&header);
        let search = hbox(8);
        search.set_margin_start(20);
        search.set_margin_end(20);
        let entry = gtk::SearchEntry::builder().hexpand(true)
            .placeholder_text("Трек или исполнитель — трек").build();
        entry.set_widget_name("rutracker-query");
        let find = button("Найти FLAC", Some("system-search-symbolic"), "primary");
        find.set_widget_name("rutracker-find");
        search.append(&entry);
        search.append(&find);
        body.append(&search);

        let status = label("", "subtle");
        status.set_margin_start(20);
        status.set_margin_end(20);
        status.set_widget_name("rutracker-status");
        status.set_wrap(true);
        body.append(&status);
        let options = vbox(8);
        options.set_margin_start(20);
        options.set_margin_end(20);
        options.set_margin_bottom(20);
        let scroll = gtk::ScrolledWindow::builder().vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never).child(&options).build();
        body.append(&scroll);

        let panel = Rc::new(Panel {
            ui: Rc::downgrade(self), active: Cell::new(true),
            entry: entry.clone(), find: find.clone(), options, status,
        });
        let weak = Rc::downgrade(&panel);
        entry.connect_activate(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.catalog();
            }
        });
        let weak = Rc::downgrade(&panel);
        find.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.catalog();
            }
        });
        reader.mount(&body, &entry, move || panel.active.set(false));
    }
}

impl Panel {
    fn clear(&self) {
        while let Some(row) = self.options.first_child() {
            self.options.remove(&row);
        }
    }

    fn set_busy(&self, busy: bool) {
        self.entry.set_sensitive(!busy);
        self.find.set_sensitive(!busy);
        self.options.set_sensitive(!busy);
    }

    fn request(
        self: &Rc<Self>, path: &'static str, body: Value, hint: &str,
        callback: impl FnOnce(Rc<Self>, Value) + 'static,
    ) {
        let Some(ui) = self.ui.upgrade() else { return };
        let api = ui.api.clone();
        let (send, receive) = async_channel::bounded(1);
        let endpoint = format!("{SERVICE}{path}");
        if !ui.net.run(move || {
            let result = api.post_with_status(&endpoint, body, Duration::from_secs(295))
                .map_err(|(_, message)| message);
            let _ = send.send_blocking(result);
        }) {
            self.status.set_text("Сеть занята. Повторите поиск позже.");
            return;
        }
        self.set_busy(true);
        self.status.set_text(hint);
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let reply = receive.recv().await;
            let Some(panel) = weak.upgrade().filter(|panel| panel.active.get()) else { return };
            panel.set_busy(false);
            match reply {
                Ok(Ok(value)) => callback(panel, value),
                Ok(Err(message)) => panel.status.set_text(&message),
                Err(_) => panel.status.set_text("Hub не вернул результат."),
            }
        });
    }

    fn catalog(self: &Rc<Self>) {
        let query = self.entry.text();
        if query.trim().is_empty() || !self.find.is_sensitive() {
            return;
        }
        self.clear();
        self.request("/catalog", json!({"query":query.as_str()}), "Ищем запись в каталогах…",
            |panel, value| {
                let Some(rows) = value.as_array().filter(|rows| !rows.is_empty()) else {
                    panel.status.set_text("Точное совпадение в каталоге не найдено.");
                    return;
                };
                if rows.len() == 1 {
                    panel.releases(rows[0].clone());
                } else {
                    panel.status.set_text("Выберите исполнителя, издание или версию.");
                    for row in rows {
                        let row = row.clone();
                        panel.option(&text(&row, "label"), {
                            let row = row.clone();
                            move |panel| panel.releases(row.clone())
                        });
                    }
                }
            });
    }

    fn option(self: &Rc<Self>, caption: &str, action: impl Fn(Rc<Self>) + 'static) {
        let choice = button("", None, "tonal");
        let text = label(caption, "");
        text.set_wrap(true);
        text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        choice.set_child(Some(&text));
        choice.set_halign(gtk::Align::Fill);
        let weak = Rc::downgrade(self);
        choice.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                action(panel);
            }
        });
        self.options.append(&choice);
    }

    fn releases(self: &Rc<Self>, recording: Value) {
        self.clear();
        self.request("/releases", json!({"selection":recording["selection"]}),
            "Ищем раздачи и читаем списки файлов…", |panel, value| {
                let Some(rows) = value.as_array().filter(|rows| !rows.is_empty()) else {
                    panel.status.set_text("Подходящий FLAC в раздачах не найден.");
                    return;
                };
                if rows.len() == 1 && rows[0]["auto"] == true {
                    panel.choose(rows[0].clone());
                } else {
                    panel.status.set_text("Выберите раздачу и файл FLAC.");
                    for row in rows {
                        let row = row.clone();
                        panel.option(&text(&row, "label"), {
                            let row = row.clone();
                            move |panel| panel.choose(row.clone())
                        });
                    }
                }
            });
    }

    fn choose(self: &Rc<Self>, candidate: Value) {
        self.clear();
        if candidate["cue_image"] == true {
            self.status.set_text(&text(&candidate, "label"));
            self.option("Загрузить весь образ и найти CUE автоматически", {
                let candidate = candidate.clone();
                move |panel| panel.submit(candidate.clone(), true, None)
            });
            self.option("Выбрать локальный CUE и загрузить весь образ", move |panel| {
                panel.choose_cue(candidate.clone());
            });
        } else {
            self.submit(candidate, false, None);
        }
    }

    fn choose_cue(self: &Rc<Self>, candidate: Value) {
        let Some(ui) = self.ui.upgrade() else { return };
        let dialog = gtk::FileDialog::builder().title("Выберите CUE").accept_label("Выбрать").build();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("CUE"));
        filter.add_pattern("*.cue");
        filter.add_pattern("*.CUE");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));
        let weak = Rc::downgrade(self);
        dialog.open(Some(&ui.window), gio::Cancellable::NONE, move |result| {
            let Some(panel) = weak.upgrade() else { return };
            if let Ok(file) = result {
                let cue = file.path().and_then(|path| {
                    let mut raw = Vec::new();
                    std::fs::File::open(path).ok()?.take(512 * 1024 + 1).read_to_end(&mut raw).ok()?;
                    if raw.len() > 512 * 1024 {
                        return None;
                    }
                    String::from_utf8(raw).ok()
                });
                if let Some(cue) = cue {
                    panel.submit(candidate.clone(), true, Some(cue));
                } else {
                    panel.status.set_text("Выберите локальный CUE в UTF-8 размером до 512 КиБ.");
                }
            }
        });
    }

    fn submit(self: &Rc<Self>, candidate: Value, image: bool, cue: Option<String>) {
        self.clear();
        self.request("", json!({"selection":candidate["selection"], "accept_image":image, "cue":cue}),
            "Добавляем файл в загрузки…", |panel, reply| {
                if let Some(id) = reply["item_id"].as_u64() {
                    panel.watch(id);
                } else {
                    panel.status.set_text("Hub не вернул номер загрузки.");
                }
            });
    }

    fn watch(self: &Rc<Self>, item: u64) {
        self.status.set_text("В очереди загрузок");
        self.set_busy(true);
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            loop {
                let Some(panel) = weak.upgrade().filter(|panel| panel.active.get()) else { return };
                let Some(ui) = panel.ui.upgrade() else { return };
                let api = ui.api.clone();
                let (send, receive) = async_channel::bounded(1);
                if ui.net.run(move || {
                    let _ = send.send_blocking(api.get_with_timeout(
                        &format!("/api/downloads/{item}"), Duration::from_secs(5)));
                }) {
                    if let Ok(Ok(reply)) = receive.recv().await {
                        if !panel.active.get() {
                            return;
                        }
                        let detail = super::downloads::description(&reply);
                        panel.status.set_text(&detail);
                        if matches!(reply["status"].as_str(), Some("done" | "failed" | "needs_review" | "cancelled")) {
                            panel.set_busy(false);
                            if let Some(warning) = reply["warnings"].as_array().and_then(|rows|
                                rows.iter().filter_map(Value::as_str).find(|line| line.starts_with("RuTracker"))) {
                                let note = label(warning, "subtle");
                                note.set_wrap(true);
                                panel.options.append(&note);
                            }
                            panel.option("Открыть задачу загрузки", move |panel| {
                                if let Some(ui) = panel.ui.upgrade() {
                                    ui.open_download(item);
                                }
                            });
                            return;
                        }
                    }
                }
                drop(panel);
                glib::timeout_future_seconds(1).await;
            }
        });
    }
}

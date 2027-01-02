use super::*;

pub(super) fn mix_title(group: &Value) -> &str {
    group["custom_title"].as_str().filter(|title| !title.trim().is_empty())
        .or(group["title"].as_str()).unwrap_or("Микс")
}

impl Ui {
    pub(super) fn refresh_playlist_index(self: &Rc<Self>) {
        if self.page.route().as_str() != "playlists" || self.page.loading() {
            return;
        }
        let cached = self.page.cached("playlists");
        if let Some(value) = cached {
            self.remember_list_anchor();
            self.receive_page(self.page.generation(), "playlists".into(), Ok((*value).clone()));
        }
    }

    pub(super) fn append_mix_items(&self, items: &mut Vec<Item>) {
        if let Some((_, cover)) = self.daily_playlist.borrow().as_ref() {
            items.push(Item::Card {
                title: "Микс дня".into(), sub: "Ежедневная подборка".into(),
                path: "mix".into(), cover: cover.clone(),
            });
        }
        let snapshot = self.personal_mixes();
        let groups = &snapshot["groups"];
        let mut seen = HashSet::new();
        for group in groups.as_array().into_iter().flatten() {
            let Some(id) = group["id"].as_str().filter(|id| !id.is_empty()) else { continue };
            let Some(track) = group["tracks"].as_array().and_then(|tracks| tracks.first()) else { continue };
            if !seen.insert(id) { continue; }
            let sub = match group["kind"].as_str() {
                Some("mood") => "Микс по настроению",
                Some("daily") => "Микс дня",
                Some("new_releases") => "Микс новинок",
                _ => "Персональный микс",
            };
            items.push(Item::Card {
                title: mix_title(group).into(), sub: sub.into(), path: format!("personal:{id}"),
                cover: api::tracks(&json!([track])).first().map(Track::cover).unwrap_or_default(),
            });
        }
        for mix in artist_mix::shelf(groups) {
            items.push(Item::Card {
                title: format!("Микс · {}", mix.name), sub: "Микс по исполнителю".into(),
                path: format!("{}{}", artist_mix::PREFIX, mix.reference), cover: mix.cover,
            });
        }
    }


    pub(super) fn playlist_menu(self: &Rc<Self>, path: String, name: String, anchor: &gtk::Widget) {
        let pop = gtk::Popover::new();
        pop.set_parent(anchor);
        pop.add_css_class("material-menu");
        pop.set_has_arrow(false);
        let actions = vbox(2);
        for (title, delete) in [("Переименовать", false), ("Удалить плейлист", true)]
        {
            let b = button(title, None, "menu-item");
            let u = self.clone();
            let path = path.clone();
            let name = name.clone();
            let menu = pop.clone();
            b.connect_clicked(move |_| {
                menu.popdown();
                u.edit_playlist(&path, &name, delete);
            });
            actions.append(&b);
        }
        pop.set_child(Some(&ripple::wrap(&actions)));
        pop.connect_closed(|p| p.unparent());
        pop.popup();
    }
    fn edit_playlist(self: &Rc<Self>, path: &str, name: &str, delete: bool) {
        let title = if delete { "Удалить плейлист" } else { "Переименовать плейлист" };
        let dialog = viewer::Reader::new(&self.window, title, (400, 220));
        let content = vbox(16);
        content.set_margin_top(20);
        content.set_margin_bottom(20);
        content.set_margin_start(20);
        content.set_margin_end(20);
        let entry = gtk::Entry::new();
        entry.set_text(name);
        if delete {
            let body = label(
                &format!("Удалить «{name}»? Музыкальные файлы останутся в библиотеке."),
                "",
            );
            body.set_wrap(true);
            content.append(&body);
        } else {
            content.append(&entry);
        }
        let actions = hbox(8);
        let cancel = button("Отмена", None, "flat");
        let d = dialog.clone();
        cancel.connect_clicked(move |_| d.close());
        actions.append(&cancel);
        let apply = button(
            if delete {
                "Удалить"
            } else {
                "Сохранить"
            },
            None,
            "primary",
        );
        actions.append(&apply);
        content.append(&actions);
        dialog.panel(&content, Some(if delete { cancel.upcast_ref() } else { entry.upcast_ref() }));
        let u = self.clone();
        let path = path.to_string();
        let d = dialog.clone();
        apply.connect_clicked(move |_| {
            let api = u.api.clone();
            let tx = u.tx.clone();
            let path = path.clone();
            let body = json!({"name":entry.text().trim()});
            u.net.run(move || {
                let result = api.mutate(if delete { "DELETE" } else { "PATCH" }, &path, body);
                let _ = tx.send_blocking(Event::PlaylistChanged(path, result, delete));
            });
            d.close();
        });
    }
    pub(super) fn reorder_playlist(self: &Rc<Self>, from: usize, to: usize) -> bool {
        let path = self.page.route().clone();
        let count = self.items.borrow().len();
        if !path.starts_with("/api/playlists/")
            || self.sort.selected() != 0 || !self.list_filter.text().trim().is_empty()
            || from >= count
            || to >= count
        {
            return false;
        }
        let mut order: Vec<_> = (0..count).collect();
        let index = order.remove(from);
        order.insert(to, index);
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.net.run(move || {
            let result = api.post(&format!("{path}/reorder"), json!({"indexes":order}));
            let _ = tx.send_blocking(Event::PlaylistChanged(path, result, false));
        });
        true
    }
    pub(super) fn move_to_playlist(self: &Rc<Self>, track: &Track, index: usize) {
        let source = self.page.route().clone();
        if !source.starts_with("/api/playlists/") || self.sort.selected() != 0 || !self.list_filter.text().trim().is_empty() {
            return;
        }
        self.playlist_picker(track, Some((source, index)));
    }
    pub(super) fn playlist_picker(self: &Rc<Self>, track: &Track, remove: Option<(String, usize)>) {
        let Some(song) = track.nd_song_id.clone() else {
            self.notice("Сначала скачайте трек в библиотеку", true);
            return;
        };
        let title = if remove.is_some() { "Переместить в плейлист" } else { "Добавить в плейлист" };
        let window = viewer::Reader::new(&self.window, title, (400, 360));
        let list = vbox(6);
        let scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .child(&list)
            .build();
        window.panel(&scroll, None);
        let (tx, rx) = async_channel::bounded(1);
        let api = self.api.clone();
        self.net.run(move || {
            let _ = tx.send_blocking(api.get("/api/playlists"));
        });
        let u = self.clone();
        let weak = Rc::downgrade(&window);
        glib::spawn_future_local(async move {
            if let Ok(Ok(v)) = rx.recv().await {
                for p in v.as_array().unwrap_or(&vec![]) {
                    let path = format!("/api/playlists/{}", text(p, "id"));
                    if remove.as_ref().is_some_and(|(s, _)| s == &path) {
                        continue;
                    }
                    let b = button(&text(p, "name"), None, "flat");
                    let api = u.api.clone();
                    let tx = u.tx.clone();
                    let song = song.clone();
                    let remove = remove.clone();
                    let u = u.clone();
                    let weak = weak.clone();
                    b.connect_clicked(move |_| {
                        let api = api.clone();
                        let tx = tx.clone();
                        let path = path.clone();
                        let song = song.clone();
                        let remove = remove.clone();
                        u.net.run(move || {
                            let result = api
                                .post(&format!("{path}/add"), json!({"song_ids":[song]}))
                                .and_then(|v| {
                                    if let Some((source, index)) = &remove {
                                        api.post(
                                            &format!("{source}/remove"),
                                            json!({"indexes":[index]}),
                                        )
                                    } else {
                                        Ok(v)
                                    }
                                });
                            if let Some((source, _)) = remove {
                                let _ =
                                    tx.send_blocking(Event::PlaylistChanged(source, result, false));
                            } else {
                                let _ = tx.send_blocking(Event::Notice(
                                    result,
                                    "Добавлено в плейлист".into(),
                                ));
                            }
                        });
                        if let Some(w) = weak.upgrade() {
                            w.close();
                        }
                    });
                    list.append(&b);
                }
            }
        });
    }
}

impl Ui {
    pub(super) fn receive_playlist_changed(
        self: &Rc<Self>,
        path: String,
        result: Result<Value, String>,
        deleted: bool,
    ) {
        match result {
            Err(e) => self.notice(&e, true),
            Ok(_) => {
                self.cache
                    .borrow_mut()
                    .retain(|(k, _)| k != &path && k != "playlists");
                self.load_sidebar();
                if *self.page.route() == path {
                    if deleted {
                        self.navigate("playlists", true)
                    } else {
                        self.navigate(&path, true)
                    }
                }
            }
        }
    }
}

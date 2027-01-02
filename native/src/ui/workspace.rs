use super::*;
impl Ui {
    pub(super) fn refresh_personal_mixes(self: &Rc<Self>) {
        let page = self.page.route();
        let Some(id) = page.strip_prefix("personal:") else { return };
        let mixes = self.personal_mixes.borrow();
        let Some(id) = mixes["groups"].as_array().and_then(|groups| groups.iter().find(|group| {
            group["id"] == id || id == "supermix" && group["kind"] == "supermix"
        })).and_then(|group| group["id"].as_str()) else { return };
        self.request_mix_refresh(Some(id));
    }

    fn request_mix_refresh(&self, series: Option<&str>) {
        let endpoint = match series {
            Some(id) => format!("/api/mixes/personal/{id}/refresh"),
            None => "/api/mixes/personal/refresh".to_owned(),
        };
        let all = series.is_none();
        self.personal_refresh.set_sensitive(false);
        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.net.run(move || {
            let result = api.post(&endpoint, json!({}));
            let message = if result.as_ref().is_ok_and(|value| value["queued"] == true) {
                if all { "Собираем все миксы" } else { "Собираем выбранный микс" }
            } else if all {
                "Миксы уже собираются или обновлялись за последние 15 минут"
            } else {
                "Микс уже собирается или недавно обновился"
            };
            let _ = tx.send_blocking(Event::Notice(result, message.into()));
            let _ = tx.send_blocking(Event::PersonalMixes(api.get("/api/mixes/personal")));
        }) {
            self.personal_refresh.set_sensitive(true);
            self.notice("Сеть занята. Попробуйте ещё раз.", false);
        }
    }

    pub(super) fn rename_personal_mix(self: &Rc<Self>) {
        let page = self.page.route().clone();
        let Some(id) = page.strip_prefix("personal:").filter(|id| *id != "supermix") else { return };
        let Some(title) = self.personal_mixes.borrow()["groups"].as_array()
            .and_then(|groups| groups.iter().find(|group| group["id"].as_str() == Some(id)))
            .and_then(|group| group["title"].as_str()).map(str::to_owned) else { return };
        let dialog = viewer::Reader::new(&self.window, "Название микса", (400, 180));
        let content = vbox(12);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);
        let entry = gtk::Entry::builder().text(title).max_length(256).build();
        entry.set_widget_name("personal-mix-name");
        content.append(&entry);
        let actions = hbox(8);
        for (caption, reset) in [("Сохранить", false), ("Сбросить имя", true)] {
            let button = button(caption, None, if reset { "tonal" } else { "primary" });
            let (owner, dialog, entry, path) = (Rc::downgrade(self), dialog.clone(), entry.clone(),
                                                format!("/api/mixes/personal/{id}"));
            button.connect_clicked(move |_| {
                let Some(ui) = owner.upgrade() else { return };
                let title = entry.text().trim().to_owned();
                if !reset && title.is_empty() {
                    return;
                }
                let (api, tx, path) = (ui.api.clone(), ui.tx.clone(), path.clone());
                if ui.net.run(move || {
                    let result = api.mutate("PATCH", &path, json!({"title":(!reset).then_some(title)}));
                    let ok = result.is_ok();
                    let _ = tx.send_blocking(Event::Notice(result, "Название обновлено".into()));
                    if ok {
                        let _ = tx.send_blocking(Event::PersonalMixes(api.get("/api/mixes/personal")));
                    }
                }) {
                    dialog.close();
                }
            });
            actions.append(&button);
        }
        content.append(&actions);
        dialog.panel(&content, Some(entry.upcast_ref()));
    }

    pub(super) fn history_step(self: &Rc<Self>, direction: isize) {
        if direction < 0 && viewer::close_inline() {
            return;
        }
        let target = self.history_index.get() as isize + direction;
        if target < 0 {
            return;
        }
        let key = self.history.borrow().get(target as usize).cloned();
        if let Some(key) = key {
            self.history_index.set(target as usize);
            self.history_move.set(direction);
            self.navigate(&key, false);
            self.history_move.set(0);
        }
    }
    pub(super) fn load_sidebar(self: &Rc<Self>) {
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.net.run(move || {
            let _ = tx.send_blocking(Event::Sidebar(api.get("/api/playlists")));
            let _ = tx.send_blocking(Event::PersonalMixes(api.get("/api/mixes/personal")));
        });
    }
    pub(super) fn fill_sidebar(self: &Rc<Self>, value: &Value) {
        while let Some(child) = self.sidebar_items.first_child() {
            self.sidebar_items.remove(&child);
        }
        self.sidebar_items
            .append(&label("Миксы", "small muted"));
        for (title, path) in [("Моя волна", "wave"), ("Микс дня", "mix")] {
            let b = button(
                title,
                Some("media-playlist-shuffle-symbolic"),
                "library-item",
            );
            b.set_widget_name(&format!("sidebar-{path}"));
            let row = hbox(8);
            row.append(&artwork::cover(
                if path == "mix" {
                    &self.mix_pictures
                } else {
                    &self.mix_pictures[..1]
                },
                if path == "mix" { 4 } else { 9 },
                32,
            ));
            row.append(&label(title, "mix-label"));
            b.set_child(Some(&row));
            let u = self.clone();
            b.connect_clicked(move |source| {
                if path == "wave" {
                    u.play_personal_wave()
                } else {
                    u.navigate_from_widget("mix", source)
                }
            });
            self.sidebar_items.append(&b);
        }
        if self.personal_sidebar.parent().is_some() {
            self.personal_sidebar.unparent();
        }
        self.sidebar_items.append(&self.personal_sidebar);
        self.sidebar_items
            .append(&label("Плейлисты", "small muted"));
        let likes = button(
            "Любимые треки",
            Some("emblem-favorite-symbolic"),
            "library-item",
        );
        let u = self.clone();
        likes.set_widget_name("sidebar-likes");
        likes.connect_clicked(move |source| u.navigate_from_widget("likes", source));
        self.sidebar_items.append(&likes);
        for p in value.as_array().unwrap_or(&vec![]) {
            let b = button(
                &text(p, "name"),
                Some("audio-x-generic-symbolic"),
                "library-item",
            );
            b.set_tooltip_text(Some(&text(p, "name")));
            let path = format!("/api/playlists/{}", text(p, "id"));
            let u = self.clone();
            let page_path = path.clone();
            b.connect_clicked(move |source| u.navigate_from_widget(&page_path, source));
            let gesture = gtk::GestureClick::new();
            gesture.set_button(3);
            let u = self.clone();
            let name = text(p, "name");
            gesture.connect_pressed(move |g, _, _, _| {
                if let Some(w) = g.widget() {
                    u.playlist_menu(path.clone(), name.clone(), &w);
                }
            });
            b.add_controller(gesture);
            self.sidebar_items.append(&b);
        }
    }
    pub(super) fn fill_personal_sidebar(self: &Rc<Self>) {
        while let Some(child) = self.personal_sidebar.first_child() {
            self.personal_sidebar.remove(&child);
        }
        if let Some(groups) = self.personal_mixes.borrow()["groups"].as_array() {
            for group in groups.iter().filter(|group| group["kind"] != "mood") {
                let row = hbox(8);
                let mut pictures = vec![];
                for t in api::tracks(&group["tracks"]).iter().take(4) {
                    let picture = gtk::Picture::new();
                    picture.set_size_request(32, 32);
                    self.load_cover(&t.cover(), &picture);
                    pictures.push(picture);
                }
                row.append(&artwork::cover(&pictures, 4, 32));
                let title = label(playlists::mix_title(group), "mix-label");
                title.set_ellipsize(gtk::pango::EllipsizeMode::End);
                title.set_max_width_chars(18);
                row.append(&title);
                let b = button("", None, "library-item");
                b.set_child(Some(&row));
                let path = format!("personal:{}", group["id"].as_str().unwrap_or(""));
                let u = self.clone();
                b.connect_clicked(move |source| u.navigate_from_widget(&path, source));
                self.personal_sidebar.append(&b);
            }
        }
    }
    pub(super) fn remember_home_collection(&self, path: &str, title: &str, caption: &str, cover: &str) {
        if title.trim().is_empty() {
            return;
        }
        let mut recent = self.home_recent.borrow_mut();
        let entry = json!({"path": path, "title": title, "artist": caption, "cover_url": cover});
        if recent.first() == Some(&entry) {
            return;
        }
        recent.retain(|entry| entry["path"] != path);
        recent.insert(0, entry);
        recent.truncate(4);
        self.save_preferences(&[("home_played_collections", json!(*recent))], &[]);
    }

    pub(super) fn fill_home(self: &Rc<Self>) {
        let shelves = HomeShelves {
            recent: self.home_recent.borrow().clone(),
            groups: self.personal_mixes.borrow()["groups"].clone(),
            building: self.personal_mixes.borrow()["building"] == true,
            show_mixes: settings::pref_bool("home_show_mixes", true),
        };
        if self.rendered_shelves.borrow().as_ref() == Some(&shelves) {
            return;
        }
        if self.shelves.first_child().is_some() && self.navigation_stage.dismissing() {
            let ui = Rc::downgrade(self);
            self.navigation_stage.after_transition(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.fill_home();
                }
            });
            return;
        }
        let only_recent_changed = self.rendered_shelves.borrow().as_ref().is_some_and(|previous| {
            previous.groups == shelves.groups && previous.building == shelves.building
                && previous.show_mixes == shelves.show_mixes
        });
        if only_recent_changed
            && let Some(grid) = self.shelves.first_child().and_then(|row| row.last_child())
                .and_downcast::<gtk::Grid>()
        {
            self.fill_home_recent(&grid, &shelves.recent);
            self.rendered_shelves.replace(Some(shelves));
            return;
        }
        while let Some(child) = self.shelves.first_child() {
            self.shelves.remove(&child);
        }
        let wave = gtk::Overlay::new();
        wave.set_widget_name("home-wave");
        wave.add_css_class("home-wave-card");
        wave.set_overflow(gtk::Overflow::Hidden);
        let art = self.home_wave.get_or_init(home_art::Wave::new);
        if let Some(previous) = art.widget.parent().and_downcast::<gtk::Overlay>() {
            previous.set_child(None::<&gtk::Widget>);
        }
        wave.set_child(Some(&art.widget));
        let content = vbox(3);
        content.set_halign(gtk::Align::Start);
        content.set_valign(gtk::Align::Center);
        content.add_css_class("home-wave-content");
        content.append(&label("Моя волна", "home-wave-title"));
        let caption = label(&self.wave_tuning.selected().caption(), "home-wave-caption muted");
        caption.set_widget_name("home-wave-caption");
        caption.set_max_width_chars(22);
        caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
        content.append(&caption);
        self.wave_tuning.caption.replace(caption.downgrade());
        let actions = hbox(8);
        actions.add_css_class("home-wave-actions");
        let play = home_play("Моя волна", "home-wave-play");
        play.add_css_class("home-wave-play");
        self.wave_tuning.bind_play(&play);
        actions.append(&play);
        actions.append(&wave_presets::trigger(self));
        content.append(&actions);
        wave.add_overlay(&content);
        self.taste.widget.bind_property("visible", &wave, "visible")
            .invert_boolean().sync_create().build();
        let ui = Rc::downgrade(self);
        play.connect_clicked(move |_| {
            if let Some(ui) = ui.upgrade() {
                ui.play_personal_wave();
            }
        });

        let recent = gtk::Grid::builder().column_homogeneous(true).row_homogeneous(true)
            .column_spacing(8).row_spacing(8).build();
        recent.set_widget_name("home-recent-grid");
        self.fill_home_recent(&recent, &shelves.recent);
        self.shelves.append(&home_art::opening(&wave, &recent));

        if shelves.show_mixes {
            let shelf = vbox(12);
            shelf.add_css_class("home-shelf");
            let header = hbox(8);
            let title = label("Мои миксы дня", "home-shelf-title");
            title.set_hexpand(true);
            title.set_xalign(0.);
            header.append(&title);
            let refresh = button(if shelves.building { "Собираем…" } else { "Обновить все" },
                                 Some("view-refresh-symbolic"), "tonal");
            refresh.set_widget_name("home-mixes-refresh");
            refresh.set_tooltip_text(Some("Пересобрать дневные миксы, супермикс и подборки по настроению"));
            self.personal_refresh.bind_property("sensitive", &refresh, "sensitive").sync_create().build();
            let owner = Rc::downgrade(self);
            refresh.connect_clicked(move |_| {
                if let Some(ui) = owner.upgrade() {
                    ui.request_mix_refresh(None);
                }
            });
            header.append(&refresh);
            shelf.append(&header);
            let row = hbox(12);
            row.set_widget_name("home-mix-grid");
            let mut groups: Vec<_> = shelves.groups.as_array().into_iter().flatten()
                .filter(|group| !matches!(group["kind"].as_str(), Some("mood" | "new_releases"))).collect();
            groups.sort_by_key(|group| {
                if group["id"] == "supermix" || group["kind"] == "supermix" {
                    0
                } else {
                    group["series_number"].as_u64().unwrap_or(7)
                }
            });
            let daily = groups.iter().filter(|group| group["id"] != "supermix" && group["kind"] != "supermix").count();
            for (index, group) in groups.into_iter().enumerate() {
                row.append(&self.home_mix_card(group, index, false));
            }
            shelf.append(&home_shelf_scroll(&row));
            if daily < 6 {
                let caption = if shelves.building {
                    "Собираем миксы дня".into()
                } else if daily == 0 {
                    "Пока нет достаточно музыки для миксов дня".into()
                } else {
                    format!("Подобрано {daily} из 6 миксов")
                };
                shelf.append(&label(&caption, "muted"));
            }
            self.shelves.append(&shelf);
        }

        let shelf = vbox(12);
        shelf.add_css_class("home-shelf");
        shelf.append(&label("По настроению", "home-shelf-title"));
        let moods = hbox(10);
        moods.set_widget_name("home-mood-grid");
        moods.set_valign(gtk::Align::Start);
        for (index, group) in shelves.groups.as_array().into_iter().flatten()
            .filter(|group| group["kind"] == "mood").enumerate()
        {
            moods.append(&self.home_mix_card(group, index, true));
        }
        if moods.first_child().is_some() {
            let scroll = home_shelf_scroll(&moods);
            scroll.set_widget_name("home-mood-scroll");
            // The adjustment measures the viewport after both side panels and margins.
            // Use weak references: the row lives inside this scroller.
            let row = moods.downgrade();
            scroll.hadjustment().connect_page_size_notify(move |adjustment| {
                let row = row.clone();
                let adjustment = adjustment.clone();
                glib::idle_add_local_once(move || {
                    let Some(row) = row.upgrade() else { return };
                    let viewport = adjustment.page_size() as i32;
                    // Leave half of the next card visible, including on narrow layouts.
                    let gap = row.spacing();
                    let minimum = 192;
                    let preview = minimum * 2 / 5;
                    let full = ((viewport - preview) / (minimum + gap)).clamp(1, 3);
                    let width = ((viewport - full * gap) * 2 / (2 * full + 1)).max(minimum);
                    let mut child = row.first_child();
                    while let Some(card) = child {
                        if card.width_request() != width {
                            card.set_width_request(width);
                        }
                        child = card.next_sibling();
                    }
                });
            });
            scroll.set_height_request(110);
            scroll.set_overlay_scrolling(false);
            scroll.hscrollbar().set_widget_name("home-mood-scrollbar");
            shelf.append(&scroll);
        } else {
            shelf.append(&label(if shelves.building { "Собираем миксы по настроению" }
                else { "Пока нет достаточно музыки для миксов по настроению" }, "muted"));
        }
        self.shelves.append(&shelf);
        self.fill_artist_mix_shelf(&shelves.groups);
        self.update_play_control();
        self.show_timeline();
        self.rendered_shelves.replace(Some(shelves));
    }

    fn fill_home_recent(self: &Rc<Self>, grid: &gtk::Grid, recent: &[Value]) {
        while let Some(child) = grid.first_child() {
            grid.remove(&child);
        }
        for index in 0..4 {
            let card = if let Some(row) = recent.get(index) {
                self.recent_card(&text(row, "title"), &text(row, "artist"),
                    &text(row, "path"), &text(row, "cover_url"))
            } else {
                let slot = hbox(0);
                slot.add_css_class("home-empty-slot");
                slot.upcast()
            };
            grid.attach(&card, index as i32 % 2, index as i32 / 2, 1, 1);
        }
    }

    fn fill_artist_mix_shelf(self: &Rc<Self>, groups: &Value) {
        let mixes = artist_mix::shelf(groups);
        if mixes.is_empty() { return; }
        let shelf = vbox(12);
        shelf.add_css_class("home-shelf");
        shelf.append(&label("По артистам", "home-shelf-title"));
        let row = hbox(12);
        row.set_widget_name("home-artist-mix-row");
        for mix in mixes {
            let route = format!("{}{}", artist_mix::PREFIX, mix.reference);
            let title = format!("Микс · {}", mix.name);
            let collection = collection_playback::Collection::new(
                &route, &title, "По артистам", &mix.cover,
            );
            let art = gtk::Picture::new();
            art.set_content_fit(gtk::ContentFit::Cover);
            art.set_size_request(144, 144);
            self.load_cover(&mix.cover, &art);
            let artwork = cover_frame(&art, 144);
            artwork.set_widget_name("home-artist-mix-cover");
            artwork.set_halign(gtk::Align::Center);
            artwork.add_css_class("home-artist-cover");
            let content = vbox(8);
            content.append(&artwork);
            content.append(&home_card_text(&mix.name, ""));
            let open = button("", None, "home-card-open");
            open.set_widget_name("home-artist-mix-open");
            open.set_child(Some(&content));
            set_action_label(&open, &title);
            let card = gtk::Overlay::new();
            card.set_hexpand(false);
            card.add_css_class("home-artist-mix-card");
            card.set_child(Some(&open));
            let play = home_play(&title, "home-artist-mix-play");
            play.set_valign(gtk::Align::Start);
            play.set_margin_top(102);
            reveal_home_play(&card, &play);
            self.register_collection_control(&play, &collection);
            let ui = Rc::downgrade(self);
            open.connect_clicked(move |source| {
                if let Some(ui) = ui.upgrade() { ui.navigate_from_widget(&route, source); }
            });
            let ui = Rc::downgrade(self);
            play.connect_clicked(move |_| {
                if let Some(ui) = ui.upgrade() { ui.request_collection(collection.clone()); }
            });
            row.append(&card);
        }
        shelf.append(&home_shelf_scroll(&row));
        self.shelves.append(&shelf);
    }

    fn home_mix_card(self: &Rc<Self>, group: &Value, index: usize, mood: bool) -> gtk::Overlay {
        let path = format!("personal:{}", text(group, "id"));
        let heading = playlists::mix_title(group);
        let caption = group["description"].as_str().unwrap_or("");
        let tracks = api::tracks(&group["tracks"]);
        let urls = home_art::preview_urls(&tracks);
        let cover = urls.first().cloned().unwrap_or_default();
        let card = gtk::Overlay::new();
        card.add_css_class(if mood { "home-mood-card" } else { "home-square-mix" });
        if mood {
            card.set_overflow(gtk::Overflow::Hidden);
        }
        card.set_hexpand(false);
        let open = button("", None, "home-card-open");
        open.set_widget_name(if mood { "home-mood-open" } else { "home-collection-open" });
        open.set_tooltip_text(Some(heading));
        let text = home_card_text(heading, caption);
        if mood {
            let content = gtk::Overlay::new();
            content.set_child(Some(&home_art::mood(self, index, &urls)));
            text.set_valign(gtk::Align::End);
            text.add_css_class("home-mood-copy");
            content.add_overlay(&text);
            open.set_child(Some(&content));
        } else {
            let tile = gtk::Overlay::new();
            let content = vbox(0);
            let art = home_art::mix(self, index, &urls, 144);
            art.set_halign(gtk::Align::Center);
            content.append(&art);
            let caption_space = vbox(0);
            caption_space.set_height_request(61);
            content.append(&caption_space);
            tile.set_child(Some(&content));
            text.set_valign(gtk::Align::End);
            text.add_css_class("home-square-copy");
            if let Some(subtitle) = text.last_child().and_downcast::<gtk::Label>() {
                subtitle.set_wrap(true);
                subtitle.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                subtitle.set_lines(2);
                subtitle.set_height_request(31);
                subtitle.set_visible(true);
                subtitle.set_yalign(0.);
            }
            tile.add_overlay(&text);
            open.set_child(Some(&tile));
        }
        card.set_child(Some(&open));
        let play = home_play(heading, "home-collection-play");
        if mood {
            play.set_widget_name("home-mood-play");
            play.set_valign(gtk::Align::End);
            play.set_margin_bottom(9);
        } else {
            play.set_valign(gtk::Align::Start);
            play.set_margin_top(92);
        }
        reveal_home_play(&card, &play);
        let collection = collection_playback::Collection::new(&path, heading, caption, &cover);
        self.register_collection_control(&play, &collection);
        let ui = Rc::downgrade(self);
        open.connect_clicked(move |source| {
            if let Some(ui) = ui.upgrade() { ui.navigate_from_widget(&path, source); }
        });
        let ui = Rc::downgrade(self);
        play.connect_clicked(move |_| {
            if let Some(ui) = ui.upgrade() {
                ui.request_collection(collection.clone());
            }
        });
        card
    }

    fn recent_card(
        self: &Rc<Self>, title: &str, artist: &str, path: &str, cover: &str,
    ) -> gtk::Widget {
        let row = gtk::Overlay::new();
        row.add_css_class("home-recent-card");
        let open = button("", None, "home-card-open");
        if path == "likes" { open.set_widget_name("home-likes"); }
        open.set_hexpand(true);
        open.set_tooltip_text(Some(title));
        let content = hbox(10);
        if cover.is_empty() {
            if path == "likes" {
                let icon = symbol("emblem-favorite-symbolic");
                icon.set_size_request(56, 56);
                content.append(&icon);
            } else {
                let shape = match path { "mix" => 1, "downloads" => 3, _ => 2 };
                content.append(&home_shape(shape, 56));
            }
        } else {
            let image = gtk::Picture::new();
            image.set_content_fit(gtk::ContentFit::Cover);
            self.load_cover(cover, &image);
            content.append(&cover_frame(&image, 56));
        }
        content.append(&home_card_text(title, artist));
        open.set_child(Some(&content));
        row.set_child(Some(&open));
        let play = home_play(title, if path == "likes" { "home-likes-play" } else { "home-recent-play" });
        reveal_home_play(&row, &play);
        let collection = collection_playback::Collection::new(path, title, artist, cover);
        self.register_collection_control(&play, &collection);
        let ui = Rc::downgrade(self);
        let route = path.to_owned();
        open.connect_clicked(move |source| {
            if let Some(ui) = ui.upgrade() { ui.navigate_from_widget(&route, source); }
        });
        let ui = Rc::downgrade(self);
        play.connect_clicked(move |_| {
            if let Some(ui) = ui.upgrade() { ui.request_collection(collection.clone()); }
        });
        row.upcast()
    }

    pub(super) fn shuffle_queue(self: &Rc<Self>) {
        let start = (self.index.get() + 1).max(self.user_queue_end.get() + 1);
        let mut queue = self.queue.borrow_mut();
        let len = queue.len();
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos() as usize;
        for i in (start..len).rev() {
            let j = start + seed.wrapping_mul(i + 13) % (i - start + 1);
            queue.swap(i, j);
        }
        drop(queue);
        if self.page.route().as_str() == "queue" {
            self.show_queue();
        }
    }
    pub(super) fn create_playlist(self: &Rc<Self>) {
        let dialog = viewer::Reader::new(&self.window, "Новый плейлист", (360, 220));
        let content = vbox(16);
        content.set_margin_top(20);
        content.set_margin_bottom(20);
        content.set_margin_start(20);
        content.set_margin_end(20);
        let entry = gtk::Entry::builder()
            .placeholder_text("Название плейлиста")
            .build();
        content.append(&entry);
        let create = button("Создать", None, "primary");
        content.append(&create);
        dialog.panel(&content, Some(entry.upcast_ref()));
        let u = self.clone();
        let d = dialog.clone();
        create.connect_clicked(move |_| {
            if !entry.text().trim().is_empty() {
                let api = u.api.clone();
                let tx = u.tx.clone();
                let name = entry.text().to_string();
                u.net.run(move || {
                    let result = api.post("/api/playlists", json!({"name":name}));
                    let _ = tx.send_blocking(Event::Notice(result, "Плейлист создан".into()));
                    let _ = tx.send_blocking(Event::Sidebar(api.get("/api/playlists")));
                });
                d.close();
            }
        });
    }
    pub(super) fn context_menu(
        self: &Rc<Self>,
        item: &gtk::ListItem,
        anchor: &gtk::Widget,
        x: f64,
        y: f64,
    ) {
        let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let data = obj.borrow::<Item>().clone();
        self.context_item_origin(data, item.position() as usize, anchor, x, y, true);
    }
    pub(super) fn context_item(
        self: &Rc<Self>,
        data: Item,
        position: usize,
        anchor: &gtk::Widget,
        x: f64,
        y: f64,
    ) {
        self.context_item_origin(data, position, anchor, x, y, false);
    }
    fn context_item_origin(
        self: &Rc<Self>,
        data: Item,
        position: usize,
        anchor: &gtk::Widget,
        x: f64,
        y: f64,
        allow_playlist: bool,
    ) {
        let pop = gtk::Popover::new();
        pop.add_css_class("material-menu");
        pop.set_has_arrow(false);
        anchor.add_css_class("context-open");
        let weak_anchor = anchor.downgrade();
        pop.connect_closed(move |_| {
            if let Some(anchor) = weak_anchor.upgrade() {
                anchor.remove_css_class("context-open");
            }
        });
        pop.set_parent(anchor);
        pop.set_position(gtk::PositionType::Right);
        pop.set_halign(gtk::Align::Start);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32 + 6, y as i32 + 8, 1, 1)));
        let actions = vbox(0);
        actions.set_width_request(260);
        let menu_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_height(true)
            .max_content_height((self.window.height() - 64).clamp(200, 600))
            .child(&actions)
            .build();
        pop.set_child(Some(&ripple::wrap(&menu_scroll)));
        if let Item::Track(t) = data {
            let header = label(&format!("{} · {}", t.title, t.artist), "menu-heading");
            header.set_ellipsize(gtk::pango::EllipsizeMode::End);
            header.set_max_width_chars(30);
            actions.append(&header);
            for (title, action) in [
                ("Волна по треку", 12),
                ("Следующей", 0),
                ("В конец очереди", 1),
                ("Добавить в плейлист", 2),
                ("Открыть альбом", 3),
                ("Открыть исполнителя", 4),
                (
                    if t.liked {
                        "Убрать из любимого"
                    } else {
                        "Добавить в любимое"
                    },
                    5,
                ),
                ("Скачать", 6),
                ("Скачать метаданные", 15),
                ("Текст песни", 7),
                ("Убрать из плейлиста", 11),
                ("Переместить в плейлист", 14),
            ] {
                if (8..=10).contains(&action) && self.page.route().as_str() != "queue" {
                    continue;
                }
                if (action == 11 || action == 14) && !allow_playlist {
                    continue;
                }
                if (action == 11 || action == 14)
                    && (!self.page.route().starts_with("/api/playlists/")
                        || self.sort.selected() != 0 || !self.list_filter.text().trim().is_empty())
                {
                    continue;
                }
                if action == 3 {
                    actions.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                }
                let b = gtk::Button::new();
                b.add_css_class("menu-item");
                if action == 12 { b.set_widget_name("track-menu-wave"); }
                if action == 6 { b.set_widget_name("track-menu-download"); }
                if action == 15 { b.set_widget_name("download-track-metadata"); }
                let row = hbox(12);
                let icon = match action {
                    0 | 1 => "view-list-symbolic",
                    2 => "list-add-symbolic",
                    3 => "media-optical-symbolic",
                    4 => "avatar-default-symbolic",
                    5 => "emblem-favorite-symbolic",
                    6 | 15 => "folder-download-symbolic",
                    7 => "lyrics-text-symbolic",
                    12 => "media-playlist-shuffle-symbolic",
                    13 => "audio-volume-high-symbolic",
                    _ => "view-list-symbolic",
                };
                row.append(&icon_widget(icon));
                row.append(&label(title, ""));
                b.set_child(Some(&row));
                let u = self.clone();
                let track = t.clone();
                let menu = pop.clone();
                let origin = anchor.downgrade();

                b.connect_clicked(move |_| {
                    if matches!(action, 3 | 4) && let Some(origin) = origin.upgrade() {
                        u.capture_navigation_source(&origin);
                    }
                    menu.popdown();
                    match action {
                        0 | 1 => {
                            u.enqueue(track.clone(), action == 0);
                        }
                        2 => u.add_to_playlist(&track),
                        3 => u.open_album(&track),
                        4 => u.open_artist(&track),
                        5 => u.favorite(&track, !track.liked),
                        6 => u.download(&track),
                        15 => u.download_metadata(track.clone()),
                        7 => u.open_details(track.clone()),
                        8 => {
                            if position < u.queue.borrow().len() {
                                u.queue.borrow_mut().remove(position);
                                if position < u.index.get() {
                                    u.index.set(u.index.get() - 1);
                                }
                                u.show_queue();
                            }
                        }
                        12 => u.wave_from(Some(&track), false),
                        13 => u.source_dialog(&track),
                        14 => u.move_to_playlist(&track, position),
                        9 | 10 => {
                            let target = if action == 9 {
                                position.saturating_sub(1)
                            } else {
                                position + 1
                            };
                            if target < u.queue.borrow().len() {
                                u.queue.borrow_mut().swap(position, target);
                                if u.index.get() == position {
                                    u.index.set(target)
                                } else if u.index.get() == target {
                                    u.index.set(position)
                                }
                                u.show_queue();
                            }
                        }
                        11 => {
                            let path = format!("{}/remove", u.page.route());
                            let api = u.api.clone();
                            let tx = u.tx.clone();
                            u.net.run(move || {
                                let _ = tx.send_blocking(Event::Notice(
                                    api.post(&path, json!({"indexes":[position]})),
                                    "Удалено из плейлиста · обновите список".into(),
                                ));
                            });
                        }
                        _ => (),
                    }
                });
                if action == 1 {
                    let cursor_gap = vbox(0);
                    cursor_gap.set_height_request(16);
                    cursor_gap.set_can_target(false);
                    actions.append(&cursor_gap);
                }
                actions.append(&b);
            }
        } else if let Item::Card {
            path, title, sub, cover
        } = data
        {
            if !cover.is_empty() {
                let b = button("Рассмотреть обложку", Some("zoom-in-symbolic"), "menu-item");
                let u = Rc::downgrade(self);
                let name = title.clone();
                let menu = pop.clone();
                b.connect_clicked(move |_| {
                    menu.popdown();
                    if let Some(u) = u.upgrade() {
                        cover_viewer::show(&u, &name, &cover, None);
                    }
                });
                actions.append(&b);
            }
            if Ui::is_album(&path) {
                let download = button("Скачать релиз", Some("folder-download-symbolic"), "menu-item");
                let u = Rc::downgrade(self);
                let title = title.clone();
                let path = path.clone();
                let menu = pop.clone();
                download.connect_clicked(move |_| {
                    menu.popdown();
                    if let Some(u) = u.upgrade() { u.download_release(&title, vec![path.clone()]); }
                });
                actions.append(&download);
            }
            if path.contains("/album") {
                let b = button("Об альбоме", Some("text-x-generic-symbolic"), "menu-item");
                let u = self.clone();
                b.connect_clicked(move |_| {
                    details::show_album(&u.window, u.api.clone(), title.clone(), sub.clone())
                });
                actions.append(&b);
            }
            if let Some(batch) = path.strip_prefix("download-batch:").and_then(|id| id.parse().ok()) {
                for (caption, action) in [("Повторить сбои группы", "retry"), ("Отменить активные задачи", "cancel")] {
                    let button = button(caption, None, "menu-item");
                    button.set_widget_name(&format!("download-batch-{action}-action"));
                    let ui = Rc::downgrade(self);
                    let menu = pop.clone();
                    button.connect_clicked(move |_| {
                        menu.popdown();
                        if let Some(ui) = ui.upgrade() { ui.batch_download_action(batch, action); }
                    });
                    actions.append(&button);
                }
            }
            let b = button("Открыть", None, "flat");
            let u = self.clone();
            let menu = pop.clone();
            b.connect_clicked(move |_| {
                menu.popdown();
                if let Some(id) = path.strip_prefix("download:").or_else(|| path.strip_prefix("download-track:"))
                    .and_then(|id| id.parse().ok()) {
                    u.open_download(id);
                } else if !path.is_empty() && !path.starts_with("download-batch:") {
                    u.navigate(&path, false);
                }
            });
            actions.append(&b);
        }
        pop.connect_closed(|p| p.unparent());
        pop.popup();
        let (_, height, _, _) = pop.measure(gtk::Orientation::Vertical, -1);
        let header_height = actions
            .first_child()
            .map(|w| w.measure(gtk::Orientation::Vertical, 260).1)
            .unwrap_or(32);
        let action_height = actions
            .first_child()
            .and_then(|w| w.next_sibling())
            .map(|w| w.measure(gtk::Orientation::Vertical, 260).1)
            .unwrap_or(36);
        // Right-side popovers center vertically on their anchor. Place the
        // pointer in the gap following "Play next", before "Add to queue".
        // Eight logical pixels each for the contents inset and popup surface
        // margin. Child natural sizes exclude both; include them in the gap.
        // Center the pointer within the explicit 16px non-action gap.
        pop.set_offset(8, height / 2 - header_height - 2 * action_height - 32);
    }
    pub(super) fn add_to_playlist(self: &Rc<Self>, track: &Track) {
        self.playlist_picker(track, None);
    }
}


fn home_shelf_scroll(row: &gtk::Box) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never).overlay_scrolling(true)
        .child(row).build()
}

fn home_card_text(title: &str, caption: &str) -> gtk::Box {
    let text = vbox(4);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let name = label(title, "home-item-title");
    name.set_max_width_chars(16);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&name);
    let subtitle = label(caption, "home-item-caption muted");
    subtitle.set_max_width_chars(18);
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
    subtitle.set_visible(!caption.is_empty());
    text.append(&subtitle);
    text
}

fn home_play(title: &str, name: &str) -> gtk::Button {
    let play = icon_button("media-playback-start-symbolic", &format!("Слушать «{title}»"), "primary home-card-play");
    play.set_widget_name(name);
    play.set_valign(gtk::Align::Center);
    play
}

fn reveal_home_play(card: &gtk::Overlay, play: &gtk::Button) {
    play.set_halign(gtk::Align::End);
    play.set_margin_end(9);
    play.set_opacity(0.);
    play.set_can_target(false);
    card.add_overlay(play);
    let motion = gtk::EventControllerMotion::new();
    let focus = gtk::EventControllerFocus::new();
    let update = {
        let (play, motion, focus) = (play.downgrade(), motion.downgrade(), focus.downgrade());
        Rc::new(move || {
            if let Some(play) = play.upgrade() {
                let shown = play.has_css_class("collection-playing")
                    || motion.upgrade().is_some_and(|motion| motion.contains_pointer())
                    || focus.upgrade().is_some_and(|focus| focus.contains_focus());
                play.set_opacity(if shown { 1. } else { 0. });
                play.set_can_target(shown);
            }
        })
    };
    let pointer = update.clone();
    motion.connect_contains_pointer_notify(move |_| pointer());
    let keyboard = update.clone();
    focus.connect_contains_focus_notify(move |_| keyboard());
    play.connect_css_classes_notify(move |_| update());
    card.add_controller(motion);
    card.add_controller(focus);
}

fn home_shape(style: usize, size: i32) -> gtk::DrawingArea {
    let shape = gtk::DrawingArea::new();
    shape.set_content_width(size);
    shape.set_content_height(size);
    shape.set_can_target(false);
    shape.add_css_class("home-shape");
    shape.set_draw_func(move |widget, cr, width, height| {
        let size = f64::from(width.min(height));
        let radius = size * 0.46;
        let color = widget.color();
        cr.translate(f64::from(width) / 2., f64::from(height) / 2.);
        cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), 0.62);
        let lobes = [4, 6, 3, 5, 8][style % 5] as f64;
        for i in 0..=96 {
            let angle = std::f64::consts::TAU * f64::from(i) / 96.;
            let scallop = radius * (0.85 + 0.15 * (angle * lobes).cos());
            let (x, y) = (angle.cos() * scallop, angle.sin() * scallop);
            if i == 0 { cr.move_to(x, y); } else { cr.line_to(x, y); }
        }
        cr.close_path();
        let _ = cr.fill();
    });
    shape
}

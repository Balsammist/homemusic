use super::*;

impl Ui {
    pub(super) fn load_more(self: &Rc<Self>) {
        let Some(offset) = self.more_offset.get() else {
            return;
        };
        let page = self.page.route().clone();
        let Some(query) = page.strip_prefix("search:") else {
            return;
        };
        let query = query.to_string();
        let generation = self.page.generation();
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.more_button.set_sensitive(false);
        self.net.run(move || {
            let result = api.query(
                "/api/search/tracks",
                &[("q", &query), ("offset", &offset.to_string())],
            );
            let _ = tx.send_blocking(Event::More(generation, result));
        });
    }

    pub(super) fn load_collection(self: &Rc<Self>, route: &'static str, refresh: bool) {
        let Some(revision) = self.page.fetch(route, refresh, Instant::now()) else {
            return;
        };
        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.navigation.run(move || {
            let path = if route == "likes" {
                "/api/nd/liked"
            } else {
                "/api/downloads?status=done&limit=500"
            };
            let result = api
                .get_with_timeout(path, Duration::from_secs(40))
                .map(|value| collection_disk::snapshot(route, value));
            let _ = tx.send_blocking(Event::CollectionCache(route, revision, result));
        }) && self
            .page
            .on_collection(route, revision, None, Instant::now())
            .is_some_and(|action| action.display != CollectionDisplay::Skip)
        {
            self.set_page_loading(false);
            self.render_items();
            self.notice("Список занят. Повторите попытку.", true);
        }
    }

    pub(super) fn restore_collections(&self) {
        for route in ["likes", "downloads"] {
            if let Some(value) = collection_disk::path(&self.api, route)
                .and_then(|path| collection_disk::load(&path))
            {
                self.page.restore(route, value);
            }
        }
    }

    pub(super) fn open_cached_collection(self: &Rc<Self>, route: &'static str, refresh: bool) {
        let cached = self.page.cached(route);
        if let Some(value) = cached {
            let generation = self.page.generation();
            let ui = Rc::downgrade(self);
            self.navigation_stage.after_paint(move || {
                if let Some(ui) = ui.upgrade()
                    && ui.page.awaiting(generation)
                {
                    ui.receive_page(generation, route.to_owned(), Ok((*value).clone()));
                }
            });
        } else {
            self.subtitle.set_text("");
            self.notice("Загружаем…", false);
        }
        self.load_collection(route, refresh);
    }

    pub(super) fn invalidate_collection(&self, route: &'static str) {
        self.page.invalidate(route);
    }

    pub(super) fn remember_page(&self, route: &str, value: &Value) {
        let mut cache = self.cache.borrow_mut();
        cache.retain(|(key, _)| key != route);
        cache.push_back((route.into(), value.clone()));
        while cache.len() > 6 {
            cache.pop_front();
        }
    }

    pub(super) fn render_cached_page(
        self: &Rc<Self>,
        generation: Generation,
        route: String,
        value: Value,
    ) {
        if !self.page.loading() || self.page.route().as_str() != route {
            self.receive_page(generation, route, Ok(value));
            return;
        }
        let u = Rc::downgrade(self);
        self.navigation_stage.after_paint(move || {
            if let Some(u) = u.upgrade()
                && u.page.awaiting(generation)
            {
                u.receive_page(generation, route, Ok(value));
            }
        });
    }

    pub(super) fn receive_collection_cache(
        self: &Rc<Self>,
        route: &'static str,
        revision: Revision,
        result: Result<Value, String>,
    ) {
        let Some(action) =
            self.page
                .on_collection(route, revision, result.as_ref().ok(), Instant::now())
        else {
            return;
        };
        if action.persist
            && let Ok(value) = &result
            && let Some(path) = collection_disk::path(&self.api, route)
        {
            let value = value.clone();
            self.collection_writer.run(move || {
                let _ = collection_disk::save(&path, &value);
            });
        }
        if action.display != CollectionDisplay::Skip {
            if action.display == CollectionDisplay::PreserveAnchor {
                self.remember_list_anchor();
            }
            if let Ok(value) = result {
                self.render_cached_page(self.page.generation(), route.to_owned(), value);
            } else {
                self.receive_page(self.page.generation(), route.to_owned(), result);
            }
        }
    }
    pub(super) fn receive_enriched_page(
        self: &Rc<Self>,
        generation: Generation,
        route: String,
        local: Value,
        value: Value,
    ) {
        if self.page.generation() == generation && self.page.route().as_str() == route {
            self.remember_list_anchor();
            self.receive_page(generation, route, Ok(value));
        } else if let Some((_, cached)) = self
            .cache
            .borrow_mut()
            .iter_mut()
            .find(|(key, _)| key == &route)
            && *cached == local
        {
            *cached = value;
        }
    }
    pub(super) fn receive_more(
        self: &Rc<Self>,
        generation: Generation,
        result: Result<Value, String>,
    ) {
        if generation != self.page.generation() {
            return;
        }
        self.more_button.set_sensitive(true);
        match result {
            Err(e) => self.notice(&e, true),
            Ok(v) => {
                let mut items = self.source_items.borrow_mut();
                for track in api::tracks(&v["tracks"]) {
                    if !items
                        .iter()
                        .any(|i| matches!(i, Item::Track(t) if t.reference == track.reference))
                    {
                        items.push(Item::Track(self.pinned(track)));
                    }
                }
                drop(items);
                self.apply_list_options();
                self.more_offset.set(v["next_offset"].as_u64());
                self.more_button
                    .set_visible(self.more_offset.get().is_some());
                self.notice(
                    &format!("Показано {} треков", self.items.borrow().len()),
                    false,
                );
            }
        }
    }
    fn displayed_tracks(&self) -> Vec<Track> {
        self.items
            .borrow()
            .iter()
            .filter_map(|i| {
                if let Item::Track(t) = i {
                    Some(t.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    fn finish_page(self: &Rc<Self>, generation: Generation, kind: &str, v: &Value, empty: bool) {
        if kind.starts_with("wave_preview:") {
            *self.preview_wave.borrow_mut() = v.clone();
            if empty {
                self.empty_wave_batch(generation, kind, v);
                return;
            }
            self.notice("", false);
            return;
        }
        if kind == "mix_play" || kind == "likes_play" {
            self.invalidate_continuation();
            self.leave_wave();
            self.set_queue_source(if kind == "mix_play" {
                "Микс дня"
            } else {
                "Любимые треки"
            });
            self.queue_context.set(if kind == "mix_play" {
                "mix:daily"
            } else {
                "library"
            });
            let tracks = self.displayed_tracks();
            self.user_queue_end.set(0);
            *self.queue_original.borrow_mut() = tracks.clone();
            *self.queue.borrow_mut() = tracks;
            self.play_index(0);
            return;
        }
        if kind == "mix" {
            if v["onboarding"].as_bool() == Some(true) {
                self.subtitle
                    .set_text("Перенесите любимую музыку — и волна узнает ваш вкус");
            } else if let Some(t) = v["mix"]["title"].as_str() {
                self.subtitle.set_text(t);
            }
        }
        if kind.starts_with("wave") {
            let q = self.displayed_tracks();
            if !q.is_empty() {
                self.invalidate_continuation();
                self.accept_wave_session(v);
                if kind == "wave_autoplay" || kind == "wave_next" {
                    let previous = self.current.borrow().as_ref().map(|t| t.reference.clone());
                    let fresh: Vec<_> = q
                        .into_iter()
                        .filter(|t| Some(&t.reference) != previous.as_ref())
                        .collect();
                    if fresh.is_empty() {
                        self.notice("Волна пока не нашла продолжение", false);
                        return;
                    }
                    let next = self.queue.borrow().len();
                    self.queue.borrow_mut().extend(fresh);
                    self.play_index(next);
                } else {
                    self.set_queue_source("Моя волна");
                    self.user_queue_end.set(0);
                    *self.queue_original.borrow_mut() = q.clone();
                    *self.queue.borrow_mut() = q;
                    self.play_index(0);
                }
                return;
            }
            if kind == "wave" {
                self.empty_wave_batch(generation, kind, v);
                return;
            }
        }
        self.notice("", false);
    }
    fn collection_header(self: &Rc<Self>, kind: &str, v: &Value, items: &[Item]) {
        if Self::is_album(kind) {
            search::set_link_enabled(&self.title, true);
            search::set_link_enabled(&self.subtitle, true);
            *self.album_artist.borrow_mut() = Some(Track {
                artist: text(v, "artist"),
                artist_ref: v["artist_ref"].as_str().map(String::from),
                nd_artist_id: v["artist_id"].as_str().map(String::from),
                ..Track::default()
            });
            *self.album_info.borrow_mut() = Some((text(v, "title"), text(v, "artist")));
        }
        let title = text(v, "title");
        let name = text(v, "name");
        if !title.is_empty() || !name.is_empty() {
            self.title
                .set_text(if title.is_empty() { &name } else { &title });
        }
        let playlist = kind.starts_with("/api/playlists/");
        let mix = kind.starts_with("/api/mixes/");
        self.subtitle.set_text(&format!(
            "{} · {} треков",
            if playlist {
                "Плейлист".into()
            } else if mix {
                "Микс".into()
            } else {
                text(v, "artist")
            },
            items.len()
        ));
        let cover = v["cover_url"].as_str().map(str::to_owned).or_else(|| {
            if playlist || mix {
                items.iter().find_map(|item| match item {
                    Item::Track(track) if !track.cover().is_empty() => Some(track.cover()),
                    _ => None,
                })
            } else {
                None
            }
        });
        if let Some(cover) = cover {
            self.page_cover.set_visible(true);
            self.load_cover(&cover, &self.page_cover);
        }
    }
    fn page_items(self: &Rc<Self>, kind: &str, v: &Value) -> Vec<Item> {
        let mut items = Vec::new();
        if kind == "home" {
            self.fill_home();
        } else if kind == "artists" {
            for x in v.as_array().into_iter().flatten() {
                let path = format!("/api/nd/artists/{}", text(x, "id"));
                items.push(Item::Card {
                    title: text(x, "name"),
                    sub: self.artist_album_subtitle(&path),
                    path,
                    cover: x["cover_url"]
                        .as_str()
                        .or(x["picture_url"].as_str())
                        .map(String::from)
                        .or_else(|| {
                            x["cover_art"]
                                .as_str()
                                .map(|id| format!("/api/nd/cover/{id}?size=96"))
                        })
                        .unwrap_or_default(),
                });
            }
        } else if kind == "library" || kind == "playlists" {
            if kind == "playlists" {
                items.push(Item::Card {
                    title: "Любимые треки".into(),
                    sub: "Актуальное избранное".into(),
                    path: "likes".into(),
                    cover: String::new(),
                });
            }
            let daily = self.daily_playlist.borrow();
            for x in v.as_array().into_iter().flatten() {
                let playlist = kind == "playlists";
                // Navidrome also exposes the generated daily playlist.
                if playlist
                    && daily
                        .as_ref()
                        .is_some_and(|(id, _)| !id.is_empty() && x["id"] == *id)
                {
                    continue;
                }
                items.push(Item::Card {
                    title: text(x, if playlist { "name" } else { "title" }),
                    sub: if playlist {
                        format!("{} треков", x["song_count"].as_u64().unwrap_or(0))
                    } else {
                        text(x, "artist")
                    },
                    path: format!(
                        "{}/{}",
                        if playlist {
                            "/api/playlists"
                        } else {
                            "/api/nd/albums"
                        },
                        text(x, "id")
                    ),
                    cover: x["cover_url"]
                        .as_str()
                        .or(x["picture_url"].as_str())
                        .map(String::from)
                        .or_else(|| {
                            x["cover_art"]
                                .as_str()
                                .map(|id| format!("/api/nd/cover/{id}?size=96"))
                        })
                        .unwrap_or_default(),
                });
            }
            if kind == "playlists" {
                self.append_mix_items(&mut items);
            }
        } else if kind == "downloads" {
            items = downloads::tracks(v).into_iter().map(Item::Track).collect();
            self.subtitle.set_text(&format!("{} треков", items.len()));
            if let Some(cover) = items.iter().find_map(|item| {
                if let Item::Track(track) = item {
                    let cover = track.cover();
                    (!cover.is_empty()).then_some(cover)
                } else {
                    None
                }
            }) {
                self.page_cover.set_visible(true);
                self.load_cover(&cover, &self.page_cover);
            }
        } else if kind == "download_jobs" {
            self.download_snapshot.replace(v.clone());
            items = self.filtered_download_rows();
            self.update_download_summary();
        } else {
            let value = if kind == "likes" || kind == "likes_play" {
                &v["songs"]
            } else if kind == "mix" || kind == "mix_play" {
                &v["mix"]["tracks"]
            } else {
                &v["tracks"]
            };
            items = api::tracks(value).into_iter().map(Item::Track).collect();
        }
        items
    }
    fn display_page(self: &Rc<Self>, generation: Generation, kind: String, v: Value) {
        if metadata_disk::is_page(&kind) {
            let identical_visible = (self.artist_view.is_visible()
                || self.content_list.is_visible())
                && self
                    .cache
                    .borrow()
                    .iter()
                    .any(|(route, previous)| route == &kind && previous == &v);
            if !self.page.render_metadata(generation, identical_visible) {
                return;
            }
        }
        if navigation::keep_snapshot(&kind, v["pending"] == true, v["errors"][0].is_string()) {
            self.remember_page(&kind, &v);
        }
        if kind.starts_with("artist_tracks:") {
            self.show_popular_tracks(&v);
            return;
        }

        if kind.starts_with("/api/catalog/artist/") || kind.starts_with("/api/nd/artists/") {
            self.display_artist(&v);

            return;
        }

        let mut items = self.page_items(&kind, &v);
        for item in &mut items {
            if let Item::Track(track) = item {
                if Self::is_album(&kind)
                    && track
                        .album_title
                        .as_deref()
                        .is_none_or(|title| title.trim().is_empty())
                {
                    track.album_title = v["title"]
                        .as_str()
                        .filter(|title| !title.trim().is_empty())
                        .map(str::to_owned);
                }
                track.liked = kind == "likes"
                    || kind == "likes_play"
                    || self.stars.borrow().contains(&track.reference)
                    || track
                        .nd_song_id
                        .as_ref()
                        .is_some_and(|id| self.stars.borrow().contains(&format!("nd:{id}")));
            }
        }
        self.more_offset.set(if kind.starts_with("search:") {
            v["tracks_next"].as_u64()
        } else {
            None
        });
        self.more_button
            .set_visible(self.more_offset.get().is_some());
        self.more_button.set_sensitive(true);
        if kind.starts_with(artist_mix::PREFIX) {
            self.title.set_text(&text(&v, "title"));
            let count = artist::count_label(items.len(), ["трек", "трека", "треков"]);
            let subtitle = if v["has_related"] == true {
                count
            } else {
                format!("{count} · Похожие треки пока недоступны")
            };
            self.subtitle.set_text(&subtitle);
            self.page_cover.set_visible(true);
            self.load_cover(&text(&v, "cover_url"), &self.page_cover);
        }
        if kind.starts_with('/') {
            self.collection_header(&kind, &v, &items);
        }
        if kind.starts_with("search:") {
            items = self.search_results(&v, items);
        }
        let n = items.len();
        if kind == "likes" {
            self.subtitle.set_text(&format!("{n} треков"));
        }
        self.set_items(items);
        if kind.starts_with("search:") {
            self.fill_search();
        } else if Self::is_collection(&kind) {
            self.fill_card_page();
        }
        if kind == "artists" || kind.starts_with("search:") {
            self.load_artist_album_counts(generation);
        }
        self.finish_page(generation, &kind, &v, n == 0);
    }
    pub(super) fn receive_page(
        self: &Rc<Self>,
        generation: Generation,
        kind: String,
        result: Result<Value, String>,
    ) {
        let stage = if self.navigation_stage.dismissing() {
            Stage::Dismissing
        } else if self.navigation_stage.waiting_for_first_frame() {
            Stage::BeforeFirstPaint
        } else {
            Stage::Ready
        };
        let animate = match self.page.on_page(generation, &kind, result.is_ok(), stage) {
            PageAction::Ignore => return,
            PageAction::WaitForDismissal => {
                let ui = Rc::downgrade(self);
                self.navigation_stage.after_transition(move || {
                    if let Some(ui) = ui.upgrade()
                        && ui.page.finish_dismissal(generation)
                    {
                        ui.receive_page(generation, kind, result);
                    }
                });
                return;
            }
            PageAction::WaitForPaint => {
                let ui = Rc::downgrade(self);
                self.navigation_stage.after_paint(move || {
                    if let Some(ui) = ui.upgrade()
                        && ui.page.awaiting(generation)
                    {
                        ui.receive_page(generation, kind, result);
                    }
                });
                return;
            }
            PageAction::Apply { animate } => animate,
        };
        if self.wave_start_request.get() == Some(generation) {
            self.wave_start_request.set(None);
            self.update_play_control();
        }
        self.status_loader.set_visible(false);
        if animate {
            self.navigation_stage
                .transition(motion::Transition::Content, self.motion_mode.get());
        }
        match result {
            Err(e) => {
                if kind == "home" {
                    if self.shelves.first_child().is_none() {
                        self.fill_home();
                    }
                    if e == api::NOT_FOUND && self.taste.widget.get_visible() {
                        self.notice("", false);
                        return;
                    }
                }
                if kind == "wave" || kind.starts_with("wave_preview:") {
                    *self.wave_hint.borrow_mut() =
                        "Подбор не загрузился. Нажмите «Применить», чтобы повторить.".into();
                    self.wave_relax_language.set_visible(
                        self.wave_tuning.selected().options["language_policy"]["mode"] == "strict",
                    );
                }
                self.render_items();
                self.notice(&e, true);
            }
            Ok(v) => self.display_page(generation, kind, v),
        }
    }
    pub(super) fn receive_album_metadata(
        self: &Rc<Self>,
        generation: Generation,
        from_now: Option<String>,
        result: Result<Value, String>,
    ) {
        if generation != self.page.generation() {
            return;
        }
        match result {
            Ok(value) => {
                let track = api::tracks(&json!([value]))
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                if track.nd_album_id.as_deref().is_some_and(|s| !s.is_empty())
                    || track.album_ref.as_deref().is_some_and(|s| !s.is_empty())
                {
                    let share = from_now.as_deref().is_some_and(|reference| {
                        track.reference == reference
                            && self
                                .current
                                .borrow()
                                .as_ref()
                                .is_some_and(|current| current.reference == reference)
                    });
                    self.resume_navigation_source(generation);
                    self.open_album_from(&track, share);
                } else {
                    self.notice("Альбом этого трека пока неизвестен", false);
                }
            }
            Err(_) => self.notice(
                "Не удалось получить альбом этой записи. Повторите нажатие позже.",
                true,
            ),
        }
    }
}

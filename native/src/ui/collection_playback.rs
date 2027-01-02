use super::*;

#[derive(Clone)]
pub(super) struct Collection {
    pub(super) route: String,
    title: String,
    caption: String,
    cover: String,
}

impl Collection {
    pub(super) fn new(route: &str, title: &str, caption: &str, cover: &str) -> Self {
        Self {
            route: route.into(),
            title: title.into(),
            caption: caption.into(),
            cover: cover.into(),
        }
    }

    fn endpoint(&self) -> &str {
        match self.route.as_str() {
            "likes" => "/api/nd/liked",
            "mix" => "/api/mixes/today",
            "downloads" => "/api/downloads",
            route => route,
        }
    }

    fn tracked(route: &str) -> bool {
        matches!(route, "likes" | "mix" | "downloads")
            || route.starts_with("personal:")
            || route.starts_with(artist_mix::PREFIX)
            || route.starts_with("/api/playlists/")
            || Ui::is_album(route)
    }
}

pub(super) struct Control {
    button: glib::WeakRef<gtk::Button>,
    route: String,
    title: String,
    active: bool,
}

impl Ui {
    pub(super) fn clear_queue_collection(&self) {
        self.queue_collection.take();
        self.pending_recent.take();
    }

    pub(super) fn toggle_collection(self: &Rc<Self>, route: &str) -> bool {
        if self.queue_collection.borrow().as_deref() != Some(route)
            || self.current.borrow().is_none()
        {
            return false;
        }
        self.wave_tuning.cancel_launch();
        self.toggle_play();
        true
    }

    pub(super) fn listening_context(route: &str) -> &'static str {
        if Self::is_album(route) || route == "album" { "album" }
        else if route.starts_with("search:") || route == "search" { "search" }
        else if route.starts_with("artist:") || route == "artist" { "artist" }
        else if route == "mix" || route == "mix:daily" { "mix:daily" }
        else if route.starts_with("personal:") || route == "mix:personal" { "mix:personal" }
        else if route.starts_with("/api/playlists/") || route == "playlist" { "playlist" }
        else if matches!(route, "likes" | "library" | "downloads") { "library" }
        else { "queue" }
    }

    pub(super) fn set_page_queue_source(&self, tracks: &[Track], explicit_collection: bool) {
        let title = self.title.text();
        let route = self.page.route();
        self.set_queue_source(&title);
        self.queue_context.set(Self::listening_context(&route));
        if !Collection::tracked(&route) {
            return;
        }
        self.queue_collection.replace(Some(route.clone()));
        if !explicit_collection && Self::is_album(&route) {
            return;
        }
        let collection = self
            .personal_collection(&route)
            .map(|(collection, _)| collection)
            .unwrap_or_else(|| {
                let caption = self
                    .album_info
                    .borrow()
                    .as_ref()
                    .map(|(_, artist)| artist.clone())
                    .unwrap_or_default();
                let cover = tracks
                    .iter()
                    .map(Track::cover)
                    .find(|cover| !cover.is_empty())
                    .unwrap_or_default();
                Collection::new(&route, &title, &caption, &cover)
            });
        self.pending_recent
            .replace(Some((String::new(), collection)));
    }

    fn personal_collection(&self, route: &str) -> Option<(Collection, Vec<Track>)> {
        let id = route.strip_prefix("personal:")?;
        let mixes = self.personal_mixes();
        let group = mixes["groups"]
            .as_array()?
            .iter()
            .find(|group| group["id"] == id || id == "supermix" && group["kind"] == "supermix")?;
        let tracks = api::tracks(&group["tracks"]);
        let cover = tracks
            .iter()
            .map(Track::cover)
            .find(|cover| !cover.is_empty())
            .unwrap_or_default();
        let title = group["custom_title"]
            .as_str()
            .filter(|title| !title.is_empty())
            .or(group["title"].as_str())
            .unwrap_or("Микс");
        Some((
            Collection::new(route, title, &text(group, "description"), &cover),
            tracks,
        ))
    }

    pub(super) fn request_collection(self: &Rc<Self>, collection: Collection) {
        if self.toggle_collection(&collection.route) {
            return;
        }
        if collection.route.starts_with("personal:") {
            if let Some((collection, tracks)) = self.personal_collection(&collection.route) {
                self.play_collection(collection, tracks);
            } else {
                self.notice("Этот микс пока недоступен", false);
            }
            return;
        }
        if collection.route.starts_with(artist_mix::PREFIX) {
            let cached = self.cache.borrow().iter().find(|(route, _)| route == &collection.route)
                .map(|(_, value)| value.clone());
            if let Some(value) = cached {
                self.play_loaded_collection(collection, &value);
                return;
            }
        }
        let api = self.api.clone();
        let tx = self.tx.clone();
        let endpoint = collection.endpoint().to_owned();
        let artist_mix_seed = self.artist_mix_seed(&endpoint);
        let generation = self.wave_tuning.cancel_launch();
        let source = self.source_request.generation();
        if endpoint.starts_with(artist_mix::PREFIX) {
            self.set_notice("Собираем микс…", false, false);
        } else {
            self.notice("Загружаем треки подборки…", false);
        }
        if !self.net.run(move || {
            let result = if let Some(reference) = endpoint.strip_prefix(artist_mix::PREFIX) {
                artist_mix::load(&api, reference, artist_mix_seed)
            } else {
                api.get_with_timeout(&endpoint, Duration::from_secs(8))
            };
            let _ = tx.send_blocking(Event::Collection(generation, source, collection, result));
        }) {
            self.notice("Не удалось открыть подборку. Повторите попытку", true);
        }
    }

    pub(super) fn play_loaded_collection(
        self: &Rc<Self>,
        mut collection: Collection,
        value: &Value,
    ) {
        if collection.route.starts_with(artist_mix::PREFIX) {
            self.remember_page(&collection.route, value);
        }
        let tracks = if collection.route == "downloads" {
            super::downloads::tracks(value)
        } else {
            api::tracks(if value.is_array() {
                value
            } else if value["songs"].is_array() {
                &value["songs"]
            } else if value["mix"]["tracks"].is_array() {
                &value["mix"]["tracks"]
            } else {
                &value["tracks"]
            })
        };
        if let Some(title) = value["name"]
            .as_str()
            .or(value["title"].as_str())
            .filter(|title| !title.is_empty())
        {
            collection.title = title.into();
        }
        if collection.cover.is_empty() {
            collection.cover = value["cover_url"]
                .as_str()
                .filter(|cover| !cover.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    tracks
                        .iter()
                        .map(Track::cover)
                        .find(|cover| !cover.is_empty())
                })
                .unwrap_or_default();
        }
        self.play_collection(collection, tracks);
    }

    pub(super) fn play_collection(self: &Rc<Self>, collection: Collection, tracks: Vec<Track>) {
        if tracks.is_empty() {
            self.notice("В этой подборке пока нет треков", false);
            return;
        }
        self.wave_tuning.cancel_launch();
        self.invalidate_continuation();
        self.leave_wave();
        self.set_queue_source(&collection.title);
        self.queue_context.set(Self::listening_context(&collection.route));
        if Collection::tracked(&collection.route) {
            self.queue_collection
                .replace(Some(collection.route.clone()));
            self.pending_recent
                .replace(Some((String::new(), collection)));
        }
        self.user_queue_end.set(0);
        self.queue_original.replace(tracks.clone());
        self.queue.replace(tracks);
        self.play_index(0);
        self.bind_recent_start();
        if self.shuffled.get() {
            self.shuffle_queue();
        }
    }

    pub(super) fn bind_recent_start(&self) {
        if let Some((playback, _)) = self.pending_recent.borrow_mut().as_mut() {
            playback.clone_from(&self.playback.borrow());
        }
    }

    pub(super) fn commit_recent_start(self: &Rc<Self>) {
        if let Some((playback, collection)) = self.pending_recent.take()
            && playback == *self.playback.borrow()
        {
            self.remember_home_collection(
                &collection.route,
                &collection.title,
                &collection.caption,
                &collection.cover,
            );
            if self.page.route().as_str() == "home" {
                self.fill_home();
            }
        }
    }

    pub(super) fn register_collection_control(
        &self,
        button: &gtk::Button,
        collection: &Collection,
    ) {
        let active = self.queue_collection.borrow().as_deref() == Some(&collection.route)
            && self.collection_play_requested();
        update_control(button, &collection.title, active);
        let mut controls = self.collection_controls.borrow_mut();
        controls.retain(|control| control.button.upgrade().is_some());
        controls.push(Control {
            button: button.downgrade(),
            route: collection.route.clone(),
            title: collection.title.clone(),
            active,
        });
    }

    fn collection_play_requested(&self) -> bool {
        self.source_request.paused().map_or_else(
            || !self.player.flag("idle-active") && !self.player.flag("pause"),
            |paused| !paused,
        )
    }

    pub(super) fn update_collection_controls(&self) {
        let requested_play = self.collection_play_requested();
        let active_route = self.queue_collection.borrow();
        self.collection_controls.borrow_mut().retain_mut(|control| {
            let Some(button) = control.button.upgrade() else {
                return false;
            };
            let active = requested_play && active_route.as_deref() == Some(&control.route);
            if active != control.active {
                update_control(&button, &control.title, active);
                control.active = active;
            }
            true
        });
        drop(active_route);
        if self.collection_play.is_visible() {
            self.update_collection_playback();
        }
    }

    pub(super) fn update_collection_header(&self, route: &str, available: bool) {
        let owns_queue = self.queue_collection.borrow().as_deref() == Some(route);
        let active = owns_queue && self.collection_play_requested();
        self.collection_play.set_sensitive(available || owns_queue);
        let (display, action) = if active {
            ("Пауза", "Пауза")
        } else if Self::is_album(route) {
            ("Слушать альбом", "Воспроизвести альбом")
        } else if route.starts_with("/api/playlists/") {
            ("Слушать плейлист", "Воспроизвести плейлист")
        } else {
            ("Слушать", "Воспроизвести список")
        };
        if self.collection_play.tooltip_text().as_deref() == Some(action) {
            return;
        }
        set_action_label(&self.collection_play, action);
        if let Some(row) = self.collection_play.child() {
            if let Some(icon) = row.first_child().and_downcast::<gtk::Label>() {
                let name = play_icon(active);
                icon.set_text(glyph(name));
                style_symbol(&icon, name);
            }
            if let Some(label) = row.last_child().and_downcast::<gtk::Label>() {
                label.set_text(display);
            }
        }
    }
}

fn play_icon(active: bool) -> &'static str {
    if active {
        "media-playback-pause-symbolic"
    } else {
        "media-playback-start-symbolic"
    }
}

fn update_control(button: &gtk::Button, title: &str, active: bool) {
    let action = if active {
        format!("Пауза · «{title}»")
    } else {
        format!("Слушать «{title}»")
    };
    if button.tooltip_text().as_deref() != Some(action.as_str()) {
        set_md_icon(button, play_icon(active));
        set_action_label(button, &action);
    }
    if button.has_css_class("collection-playing") != active {
        if active {
            button.add_css_class("collection-playing");
        } else {
            button.remove_css_class("collection-playing");
        }
    }
}

impl Ui {
    pub(super) fn receive_collection(
        self: &Rc<Self>,
        generation: u64,
        source: u64,
        collection: collection_playback::Collection,
        result: Result<Value, String>,
    ) {
        if !self.wave_tuning.is_latest(generation) || source != self.source_request.generation() {
            return;
        }
        match result {
            Ok(value) => self.play_loaded_collection(collection, &value),
            Err(error) => self.notice(&error, true),
        }
    }
}

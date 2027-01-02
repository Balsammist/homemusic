use super::*;

impl Ui {
    pub(super) fn accept_wave_session(&self, value: &Value) {
        let Some(id) = value["session_id"].as_str() else { return };
        let previous = self.wave.replace(Some(id.into()));
        if previous.as_deref() != Some(id) {
            self.consecutive_wave_failures.set(0);
            self.continuation_restarted.set(false);
        }
        self.set_wave_buffer(value);
        if self.wave_buffer_revision.get().is_some() && let Some(previous) = previous.filter(|old| old != id) {
            let api = self.api.clone();
            self.net.run(move || {
                let _ = api.post_with_status(&format!("/api/wave/{previous}/retire"), json!({}), Duration::from_secs(8));
            });
        }
    }

    pub(super) fn set_wave_buffer(&self, value: &Value) {
        self.wave_mood.replace(value["mood"].clone());
        self.wave_buffer_revision.set(value["buffer_revision"].as_u64());
        self.wave_buffer_request.borrow_mut().take();
        *self.wave_strict_policy.borrow_mut() = if value["language_policy"]["mode"] == "strict" {
            value["language_policy"].clone()
        } else {
            Value::Null
        };
    }

    pub(super) fn open_details(self: &Rc<Self>, track: Track) {
        self.open_details_tab(track, "lyrics");
    }

    pub(super) fn open_track_info(self: &Rc<Self>, track: Track) {
        self.open_details_tab(track, "info");
    }

    pub(super) fn source_dialog(self: &Rc<Self>, track: &Track) {
        self.open_details_tab(track.clone(), "sources");
    }

    fn open_details_tab(self: &Rc<Self>, track: Track, tab: &str) {
        self.track_reader(track, tab);
    }

    fn track_reader(self: &Rc<Self>, track: Track, tab: &str) -> Rc<viewer::Reader> {
        let seek_ui = Rc::downgrade(self);
        let position_ui = seek_ui.clone();
        let current_ui = seek_ui.clone();
        let playing_ui = seek_ui.clone();
        let switch_ui = seek_ui.clone();
        let reload_ui = seek_ui.clone();
        let seek_track = track.reference.clone();
        let lyrics_track = seek_track.clone();
        let reload_track = track.reference.clone();
        let show_ui = seek_ui.clone();
        let show_track = track.reference.clone();
        let audio_ui = Rc::downgrade(self);
        let audio_track = track.clone();
        let reader = details::TrackReader {
            audio: Rc::new(move || Some(audio_ui.upgrade()?.audio_sources(&audio_track).upcast())),
            current: Rc::new(move || current_ui.upgrade()?.current.borrow().clone()),
            playing: Rc::new(move || playing_ui.upgrade().is_some_and(|ui| {
                !ui.player.flag("pause") && !ui.player.flag("idle-active") && !ui.player.loading()
            })),
            switch: Rc::new(move |track, tab, detached, expanded| {
                if let Some(ui) = switch_ui.upgrade() {
                    ui.track_reader(track, &tab).restore_presentation(detached, expanded);
                }
            }),
            initial_tab: tab.into(),
            show_lyrics: Rc::new(move |found| {
                if let Some(ui) = show_ui.upgrade()
                    && ui.current.borrow().as_ref().is_some_and(|t| t.reference == show_track)
                {
                    ui.now_lyrics.show_selected(found, ui.player.position().unwrap_or(0.));
                }
            }),
            reload_lyrics: Rc::new(move || {
                if let Some(ui) = reload_ui.upgrade()
                    && let Some(track) = ui.current.borrow().as_ref().filter(|t| t.reference == reload_track)
                {
                    ui.now_lyrics.load(&ui, Some(track));
                }
            }),
        };
        let artist_track = track.clone();
        let album_track = track.clone();
        let artist_ui = Rc::downgrade(self);
        let album_ui = Rc::downgrade(self);
        let working_lyrics = self.current.borrow().as_ref()
            .filter(|current| current.reference == track.reference)
            .and_then(|_| self.now_lyrics.preview_document());
        details::show(
            &self.window,
            self.api.clone(),
            track,
            move || {
                position_ui.upgrade()
                    .filter(|u| u.current.borrow().as_ref().is_some_and(|t| t.reference == lyrics_track))
                    .and_then(|u| u.player.position())
                    .unwrap_or(f64::NAN)
            },
            move |seconds| {
                if let Some(u) = seek_ui.upgrade()
                    && u.current.borrow().as_ref().is_some_and(|t| t.reference == seek_track)
                {
                    u.seek_to(seconds);
                }
            },
            Some(reader),
            tab == "info",
            Some((
                Rc::new(move || {
                    if let Some(u) = artist_ui.upgrade() {
                        u.open_artist(&artist_track);
                    }
                }),
                Rc::new(move || {
                    if let Some(u) = album_ui.upgrade() {
                        u.open_album(&album_track);
                    }
                }),
            )),
            working_lyrics,
        )
    }

    pub(super) fn wave_from(self: &Rc<Self>, track: Option<&Track>, continuation: bool) {
        if continuation {
            self.wave_waiting.set(true);
            self.restart_continuation(track);
            return;
        }
        let mut choice = self.wave_tuning.selected();
        let seed = wave_payload("track_menu", track, 0, 0);
        choice.preset = None;
        choice.options["seed"] = seed["seed"].clone();
        choice.options["seed_as_anchor"] = json!(seed["seed_as_anchor"] == true);
        self.launch_wave(choice, false, None, false);
    }

}
impl Ui {
    pub(super) fn set_shuffle(self: &Rc<Self>, enabled: bool) {
        if self.shuffled.replace(enabled) == enabled {
            return;
        }
        if enabled {
            *self.queue_original.borrow_mut() = self.queue.borrow().clone();
            self.shuffle_queue();
        } else {
            // Restore only the remaining source, never relocate a duplicate current
            // position by canonical ref or shuffle the user's explicit additions.
            let start = (self.index.get() + 1).max(self.user_queue_end.get() + 1);
            let original = self.queue_original.borrow().clone();
            let mut queue = self.queue.borrow_mut();
            if start < queue.len() && start < original.len() {
                let mut remaining = queue[start..].to_vec();
                let mut unconsumed = original.clone();
                for consumed in &queue[..start] {
                    if let Some(i) = unconsumed.iter().position(|t| {
                        t.reference == consumed.reference && t.playback_ref == consumed.playback_ref
                    }) {
                        unconsumed.remove(i);
                    }
                }
                let mut ordered = vec![];
                for t in &unconsumed {
                    if let Some(i) = remaining.iter().position(|x| {
                        x.reference == t.reference && x.playback_ref == t.playback_ref
                    }) {
                        ordered.push(remaining.remove(i));
                    }
                }
                ordered.extend(remaining);
                queue.truncate(start);
                queue.extend(ordered);
            }
        }
        if self.queue_panel.is_visible() {
            self.fill_queue_panel();
        }
    }
}

impl Ui {
    pub(super) fn invalidate_continuation(&self) {
        self.continuation_generation
            .set(self.continuation_generation.get().wrapping_add(1));
        self.autoplay_pending.set(false);
        self.continuation_restarted.set(false);
        self.wave_waiting.set(false);
        self.refill_after.set(Instant::now());
    }
    fn restart_continuation(self: &Rc<Self>, track: Option<&Track>) {
        if self.queue_context.get() == "search" {
            let first = self.queue.borrow().first().cloned();
            self.continue_from_track(first.as_ref().or(track), "search");
        } else {
            self.continue_from_track(track, "queue_end");
        }
    }

    pub(super) fn continue_from_track(self: &Rc<Self>, track: Option<&Track>, origin: &str) {
        self.autoplay_pending.set(true);
        let generation = self.continuation_generation.get();
        let api = self.api.clone();
        let tx = self.tx.clone();
        let seed = wave_payload(origin, track, 0, 0);
        let body = if origin == "search" {
            seed
        } else if origin == "home_card" {
            self.wave_tuning.confirmed().body(origin, false)
        } else {
            let mut body = self.wave_tuning.confirmed().body(origin, false);
            body["seed"] = seed["seed"].clone();
            body["seed_as_anchor"] = json!(seed["seed_as_anchor"] == true);
            body
        };
        if !self.net.run(move || {
            let policy = body["language_policy"].clone();
            let mood = body["mood"].clone();
            let _ = tx.send_blocking(Event::Continuation(
                generation,
                String::new(),
                api.post("/api/wave/start", body).and_then(|value| {
                    if !mood.is_null() && value["mood"] != mood {
                        return Err("Сервер не подтвердил настроение волны".into());
                    }
                    if policy["mode"] == "strict" {
                        api::confirm_wave_policy(value, &policy)
                    } else {
                        Ok(value)
                    }
                }),
            ));
        }) {
            self.autoplay_pending.set(false);
            self.refill_after
                .set(Instant::now() + Duration::from_secs(2));
            self.notice("Подбор продолжения занят; повторим попытку", false);
        }
    }
    pub(super) fn continue_session(self: &Rc<Self>, id: &str) {
        if self.autoplay_pending.replace(true) {
            return;
        }
        let api = self.api.clone();
        let tx = self.tx.clone();
        let path = format!("/api/wave/{id}/next");
        let session = id.to_string();
        let generation = self.continuation_generation.get();
        let revision = self.wave_buffer_revision.get();
        let request_id = revision.map(|_| {
            self.wave_buffer_request.borrow_mut().get_or_insert_with(unique).clone()
        });
        if request_id.is_some() {
            self.save_playback();
        }
        let played: Vec<Value> = vec![]; // Playback events are reported through /api/plays, never forge plays for buffering.
        let strict = self.wave_strict_policy.borrow().clone();
        let mood = self.wave_mood.borrow().clone();
        let legacy_strict = revision.is_none() && self.queue.borrow().iter().any(|t| t.vocal_language_ref.is_some());
        let queued: Vec<_> = self
            .queue
            .borrow()
            .iter()
            .skip(self.index.get() + 1)
            .rev()
            .take(50)
            .map(|t| t.reference.clone())
            .collect();
        if !self.net.run(move || {
            let _ = tx.send_blocking(Event::Continuation(
                generation,
                session,
                api.post_with_status(
                    &path,
                    json!({"played":played,"queued":queued,"append":true,"buffer_revision":revision,"request_id":request_id}),
                    Duration::from_secs(100),
                ).map_err(|(status, detail)| match status {
                    Some(404) => api::NOT_FOUND.to_owned(),
                    _ => detail,
                }).and_then(|value| {
                    if !mood.is_null() && value["mood"] != mood {
                        return Err("Сервер не подтвердил настроение волны".into());
                    }
                    if !strict.is_null() {
                        api::confirm_wave_policy(value, &strict)
                    } else if legacy_strict {
                        api::confirm_strict_wave(value, None)
                    } else {
                        Ok(value)
                    }
                }),
            ));
        }) {
            self.autoplay_pending.set(false);
            self.refill_after
                .set(Instant::now() + Duration::from_secs(2));
            self.notice("Подбор продолжения занят; повторим попытку", false);
        }
    }
    fn apply_continuation(self: &Rc<Self>, result: Result<Value, String>) {
        self.autoplay_pending.set(false);
        match result {
            Err(e) => {
                self.refill_after
                    .set(Instant::now() + Duration::from_secs(15));
                if e == api::NOT_FOUND && !self.continuation_restarted.replace(true) {
                    if self.personal_wave_active() {
                        // Keep the buffered tracks playable while renewing the expired session.
                        self.continue_from_track(None, "home_card");
                        return;
                    }
                    if !self.wave_mood.borrow().is_null() {
                        self.notice("Сессия истекла. Запустите волну с выбранным настроением заново", false);
                        return;
                    }
                    if !self.wave_strict_policy.borrow().is_null()
                        || self.queue.borrow().iter().any(|t| t.vocal_language_ref.is_some())
                    {
                        self.notice("Сессия волны истекла. Запустите новую волну с выбранным языком", false);
                        return;
                    }
                    *self.wave.borrow_mut() = None;
                    self.notice("Сессия волны истекла; подбираем новое продолжение", false);
                    let seed = self.current.borrow().clone();
                    self.restart_continuation(seed.as_ref());
                } else {
                    self.notice(&e, true);
                }
            }
            Ok(v) => {
                let previous = if v["mood"].is_string() { self.index.get().saturating_sub(3) } else { 0 };
                let fresh: Vec<_> = api::tracks(&v["tracks"])
                    .into_iter()
                    .filter(|t| {
                        !self.queue.borrow().iter().skip(previous)
                            .any(|q| q.reference == t.reference)
                    })
                    .collect();
                if v["session_id"].is_string() {
                    self.accept_wave_session(&v);
                }
                if fresh.is_empty() {
                    self.save_playback();
                    if v["pending"] == true {
                        self.refill_after.set(Instant::now() + Duration::from_secs(1));
                        return;
                    }
                    self.refill_after.set(Instant::now() + Duration::from_secs(15));
                    let message = if v["deficit"] == "mood_candidates_exhausted" {
                        "Пока не нашли продолжение с выбранным настроением"
                    } else if v["deficit"] == "genre_candidates_exhausted" {
                        "Не хватает треков выбранного жанра"
                    } else if v["deficit"].as_str() == Some("language_candidates_exhausted") {
                        "Не хватает треков с выбранным языком вокала"
                    } else {
                        "Волна пока не нашла продолжение"
                    };
                    self.notice(message, false);
                    return;
                }
                let next = self.queue.borrow().len();
                self.queue_original.borrow_mut().extend(fresh.clone());
                self.queue.borrow_mut().extend(fresh);
                if self.wave_waiting.replace(false) {
                    self.clear_queue_collection();
                    self.play_index(next);
                }
                if self.queue_panel.is_visible() {
                    self.fill_queue_panel();
                }
            }
        }
    }
}

impl Ui {
    pub(super) fn receive_resolved(
        self: &Rc<Self>,
        generation: u64,
        result: Result<Value, String>,
    ) {
        if generation != self.resolve.get() {
            return;
        }
        let paused = self.resolving_pause.take().unwrap_or(false);
        let start_paused = paused || self.restore_position.get().is_some();
        match result {
            Err(e) => {
                if self.playback_failed(&e, paused) {
                    return;
                }
            }
            Ok(v) if v["kind"] == "preview" => {
                if self.playback_failed("Доступно только превью. Выберите другой источник.", paused)
                {
                    return;
                }
            }
            Ok(v) => {
                if let Some(path) = v["local_path"].as_str() {
                    let buffer = read_pref("audio_buffer").as_u64().unwrap_or(0);
                    if self
                        .player
                        .load_local(std::path::Path::new(path), start_paused, buffer)
                    {
                        self.source_loaded(&v, paused);
                    } else if self.playback_failed("Не удалось открыть выбранный файл", paused)
                    {
                        return;
                    }
                } else if let Some(path) = v["stream_url"].as_str() {
                    let mut url = format!("{}{path}", self.api.base);
                    if path.starts_with("/api/listen/stream?") {
                        url.push_str("&full=1");
                    }
                    if path.starts_with("/api/listen/stream?")
                        && read_pref("audio_quality") == "mobile"
                    {
                        url.push_str("&q=mobile");
                    }
                    let buffer = read_pref("audio_buffer").as_u64().unwrap_or(0);
                    let loaded = self
                        .player
                        .load(&url, &self.api.cookie(), start_paused, buffer);
                    if loaded {
                        self.source_loaded(&v, paused);
                    } else if self.playback_failed(
                        "Аудиоплеер не смог открыть поток. Нажмите Play, чтобы повторить",
                        paused,
                    ) {
                        return;
                    }
                } else if self.playback_failed(
                    "Сервер не вернул аудиопоток. Нажмите Play, чтобы повторить",
                    paused,
                ) {
                    return;
                }
            }
        }
        self.update_play_control();
        self.show_timeline();
        if let Some(reference) = self
            .current
            .borrow()
            .as_ref()
            .map(|track| track.reference.clone())
        {
            let download = self.source_download.borrow().clone();
            self.offer_imported_source(&reference, &download);
        }
    }
}

impl Ui {
    pub(super) fn receive_continuation(
        self: &Rc<Self>,
        generation: u64,
        session: String,
        result: Result<Value, String>,
    ) {
        if generation != self.continuation_generation.get() {
            return;
        }
        let active = self.wave.borrow().clone();
        if session.is_empty() || active.as_deref() == Some(session.as_str()) {
            self.apply_continuation(result);
        } else {
            self.autoplay_pending.set(false);
            self.wave_waiting.set(false);
        }
    }
}

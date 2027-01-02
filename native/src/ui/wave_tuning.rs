use super::*;

pub(super) const MOODS: [(&str, &str); 5] = [
    ("Любое", ""), ("Грустное", "sad"), ("Спокойное", "calm"),
    ("Весёлое", "happy"), ("Бодрое", "energetic"),
];
pub(super) const CHARACTERS: [(&str, f64, f64); 3] = [
    ("Баланс", 0.50, 0.35), ("Больше знакомого", 0.15, 0.10), ("Больше нового", 0.80, 0.65),
];
pub(super) const LANGUAGES: [&str; 4] = ["Любой", "Русский", "Английский", "Без вокала"];

type Refresh = Rc<dyn Fn()>;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Choice {
    pub options: Value,
    pub preset: Option<Value>,
}

impl Choice {
    pub(super) fn new(mut options: Value) -> Self {
        if !options.is_object() {
            options = json!({});
        }
        if options["mood"] == "calm_sad" {
            options["mood"] = json!("sad");
        }
        let mut defaults = json!({
            "novelty": 0.5, "new_artists": 0.35, "audio_weight": 1.0, "session_weight": 1.0,
            "artist_gap": 8, "repeat_days": null, "genres": [], "strict_genre": false
        });
        if let Some(fields) = options["tuning"].as_object() {
            for (key, value) in fields.iter().filter(|(_, value)| !value.is_null()) {
                defaults[key] = value.clone();
            }
        }
        let fields = options.as_object_mut().unwrap();
        fields.retain(|key, value| {
            matches!(key.as_str(), "seed" | "seed_as_anchor" | "mode" | "mood" | "language_policy")
                && !value.is_null() && (key != "seed_as_anchor" || *value == true)
        });
        if let Some(policy) = options.get_mut("language_policy")
            && policy["languages"].as_array().is_some_and(|codes| !codes.is_empty())
        {
            policy["mode"] = json!("strict");
            policy.as_object_mut().unwrap().remove("allow_unknown");
        }
        options["tuning"] = defaults;
        Self { options, preset: None }
    }

    pub(super) fn from_preset(preset: &Value) -> Self {
        let mut choice = Self::new(preset["options"].clone());
        choice.preset = Some(preset.clone());
        choice.without_seed()
    }

    pub(super) fn character(&self) -> Option<usize> {
        let tuning = &self.options["tuning"];
        CHARACTERS.iter().position(|(_, novelty, artists)| {
            tuning["novelty"].as_f64().is_some_and(|v| (v - novelty).abs() < 0.0001)
                && tuning["new_artists"].as_f64().is_some_and(|v| (v - artists).abs() < 0.0001)
        })
    }

    pub(super) fn language(&self) -> Option<usize> {
        let policy = &self.options["language_policy"];
        match (policy["mode"].as_str(), policy["languages"].as_array().map(Vec::as_slice)) {
            (Some("strict"), Some([])) if policy["allow_instrumental"] == true && policy["allow_unknown"] != true => Some(3),
            (Some("strict" | "auto"), Some([lang])) if lang == "ru" => Some(1),
            (Some("strict" | "auto"), Some([lang])) if lang == "en" => Some(2),
            (None | Some("any" | "auto"), None | Some([])) => Some(0),
            _ => None,
        }
    }

    pub(super) fn language_index(&self) -> u32 {
        self.language().map_or(4, |index| index as u32)
    }

    pub(super) fn caption(&self) -> String {
        if let Some(name) = self.preset.as_ref().and_then(|item| item["name"].as_str()) {
            return name.into();
        }
        if self.options == Self::new(json!({})).options {
            return "Для меня".into();
        }
        let mut parts = vec!["Свои настройки"];
        if let Some((name, _)) = MOODS.iter().skip(1).find(|(_, value)| self.options["mood"] == *value) {
            parts.push(name);
        }
        match self.language() {
            Some(0) => (),
            Some(i) => parts.push(LANGUAGES[i]),
            None => parts.push("Языковой фильтр"),
        }
        parts.join(" · ")
    }

    pub(super) fn body(&self, origin: &str, with_revision: bool) -> Value {
        let mut body = self.options.clone();
        if with_revision && let Some(preset) = &self.preset {
            body = json!({"preset_id":preset["id"], "preset_revision":preset["revision"]});
        }
        body["origin"] = json!(origin);
        body["client"] = json!("native/0.3");
        body
    }

    fn without_seed(mut self) -> Self {
        if let Some(fields) = self.options.as_object_mut() {
            if fields.remove("seed").is_some() {
                self.preset = None;
            }
            fields.remove("seed_as_anchor");
        }
        self
    }

    fn stored() -> Self {
        let stored = read_pref("wave_tuning");
        if stored["options"].is_object() {
            let mut choice = Self::new(stored["options"].clone());
            choice.preset = stored.get("preset").filter(|preset| preset.is_object()).cloned();
            // Older clients always persisted three days for the standard modes.
            if choice.preset.is_none() && choice.options["tuning"]["repeat_days"] == 3
                && stored.get("repeat_policy").is_none()
            {
                choice.options["tuning"]["repeat_days"] = Value::Null;
            }
            return choice.without_seed();
        }
        Self::new(wave_payload("home_card", None, settings::wave_language_index(), settings::wave_mood_index()))
    }
}

pub(super) struct Tuning {
    confirmed: RefCell<Choice>,
    requested: RefCell<Option<Choice>>,
    generation: Arc<AtomicU64>,
    pub pending: Cell<bool>,
    status: RefCell<String>,
    pub caption: RefCell<glib::WeakRef<gtk::Label>>,
    play: RefCell<glib::WeakRef<gtk::Button>>,
    pub refresh: RefCell<Option<Refresh>>,
}

impl Tuning {
    pub(super) fn new() -> Self {
        Self {
            confirmed: RefCell::new(Choice::stored()), requested: RefCell::new(None),
            generation: Arc::new(AtomicU64::new(0)), pending: Cell::new(false),
            status: RefCell::new(String::new()), caption: RefCell::new(glib::WeakRef::new()),
            play: RefCell::new(glib::WeakRef::new()),
            refresh: RefCell::new(None),
        }
    }

    pub(super) fn selected(&self) -> Choice {
        self.requested.borrow().as_ref().unwrap_or(&self.confirmed.borrow()).clone()
    }

    pub(super) fn confirmed(&self) -> Choice {
        self.confirmed.borrow().clone()
    }

    pub(super) fn cancel_launch(&self) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        if self.pending.replace(false) {
            self.requested.take();
            self.display("");
        }
        generation
    }

    pub(super) fn is_latest(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Relaxed) == generation
    }

    pub(super) fn status(&self) -> String {
        self.status.borrow().clone()
    }

    pub(super) fn bind_play(&self, play: &gtk::Button) {
        self.play.replace(play.downgrade());
        self.update_play(false);
    }

    pub(super) fn update_play(&self, playing: bool) {
        if let Some(play) = self.play.borrow().upgrade() {
            let (icon, label) = if self.pending.get() && self.requested.borrow().is_some() {
                ("window-close-symbolic", "Отменить подбор")
            } else if playing {
                ("media-playback-pause-symbolic", "Пауза · Моя волна")
            } else {
                ("media-playback-start-symbolic", "Слушать «Моя волна»")
            };
            if play.tooltip_text().as_deref() != Some(label) {
                set_md_icon(&play, icon);
                set_action_label(&play, label);
            }
        }
    }

    fn display(&self, status: &str) {
        self.status.replace(status.into());
        if let Some(caption) = self.caption.borrow().upgrade() {
            caption.set_text(&self.selected().caption());
        }
        if let Some(refresh) = self.refresh.borrow().as_ref() {
            refresh();
        }
    }
}

fn retire(api: &Api, value: &Value) {
    if let Some(session) = value["session_id"].as_str() {
        let _ = api.post_with_status(&format!("/api/wave/{session}/retire"), json!({}), Duration::from_secs(3));
    }
}

fn retire_background(ui: &Ui, value: Value) {
    let api = ui.api.clone();
    ui.net.run(move || retire(&api, &value));
}

impl Ui {
    pub(super) fn personal_wave_active(&self) -> bool {
        self.wave.borrow().is_some() && self.current.borrow().is_some()
            && self.queue_source.borrow().as_deref() == Some("Далее из «Моя волна»")
    }

    pub(super) fn play_personal_wave(self: &Rc<Self>) {
        if self.taste.widget.is_visible() {
            if self.page.route().as_str() != "home" { self.navigate("home", false); }
            return;
        }
        if self.wave_tuning.pending.get() && self.wave_tuning.requested.borrow().is_some() {
            let generation = self.wave_tuning.cancel_launch();
            self.finish_wave_request(generation, "Подбор отменён", false);
            return;
        }
        if self.personal_wave_active() {
            self.wave_tuning.cancel_launch();
            self.toggle_play();
        } else if !self.resume_wave() {
            self.launch_wave(self.wave_tuning.selected(), false, None, false);
        }
    }

    pub(super) fn change_wave_settings(self: &Rc<Self>, choice: Choice) {
        if choice == self.wave_tuning.selected() {
            self.wave_tuning.display(&self.wave_tuning.status());
            return;
        }
        let active = self.personal_wave_active() && !self.player.flag("idle-active");
        if active || self.wave_tuning.requested.borrow().is_some() {
            self.launch_wave(choice, active, None, true);
        } else {
            let saved = self.suspended_wave.take();
            if let Some(id) = saved["wave"].as_str() {
                self.save_playback();
                retire_background(self, json!({"session_id":id}));
            }
            self.confirm_wave_settings(choice, "Настройки сохранены для следующего запуска волны");
        }
    }

    fn confirm_wave_settings(&self, choice: Choice, status: &str) {
        let stored = json!({"repeat_policy":2, "options":choice.options, "preset":choice.preset});
        self.save_preferences(&[("wave_tuning", stored)], &[]);
        self.wave_tuning.confirmed.replace(choice);
        self.wave_tuning.requested.take();
        self.wave_tuning.display(status);
    }

    pub(super) fn reconcile_saved_preset(&self, saved: &Value, removed: Option<&str>) {
        let confirmed = self.wave_tuning.confirmed();
        let Some(preset) = &confirmed.preset else { return };
        let id = preset["id"].as_str();
        let mut updated = confirmed.clone();
        if removed.is_some() && removed == id {
            updated.preset = None;
        } else if saved["id"].as_str() == id && Choice::new(saved["options"].clone()).options == confirmed.options {
            updated.preset = Some(saved.clone());
        } else {
            return;
        }
        let stored = json!({"repeat_policy":2, "options":updated.options, "preset":updated.preset});
        self.save_preferences(&[("wave_tuning", stored)], &[]);
        self.wave_tuning.confirmed.replace(updated);
        self.wave_tuning.display(&self.wave_tuning.status());
    }

    fn finish_wave_request(&self, generation: u64, message: &str, error: bool) {
        if self.wave_tuning.generation.load(Ordering::Relaxed) == generation {
            self.wave_tuning.pending.set(false);
            self.wave_tuning.requested.take();
            self.wave_tuning.display(message);
            self.wave_hint.replace(message.into());
            if self.page.route().as_str() == "wave" {
                self.set_page_loading(false);
                self.render_items();
            }
            self.update_play_control();
            self.notice(message, error);
        }
    }

    pub(super) fn launch_wave(self: &Rc<Self>, choice: Choice, replace: bool, collection: Option<&'static str>, keep_paused: bool) {
        let tuning = &self.wave_tuning;
        let generation = tuning.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let personal = collection.is_none() && choice.options["seed"].is_null();
        tuning.requested.replace(personal.then(|| choice.clone()));
        tuning.pending.set(true);
        self.show_wave_progress("Подбираем треки…");
        self.update_play_control();
        let session = self.wave.borrow().clone();
        let source = self.source_request.generation();
        let manual = self.manual_wave_queue();
        let queued: Vec<_> = manual.iter().take(50).map(|track| track.reference.clone()).collect();
        let mut excluded: HashSet<_> = manual.into_iter().map(|track| track.reference).collect();
        if replace && let Some(current) = self.current.borrow().as_ref() {
            excluded.insert(current.reference.clone());
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(100), move || {
            let Some(ui) = weak.upgrade() else { return };
            let latest = ui.wave_tuning.generation.clone();
            if latest.load(Ordering::Relaxed) != generation { return; }
            let api = ui.api.clone();
            let request = choice.clone();
            let (send, receive) = async_channel::bounded(1);
            if !ui.net.run(move || {
                let origin = if request.options["seed"].is_null() { "home_card" } else { "track_menu" };
                let policy = &request.options["language_policy"];
                let deadline = Instant::now() + Duration::from_secs(20);
                let current = || latest.load(Ordering::Relaxed) == generation;
                if !current() { return; }
                let body = request.body(origin, true);
                let mut response = api.post_with_status("/api/wave/start", body.clone(), remaining(deadline));
                if matches!(response, Err((Some(401), _))) && current() && api.login().is_ok() {
                    if !current() { return; }
                    response = api.post_with_status("/api/wave/start", body, remaining(deadline));
                }
                let mut value = match response {
                    Ok(value) => value,
                    Err((Some(409), _)) if request.preset.is_none() && request.options["seed"].is_null() => {
                        let _ = send.send_blocking(Err("wave_needs_artists".into()));
                        return;
                    }
                    Err((Some(401), _)) => {
                        let _ = send.send_blocking(Err("Вход в HomeMusic не восстановился. Проверьте подключение в настройках.".into()));
                        return;
                    }
                    Err((Some(409), _)) => {
                        let _ = send.send_blocking(Err("Версия пресета изменилась. Выберите его заново.".into()));
                        return;
                    }
                    Err((_, message)) => {
                        let message = if Instant::now() >= deadline { "Волна не ответила вовремя".into() } else { message };
                        let _ = send.send_blocking(Err(message));
                        return;
                    }
                };
                let selection_timeout = || {
                    if policy["mode"] == "strict" || !request.options["mood"].is_null()
                        || request.options["tuning"]["strict_genre"] == true
                    {
                        "Не удалось подтвердить совпадения за 20 секунд. Измените фильтры или повторите подбор."
                    } else {
                        "Подбор занял больше 20 секунд. Повторите запуск волны."
                    }
                };
                let initial = value.clone();
                let result = (|| {
                    if let Some(preset) = &request.preset
                        && (value["preset_id"] != preset["id"] || value["preset_revision"] != preset["revision"])
                    {
                        return Err("Версия пресета изменилась. Выберите его заново.".into());
                    }
                    loop {
                        if !current() { return Err(String::new()); }
                        if !request.options["mood"].is_null() && value["mood"] != request.options["mood"] {
                            return Err("Сервер не подтвердил выбранное настроение".into());
                        }
                        if policy["mode"] == "strict" {
                            api::confirm_wave_policy(value.clone(), policy)?;
                        }
                        let tracks: Vec<_> = api::tracks(&value["tracks"]).into_iter()
                            .filter(|track| !excluded.contains(&track.reference)).collect();
                        if !tracks.is_empty() { return Ok((value, tracks)); }
                        if value["pending"] != true || Instant::now() >= deadline {
                            if value["deficit"] == "mood_candidates_exhausted" {
                                return Err("Пока нет треков с подтверждённым настроением. Попробуйте изменить фильтры.".into());
                            }
                            if value["deficit"] == "genre_candidates_exhausted" {
                                return Err("Нет новых треков с подтверждённым жанром. Измените фильтр жанра.".into());
                            }
                            if value["deficit"] == "language_candidates_exhausted" {
                                return Err("Нет новых треков с подтверждённым языком вокала. Измените фильтр языка.".into());
                            }
                            if value["pending"] == true {
                                return Err(selection_timeout().into());
                            }
                            return Err("Подходящих новых треков пока нет".into());
                        }
                        let Some(id) = value["session_id"].as_str() else { return Err("Сервер не открыл сессию волны".into()); };
                        std::thread::sleep(remaining(deadline).min(Duration::from_millis(500)));
                        if Instant::now() >= deadline { return Err(selection_timeout().into()); }
                        if !current() { return Err(String::new()); }
                        value = api.post_with_status(&format!("/api/wave/{id}/next"), json!({
                            "append":true,"queued":queued,"played":[],"buffer_revision":value["buffer_revision"]
                        }), remaining(deadline)).map_err(|(_, message)| {
                            if Instant::now() >= deadline { selection_timeout().into() } else { message }
                        })?;
                    }
                })();
                if result.is_err() { retire(&api, &initial); }
                let _ = send.send_blocking(result);
            }) {
                ui.finish_wave_request(generation, "Подбор занят. Повторите попытку.", true);
                return;
            }
            glib::MainContext::default().spawn_local(async move {
                let result = receive.recv().await;
                let Some(ui) = weak.upgrade() else { return };
                let unchanged = || {
                    ui.wave_tuning.generation.load(Ordering::Relaxed) == generation
                        && *ui.wave.borrow() == session
                        && (replace || ui.source_request.generation() == source)
                };
                let (value, tracks) = match result {
                    Ok(Ok((value, tracks))) if unchanged() => (value, tracks),
                    Ok(Ok((value, _))) => {
                        retire_background(&ui, value);
                        ui.finish_wave_request(generation, "", false);
                        return;
                    }
                    Ok(Err(message)) if unchanged() => {
                        if message == "wave_needs_artists" && !replace {
                            ui.finish_wave_request(generation, "", false);
                            ui.receive_wave_needs_artists(ui.page.generation());
                        } else {
                            ui.finish_wave_request(generation, &message, true);
                        }
                        return;
                    }
                    _ => {
                        ui.finish_wave_request(generation, "", false);
                        return;
                    }
                };
                ui.show_wave_progress("Ищем доступный источник…");
                ui.prepare_wave_track(generation, choice, value, tracks, session, source, replace, collection, keep_paused);
            });
        });
    }

    fn prepare_wave_track(
        self: &Rc<Self>, generation: u64, choice: Choice, value: Value, candidates: Vec<Track>,
        session: Option<String>, source: u64, replace: bool, collection: Option<&'static str>, keep_paused: bool,
    ) {
        let weak = Rc::downgrade(self);
        let mut candidates: VecDeque<_> = candidates.into_iter().collect();
        let latest = move |ui: &Ui| {
            ui.wave_tuning.is_latest(generation) && *ui.wave.borrow() == session
                && (replace || ui.source_request.generation() == source)
        };
        glib::MainContext::default().spawn_local(async move {
            let deadline = Instant::now() + Duration::from_secs(22);
            let mut last_error = "Аудио волны не загрузилось".to_owned();
            for attempt in 0..5 {
                let Some(ui) = weak.upgrade() else { return };
                if !latest(&ui) || Instant::now() >= deadline { break; }
                let Some(track) = candidates.pop_front() else { break };
                let selected = ui.pinned(track);
                let (reference, _) = ui.playback_source(&selected);
                let requested = reference.clone();
                let api = ui.api.clone();
                let (send, receive) = async_channel::bounded(1);
                if !ui.net.run(move || {
                    let result = if requested.starts_with("local-file:") {
                        audio_sources::resolve_local(&requested)
                    } else {
                        api.query_with_timeout("/api/listen", &[("ref", &requested), ("full", "1")],
                            remaining(deadline).min(Duration::from_secs(5)))
                    };
                    let _ = send.send_blocking(result);
                }) {
                    last_error = "Поиск аудио занят. Повторите попытку.".into();
                    break;
                }
                drop(ui);
                let Ok(result) = receive.recv().await else { break };
                let Some(ui) = weak.upgrade() else { return };
                if !latest(&ui) { break; }
                if ui.playback_source(&selected).0 != reference {
                    candidates.push_front(selected);
                    continue;
                }
                let resolved = match result {
                    Ok(value) if value["kind"] == "preview" => {
                        last_error = "Для записей волны доступны только превью.".into();
                        continue;
                    }
                    Ok(value) => value,
                    Err(message) => { last_error = message; continue; }
                };
                let player = Player::new().ok().filter(|player| {
                    let buffer = read_pref("audio_buffer").as_u64().unwrap_or(0);
                    if let Some(path) = resolved["local_path"].as_str() {
                        return player.load_local(std::path::Path::new(path), true, buffer);
                    }
                    let Some(path) = resolved["stream_url"].as_str() else { return false };
                    let mut url = format!("{}{path}", ui.api.base);
                    if path.starts_with("/api/listen/stream?") {
                        url.push_str("&compare=1&full=1");
                        if read_pref("audio_quality") == "mobile" { url.push_str("&q=mobile"); }
                    }
                    player.load(&url, &ui.api.cookie(), true, buffer)
                });
                drop(ui);
                let Some(player) = player else { continue };
                let until = (Instant::now() + Duration::from_secs(if attempt == 0 { 8 } else { 5 })).min(deadline);
                loop {
                    let Some(ui) = weak.upgrade() else { return };
                    if !latest(&ui) { break; }
                    if ui.playback_source(&selected).0 != reference {
                        candidates.push_front(selected);
                        break;
                    }
                    if player.ready() {
                        ui.commit_wave(choice, value, selected, candidates.into_iter().collect(),
                            (player, resolved), collection, keep_paused);
                        return;
                    }
                    if player.take_failure() || Instant::now() >= until { break; }
                    drop(ui);
                    glib::timeout_future(Duration::from_millis(40)).await;
                }
            }
            if let Some(ui) = weak.upgrade() {
                let current = latest(&ui);
                retire_background(&ui, value);
                ui.finish_wave_request(generation, if current { &last_error } else { "" }, current);
            }
        });
    }

    fn manual_wave_queue(&self) -> Vec<Track> {
        self.queue.borrow().iter().enumerate()
            .filter(|(index, _)| *index > self.index.get() && *index <= self.user_queue_end.get())
            .map(|(_, track)| track.clone())
            .collect()
    }

    fn show_wave_progress(&self, text: &str) {
        self.wave_tuning.display(text);
        self.wave_hint.replace(text.into());
        self.set_notice(text, false, false);
    }

    fn commit_wave(
        self: &Rc<Self>, choice: Choice, value: Value, selected: Track, tracks: Vec<Track>,
        prepared: (Player, Value), collection: Option<&'static str>, keep_paused: bool,
    ) {
        let manual = self.manual_wave_queue();
        let personal = collection.is_none() && choice.options["seed"].is_null();
        let items = std::iter::once(selected.clone()).chain(tracks.iter().cloned())
            .map(Item::Track).collect::<Vec<_>>();
        let mut seen: HashSet<_> = manual.iter().map(|track| track.reference.clone()).collect();
        seen.insert(selected.reference.clone());
        let paused = keep_paused && self.player.flag("pause");
        if self.started.replace(false) {
            self.report("selected_other");
        }
        self.invalidate_continuation();
        if personal {
            self.suspended_wave.take();
        } else {
            self.leave_wave();
        }
        self.accept_wave_session(&value);
        self.set_queue_source(collection.unwrap_or(if personal { "Моя волна" } else { "Волна по треку" }));
        self.user_queue_end.set(manual.len());
        let mut queue = vec![selected];
        queue.extend(manual);
        queue.extend(tracks.into_iter().filter(|track| seen.insert(track.reference.clone())));
        self.queue_original.replace(queue.clone());
        self.queue.replace(queue);
        self.wave_tuning.pending.set(false);
        if self.page.route().as_str() == "wave" {
            self.set_page_loading(false);
        }
        if personal {
            let status = if value["deficit"] == "mood_candidates_exhausted" {
                "Мало треков с подтверждённым настроением."
            } else { "" };
            self.confirm_wave_settings(choice, status);
        } else {
            self.wave_tuning.requested.take();
            self.wave_tuning.display("");
        }
        if self.page.route().as_str() == "wave" || (self.page.route().as_str() == "wave_preview" && personal
            && self.title.text() == "Моя волна") {
            self.preview_wave.replace(value);
            self.set_items(items);
        }
        self.open_queue_entry_with(0, None, paused, Some(prepared));
        self.notice("", false);
        self.save_playback();
    }


}

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))
}

impl Ui {
    pub(super) fn receive_wave_needs_artists(self: &Rc<Self>, generation: Generation) {
        if self.wave_start_request.get() == Some(generation) {
            self.wave_start_request.set(None);
            self.update_play_control();
        }
        if generation == self.page.generation() {
            self.taste.wave_needs_artists.set(true);
            self.show_taste(true);
            self.navigate("home", false);
        }
    }
}

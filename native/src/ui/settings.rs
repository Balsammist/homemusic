use super::*;

const SECTIONS: [(&str, &str); 8] = [
    ("Внешний вид", "preferences-system-symbolic"),
    ("Воспроизведение", "audio-volume-high-symbolic"),
    ("Библиотека", "folder-music-symbolic"),
    ("Загрузки", "folder-download-symbolic"),
    ("Сочетания клавиш", "input-keyboard-symbolic"),
    ("Соединение", "network-wired-symbolic"),
    ("Навигация", "go-home-symbolic"),
    ("Тексты песен", "text-x-generic-symbolic"),
];

const APPEARANCE: &[&str] = &[
    "theme_mode",
    "text_size",
    "interface_font",
    "compact",
    "motion_mode",
    "progress_status",
    "shape",
    "slider",
    "accent",
    "sidebar_width",
    "right_panel_width",
    "deep_dark",
    "persistent_card_play",
    "palette_source",
    "theme_seed",
    "palette_variant",
    "progress_style",
    "volume_style",
    "wave_height",
    "wave_length",
    "wave_speed",
    "wave_transition_speed",
    "cover_style",
    "player_tone",
    "player_button_shape",
    "transport_motion",
    "player_album_line",
    "player_cover_fit",
    "system_window_frame",
    "queue_layout",
];
const LYRICS: &[&str] = &[
    "lyrics_size",
    "lyrics_size_px",
    "lyrics_spacing",
    "lyrics_spacing_ratio",
    "lyrics_alignment",
    "lyrics_focus",
    "lyrics_follow",
    "lyrics_seek",
    "lyrics_offset",
    "lyrics_active_alignment",
    "lyrics_agents",
    "lyrics_show_background",
    "lyrics_neutral",
    "lyrics_animation",
    "lyrics_camera",
    "lyrics_word_animation",
    "lyrics_in_player",
    "lyrics_live_in_player",
    "lyrics_hide_status",
    "lyrics_real_timing",
    "lyrics_soft_focus",
    "lyrics_prefer_words",
    "lyrics_lrclib",
    "lyrics_lrcred",
    "lyrics_kugou",
    "lyrics_simpmusic",
    "lyrics_betterlyrics",
    "lyrics_unison",
    "lyrics_provider_first",
    "lyrics_romanize",
    "lyrics_romanize_main",
    "lyrics_romanize_script",
    "lyrics_subtitle_size",
    "lyrics_subtitle_px",
    "lyrics_translation",
    "lyrics_source_translation",
    "lyrics_translate_language",
    "lyrics_translate_formality",
    "lyrics_deepl_key",
];
const DOWNLOADS: &[&str] = &["download_artwork", "download_lyrics", "download_info"];
const MAX_QUEUE_DISPLAY_LIMIT: u64 = 1000;

thread_local! {
    static LYRIC_SETTINGS_REVISION: Cell<u64> = const { Cell::new(0) };
    static LYRIC_PREVIEW_PROBE: RefCell<Value> = const { RefCell::new(Value::Null) };
}

pub(super) fn lyrics_preview_probe() -> Value {
    LYRIC_PREVIEW_PROBE.with(|probe| probe.borrow().clone())
}

pub(super) fn queue_display_limit() -> usize {
    read_pref("queue_display_limit")
        .as_u64()
        .unwrap_or(50)
        .clamp(1, MAX_QUEUE_DISPLAY_LIMIT) as usize
}

const START_PAGES: &[&str] = &["home", "library", "likes", "playlists", "downloads", "last"];
const START_LABELS: &[&str] = &[
    "Главная",
    "Библиотека",
    "Любимые треки",
    "Плейлисты",
    "Загрузки",
    "Последний открытый раздел",
];
pub(super) const SEARCH_SCOPES: &[&str] = &["Каталог", "Файлы", "Перезаливы"];
pub(super) const SEARCH_KINDS: &[&str] = &[
    "Все результаты",
    "Треки",
    "Альбомы",
    "Исполнители",
    "В библиотеке",
];

pub(super) fn default_search_scope() -> u32 {
    pref_index("default_search_scope", 0, SEARCH_SCOPES.len() as u64)
}

pub(super) fn default_search_kind() -> u32 {
    pref_index("default_search_kind", 0, SEARCH_KINDS.len() as u64)
}

pub(super) fn default_collection_view() -> u32 {
    pref_index("default_collection_view", 0, 2)
}

fn startup_page() -> String {
    let page = read_pref("startup_page");
    if page.as_str() == Some("last") {
        return remembered_page(&read_pref("last_page"))
            .unwrap_or("home")
            .to_string();
    }
    remembered_page(&page).unwrap_or("home").to_string()
}

fn remembered_page(page: &Value) -> Option<&str> {
    page.as_str().filter(|page| START_PAGES[..5].contains(page))
}

pub(super) fn right_panel_startup() -> Option<bool> {
    match read_pref("right_panel_startup").as_str() {
        Some("show") => Some(true),
        Some("hide") => Some(false),
        _ => None,
    }
}

type Binding = (gdk::Key, gdk::ModifierType);

#[derive(Clone, Copy)]
enum Shortcut {
    Search,
    Settings,
    Details,
    Play,
    Next,
    Restart,
    Queue,
    Back,
    Forward,
}

const SHORTCUTS: [(Shortcut, &str, &str, &str); 9] = [
    (Shortcut::Search, "search", "Поиск", "<Control>k"),
    (
        Shortcut::Settings,
        "settings",
        "Настройки",
        "<Control>comma",
    ),
    (
        Shortcut::Details,
        "details",
        "Сведения о треке",
        "<Control>l",
    ),
    (Shortcut::Play, "play", "Воспроизвести / пауза", "space"),
    (Shortcut::Next, "next", "Следующий трек", "<Control>Right"),
    (
        Shortcut::Restart,
        "restart",
        "В начало трека",
        "<Control>Left",
    ),
    (Shortcut::Queue, "queue", "Открыть очередь", "<Control>q"),
    (Shortcut::Back, "back", "Предыдущая страница", "<Alt>Left"),
    (
        Shortcut::Forward,
        "forward",
        "Следующая страница",
        "<Alt>Right",
    ),
];

#[derive(Clone, Copy, Default)]
enum Connection {
    #[default]
    Unchecked,
    Checking,
    Connected,
    Disconnected,
}

impl Connection {
    fn description(self) -> &'static str {
        match self {
            Self::Unchecked => "Соединение ещё не проверено",
            Self::Checking => "Подключаемся к HomeMusic…",
            Self::Connected => "Сервер доступен · сеанс активен",
            Self::Disconnected => "Не удалось подключиться к серверу",
        }
    }
}

pub(super) struct Settings {
    section: Cell<u32>,
    palette_preferences: RefCell<Vec<Value>>,
    shortcuts: RefCell<Vec<Binding>>,
    connection: Cell<Connection>,
    connection_label: glib::WeakRef<gtk::Label>,
    retry_button: glib::WeakRef<gtk::Button>,
    authenticated: Cell<bool>,
    pub(super) record_history: Cell<bool>,
    last_page: RefCell<String>,
}

impl Settings {
    pub(super) fn new() -> Self {
        let saved = read_pref("shortcuts");
        let defaults = || {
            SHORTCUTS
                .iter()
                .map(|(_, _, _, key)| gtk::accelerator_parse(*key).unwrap())
        };
        let shortcuts: Vec<_> = SHORTCUTS
            .iter()
            .zip(defaults())
            .map(|((_, id, _, _), fallback)| {
                saved[*id]
                    .as_str()
                    .and_then(gtk::accelerator_parse)
                    .map(|(key, mods)| normalize(key, mods))
                    .filter(|binding| allowed(*binding))
                    .unwrap_or(fallback)
            })
            .collect();
        let shortcuts = if bindings_conflict(&shortcuts) {
            defaults().collect()
        } else {
            shortcuts
        };
        Self {
            section: Cell::new(0),
            palette_preferences: RefCell::new(Vec::new()),
            shortcuts: RefCell::new(shortcuts),
            connection: Cell::new(Connection::Unchecked),
            connection_label: glib::WeakRef::new(),
            retry_button: glib::WeakRef::new(),
            authenticated: Cell::new(false),
            record_history: Cell::new(pref_bool("record_history", true)),
            last_page: RefCell::new(
                remembered_page(&read_pref("last_page"))
                    .unwrap_or("home")
                    .to_string(),
            ),
        }
    }

    fn set_connection(&self, connection: Connection) {
        self.connection.set(connection);
        if let Some(label) = self.connection_label.upgrade() {
            label.set_text(connection.description());
        }
        if let Some(button) = self.retry_button.upgrade() {
            button.set_sensitive(!matches!(connection, Connection::Checking));
        }
    }
}

impl Ui {
    pub(super) fn save_preferences(&self, values: &[(&str, Value)], remove: &[&str]) -> bool {
        match crate::config::update_settings(values, remove) {
            Ok(()) => {
                if values.iter().any(|(key, _)| LYRICS.contains(key)) || remove.iter().any(|key| LYRICS.contains(key)) {
                    LYRIC_SETTINGS_REVISION.with(|revision| revision.set(revision.get().wrapping_add(1)));
                }
                if values.iter().any(|(key, _)| *key == "lyrics_offset") || remove.contains(&"lyrics_offset") {
                    self.now_lyrics.refresh_offset(self.current.borrow().as_ref());
                }
                true
            }
            Err(error) => {
                self.notice(&format!("Не удалось сохранить настройки · {error}"), true);
                false
            }
        }
    }

    pub(super) fn preferences(self: &Rc<Self>) {
        self.navigate("settings", false);
    }

    pub(super) fn download_preferences(self: &Rc<Self>) {
        self.settings.section.set(3);
        self.preferences();
    }

    pub(super) fn show_preferences(self: &Rc<Self>) {
        let content = vbox(20);
        content.add_css_class("settings-page");
        content.set_margin_top(6);
        content.set_margin_bottom(28);
        content.set_margin_start(20);
        content.set_margin_end(20);
        let search = gtk::SearchEntry::new();
        search.set_widget_name("settings-search");
        search.set_placeholder_text(Some("Поиск по настройкам"));
        search.update_property(&[gtk::accessible::Property::Label("Поиск по настройкам")]);
        content.append(&search);

        let navigation = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(SECTIONS.len() as u32)
            .column_spacing(6)
            .row_spacing(6)
            .build();
        navigation.add_css_class("settings-navigation");
        content.append(&navigation);

        let pages = gtk::Stack::new();
        pages.set_widget_name("settings-pages");
        pages.set_hhomogeneous(false);
        pages.set_vhomogeneous(false);
        let results = vbox(18);
        results.set_widget_name("settings-results");
        pages.add_named(&results, Some("results"));
        let stage = motion::Stage::wrap(&pages);
        stage.set_widget_name("settings-motion-stage");
        content.append(&stage);
        let mut first = None;
        for (index, (title, icon)) in SECTIONS.iter().enumerate() {
            let tab = gtk::ToggleButton::new();
            tab.set_widget_name(&format!("settings-section-{index}"));
            tab.add_css_class("settings-tab");
            tab.update_property(&[gtk::accessible::Property::Label(title)]);
            let contents = hbox(8);
            let icon = gtk::Image::from_icon_name(icon);
            icon.set_pixel_size(16);
            contents.append(&icon);
            contents.append(&label(title, ""));
            tab.set_child(Some(&contents));
            if let Some(first) = &first {
                tab.set_group(Some(first));
            } else {
                first = Some(tab.clone());
            }
            tab.set_active(index as u32 == self.settings.section.get());
            let u = Rc::downgrade(self);
            let body = pages.downgrade();
            let search = search.downgrade();
            let stage = stage.downgrade();
            tab.connect_clicked(move |tab| {
                let (Some(u), Some(body), Some(search)) =
                    (u.upgrade(), body.upgrade(), search.upgrade())
                else {
                    return;
                };
                tab.set_active(true);
                let previous = u.settings.section.replace(index as u32);
                let searching = body.visible_child_name().as_deref() == Some("results");
                search.set_text("");
                if previous != index as u32 || searching {
                    if let Some(stage) = stage.upgrade() {
                        stage.transition(motion::Transition::Lateral(index as isize - previous as isize), u.motion_mode.get());
                    }
                    u.render_settings_section(index, &body);
                    u.settings_view.vadjustment().set_value(0.);
                }
            });
            navigation.insert(&tab, -1);
            if let Some(wrapper) = tab.parent() {
                wrapper.set_focusable(false);
            }
        }
        let u = Rc::downgrade(self);
        let body = pages.downgrade();
        search.connect_search_changed(move |search| {
            if let (Some(u), Some(body)) = (u.upgrade(), body.upgrade()) {
                let query = search.text().to_lowercase();
                let terms: Vec<_> = query.split_whitespace().collect();
                let showing_results = body.visible_child_name().as_deref() == Some("results");
                if terms.is_empty() {
                    if showing_results {
                        u.render_settings_section(u.settings.section.get() as usize, &body);
                        motion::page(&body, u.motion_mode.get());
                    }
                } else if let Some(results) = body.child_by_name("results").and_downcast::<gtk::Box>() {
                    if !showing_results {
                        for index in 0..SECTIONS.len() {
                            if let Some(page) = body.child_by_name(&index.to_string()) {
                                body.remove(&page);
                            }
                        }
                    }
                    u.render_settings_results(&results, &terms);
                    body.set_visible_child(&results);
                }
            }
        });
        self.render_settings_section(self.settings.section.get() as usize, &pages);
        self.settings_view.set_child(Some(&content));
        self.settings_view.vadjustment().set_value(0.);
        if crate::config::read_settings().is_err() {
            self.notice(
                "Не удалось прочитать файл настроек · проверьте формат JSON и права доступа",
                true,
            );
        }
    }

    pub(super) fn settings_section(&self) -> u32 {
        self.settings.section.get()
    }

    fn render_settings_section(self: &Rc<Self>, section: usize, stack: &gtk::Stack) {
        let name = section.to_string();
        if stack.child_by_name(&name).is_none() {
            let page = vbox(18);
            self.build_settings_section(section, &page);
            stack.add_named(&page, Some(&name));
        }
        stack.set_visible_child_name(&name);
        if let Some(results) = stack.child_by_name("results").and_downcast::<gtk::Box>() {
            clear_settings_body(&results);
            results.remove_css_class("settings-results");
        }
    }

    fn build_settings_section(self: &Rc<Self>, section: usize, page: &gtk::Box) {
        page.append(&label(SECTIONS[section].0, "section-title"));
        match section {
            0 => self.appearance_settings(page),
            1 => self.playback_settings(page),
            2 => self.library_settings(page),
            3 => self.download_settings(page),
            4 => self.shortcut_settings(page),
            5 => self.connection_settings(page),
            6 => self.navigation_settings(page),
            7 => self.lyric_settings(page),
            _ => unreachable!(),
        }
    }

    fn render_settings_results(self: &Rc<Self>, page: &gtk::Box, terms: &[&str]) {
        if !page.has_css_class("settings-results") {
            clear_settings_body(page);
            page.add_css_class("settings-results");
            for section in 0..SECTIONS.len() {
                let body = vbox(12);
                self.build_settings_section(section, &body);
                page.append(&body);
            }
            page.append(&label("Настройки не найдены", "muted"));
        }
        let mut child = page.first_child();
        let mut found = false;
        for (title, _) in SECTIONS {
            let body = child.and_downcast::<gtk::Box>().unwrap();
            child = body.next_sibling();
            let matches = filter_settings(&body, &title.to_lowercase(), terms);
            body.set_visible(matches);
            found |= matches;
        }
        if let Some(empty) = child {
            empty.set_visible(!found);
        }
    }

    pub(super) fn apply_appearance(self: &Rc<Self>) {
        let settings = Value::Object(crate::config::read_settings().unwrap_or_default());
        self.apply_preferences_appearance(&settings);
    }

    pub(super) fn apply_transport_motion(&self, preference: &Value) {
        let preset = self.motion_mode.get();
        let mode = match preference.as_u64() {
            Some(1) => 2,
            Some(2) => 1,
            Some(3) => 0,
            _ => preset,
        };
        let enabled = mode != 0 && motion::enabled(preset);
        for (class, active) in [
            ("transport-expressive", enabled && mode == 2),
            ("transport-no-icon-motion", !enabled),
        ] {
            if active {
                self.window.add_css_class(class);
            } else {
                self.window.remove_css_class(class);
            }
        }
    }

    fn apply_preferences_appearance(&self, settings: &Value) {
        let progress = progress_style(settings);
        let bars_changed = material::Bars::from_settings(settings, progress).install();
        let cover = settings["cover_style"].as_u64().unwrap_or_default();
        for (class, active) in [
            ("compact", settings["compact"].as_bool().unwrap_or(false)),
            ("interface-google-sans", settings["interface_font"].as_u64().unwrap_or(0) == 0),
            ("expressive", settings["shape"].as_u64() == Some(1)),
            ("md-slider", progress == 3),
            ("progress-line", progress == 1),
            ("progress-wave", progress == 2),
            ("rounded-artwork", cover == 1),
            ("square-artwork", cover == 2),
            ("player-tonal", settings["player_tone"].as_u64() == Some(1)),
            (
                "player-elevated",
                settings["player_tone"].as_u64() == Some(2),
            ),
            (
                "player-play-rect",
                settings["player_button_shape"].as_u64() == Some(1),
            ),
            (
                "player-play-tonal",
                settings["player_button_shape"].as_u64() == Some(2),
            ),
            (
                "persistent-card-play",
                settings["persistent_card_play"].as_bool().unwrap_or(false),
            ),
        ] {
            if active {
                self.window.add_css_class(class);
            } else {
                self.window.remove_css_class(class);
            }
        }
        let motion_mode = settings["motion_mode"].as_u64().unwrap_or(1).min(2) as u32;
        self.motion_mode.set(motion_mode);
        motion::apply(&self.window.clone().upcast(), motion_mode);
        self.apply_transport_motion(&settings["transport_motion"]);
        self.status_level.set(settings["progress_status"].as_u64().unwrap_or(2).min(2) as u32);
        self.update_status_visibility();
        let framed = settings["system_window_frame"].as_bool().unwrap_or(false);
        self.window.set_decorated(framed);
        let close = self
            .top_bar
            .end_widget()
            .and_downcast::<gtk::Box>()
            .and_then(|row| row.last_child())
            .filter(|child| child.has_css_class("custom-window-close"));
        if let Some(close) = close {
            close.set_visible(!framed);
        }
        self.lyrics_button
            .set_visible(settings["lyrics_in_player"].as_bool().unwrap_or(true));
        self.now_lyrics.configure(self, settings);
        self.mini_album
            .set_visible(settings["player_album_line"].as_bool().unwrap_or(true));
        self.mini_picture.set_content_fit(
            if settings["player_cover_fit"].as_bool().unwrap_or(true) {
                gtk::ContentFit::Cover
            } else {
                gtk::ContentFit::Contain
            },
        );
        let palette = [
            "palette_source", "palette_variant", "theme_seed", "theme_mode",
            "accent", "deep_dark", "text_size", "interface_font",
        ].into_iter().map(|key| settings[key].clone()).collect::<Vec<_>>();
        if self.settings.palette_preferences.replace(palette.clone()) != palette {
            if settings["palette_source"].as_str() == Some("cover") {
                theme::update_cover(&self._theme, &self.mini_picture);
            }
            theme::reload(&self._theme);
        }
        if bars_changed {
            theme::repaint_controls();
        }
        self.timeline.canvas.queue_draw();
    }

    fn appearance_settings(self: &Rc<Self>, page: &gtk::Box) {
        let changes = |u: &Rc<Self>| u.apply_appearance();
        let colors = group(page, "Цвета");
        self.choice(
            &colors,
            "Тема",
            "Системная тема следует настройкам рабочего стола.",
            "theme_mode",
            &["Системная", "Светлая", "Тёмная"],
            match read_pref("theme_mode").as_str() {
                Some("light") => 1,
                Some("dark") => 2,
                _ => 0,
            },
            |index| json!(["system", "light", "dark"][index as usize]),
            changes,
        );
        self.palette_settings(&colors);
        self.toggle(
            &colors,
            "Почти чёрный фон",
            "Затемняет фон и панели в тёмной теме.",
            "deep_dark",
            false,
            |u, _| u.apply_appearance(),
        );
        let interface = group(page, "Интерфейс");
        self.choice(
            &interface,
            "Вид очереди",
            "В режиме с разделами отдельно видны текущий трек, ручная очередь и продолжение списка.",
            "queue_layout",
            &["Единый список", "С разделами"],
            pref_index("queue_layout", 0, 2),
            |index| json!(index),
            |u| u.fill_queue_panel(),
        );
        self.choice(
            &interface,
            "Шрифт интерфейса",
            "Google Sans и Roboto поставляются с HomeMusic.",
            "interface_font",
            &["Google Sans", "Roboto", "Noto Sans", "Системный"],
            pref_index("interface_font", 0, 4),
            |index| json!(index),
            changes,
        );
        self.choice(
            &interface,
            "Размер текста",
            "",
            "text_size",
            &["Мелкий", "Обычный", "Крупный"],
            pref_index("text_size", 1, 3),
            |index| json!(index),
            changes,
        );
        self.choice(
            &interface,
            "Анимации",
            "",
            "motion_mode",
            &["Выключены", "Стандартные", "Выразительные"],
            self.motion_mode.get(),
            |index| json!(index),
            changes,
        );
        self.motion_preview(&interface);
        self.choice(
            &interface,
            "Статус в левом нижнем углу",
            "Сообщения о ходе операций и их результате.",
            "progress_status",
            &["Скрыт", "Только ошибки", "Все сообщения"],
            pref_index("progress_status", 2, 3),
            |index| json!(index),
            changes,
        );
        self.toggle(
            &interface,
            "Плотные списки",
            "Уменьшает высоту строк в списках треков.",
            "compact",
            false,
            |u, _| u.apply_appearance(),
        );
        self.toggle(
            &interface,
            "Всегда показывать кнопки воспроизведения",
            "Кнопки остаются видны на обложках без наведения курсора.",
            "persistent_card_play",
            false,
            |u, _| u.apply_appearance(),
        );
        self.toggle(
            &interface,
            "Системная рамка окна",
            "Показывает заголовок и рамку рабочего стола.",
            "system_window_frame",
            false,
            |u, _| u.apply_appearance(),
        );
        let player = group(page, "Плеер");
        let initial = progress_style(&Value::Object(
            crate::config::read_settings().unwrap_or_default(),
        ));
        self.choice(
            &player,
            "Форма шкалы перемотки",
            "XS и S — размеры ползунка Material 3 Expressive.",
            "progress_style",
            material::SEEK_STYLES,
            initial,
            |index| json!(index),
            changes,
        );
        self.choice(
            &player,
            "Цвет контейнера",
            "Фон и элементы плеера меняются вместе.",
            "player_tone",
            &["Surface", "Secondary container", "Surface container high"],
            pref_index("player_tone", 0, 3),
            |index| json!(index),
            changes,
        );
        self.choice(
            &player,
            "Кнопка воспроизведения",
            "Форма и цвет кнопки Play/Pause.",
            "player_button_shape",
            &[
                "Заполненная",
                "Заполненная · более выраженные углы",
                "Тональная",
            ],
            pref_index("player_button_shape", 0, 3),
            |index| json!(index),
            changes,
        );
        self.choice(
            &player,
            "Анимация кнопок плеера",
            "Стандартный пресет анимирует значки. Выразительный также меняет размеры кнопок. Общий режим без анимаций действует и здесь.",
            "transport_motion",
            &["По пресету", "Выразительная", "Только значки", "Выключена"],
            pref_index("transport_motion", 0, 4),
            |index| json!(index),
            changes,
        );
        self.choice(
            &player,
            "Появление и затухание волны",
            "Скорость перехода между волной и прямой на шкале перемотки.",
            "wave_transition_speed",
            &["Медленно", "Обычно", "Быстро"],
            pref_index("wave_transition_speed", 1, 3),
            |index| json!(index),
            changes,
        );
        self.toggle(
            &player,
            "Название альбома в плеере",
            "Добавляет третью строку под исполнителем внизу окна.",
            "player_album_line",
            true,
            |u, _| u.apply_appearance(),
        );
        let preview_playing = Rc::new(Cell::new(true));
        let volume_preview = material::volume_preview(preview_playing.clone());
        append_preview(&player, "Предпросмотр плеера", &material::player_preview(preview_playing, &volume_preview));

        let sliders = group(page, "Громкость и волна");
        self.choice(
            &sliders, "Шкала громкости", "Форма регулятора в нижней панели.", "volume_style",
            material::SEEK_STYLES, pref_index("volume_style", 1, 4), |index| json!(index), changes,
        );
        append_preview(&sliders, "Предпросмотр громкости", &volume_preview);
        for (title, key, options) in [
            ("Высота волны", "wave_height", ["Низкая", "Средняя", "Высокая"]),
            ("Длина волны", "wave_length", ["Короткая", "Средняя", "Длинная"]),
            ("Движение волны", "wave_speed", ["Неподвижная", "Плавная", "Быстрая"]),
        ] {
            self.choice(&sliders, title, "Действует на обе шкалы со стилем «Волна».", key,
                &options, pref_index(key, 1, 3), |index| json!(index), changes);
        }

        let covers = group(page, "Обложки");
        self.choice(
            &covers,
            "Форма обложек",
            "Выразительный вариант сохраняет фигурные обложки миксов и волн.",
            "cover_style",
            &["Выразительная", "Скруглённый квадрат", "Квадрат"],
            pref_index("cover_style", 0, 3),
            |index| json!(index),
            changes,
        );
        self.toggle(
            &covers,
            "Заполнять мини-обложку",
            "Обрезает края вместо показа исходных пропорций.",
            "player_cover_fit",
            true,
            |u, _| u.apply_appearance(),
        );
        let art = artwork::cover(&[], 9, 56);
        art.set_halign(gtk::Align::Start);
        append_preview(&covers, "Предпросмотр обложки", &art);
        self.reset_section(
            page,
            "Сбросить оформление",
            APPEARANCE,
            |u| {
                u.sidebar_width.set(240);
                u.right_width.set(280);
                u.apply_appearance();
                u.update_panels();
            },
        );
    }

    fn motion_preview(self: &Rc<Self>, group: &gtk::Box) {
        let sample = vbox(8);
        sample.set_halign(gtk::Align::Start);
        sample.set_width_request(280);
        let pages = gtk::Stack::new();
        let overview = hbox(8);
        overview.set_valign(gtk::Align::Center);
        let entry = hbox(8);
        entry.add_css_class("motion-sample-panel");
        entry.append(&symbol("folder-music-symbolic"));
        entry.append(&label("Альбом", "settings-row-title"));
        overview.append(&entry);
        let album = hbox(12);
        album.add_css_class("motion-sample-panel");
        album.append(&symbol("folder-music-symbolic"));
        let captions = vbox(2);
        captions.append(&label("Альбом", "settings-row-title"));
        captions.append(&label("Трек · 3:24", "small"));
        album.append(&captions);
        pages.add_named(&overview, Some("overview"));
        pages.add_named(&album, Some("album"));
        let stage = motion::Stage::wrap(&pages);
        stage.set_widget_name("motion-preview-stage");
        sample.append(&stage);

        let actions = hbox(8);
        actions.set_widget_name("motion-preview-pages");
        actions.add_css_class("player");
        actions.add_css_class("player-preview");
        let play = icon_button("media-playback-start-symbolic", "Воспроизвести", "primary large-play");
        let face = material::TransportFace::new(&play);
        let shuffle = gtk::ToggleButton::new();
        material::transport_mode_icon(shuffle.upcast_ref(), "media-playlist-shuffle-symbolic");
        set_action_label(shuffle.upcast_ref(), "Перемешивание");
        let toggle = |play: &gtk::Button, face: &material::TransportFace, playing| {
            if playing {
                play.add_css_class("transport-playing");
            } else {
                play.remove_css_class("transport-playing");
            }
            face.update(playing, false);
            set_action_label(play, if playing { "Пауза" } else { "Воспроизвести" });
        };
        let face = Rc::new(face);
        let action_face = face.clone();
        play.connect_clicked(move |play| {
            toggle(play, &action_face, !play.has_css_class("transport-playing"));
        });
        actions.append(&play);
        actions.append(&shuffle);
        sample.append(&motion::surface(&actions));

        let replay = button("Показать переход", None, "tonal");
        replay.set_widget_name("motion-preview-replay");
        replay.set_halign(gtk::Align::Start);
        let ui = Rc::downgrade(self);
        let origin = RefCell::new(None::<motion::Origin>);
        replay.connect_clicked(move |_| {
            let Some(ui) = ui.upgrade() else { return };
            let mode = ui.motion_mode.get();
            let opening = pages.visible_child_name().as_deref() == Some("overview");
            if opening {
                origin.replace(if motion::container_enabled(mode) { stage.origin(&entry) } else { None });
            }
            let transition = origin.borrow().clone().map_or(motion::Transition::Section, |origin| {
                motion::Transition::Container(origin, !opening)
            });
            stage.transition(transition, mode);
            pages.set_visible_child_name(if opening { "album" } else { "overview" });
            toggle(&play, &face, opening);
            shuffle.set_active(opening);
            motion::page(&actions, mode);
        });
        sample.append(&replay);
        append_preview(group, "Предпросмотр анимации", &sample);
    }

    fn palette_settings(self: &Rc<Self>, colors: &gtk::Box) {
        let apply = |u: &Rc<Self>| u.apply_appearance();
        let source = self.choice(
            colors,
            "Источник палитры",
            "Quickshell следует рабочему столу. Два других источника строят палитру Material 3.",
            "palette_source",
            &["Quickshell", "Свой цвет", "Обложка трека"],
            match read_pref("palette_source").as_str() {
                Some("custom") => 1,
                Some("cover") => 2,
                _ => 0,
            },
            |index| json!(["quickshell", "custom", "cover"][index as usize]),
            apply,
        );

        let dialog = gtk::ColorDialog::builder()
            .title("Исходный цвет палитры")
            .with_alpha(false)
            .modal(true)
            .build();
        let picker = gtk::ColorDialogButton::new(Some(dialog));
        picker.add_css_class("tonal");
        picker.set_widget_name("pref-theme_seed");
        let initial = read_pref("theme_seed");
        let seed = theme::seed_color(&initial);
        picker.set_rgba(&gdk::RGBA::parse(seed).expect("validated color seed"));
        let restored = Rc::new(Cell::new(picker.rgba()));

        let hex = gtk::Entry::new();
        hex.set_width_chars(8);
        hex.set_max_length(18);
        hex.set_text(seed);
        hex.set_widget_name("palette-hex");
        hex.update_property(&[gtk::accessible::Property::Label("Код цвета HEX")]);
        let input = hbox(8);
        input.append(&hex);
        input.append(&picker);
        colors.append(&row(
            "Исходный цвет",
            "Выберите цвет или введите HEX и нажмите Enter.",
            &input,
        ));
        let weak_hex = hex.downgrade();
        let u = Rc::downgrade(self);
        let saved = restored.clone();
        picker.connect_rgba_notify(move |picker| {
            let rgba = picker.rgba();
            if rgba == saved.get() {
                return;
            }
            let channel = |value: f32| (255. * value).round() as u8;
            let seed = format!(
                "#{:02X}{:02X}{:02X}",
                channel(rgba.red()),
                channel(rgba.green()),
                channel(rgba.blue())
            );
            if let Some(u) = u.upgrade()
                && u.save_preferences(&[("theme_seed", json!(seed))], &[])
            {
                saved.set(rgba);
                if let Some(hex) = weak_hex.upgrade() {
                    hex.set_text(&seed);
                }
                u.apply_appearance();
                return;
            }
            picker.set_rgba(&saved.get());
        });
        let u = Rc::downgrade(self);
        let weak_picker = picker.downgrade();
        hex.connect_activate(move |hex| {
            let value = hex.text();
            let value = value.trim();
            let valid = value.len() == 7
                && value.starts_with('#')
                && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit());
            if valid && let Some(picker) = weak_picker.upgrade() {
                let rgba = gdk::RGBA::parse(value).expect("validated color seed");
                picker.set_rgba(&rgba);
            } else if let Some(u) = u.upgrade() {
                u.notice("Введите цвет в формате #RRGGBB", true);
            }
        });

        let variant = self.choice(
            colors,
            "Стиль палитры",
            "Алгоритм Material Color Utilities для выбранного цвета или обложки.",
            "palette_variant",
            &[
                "Tonal Spot",
                "Vibrant",
                "Expressive",
                "Monochrome",
                "Neutral",
                "Fidelity",
                "Content",
                "Rainbow",
                "Fruit Salad",
            ],
            pref_index("palette_variant", 0, 9),
            |index| json!(index),
            apply,
        );
        let enabled = source.selected() == 1;
        input.set_sensitive(enabled);
        variant.set_sensitive(source.selected() != 0);
        let weak_input = input.downgrade();
        let weak_variant = variant.downgrade();
        source.connect_selected_notify(move |control| {
            let enabled = control.selected() == 1;
            if let Some(input) = weak_input.upgrade() {
                input.set_sensitive(enabled);
            }
            if let Some(variant) = weak_variant.upgrade() {
                variant.set_sensitive(control.selected() != 0);
            }
        });

        let preview = hbox(6);
        preview.add_css_class("palette-preview");
        preview.append(&label("Акцент", "palette-sample-primary"));
        preview.append(&label("Тональная", "palette-sample-tonal"));
        preview.append(&label("Фон", "palette-sample-surface"));
        append_preview(&colors, "Предпросмотр палитры", &preview);
    }

    fn lyric_settings(self: &Rc<Self>, page: &gtk::Box) {
        let display = group(page, "Оформление текста");
        let appearance = LyricsAppearance::current();
        let preview = self.lyrics_settings_preview(appearance);
        append_preview(&display, "Предпросмотр текста", &preview);
        let update = |u: &Rc<Self>| {
            let settings = Value::Object(crate::config::read_settings().unwrap_or_default());
            u.now_lyrics.configure(u, &settings);
        };
        for (title, key, min, max, step, initial) in [
            ("Размер текста", "lyrics_size_px", 10., 40., 1., appearance.size as f64),
            ("Интервал в длинных строках", "lyrics_spacing_ratio", 1., 2.5, 0.1, appearance.spacing),
            ("Размер дополнительного текста", "lyrics_subtitle_px", 10., 40., 1., appearance.subtitle_size as f64),
        ] {
            let control = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, step);
            control.set_widget_name(&format!("pref-{key}"));
            control.set_draw_value(true);
            control.set_width_request(164);
            control.set_value(initial);
            let saved = Cell::new(initial);
            let ui = Rc::downgrade(self);
            let update = update.clone();
            control.connect_value_changed(move |control| {
                let value = (control.value() / step).round() * step;
                let value = (value * 10.).round() / 10.;
                if (saved.get() - value).abs() < 0.001 {
                    return;
                }
                if let Some(ui) = ui.upgrade()
                    && ui.save_preferences(&[(key, json!(value))], &[])
                {
                    saved.set(value);
                    update(&ui);
                } else {
                    control.set_value(saved.get());
                }
            });
            display.append(&row(title, "", &control));
        }
        self.choice(
            &display, "Выравнивание", "", "lyrics_alignment",
            &["По левому краю", "По центру", "По правому краю"],
            pref_index("lyrics_alignment", 1, 3), |index| json!(index), update.clone(),
        );
        let update_focus = update.clone();
        self.toggle(
            &display,
            "Приглушать соседние строки",
            "Текущая строка остаётся самой заметной.",
            "lyrics_focus",
            true,
            move |ui, _| update_focus(ui),
        );
        self.choice(
            &display,
            "Выравнивание активной строки",
            "Расположение строки, которая звучит сейчас.",
            "lyrics_active_alignment",
            &[
                "Как остальной текст",
                "По левому краю",
                "По центру",
                "По правому краю",
            ],
            pref_index("lyrics_active_alignment", 0, 4),
            |index| json!(index),
            update.clone(),
        );
        self.choice(
            &display,
            "Цвет текста",
            "",
            "lyrics_neutral",
            &["Акцент темы", "Нейтральный"],
            u32::from(pref_bool("lyrics_neutral", false)),
            |index| json!(index == 1),
            update.clone(),
        );
        self.choice(
            &display,
            "Стиль анимации",
            "",
            "lyrics_animation",
            &["Apple Music", "Braccato", "Expressive", "Простая", "Без анимации"],
            LyricsStyle::current().choice(),
            |index| json!([2, 3, 4, 1, 0][index as usize]),
            update.clone(),
        );
        self.choice(
            &display,
            "Движение текста",
            "Выразительная прокрутка добавляет плавное движение соседних строк.",
            "lyrics_camera",
            &["Стандартное", "Выразительное", "Без анимации"],
            pref_index("lyrics_camera", 1, 3),
            |index| json!(index),
            |_| {},
        );
        self.choice(
            &display,
            "Когда анимировать слова",
            "Для текста с таймингами строк можно приблизительно рассчитать время каждого слова.",
            "lyrics_word_animation",
            &["Всегда", "Только с таймингами слов", "Никогда"],
            pref_index("lyrics_word_animation", 0, 3),
            |index| json!(index),
            update.clone(),
        );
        self.toggle(
            &display,
            "Разделять голоса",
            "Второй голос выравнивается к противоположному краю, если источник пометил голоса.",
            "lyrics_agents",
            true,
            |_, _| {},
        );
        self.toggle(
            &display,
            "Всегда показывать фоновые строки",
            "Показывать бэк-вокал вместе с основным текстом, даже когда он не звучит.",
            "lyrics_show_background",
            false,
            |_, _| {},
        );
        self.toggle(
            &display,
            "Размывать дальние строки",
            "Степень размытия растёт с расстоянием от текущей строки.",
            "lyrics_soft_focus",
            false,
            |_, _| {},
        );
        let sync = group(page, "Синхронизация");
        self.toggle(
            &sync,
            "Автопрокрутка",
            "Показывает текущую строку по мере воспроизведения.",
            "lyrics_follow",
            true,
            |_, _| {},
        );
        self.toggle(
            &sync,
            "Перемотка по строке",
            "Нажатие на строку переносит воспроизведение к ней.",
            "lyrics_seek",
            true,
            |_, _| {},
        );
        self.toggle(
            &sync,
            "Учитывать конец строки",
            "В паузах между строками подсветка исчезает, если источник задал окончание.",
            "lyrics_real_timing",
            false,
            |_, _| {},
        );
        self.toggle(
            &sync,
            "Кнопка текста в плеере",
            "Текст также открывается через сведения о треке.",
            "lyrics_in_player",
            true,
            |u, _| u.apply_appearance(),
        );
        self.toggle(
            &sync,
            "Текущая строка в плеере",
            "Показывает синхронизированный текст в панели «Сейчас играет».",
            "lyrics_live_in_player",
            false,
            |u, _| u.apply_appearance(),
        );
        self.toggle(
            &sync,
            "Скрывать статус в полноэкранном режиме",
            "Убирает строку состояния над текстом.",
            "lyrics_hide_status",
            false,
            |_, _| {},
        );
        let offset = gtk::SpinButton::with_range(-30., 30., 0.1);
        offset.set_widget_name("pref-lyrics_offset");
        offset.set_digits(1);
        offset.set_value(LyricsAppearance::current().offset_seconds);
        let saved = Cell::new(offset.value());
        let u = Rc::downgrade(self);
        offset.connect_value_changed(move |control| {
            let seconds = control.value();
            if (seconds - saved.get()).abs() < 0.01 {
                return;
            }
            if let Some(u) = u.upgrade()
                && u.save_preferences(&[("lyrics_offset", json!(seconds))], &[])
            {
                saved.set(seconds);
            } else {
                control.set_value(saved.get());
            }
        });
        sync.append(&row(
            "Смещение, с",
            "Положительное значение показывает строки раньше.",
            &offset,
        ));
        let sources = group(page, "Поиск текста");
        self.toggle(
            &sources,
            "Предпочитать пословную синхронизацию",
            "Сравнивает ответы включённых источников, чтобы найти пословный тайминг.",
            "lyrics_prefer_words",
            true,
            |u, _| u.now_lyrics.load(u, u.current.borrow().as_ref()),
        );
        let provider_names: Vec<_> = super::lyric_sources::PROVIDERS.iter().map(|(name, _, _)| *name).collect();
        self.choice(
            &sources,
            "Первый источник",
            "При одинаковом качестве текст берётся из приоритетного источника.",
            "lyrics_provider_first",
            &provider_names,
            pref_index("lyrics_provider_first", 0, provider_names.len() as u64),
            |index| json!(index),
            |u| u.now_lyrics.load(u, u.current.borrow().as_ref()),
        );
        for &(name, _, key) in super::lyric_sources::PROVIDERS {
            let description = if key == "lyrics_simpmusic" {
                "Используется для треков с идентификатором YouTube."
            } else {
                ""
            };
            self.toggle(&sources, name, description, key, true, |u, _| u.now_lyrics.load(u, u.current.borrow().as_ref()));
        }
        let translate = group(page, "Перевод");
        self.toggle(
            &translate,
            "Перевод из источника",
            "Показывает перевод, если он входит в полученный текст песни.",
            "lyrics_source_translation",
            true,
            |_, _| {},
        );
        self.choice(
            &translate,
            "Перевод через DeepL",
            "При переводе текст отправляется в DeepL. Для работы нужен ключ API.",
            "lyrics_translation",
            &["Выключен", "По кнопке", "При открытии текста"],
            pref_index("lyrics_translation", 0, 3),
            |index| json!(index),
            |_| {},
        );
        self.choice(
            &translate,
            "Язык перевода",
            "",
            "lyrics_translate_language",
            super::lyric_translation::LANGUAGES,
            pref_index(
                "lyrics_translate_language",
                0,
                super::lyric_translation::LANGUAGES.len() as u64,
            ),
            |index| json!(index),
            |_| {},
        );
        self.choice(
            &translate,
            "Формальность перевода",
            "",
            "lyrics_translate_formality",
            &["По умолчанию", "Менее формально", "Более формально"],
            pref_index("lyrics_translate_formality", 0, 3),
            |index| json!(index),
            |_| {},
        );
        let key = gtk::PasswordEntry::new();
        key.set_widget_name("pref-lyrics_deepl_key");
        let configured = read_pref("lyrics_deepl_key")
            .as_str()
            .is_some_and(|key| !key.is_empty());
        key.set_placeholder_text(Some(if configured {
            "Ключ сохранён"
        } else {
            "Введите ключ"
        }));
        key.update_property(&[gtk::accessible::Property::Label("Ключ DeepL API")]);
        let weak = Rc::downgrade(self);
        key.connect_activate(move |key| {
            if let Some(u) = weak.upgrade() {
                let text = key.text();
                let value = text.trim();
                if value.len() > 256
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
                {
                    u.notice("Проверьте формат ключа DeepL", true);
                    return;
                }
                let saved = if value.is_empty() {
                    u.save_preferences(&[], &["lyrics_deepl_key"])
                } else {
                    u.save_preferences(&[("lyrics_deepl_key", json!(value))], &[])
                };
                if saved {
                    key.set_placeholder_text(Some(if value.is_empty() {
                        "Введите ключ"
                    } else {
                        "Ключ сохранён"
                    }));
                    key.set_text("");
                }
            }
        });
        translate.append(&row(
            "Ключ DeepL API",
            "Нажмите Enter для сохранения. Пустое поле удаляет ключ.",
            &key,
        ));
        let romanize = group(page, "Романизация");
        self.toggle(
            &romanize,
            "Показывать романизацию",
            "Преобразует поддерживаемые письменности в латиницу с помощью ICU.",
            "lyrics_romanize",
            false,
            |_, _| {},
        );
        self.toggle(
            &romanize,
            "Романизация как основной текст",
            "Показывает оригинал под романизацией, если преобразование доступно.",
            "lyrics_romanize_main",
            false,
            |_, _| {},
        );
        self.choice(
            &romanize,
            "Письменность",
            "",
            "lyrics_romanize_script",
            &[
                "Авто",
                "Кириллица",
                "Китайская",
                "Японская",
                "Корейская",
                "Греческая",
                "Арабская",
                "Иврит",
            ],
            pref_index("lyrics_romanize_script", 0, 8),
            |index| json!(index),
            |_| {},
        );
        self.reset_section(
            page,
            "Сбросить настройки текста",
            LYRICS,
            Self::apply_appearance,
        );
    }

    fn lyrics_settings_preview(self: &Rc<Self>, appearance: LyricsAppearance) -> gtk::Box {
        use super::{details::{Lyrics, LyricsSurface}, lyric_sources};
        let preview = vbox(6);
        preview.set_widget_name("lyrics-settings-preview");
        let surface = LyricsSurface::new(appearance);
        surface.scroll.set_widget_name("lyrics-preview-viewport");
        surface.root.set_height_request(320);
        surface.root.add_css_class("lyrics-preview-surface");
        let plain = label("", "plain-lyrics");
        plain.set_wrap(true);
        plain.set_visible(false);
        surface.body.append(&plain);
        let status = label("", "muted");
        status.set_margin_top(12);
        let retry = button("Повторить", None, "tonal");
        retry.set_halign(gtk::Align::Start);
        retry.set_visible(false);
        let provider = label("", "small muted");
        preview.append(&surface.root);
        preview.append(&status);
        preview.append(&retry);
        preview.append(&provider);

        let live = Rc::new(Cell::new(false));
        let position = Rc::new(Cell::new(f64::NAN));
        let offset = Rc::new(Cell::new(0.));
        let moving = Rc::new(Cell::new(false));
        let sample_seek = Rc::new(Cell::new(None::<f64>));
        let last_frame = Rc::new(Cell::new(None::<i64>));
        let ui = Rc::downgrade(self);
        let seek: Rc<dyn Fn(f64)> = {
            let live = live.clone();
            let sample_seek = sample_seek.clone();
            Rc::new(move |seconds| {
                if live.get() {
                    if let Some(ui) = ui.upgrade() {
                        ui.seek_to(seconds);
                    }
                } else {
                    sample_seek.set(Some(seconds));
                }
            })
        };
        let read_position = position.clone();
        let is_moving = moving.clone();
        surface.bind(0, move || read_position.get(), || true, move || is_moving.get(), offset.clone());

        let ui = Rc::downgrade(self);
        preview.connect_map(move |_| {
            if let Some(ui) = ui.upgrade() {
                ui.now_lyrics.set_settings_preview_visible(&ui, true);
            }
        });
        let ui = Rc::downgrade(self);
        let reset_frame = last_frame.clone();
        preview.connect_unmap(move |_| {
            if let Some(ui) = ui.upgrade() {
                ui.now_lyrics.set_settings_preview_visible(&ui, false);
            }
            reset_frame.set(None);
            LYRIC_PREVIEW_PROBE.with(|probe| probe.replace(Value::Null));
        });

        let attempt = Rc::new(Cell::new(0u64));
        let retry_attempt = attempt.clone();
        retry.connect_clicked(move |_| retry_attempt.set(retry_attempt.get().wrapping_add(1)));
        let (send, receive) = async_channel::unbounded();
        let ui = Rc::downgrade(self);
        let mut current_appearance = appearance;
        let mut prefs_revision = None;
        let mut requested = None;
        let mut pending = false;
        let mut sample: Option<Rc<lyric_sources::Match>> = None;
        let mut shown: Option<Rc<lyric_sources::Match>> = None;
        let mut sample_start = 0.;
        let mut sample_position = 0.;

        // GTK tick callbacks take Fn; this closure owns the preview's playback state.
        let update = RefCell::new(move |frame: i64| {
            let Some(ui) = ui.upgrade() else { return glib::ControlFlow::Break; };
            let revision = LYRIC_SETTINGS_REVISION.with(Cell::get);
            let mut restyle = false;
            if prefs_revision != Some(revision) {
                prefs_revision = Some(revision);
                let next_appearance = LyricsAppearance::current();
                restyle = current_appearance != next_appearance;
                current_appearance = next_appearance;
                surface.configure(current_appearance);
            }
            let playing = !ui.player.flag("pause") && !ui.player.flag("idle-active");
            let current = ui.now_lyrics.preview_document().filter(|found| {
                playing && match &found.lyrics {
                    Lyrics::Synced(lines) => lines.iter().any(|line| !line.words.trim().is_empty()),
                    Lyrics::Plain(text) => !text.trim().is_empty(),
                    Lyrics::Notice(_) => false,
                }
            });
            let use_live = current.is_some();
            let was_live = live.replace(use_live);
            let key = attempt.get();
            if !use_live && requested.as_ref() != Some(&key) {
                requested = Some(key);
                sample = None;
                pending = true;
                let send = send.clone();
                if !super::details::reader_workers().run(move || {
                    let result = lyric_sources::preview_sample();
                    let _ = send.send_blocking((key, result));
                }) {
                    pending = false;
                }
            }
            while let Ok((key, result)) = receive.try_recv() {
                if requested.as_ref() == Some(&key) {
                    sample = result.map(Rc::new);
                    pending = false;
                    sample_start = sample.as_ref().and_then(|song| match &song.lyrics {
                        Lyrics::Synced(lines) => lines.iter().find(|line| !line.words.trim().is_empty())
                            .map(|line| line.seconds),
                        _ => None,
                    }).unwrap_or(0.);
                    sample_position = sample_start;
                }
            }

            let next = current.or_else(|| sample.clone());
            let document_changed = match (&shown, &next) {
                (Some(a), Some(b)) => !Rc::ptr_eq(a, b),
                (None, None) => false,
                _ => true,
            };
            if document_changed || restyle || was_live != use_live {
                surface.clear();
                shown = next;
                plain.set_visible(false);
                provider.set_visible(false);
                if let Some(song) = &shown {
                    if !use_live && song.source.is_some() {
                        provider.set_label(lyric_sources::PREVIEW_TITLE);
                        provider.set_visible(true);
                    } else if let Some(source) = song.source.as_ref().and_then(|source| source.name()) {
                        provider.set_label(&format!("Источник текста · {source}"));
                        provider.set_visible(true);
                    }
                    match &song.lyrics {
                        Lyrics::Synced(lines) => surface.populate(lines.clone(), &[], seek.clone(), offset.clone(), 0),
                        Lyrics::Plain(words) => {
                            current_appearance.format_label(&plain);
                            plain.set_label(words);
                            plain.set_visible(true);
                        }
                        Lyrics::Notice(_) => {}
                    }
                }
            }
            let loading = !use_live && pending;
            let unavailable = !loading && shown.is_none();
            status.set_visible(loading || unavailable);
            status.set_label(if loading { "Загружаем текст для предпросмотра…" } else { "Текст для предпросмотра не найден" });
            retry.set_visible(unavailable);
            let elapsed = last_frame.replace(Some(frame))
                .map_or(0., |previous| ((frame - previous) as f64 / 1_000_000.).max(0.));
            if use_live {
                position.set(ui.player.position().unwrap_or(f64::NAN));
                offset.set(ui.now_lyrics.preview_position(0.));
                moving.set(!ui.player.loading());
            } else if let Some(song) = &shown {
                if was_live {
                    sample_position = sample_start;
                }
                let last_cue = match &song.lyrics {
                    Lyrics::Synced(lines) => lines.last()
                        .map_or(0., |line| line.timed_end().unwrap_or(line.seconds + 4.)),
                    _ => 0.,
                };
                let duration = song.duration_s.unwrap_or(last_cue).max(last_cue);
                if let Some(seconds) = sample_seek.take() {
                    sample_start = seconds.clamp(0., duration);
                    sample_position = sample_start;
                } else {
                    sample_position = (sample_position + elapsed).min(duration);
                }
                position.set(sample_position);
                offset.set(current_appearance.offset_seconds);
                moving.set(sample_position < duration);
            } else {
                position.set(f64::NAN);
                moving.set(false);
            }
            if crate::config::test() {
                LYRIC_PREVIEW_PROBE.with(|probe| probe.replace(json!({
                    "live": use_live,
                    "position": position.get().is_finite().then_some(position.get()),
                    "scroll": surface.scroll.vadjustment().value(),
                    "loaded": shown.is_some(),
                    "word_timed_lines": shown.as_ref().map_or(0, |song| match &song.lyrics {
                        Lyrics::Synced(lines) => lines.iter().filter(|line| line.timing.len() >= 2).count(),
                        _ => 0,
                    }),
                })));
            }
            glib::ControlFlow::Continue
        });
        preview.add_tick_callback(move |_, clock| (update.borrow_mut())(clock.frame_time()));
        preview
    }

    fn playback_settings(self: &Rc<Self>, page: &gtk::Box) {
        let reader = group(page, "О треке");
        self.choice(
            &reader,
            "При смене играющего трека",
            "Поведение открытого окна «О треке».",
            "track_reader_follow",
            &["Оставить открытый трек", "Предложить перейти", "Открывать текущий трек"],
            pref_index("track_reader_follow", 1, 3),
            |index| json!(index),
            |_| {},
        );

        let queue = group(page, "Очередь");
        let limit = gtk::SpinButton::with_range(1., MAX_QUEUE_DISPLAY_LIMIT as f64, 1.);
        limit.set_widget_name("pref-queue_display_limit");
        limit.set_value(queue_display_limit() as f64);
        let ui = Rc::downgrade(self);
        let saved = Cell::new(limit.value_as_int());
        limit.connect_value_changed(move |limit| {
            let value = limit.value_as_int();
            if value == saved.get() {
                return;
            }
            if let Some(ui) = ui.upgrade()
                && ui.save_preferences(&[("queue_display_limit", json!(value))], &[])
            {
                saved.set(value);
                ui.reset_queue_display();
                if ui.queue_is_visible() {
                    ui.fill_queue_panel();
                }
                return;
            }
            limit.set_value(f64::from(saved.get()));
        });
        queue.append(&row(
            "Треков в очереди за раз",
            "Кнопка «Показать ещё» добавляет столько же треков к списку.",
            &limit,
        ));
        self.toggle(
            &queue,
            "Продолжать очередь «Моей волной»",
            "Когда закончится последний трек, HomeMusic подберёт следующие.",
            "autoplay",
            true,
            |u, active| u.autoplay.set(active),
        );
        self.toggle(
            &queue,
            "Восстанавливать очередь с паузой",
            "При запуске открывает трек и очередь прошлого сеанса.",
            "restore_playback",
            true,
            |_, _| {},
        );
        self.toggle(
            &queue,
            "Запоминать позицию трека",
            "При восстановлении очереди продолжает с места остановки.",
            "restore_track_position",
            true,
            |_, _| {},
        );
        self.toggle(
            &queue,
            "Сохранять паузу при переключении",
            "При переходе по очереди плеер остаётся на паузе.",
            "keep_paused_on_skip",
            false,
            |_, _| {},
        );
        self.toggle(
            &queue,
            "Не добавлять дубли в очередь",
            "Проверяет текущий и предстоящие треки при ручном добавлении.",
            "prevent_queue_duplicates",
            false,
            |_, _| {},
        );
        self.choice(
            &queue,
            "Шаг перемотки стрелками",
            "Работает, когда шкала перемотки в фокусе.",
            "seek_step",
            &["1 с", "5 с", "10 с", "15 с", "30 с"],
            pref_index("seek_step", 0, 5),
            |index| json!(index),
            |u| u.apply_seek_step(),
        );
        self.action(
            &queue,
            "Открыть очередь",
            "Посмотреть и переставить следующие треки.",
            "view-list-symbolic",
            Self::show_queue,
        );
        self.choice(
            &queue,
            "Язык новой волны",
            "При выборе языка волна подбирает только треки с этим языком вокала.",
            "wave_language_choice",
            WAVE_LANGUAGES,
            self.wave_tuning.selected().language_index(),
            |index| json!(index),
            |ui| {
                let mut choice = ui.wave_tuning.selected();
                choice.preset = None;
                let index = pref_index("wave_language_choice", 0, WAVE_LANGUAGES.len() as u64);
                if index == 4 { return; }
                let saved = wave_payload("home_card", None, index, 0);
                choice.options["language_policy"] = saved["language_policy"].clone();
                ui.change_wave_settings(choice);
            },
        ).set_widget_name("pref-wave_language");
        let sound = group(page, "Звук");
        let volume = gtk::Scale::new(
            gtk::Orientation::Horizontal,
            Some(&self.volume_control.adjustment()),
        );
        volume.set_size_request(112, -1);
        volume.set_draw_value(true);
        volume.set_format_value_func(|_, value| format!("{value:.0} %"));
        volume.set_widget_name("pref-volume");
        sound.append(&row("Громкость", "Меняет громкость плеера.", &volume));
        self.choice(
            &sound,
            "Ограничение громкости",
            "Ограничивает громкость плеера, включая системное управление.",
            "volume_limit",
            &["100 %", "85 %", "70 %", "50 %"],
            pref_index("volume_limit", 0, 4),
            |index| json!(index),
            Self::apply_volume_limit,
        );
        let wheel = gtk::SpinButton::with_range(1., 15., 1.);
        wheel.set_widget_name("pref-volume_wheel_step");
        wheel.set_value(f64::from(material::volume_wheel_step()));
        let ui = Rc::downgrade(self);
        wheel.connect_value_changed(move |wheel| {
            if let Some(ui) = ui.upgrade() {
                ui.save_preferences(&[("volume_wheel_step", json!(wheel.value_as_int()))], &[]);
            }
        });
        sound.append(&row("Шаг колеса громкости", "В процентных пунктах за деление колеса.", &wheel));
        let stream = group(page, "Потоковое аудио");
        self.choice(
            &stream,
            "Качество звука",
            "Применяется со следующего трека.",
            "audio_quality",
            &["Исходное", "Экономия трафика"],
            u32::from(read_pref("audio_quality").as_str() == Some("mobile")),
            |index| json!(["original", "mobile"][index as usize]),
            |_| {},
        );
        self.choice(
            &stream,
            "Буферизация",
            "Размер буфера со следующего трека.",
            "audio_buffer",
            &["Стандартная", "Быстрый запуск", "Нестабильная сеть"],
            pref_index("audio_buffer", 0, 3),
            |index| json!(index),
            |_| {},
        );
        self.reset_section(
            page,
            "Сбросить параметры воспроизведения",
            &[
                "autoplay",
                "restore_playback",
                "restore_track_position",
                "volume_curve_v2",
                "volume",
                "volume_limit",
                "volume_wheel_step",
                "audio_quality",
                "audio_buffer",
                "keep_paused_on_skip",
                "prevent_queue_duplicates",
                "queue_display_limit",
                "track_reader_follow",
                "seek_step",
            ],
            |u| {
                u.autoplay.set(true);
                u.apply_volume_limit();
                u.apply_seek_step();
                u.volume_control.set_value(20.);
                u.reset_queue_display();
                if u.queue_is_visible() {
                    u.fill_queue_panel();
                }
            },
        );
    }

    pub(super) fn apply_seek_step(&self) {
        let seconds = [1., 5., 10., 15., 30.][pref_index("seek_step", 0, 5) as usize];
        self.seek.adjustment().set_step_increment(seconds);
    }

    pub(super) fn apply_volume_limit(self: &Rc<Self>) {
        let limit = [100., 85., 70., 50.][pref_index("volume_limit", 0, 4) as usize];
        let volume = self.volume_control.adjustment();
        volume.configure(
            volume.value(),
            volume.lower(),
            limit,
            volume.step_increment(),
            volume.page_increment(),
            volume.page_size(),
        );
    }

    fn library_settings(self: &Rc<Self>, page: &gtk::Box) {
        let library = group(page, "Представление");
        self.choice(
            &library,
            "Вид новых коллекций",
            "Применяется к альбомам, исполнителям и плейлистам без своего сохранённого вида.",
            "default_collection_view",
            &["Список", "Сетка"],
            default_collection_view(),
            |index| json!(index),
            |_| {},
        );
        self.toggle(
            &library,
            "Разрешить статьи на английском",
            "Если русскоязычная статья недоступна, HomeMusic может открыть английскую.",
            "wiki_english",
            true,
            |_, _| {},
        );
        let history = group(page, "История прослушиваний");
        self.toggle(
            &history,
            "Сохранять прослушивания на сервере",
            "Сервер использует новые прослушивания для истории и персональных рекомендаций.",
            "record_history",
            true,
            |u, active| u.settings.record_history.set(active),
        );
        let imports = group(page, "Перенос музыки");
        self.action(
            &imports,
            "Импорт из Spotify",
            "Перенести библиотеку и плейлисты.",
            "document-import-symbolic",
            Self::import_dialog,
        );
        self.action(
            &imports,
            "Статус импорта Spotify",
            "Проверить выполнение и результат.",
            "view-refresh-symbolic",
            Self::import_status,
        );
        self.reset_section(
            page,
            "Сбросить параметры библиотеки",
            &[
                "wiki_english",
                "list_sorts",
                "list_views",
                "default_collection_view",
                "record_history",
            ],
            |u| u.settings.record_history.set(true),
        );
    }

    fn torrent_account(self: &Rc<Self>, options: &gtk::Box) -> impl Fn(&Value) + use<> {
        const PATH: &str = "/api/downloads/rutracker/account";
        let panel = vbox(8);
        panel.set_visible(false);
        let status = label("Проверяем подключение…", "muted");
        status.set_wrap(true);
        panel.append(&row("Учётная запись RuTracker", "Общая для загрузок на этом сервере.", &status));
        let fields = vbox(8);
        let username = gtk::Entry::new();
        let password = gtk::PasswordEntry::new();
        fields.append(&row("Логин", "", &username));
        fields.append(&row("Пароль", "", &password));
        let captcha = gtk::Picture::new();
        captcha.set_can_shrink(false);
        captcha.set_halign(gtk::Align::Start);
        let answer = gtk::Entry::new();
        let challenge_fields = vbox(8);
        challenge_fields.append(&captcha);
        challenge_fields.append(&row("Код с картинки", "", &answer));
        panel.append(&fields);
        panel.append(&challenge_fields);
        let actions = hbox(8);
        let submit = button("Войти", None, "tonal");
        let refresh = button("Обновить статус", None, "tonal");
        refresh.set_widget_name("torrent-account-refresh");
        status.set_widget_name("torrent-account-status");
        let disconnect = button("Удалить вход…", None, "tonal");
        disconnect.set_widget_name("torrent-account-disconnect");
        let reset = button("Начать заново", None, "tonal");
        actions.append(&submit);
        actions.append(&refresh);
        actions.append(&disconnect);
        actions.append(&reset);
        panel.append(&actions);
        options.append(&panel);
        fields.set_visible(false);
        challenge_fields.set_visible(false);
        submit.set_visible(false);
        disconnect.set_visible(false);
        reset.set_visible(false);

        let state = Rc::new(RefCell::new(Value::Null));
        let render = Rc::new({
            let status = status.downgrade();
            let fields = fields.downgrade();
            let challenge_fields = challenge_fields.downgrade();
            let captcha = captcha.downgrade();
            let answer = answer.downgrade();
            let submit = submit.downgrade();
            let refresh = refresh.downgrade();
            let disconnect = disconnect.downgrade();
            let reset = reset.downgrade();
            move |value: &Value| {
                let (Some(status), Some(fields), Some(challenge_fields), Some(captcha), Some(answer),
                    Some(submit), Some(refresh), Some(disconnect), Some(reset)) = (status.upgrade(), fields.upgrade(),
                    challenge_fields.upgrade(), captcha.upgrade(), answer.upgrade(),
                    submit.upgrade(), refresh.upgrade(), disconnect.upgrade(), reset.upgrade()) else { return };
                let mode = value["status"].as_str().unwrap_or_default();
                let needs_code = mode == "captcha";
                fields.set_visible(mode == "disconnected");
                challenge_fields.set_visible(needs_code);
                submit.set_visible(matches!(mode, "connected" | "expired" | "disconnected" | "captcha"));
                disconnect.set_visible(matches!(mode, "connected" | "expired"));
                reset.set_visible(needs_code);
                refresh.set_label(if needs_code { "Обновить картинку" } else { "Проверить доступ" });
                submit.set_label(match mode {
                    "captcha" => "Подтвердить код",
                    "connected" | "expired" => "Обновить вход",
                    _ => "Войти",
                });
                let image = value["captcha_image"].as_str()
                    .and_then(|image| image.split_once(";base64,"))
                    .filter(|(mime, data)| matches!(*mime, "data:image/gif" | "data:image/png" | "data:image/jpeg")
                        && data.len() <= 350_000)
                    .and_then(|(_, data)| gdk::Texture::from_bytes(
                        &glib::Bytes::from_owned(glib::base64_decode(data))).ok());
                captcha.set_paintable(image.as_ref());
                answer.set_text("");
                let caption = match mode {
                    "connected" => format!("Аккаунт сохранён · {}", text(value, "username")),
                    "expired" => "Сессия истекла. Обновите вход.".into(),
                    "disconnected" => "Вход не выполнен.".into(),
                    "captcha" if image.is_some() => "Введите код с картинки RuTracker.".into(),
                    "captcha" => "Не удалось показать картинку. Обновите её.".into(),
                    "unavailable" | "unconfigured" => text(value, "message"),
                    _ => "Проверьте подключение к RuTracker.".into(),
                };
                if let Some(reason) = value["message"].as_str()
                    && matches!(mode, "connected" | "expired" | "disconnected")
                {
                    status.set_text(&format!("{caption}\n{reason}"));
                } else {
                    status.set_text(&caption);
                }
            }
        });
        let request = Rc::new({
            let ui = Rc::downgrade(self);
            let panel = panel.downgrade();
            let status = status.downgrade();
            let state = state.clone();
            move |payload: Option<Value>| {
                let (Some(ui), Some(panel), Some(status)) = (ui.upgrade(), panel.upgrade(), status.upgrade()) else { return };
                if !panel.is_sensitive() { return; }
                let api = ui.api.clone();
                let (send, receive) = async_channel::bounded(1);
                if !details::reader_workers().run(move || {
                    let timeout = Duration::from_secs(110);
                    let result = match payload {
                        Some(body) => api.post_with_status(PATH, body, timeout).map_err(|(_, message)| message),
                        None => api.get_with_timeout(PATH, timeout),
                    };
                    let _ = send.send_blocking(result);
                }) {
                    status.set_text("Сеть занята. Повторите попытку.");
                    return;
                }
                panel.set_sensitive(false);
                status.set_text("Проверяем подключение RuTracker…");
                let state = state.clone();
                let render = render.clone();
                glib::spawn_future_local(async move {
                    let result = receive.recv().await;
                    panel.set_sensitive(true);
                    match result {
                        Ok(Ok(value)) => {
                            render(&value);
                            state.replace(value);
                        }
                        Ok(Err(message)) => status.set_text(&message),
                        Err(_) => status.set_text("Hub не вернул статус RuTracker."),
                    }
                });
            }
        });
        {
            let request = request.clone();
            let state = state.clone();
            submit.connect_clicked(move |_| {
                let current = state.borrow();
                let payload = match current["status"].as_str() {
                    Some("captcha") => json!({"action": "answer", "challenge": current["challenge"], "answer": answer.text().as_str()}),
                    Some("connected" | "expired") => json!({"action": "reauth"}),
                    _ => {
                        let data = json!({"action": "login", "username": username.text().as_str(),
                                          "password": password.text().as_str()});
                        password.set_text("");
                        data
                    }
                };
                request(Some(payload));
            });
        }
        {
            let request = request.clone();
            let state = state.clone();
            refresh.connect_clicked(move |_| {
                let current = state.borrow();
                request(Some(if current["status"] == "captcha" {
                    json!({"action": "refresh", "challenge": current["challenge"]})
                } else {
                    json!({"action": "check"})
                }));
            });
        }
        {
            let request = request.clone();
            let state = state.clone();
            let window = self.window.downgrade();
            disconnect.connect_clicked(move |_| {
                let Some(window) = window.upgrade() else { return };
                let current = state.borrow();
                let Some(confirmation) = current["confirmation"].as_str().map(String::from) else {
                    request(None);
                    return;
                };
                let dialog = gtk::AlertDialog::builder()
                    .message(format!("Удалить вход RuTracker для {}?", text(&current, "username")))
                    .detail("Все пользователи этого Hub потеряют доступ к RuTracker. Для повторного входа могут понадобиться пароль и капча. Чтобы временно выключить загрузки, используйте переключатель в настройках.")
                    .buttons(["Отмена", "Удалить вход"])
                    .cancel_button(0).default_button(0).modal(true).build();
                let request = request.clone();
                dialog.choose(Some(&window), None::<&gio::Cancellable>, move |answer| {
                    if matches!(answer, Ok(1)) {
                        request(Some(json!({"action": "disconnect", "confirmation": confirmation})));
                    }
                });
            });
        }
        {
            let request = request.clone();
            reset.connect_clicked(move |_| request(None));
        }
        let started = Cell::new(false);
        move |value| {
            let visible = value["manage_account"] == true;
            let configured = value["configured"] == true;
            panel.set_visible(visible);
            if visible && !started.replace(true) {
                if configured {
                    request(None);
                } else {
                    status.set_text("На этом сервере HomeMusic не настроен загрузчик RuTracker.");
                }
            }
        }
    }

    fn torrent_settings(self: &Rc<Self>, page: &gtk::Box) {
        let options = group(page, "RuTracker");
        let status = label("Получаем настройки аккаунта…", "muted");
        status.set_wrap(true);
        options.append(&status);
        let account = self.torrent_account(&options);
        let switches = Rc::new(RefCell::new(Vec::<(&str, gtk::Switch)>::new()));
        let loading = Rc::new(Cell::new(false));
        for (key, title, explanation) in [
            ("enabled", "Загрузки с RuTracker", "BitTorrent использует прямое подключение с IP РФ."),
            ("flac", "Скачивать FLAC", "Показывает загрузку FLAC в источниках аудио."),
            ("mp3", "Скачивать MP3", "Добавляет RuTracker MP3 в выбор источника загрузки."),
            ("fallback", "Пробовать запасные раздачи", "Продолжает поиск, если первая раздача недоступна или запись не совпадает."),
            ("reuse", "Проверять знакомые раздачи первыми", "Использует раздачи, из которых уже скачаны треки исполнителя."),
            ("seeding", "Раздавать скачанное", "Сохраняет оригинальные части новых раздач в пределах заданных лимитов."),
        ] {
            let switch = gtk::Switch::new();
            switch.set_widget_name(&format!("torrent-settings-{key}"));
            switch.set_sensitive(false);
            options.append(&row(title, explanation, &switch));
            switches.borrow_mut().push((key, switch));
        }
        let rate = gtk::SpinButton::with_range(16., 20480., 16.);
        rate.set_value(256.);
        rate.set_widget_name("torrent-seed-speed");
        let storage = gtk::SpinButton::with_range(1., 128., 1.);
        storage.set_value(4.);
        storage.set_widget_name("torrent-seed-storage");
        options.append(&row("Скорость отдачи, КиБ/с", "Лимит для всех ваших раздач.", &rate));
        options.append(&row("Хранилище отдачи, ГиБ", "Изменение лимита применяется к новым блокам.", &storage));
        let save_limits = button("Сохранить лимиты", None, "tonal");
        save_limits.set_widget_name("torrent-seed-save");
        save_limits.set_sensitive(false);
        options.append(&save_limits);
        let restore = button("Проверить старые загрузки", None, "tonal");
        restore.set_widget_name("torrent-seed-restore");
        restore.set_sensitive(false);
        let restore_status = label("", "muted");
        restore_status.set_widget_name("torrent-seed-restore-result");
        restore_status.set_wrap(true);
        restore_status.set_selectable(true);
        let report = gtk::Expander::new(Some("Результат проверки оригиналов"));
        report.set_child(Some(&restore_status));
        report.set_visible(false);
        options.append(&restore);
        options.append(&report);
        let ui = Rc::downgrade(self);
        let report_display = report.downgrade();
        let restore_display = restore_status.downgrade();
        restore.connect_clicked(move |button| {
            let (Some(u), Some(report), Some(status)) = (ui.upgrade(), report_display.upgrade(), restore_display.upgrade()) else { return };
            let api = u.api.clone();
            let (send, receive) = async_channel::bounded(1);
            if !details::reader_workers().run(move || {
                let result = api.post_with_status("/api/downloads/rutracker/seeding/restore", json!({}), Duration::from_secs(120));
                let _ = send.send_blocking(result);
            }) { return; }
            button.set_sensitive(false);
            report.set_visible(true);
            report.set_expanded(true);
            status.set_text("Сверяем оригинальные байты сохранённых раздач…");
            let button = button.downgrade();
            glib::spawn_future_local(async move {
                match receive.recv().await {
                    Ok(Ok(value)) => {
                        let rows = value["results"].as_array().into_iter().flatten().map(|item| {
                            let outcome = if item["retained"] == true { "Готов к раздаче" }
                                else { item["error"].as_str().unwrap_or("Оригинал недоступен") };
                            format!("{} · {outcome}", text(item, "title"))
                        }).collect::<Vec<_>>();
                        status.set_text(&if rows.is_empty() { "Нет старых раздач для проверки.".into() } else { rows.join("\n") });
                    }
                    Ok(Err((_, message))) => status.set_text(&message),
                    Err(_) => status.set_text("Hub не вернул результат сверки."),
                }
                if let Some(button) = button.upgrade() { button.set_sensitive(true); }
            });
        });
        let apply = Rc::new({
            let loading = loading.clone();
            let status = status.downgrade();
            let limits = (rate.downgrade(), storage.downgrade(), save_limits.downgrade());
            let restore = restore.downgrade();
            let controls = switches.borrow().iter().map(|(key, widget)| (*key, widget.downgrade())).collect::<Vec<_>>();
            move |value: &Value| {
                loading.set(true);
                let available = value["configured"] == true;
                account(value);
                for (key, widget) in &controls {
                    if let Some(widget) = widget.upgrade() {
                        widget.set_active(value[*key] == true);
                        widget.set_sensitive(value[*key].is_boolean());
                    }
                }
                if let Some(restore) = restore.upgrade() {
                    restore.set_sensitive(available && value["enabled"] == true && value["seeding"] == true);
                }
                if let (Some(rate), Some(storage), Some(save)) = (limits.0.upgrade(), limits.1.upgrade(), limits.2.upgrade()) {
                    rate.set_value(value["seed_upload_kib"].as_f64().unwrap_or(256.));
                    storage.set_value(value["seed_storage_gib"].as_f64().unwrap_or(4.));
                    let enabled = value["enabled"].is_boolean();
                    rate.set_sensitive(enabled);
                    storage.set_sensitive(enabled);
                    save.set_sensitive(enabled);
                }
                loading.set(false);
                if let Some(status) = status.upgrade() {
                    let show_status = !available && value["manage_account"] != true;
                    status.set_text(if show_status { "На Hub не настроен загрузчик RuTracker." } else { "" });
                    status.set_visible(show_status);
                }
            }
        });
        let saved = Rc::new(RefCell::new(Value::Null));
        for (key, widget) in switches.borrow().iter() {
            let key = *key;
            let u = Rc::downgrade(self);
            let loading = loading.clone();
            let apply = apply.clone();
            let saved = saved.clone();
            let options = options.downgrade();
            widget.connect_active_notify(move |widget| {
                if loading.get() { return };
                let (Some(u), Some(options)) = (u.upgrade(), options.upgrade()) else { return };
                let api = u.api.clone();
                let enabled = widget.is_active();
                let (send, receive) = async_channel::bounded(1);
                if !u.net.run(move || {
                    let result = api.post_with_status("/api/downloads/rutracker/settings",
                                                     json!({ (key): enabled }), Duration::from_secs(8));
                    let _ = send.send_blocking(result);
                }) {
                    apply(&saved.borrow());
                    u.notice("Не удалось сохранить настройки RuTracker.", true);
                    return;
                }
                options.set_sensitive(false);
                let apply = apply.clone();
                let saved = saved.clone();
                glib::spawn_future_local(async move {
                    match receive.recv().await {
                        Ok(Ok(value)) => { saved.replace(value); }
                        Ok(Err((_, error))) => u.notice(&error, true),
                        Err(_) => u.notice("Hub не сохранил настройки RuTracker.", true),
                    }
                    apply(&saved.borrow());
                    options.set_sensitive(true);
                });
            });
        }
        let ui = Rc::downgrade(self);
        let apply_limits = apply.clone();
        let limit_state = saved.clone();
        let rate = rate.downgrade();
        let storage = storage.downgrade();
        save_limits.connect_clicked(move |button| {
            let (Some(u), Some(rate), Some(storage)) = (ui.upgrade(), rate.upgrade(), storage.upgrade()) else { return };
            let payload = json!({"seed_upload_kib": rate.value_as_int(), "seed_storage_gib": storage.value_as_int()});
            let api = u.api.clone();
            let (send, receive) = async_channel::bounded(1);
            if !u.net.run(move || {
                let result = api.post_with_status("/api/downloads/rutracker/settings", payload, Duration::from_secs(8));
                let _ = send.send_blocking(result);
            }) { return; }
            button.set_sensitive(false);
            let button = button.downgrade();
            let apply = apply_limits.clone();
            let state = limit_state.clone();
            glib::spawn_future_local(async move {
                match receive.recv().await {
                    Ok(Ok(value)) => {
                        apply(&value);
                        state.replace(value);
                        u.notice("Лимиты отдачи сохранены.", false);
                    }
                    Ok(Err((_, message))) => u.notice(&message, true),
                    Err(_) => u.notice("Hub не сохранил лимиты отдачи.", true),
                }
                if let Some(button) = button.upgrade() { button.set_sensitive(true); }
            });
        });
        let api = self.api.clone();
        let (send, receive) = async_channel::bounded(1);
        if self.net.run(move || {
            let _ = send.send_blocking(api.get_with_timeout("/api/downloads/rutracker/settings", Duration::from_secs(8)));
        }) {
            glib::spawn_future_local(async move {
                match receive.recv().await {
                    Ok(Ok(value)) => {
                        apply(&value);
                        saved.replace(value);
                    }
                    _ => status.set_text("Не удалось загрузить настройки RuTracker."),
                }
            });
        } else {
            apply(&Value::Null);
        }
    }

    fn download_settings(self: &Rc<Self>, page: &gtk::Box) {
        let files = group(page, "Файлы рядом с треком");
        for (title, explanation, key) in [
            (
                "Сохранять обложку",
                "Загружает изображение релиза, если оно найдено.",
                "download_artwork",
            ),
            (
                "Сохранять текст",
                "Скачивает доступный текст песни отдельным файлом.",
                "download_lyrics",
            ),
            (
                "Сохранять сведения",
                "Добавляет файл с информацией о треке.",
                "download_info",
            ),
        ] {
            self.toggle(&files, title, explanation, key, true, |_, _| {});
        }
        self.action(
            &files,
            "Открыть задачи загрузки",
            "Посмотреть состояние скачиваемых треков.",
            "folder-download-symbolic",
            |u| u.navigate("download_jobs", true),
        );
        self.reset_section(page, "Сбросить параметры загрузок", DOWNLOADS, |_| {});
        self.torrent_settings(page);
    }

    fn navigation_settings(self: &Rc<Self>, page: &gtk::Box) {
        let home = group(page, "Разделы на Главной");
        self.toggle(
            &home,
            "Мои миксы дня",
            "Показывает сетку персональных миксов.",
            "home_show_mixes",
            true,
            |_, _| {},
        );
        let startup = group(page, "При запуске");
        let saved = read_pref("startup_page");
        self.choice(
            &startup,
            "Начальный раздел",
            "Куда перейти после подключения к HomeMusic.",
            "startup_page",
            START_LABELS,
            START_PAGES
                .iter()
                .position(|page| saved.as_str() == Some(page))
                .unwrap_or(0) as u32,
            |index| json!(START_PAGES[index as usize]),
            |_| {},
        );
        let current = match right_panel_startup() {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        };
        self.choice(
            &startup,
            "Правая панель при запуске",
            "В автоматическом режиме она открывается в широком окне.",
            "right_panel_startup",
            &["Автоматически", "Показывать", "Скрывать"],
            current,
            |index| json!(["auto", "show", "hide"][index as usize]),
            |u| {
                u.show_details.set(right_panel_startup());
                u.update_panels();
            },
        );
        let search = group(page, "Поиск музыки");
        self.choice(
            &search,
            "Источник по умолчанию",
            "Какой источник открыть для поиска музыки.",
            "default_search_scope",
            SEARCH_SCOPES,
            default_search_scope(),
            |index| json!(index),
            |u| u.search_scope.set_selected(default_search_scope()),
        );
        self.choice(
            &search,
            "Тип результатов в каталоге",
            "",
            "default_search_kind",
            SEARCH_KINDS,
            default_search_kind(),
            |index| json!(index),
            |u| u.search_kind.set_selected(default_search_kind()),
        );
        self.reset_section(
            page,
            "Сбросить параметры навигации",
            &[
                "startup_page",
                "home_show_mixes",
                "right_panel_startup",
                "default_search_scope",
                "default_search_kind",
            ],
            |u| {
                u.show_details.set(None);
                u.update_panels();
                u.search_scope.set_selected(0);
                u.search_kind.set_selected(0);
            },
        );
    }

    fn shortcut_settings(self: &Rc<Self>, page: &gtk::Box) {
        let help = label(
            "Активируйте кнопку сочетания и нажмите клавишу или сочетание. Щёлкните вне кнопки, чтобы отменить запись.",
            "muted",
        );
        help.set_wrap(true);
        page.append(&help);
        let keyboard = group(page, "Клавиатура");
        let mut entries = Vec::new();
        for ((_, id, title, _), (key, mods)) in SHORTCUTS
            .iter()
            .zip(self.settings.shortcuts.borrow().iter().copied())
        {
            let input = button(&gtk::accelerator_get_label(key, mods), None, "tonal shortcut-editor");
            input.set_widget_name(&format!("shortcut-{id}"));
            input.set_width_request(140);
            let draft = Rc::new(Cell::new((key, mods)));
            let recording = Rc::new(Cell::new(false));
            let active = recording.clone();
            input.connect_clicked(move |input| {
                active.set(true);
                input.set_label("Нажмите клавишу…");
            });
            let focus = gtk::EventControllerFocus::new();
            let active = recording.clone();
            let value = draft.clone();
            let field = input.downgrade();
            focus.connect_leave(move |_| {
                if active.replace(false) && let Some(field) = field.upgrade() {
                    let (key, mods) = value.get();
                    field.set_label(&gtk::accelerator_get_label(key, mods));
                }
            });
            input.add_controller(focus);
            let value = draft.clone();
            let field = input.downgrade();
            let active = recording.clone();
            watch_bindings(
                &input,
                move |_| active.get(),
                move |binding| {
                    recording.set(false);
                    value.set(binding);
                    if let Some(field) = field.upgrade() {
                        field.set_label(&gtk::accelerator_get_label(binding.0, binding.1));
                    }
                    glib::Propagation::Stop
                },
            );
            keyboard.append(&row(title, "", &input));
            entries.push(draft);
        }
        let apply = button("Применить сочетания", None, "primary");
        apply.set_widget_name("shortcut-apply");
        apply.set_halign(gtk::Align::Start);
        let u = Rc::downgrade(self);
        apply.connect_clicked(move |_| {
            let Some(u) = u.upgrade() else { return };
            let bindings: Vec<_> = entries.iter().map(|draft| draft.get()).collect();
            if bindings_conflict(&bindings) {
                u.notice("Сочетание уже назначено другому действию", true);
                return;
            }
            let values: serde_json::Map<_, _> = SHORTCUTS
                .iter()
                .zip(&bindings)
                .map(|((_, id, _, _), (key, mods))| {
                    (
                        (*id).into(),
                        json!(gtk::accelerator_name(*key, *mods).as_str()),
                    )
                })
                .collect();
            if u.save_preferences(&[("shortcuts", Value::Object(values))], &[]) {
                *u.settings.shortcuts.borrow_mut() = bindings;
                u.notice("Сочетания сохранены", false);
            }
        });
        page.append(&apply);
        self.reset_section(
            page,
            "Сбросить сочетания",
            &["shortcuts"],
            |u| {
                *u.settings.shortcuts.borrow_mut() = SHORTCUTS
                    .iter()
                    .map(|(_, _, _, key)| gtk::accelerator_parse(*key).unwrap())
                    .collect();
            },
        );
    }

    fn connection_settings(self: &Rc<Self>, page: &gtk::Box) {
        let backend = group(page, "Сервер HomeMusic");
        let state = label(self.settings.connection.get().description(), "");
        state.set_widget_name("connection-status");
        state.set_wrap(true);
        self.settings.connection_label.set(Some(&state));
        let retry = button(
            "Повторить подключение",
            Some("view-refresh-symbolic"),
            "tonal",
        );
        retry.set_widget_name("connection-retry");
        retry.set_sensitive(!matches!(
            self.settings.connection.get(),
            Connection::Checking
        ));
        let u = Rc::downgrade(self);
        retry.connect_clicked(move |_| {
            if let Some(u) = u.upgrade() {
                u.connect_backend();
            }
        });
        self.settings.retry_button.set(Some(&retry));
        backend.append(&row("Статус подключения", "", &state));
        backend.append(&row("Проверка соединения", "", &retry));
        let copy = button("Копировать диагностику", None, "tonal");
        let u = Rc::downgrade(self);
        copy.connect_clicked(move |_| {
            if let Some(u) = u.upgrade() {
                u.window.clipboard().set_text(&format!(
                    "HomeMusic Native {}\nBackend: localhost\n{}",
                    env!("CARGO_PKG_VERSION"),
                    u.settings.connection.get().description()
                ));
                u.notice("Диагностика скопирована", false);
            }
        });
        backend.append(&row(
            "Диагностика",
            "Версия приложения и состояние подключения.",
            &copy,
        ));
        let network = group(page, "Сеть");
        let proxy = gtk::Entry::new();
        proxy.set_width_chars(18);
        proxy.set_placeholder_text(Some("http://127.0.0.1:2080"));
        let saved_proxy = read_pref("proxy");
        proxy.set_text(saved_proxy.as_str().unwrap_or_default());
        network.append(&row("Прокси", "Для новых запросов текстов и сведений об исполнителях. Настройки источников Hub задаются отдельно.", &proxy));
        let save = button("Сохранить прокси", None, "tonal");
        save.set_halign(gtk::Align::Start);
        let u = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            let Some(u) = u.upgrade() else { return };
            let value = proxy.text();
            let value = value.trim();
            let saved = if value.is_empty() {
                u.save_preferences(&[], &["proxy"])
            } else if ureq::Proxy::new(value).is_ok() {
                u.save_preferences(&[("proxy", json!(value))], &[])
            } else {
                u.notice("Укажите корректный URL прокси", true);
                return;
            };
            if saved {
                u.notice("Прокси сохранён · применяется после перезапуска", false);
            }
        });
        page.append(&save);
        self.reset_section(page, "Сбросить адрес прокси", &["proxy"], |_| {});
        let metadata = group(page, "Last.fm");
        let fields = hbox(8);
        let entry = gtk::PasswordEntry::new();
        entry.set_widget_name("pref-lastfm_api_key");
        entry.set_hexpand(true);
        entry.update_property(&[gtk::accessible::Property::Label("Ключ Last.fm API")]);
        entry.set_placeholder_text(Some(if read_pref("lastfm_api_key").as_str().is_some_and(|key| !key.is_empty()) {
            "Ключ сохранён"
        } else {
            "Введите ключ"
        }));
        fields.append(&entry);
        let save = button("Сохранить ключ", None, "tonal");
        let u = Rc::downgrade(self);
        save.connect_clicked(move |_| {
            let Some(u) = u.upgrade() else { return };
            let input = entry.text();
            let key = input.trim();
            if !key.is_empty() && (key.len() > 128 || !key.bytes().all(|byte| byte.is_ascii_alphanumeric())) {
                u.notice("Проверьте формат ключа Last.fm", true);
                return;
            }
            let saved = if key.is_empty() {
                u.save_preferences(&[], &["lastfm_api_key"])
            } else {
                u.save_preferences(&[("lastfm_api_key", json!(key))], &[])
            };
            if saved {
                entry.set_text("");
                entry.set_placeholder_text(Some(if key.is_empty() { "Введите ключ" } else { "Ключ сохранён" }));
            }
        });
        fields.append(&save);
        metadata.append(&row("Ключ API", "Для биографий и числа слушателей. Пустое поле при сохранении удаляет ключ.", &fields));

    }

    pub(super) fn remember_startup_page(&self, page: &str) {
        if START_PAGES[..5].contains(&page) && self.settings.last_page.borrow().as_str() != page {
            self.settings.last_page.replace(page.to_string());
        }
    }

    pub(super) fn save_startup_page(&self) {
        self.save_preferences(
            &[("last_page", json!(*self.settings.last_page.borrow()))],
            &[],
        );
    }

    pub(super) fn backend_ready(&self) -> bool {
        matches!(self.settings.connection.get(), Connection::Connected)
    }

    pub(super) fn connect_backend(self: &Rc<Self>) {
        if matches!(self.settings.connection.get(), Connection::Checking) {
            return;
        }
        self.settings.set_connection(Connection::Checking);
        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.net.run(move || {
            let result = api.login();
            if result.is_ok() {
                let stars = api.get_with_timeout("/api/starred", Duration::from_secs(3));
                let _ = tx.send_blocking(Event::Stars(stars));
            }
            let _ = tx.send_blocking(Event::Login(result));
        }) {
            self.settings.set_connection(Connection::Disconnected);
            self.notice("Не удалось начать подключение · повторите попытку", true);
        }
    }

    pub(super) fn connection_result(self: &Rc<Self>, result: Result<(), String>) {
        if let Err(error) = result {
            self.settings.set_connection(Connection::Disconnected);
            self.notice(&error, true);
            return;
        }
        self.settings.set_connection(Connection::Connected);
        self.notice("", false);
        self.load_sidebar();
        let first = !self.settings.authenticated.replace(true);
        if !first {
            self.invalidate_collection("likes");
            self.invalidate_collection("downloads");
        }
        self.restore_collections();
        let page = self.page.borrow().clone();
        if page.is_empty() {
            self.navigate(&startup_page(), true);
        } else if !matches!(page.as_str(), "settings" | "search") && !page.starts_with("search:") {
            self.navigate(&page, true);
        }
        self.load_collection("likes", false);
        self.load_collection("downloads", false);
        if first && read_pref("restore_playback").as_bool().unwrap_or(true) {
            self.restore_playback();
        }
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.net.run(move || {
            let _ = tx.send_blocking(Event::Recent(api.get("/api/plays/recent?limit=100")));
        });
    }

    pub(super) fn install_shortcuts(self: &Rc<Self>, window: &impl IsA<gtk::Window>) {
        let is_main = window.as_ref() == self.window.upcast_ref::<gtk::Window>();
        let target = window.as_ref().downgrade();
        let target_window = target.clone();
        let ui = Rc::downgrade(self);
        let weak = ui.clone();
        watch_bindings(
            window.as_ref(),
            move |binding| {
                let (Some(window), Some(ui)) = (target.upgrade(), weak.upgrade()) else {
                    return false;
                };
                !gtk::prelude::RootExt::focus(&window).is_some_and(|focus| {
                    focus.is::<gtk::Editable>()
                        || focus.is::<gtk::TextView>()
                        || focus.has_css_class("shortcut-editor")
                        || focus == *ui.search.upcast_ref::<gtk::Widget>()
                        || focus.is_ancestor(&ui.search)
                        || focus.is_ancestor(&ui.taste.widget)
                        || binding.1.is_empty()
                            && matches!(binding.0, gdk::Key::space | gdk::Key::Return | gdk::Key::KP_Enter
                                | gdk::Key::Up | gdk::Key::Down | gdk::Key::Left | gdk::Key::Right
                                | gdk::Key::Home | gdk::Key::End | gdk::Key::Escape)
                            && (focus.is_ancestor(&ui.wave_options)
                                || focus == *ui.wave_relax_language.upcast_ref::<gtk::Widget>()
                                || focus.is_ancestor(&ui.wave_relax_language))
                })
            },
            move |binding| {
                ui.upgrade().map_or(glib::Propagation::Proceed, |ui| {
                    let preview = target_window.upgrade()
                        .and_then(|window| gtk::prelude::RootExt::focus(&window))
                        .is_some_and(|focus| in_player_preview(&focus));
                    let action = ui.handle_shortcut(binding, is_main && !preview && !viewer::inline_active());
                    if preview && binding == (gdk::Key::space, gdk::ModifierType::empty()) {
                        glib::Propagation::Stop
                    } else {
                        action
                    }
                })
            },
        );
    }

    fn handle_shortcut(
        self: &Rc<Self>,
        binding: Binding,
        main_page: bool,
    ) -> glib::Propagation {
        let action = self
            .settings
            .shortcuts
            .borrow()
            .iter()
            .position(|candidate| *candidate == binding);
        let Some(action) = action.map(|index| SHORTCUTS[index].0) else {
            return glib::Propagation::Proceed;
        };
        if !main_page && !matches!(action, Shortcut::Play) {
            return glib::Propagation::Proceed;
        }
        match action {
            Shortcut::Search => {
                self.search.grab_focus();
            }
            Shortcut::Settings => self.preferences(),
            Shortcut::Details => {
                let track = self.current.borrow().clone();
                if let Some(track) = track {
                    self.open_details(track);
                }
            }
            Shortcut::Play => self.toggle_play(),
            Shortcut::Next => self.next(false),
            Shortcut::Restart => {
                self.seek_to(0.);
            }
            Shortcut::Queue => self.show_queue(),
            Shortcut::Back => self.history_step(-1),
            Shortcut::Forward => self.history_step(1),
        }
        glib::Propagation::Stop
    }

    fn reset_section(
        self: &Rc<Self>,
        page: &gtk::Box,
        title: &str,
        keys: &'static [&'static str],
        apply: impl Fn(&Rc<Self>) + 'static,
    ) {
        let reset = button(title, None, "tonal");
        reset.set_widget_name("settings-reset");
        reset.set_halign(gtk::Align::Start);
        let u = Rc::downgrade(self);
        reset.connect_clicked(move |_| {
            if let Some(u) = u.upgrade() {
                if u.save_preferences(&[], keys) {
                    apply(&u);
                    u.show_preferences();
                    if let Some(reset) =
                        find_widget(&u.settings_view.clone().upcast(), "settings-reset")
                    {
                        reset.grab_focus();
                    }
                    u.notice("Настройки раздела сброшены", false);
                }
            }
        });
        page.append(&reset);
    }

    fn toggle(
        self: &Rc<Self>,
        page: &gtk::Box,
        title: &str,
        description: &str,
        key: &'static str,
        fallback: bool,
        apply: impl Fn(&Rc<Self>, bool) + 'static,
    ) {
        let toggle = gtk::Switch::new();
        toggle.set_widget_name(&format!("pref-{key}"));
        toggle.set_active(pref_bool(key, fallback));
        toggle.set_valign(gtk::Align::Center);
        let u = Rc::downgrade(self);
        let saved = Cell::new(toggle.is_active());
        toggle.connect_active_notify(move |toggle| {
            let active = toggle.is_active();
            if active == saved.get() {
                return;
            }
            if let Some(u) = u.upgrade()
                && u.save_preferences(&[(key, json!(active))], &[])
            {
                saved.set(active);
                apply(&u, active);
                return;
            }
            toggle.set_active(saved.get());
        });
        page.append(&row(title, description, &toggle));
    }

    fn choice(
        self: &Rc<Self>,
        page: &gtk::Box,
        title: &str,
        description: &str,
        key: &'static str,
        options: &[&str],
        initial: u32,
        value: impl Fn(u32) -> Value + 'static,
        apply: impl Fn(&Rc<Self>) + 'static,
    ) -> gtk::DropDown {
        let control = ripple::dropdown(options);
        control.set_widget_name(&format!("pref-{key}"));
        control.set_selected(initial);
        let saved = Cell::new(initial);
        let u = Rc::downgrade(self);
        control.connect_selected_notify(move |control| {
            let state = control.selected();
            if state == saved.get() || state == gtk::INVALID_LIST_POSITION {
                return;
            }
            if let Some(u) = u.upgrade() {
                if u.save_preferences(&[(key, value(state))], &[]) {
                    saved.set(state);
                    apply(&u);
                    return;
                }
            }
            control.set_selected(saved.get());
        });
        page.append(&row(title, description, &control));
        control
    }

    fn action(
        self: &Rc<Self>,
        page: &gtk::Box,
        title: &str,
        description: &str,
        icon: &str,
        apply: impl Fn(&Rc<Self>) + 'static,
    ) {
        let action = icon_button(icon, title, "tonal");
        let u = Rc::downgrade(self);
        action.connect_clicked(move |_| {
            if let Some(u) = u.upgrade() {
                apply(&u);
            }
        });
        page.append(&row(title, description, &action));
    }
}

fn progress_style(settings: &Value) -> u32 {
    settings["progress_style"]
        .as_u64()
        .filter(|style| *style <= 3)
        .map(|style| style as u32)
        .unwrap_or_else(|| {
            if settings["slider"].as_u64() == Some(1) {
                3
            } else {
                0
            }
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LyricsStyle {
    None = 0,
    Simple = 1,
    Apple = 2,
    Braccato = 3,
    Expressive = 4,
}

impl LyricsStyle {
    fn saved(value: &Value) -> Self {
        match value.as_u64() {
            Some(0) => Self::None,
            Some(1) => Self::Simple,
            Some(3) => Self::Braccato,
            Some(4) => Self::Expressive,
            _ => Self::Apple,
        }
    }

    fn current() -> Self {
        Self::saved(&read_pref("lyrics_animation"))
    }

    fn choice(self) -> u32 {
        match self {
            Self::Apple => 0,
            Self::Braccato => 1,
            Self::Expressive => 2,
            Self::Simple => 3,
            Self::None => 4,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct LyricsAppearance {
    size: u64,
    spacing: f64,
    alignment: u64,
    active_alignment: Option<u64>,
    agents: bool,
    pub(super) show_background: bool,
    neutral: bool,
    pub(super) soft_focus: bool,
    focus: bool,
    animation: LyricsStyle,
    pub(super) camera: super::lyric_display::CameraMotion,
    word_animation: u64,
    pub(super) real_timing: bool,
    pub(super) hide_status: bool,
    pub(super) romanize: bool,
    pub(super) source_translation: bool,
    pub(super) romanize_main: bool,
    pub(super) romanize_script: usize,
    pub(super) subtitle_size: u64,
    pub(super) follow: bool,
    pub(super) seek: bool,
    pub(super) offset_seconds: f64,
}

impl LyricsAppearance {
    pub(super) fn current() -> Self {
        let value = Value::Object(crate::config::read_settings().unwrap_or_default());
        Self {
            size: value["lyrics_size_px"].as_f64().map(|size| size.clamp(10., 40.).round() as u64)
                .unwrap_or_else(|| value["lyrics_size"].as_u64().map_or(36, |preset| [17, 22, 28][preset.min(2) as usize])),
            spacing: value["lyrics_spacing_ratio"].as_f64().map(|ratio| ratio.clamp(1., 2.5))
                .unwrap_or_else(|| value["lyrics_spacing"].as_u64().map_or(1.3, |preset| [1.1, 1.3, 1.8][preset.min(2) as usize])),
            alignment: value["lyrics_alignment"].as_u64().unwrap_or(1),
            active_alignment: value["lyrics_active_alignment"]
                .as_u64()
                .and_then(|v| v.checked_sub(1)),
            agents: value["lyrics_agents"].as_bool().unwrap_or(true),
            show_background: value["lyrics_show_background"].as_bool().unwrap_or(false),
            neutral: value["lyrics_neutral"].as_bool().unwrap_or(false),
            soft_focus: value["lyrics_soft_focus"].as_bool().unwrap_or(false),
            animation: LyricsStyle::saved(&value["lyrics_animation"]),
            camera: super::lyric_display::CameraMotion::from_choice(
                value["lyrics_camera"].as_u64().unwrap_or(1),
            ),
            word_animation: value["lyrics_word_animation"].as_u64().unwrap_or(0).min(2),
            real_timing: value["lyrics_real_timing"].as_bool().unwrap_or(false),
            hide_status: value["lyrics_hide_status"].as_bool().unwrap_or(false),
            romanize: value["lyrics_romanize"].as_bool().unwrap_or(false),
            source_translation: value["lyrics_source_translation"].as_bool().unwrap_or(true),
            romanize_main: value["lyrics_romanize_main"].as_bool().unwrap_or(false),
            romanize_script: value["lyrics_romanize_script"].as_u64().unwrap_or(0).min(7) as usize,
            subtitle_size: value["lyrics_subtitle_px"].as_f64().map(|size| size.clamp(10., 40.).round() as u64)
                .unwrap_or_else(|| value["lyrics_subtitle_size"].as_u64().map_or(16, |preset| [13, 16, 20][preset.min(2) as usize])),
            focus: value["lyrics_focus"].as_bool().unwrap_or(true),
            follow: value["lyrics_follow"].as_bool().unwrap_or(true),
            seek: value["lyrics_seek"].as_bool().unwrap_or(true),
            offset_seconds: value["lyrics_offset"]
                .as_f64()
                .unwrap_or(0.)
                .clamp(-30., 30.),
        }
    }

    pub(super) fn word_animation(&self, has_timings: bool) -> LyricsStyle {
        match self.word_animation {
            0 => self.animation,
            1 if has_timings => self.animation,
            _ => LyricsStyle::None,
        }
    }

    pub(super) fn neutral_color(&self) -> bool {
        self.neutral
    }

    pub(super) fn decorate(&self, parent: &impl IsA<gtk::Widget>) {
        let parent = parent.as_ref();
        for class in parent.css_classes().iter() {
            if class.starts_with("lyrics-text-px-") || class.starts_with("lyrics-secondary-px-")
                || class.starts_with("lyrics-leading-")
            {
                parent.remove_css_class(class);
            }
        }
        parent.add_css_class(&format!("lyrics-text-px-{}", self.size));
        parent.add_css_class(&format!("lyrics-secondary-px-{}", self.subtitle_size));
        parent.add_css_class(&format!("lyrics-leading-{}", (self.spacing * 10.).round() as u32));
        for (class, active) in [
            ("lyrics-focus", self.focus),
            ("lyrics-neutral", self.neutral),
            ("lyrics-soft-focus", self.soft_focus),
            ("lyrics-braccato", self.word_animation(true) == LyricsStyle::Braccato),
        ] {
            if active {
                parent.add_css_class(class);
            } else {
                parent.remove_css_class(class);
            }
        }
    }

    pub(super) fn format_label(&self, label: &gtk::Label) {
        self.format_line(label, false, false);
    }

    pub(super) fn format_line(&self, label: &gtk::Label, active: bool, alternate: bool) {
        let side = if alternate && self.agents {
            2
        } else if active {
            self.active_alignment.unwrap_or(self.alignment)
        } else {
            self.alignment
        };
        let (alignment, justification) = match side {
            1 => (0.5, gtk::Justification::Center),
            2 => (1., gtk::Justification::Right),
            _ => (0., gtk::Justification::Left),
        };
        label.set_xalign(alignment);
        label.set_justify(justification);
    }
}

fn group(page: &gtk::Box, title: &str) -> gtk::Box {
    let group = vbox(6);
    group.add_css_class("settings-group");
    group.append(&label(title, "settings-group-title"));
    let card = vbox(0);
    card.add_css_class("settings-card");
    group.append(&card);
    page.append(&group);
    card
}

fn row(title: &str, description: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = hbox(12);
    row.add_css_class("settings-row");
    let copy = vbox(3);
    copy.set_hexpand(true);
    let name = label(title, "settings-row-title");
    name.set_wrap(true);
    copy.append(&name);
    if !description.is_empty() {
        let detail = label(description, "small muted");
        detail.set_wrap(true);
        copy.append(&detail);
        control.as_ref().update_property(&[
            gtk::accessible::Property::Label(title),
            gtk::accessible::Property::Description(description),
        ]);
    } else if !control.as_ref().is::<gtk::Label>() {
        control
            .as_ref()
            .update_property(&[gtk::accessible::Property::Label(title)]);
    }
    control.as_ref().set_valign(gtk::Align::Center);
    row.append(&copy);
    row.append(control);
    row
}

fn append_preview(group: &gtk::Box, title: &str, content: &impl IsA<gtk::Widget>) {
    let row = vbox(8);
    row.add_css_class("settings-row");
    row.add_css_class("settings-preview-row");
    row.append(&label(title, "settings-row-title"));
    row.append(content);
    group.append(&row);
}

fn clear_settings_body(page: &gtk::Box) {
    while let Some(child) = page.first_child() {
        page.remove(&child);
    }
}

fn filter_settings(page: &gtk::Box, section: &str, terms: &[&str]) -> bool {
    let mut found = false;
    let mut child = page.first_child();
    while let Some(group) = child {
        child = group.next_sibling();
        if !group.has_css_class("settings-group") {
            continue;
        }
        let title = group
            .first_child()
            .and_downcast::<gtk::Label>()
            .unwrap()
            .text();
        let group_terms = format!("{section} {}", title.to_lowercase());
        let mut group_found = false;
        let mut previews = Vec::new();
        let mut row = group.last_child().and_then(|card| card.first_child());
        while let Some(item) = row {
            row = item.next_sibling();
            let mut searchable = group_terms.clone();
            let mut copy = item.first_child().and_then(|copy| copy.first_child());
            while let Some(line) = copy.and_downcast::<gtk::Label>() {
                searchable.push(' ');
                searchable.push_str(&line.text().to_lowercase());
                copy = line.next_sibling();
            }
            let matches = terms.iter().all(|term| searchable.contains(term));
            if item.has_css_class("settings-preview-row") {
                previews.push(item.clone());
            }
            item.set_visible(matches);
            group_found |= matches;
        }
        for preview in previews {
            preview.set_visible(group_found);
        }
        group.set_visible(group_found);
        found |= group_found;
    }
    found
}

pub(super) fn pref_bool(key: &str, fallback: bool) -> bool {
    read_pref(key).as_bool().unwrap_or(fallback)
}

fn pref_index(key: &str, fallback: u32, count: u64) -> u32 {
    read_pref(key)
        .as_u64()
        .filter(|index| *index < count)
        .map(|index| index as u32)
        .unwrap_or(fallback)
}

fn in_player_preview(widget: &gtk::Widget) -> bool {
    std::iter::successors(Some(widget.clone()), gtk::Widget::parent)
        .any(|widget| widget.has_css_class("interactive-player-preview"))
}


pub(super) const WAVE_LANGUAGES: &[&str] = &[
    "Любой", "Только русский", "Только английский", "Без вокала", "Свой фильтр",
];

pub(super) fn wave_language_index() -> u32 {
    if let Some(index) = read_pref("wave_language_choice").as_u64().filter(|index| *index < 4) {
        return index as u32;
    }
    match read_pref("wave_language").as_u64() {
        Some(1 | 3) => 1,
        Some(2 | 4) => 2,
        Some(5) => 3,
        _ => 0,
    }
}

pub(super) fn wave_mood_index() -> u32 {
    pref_index("wave_mood", 0, 3)
}

fn normalize(key: gdk::Key, mods: gdk::ModifierType) -> Binding {
    let mods = mods & gtk::accelerator_get_default_mod_mask();
    if key == gdk::Key::ISO_Left_Tab {
        return (gdk::Key::Tab, mods | gdk::ModifierType::SHIFT_MASK);
    }
    (key.to_lower(), mods)
}

fn allowed((key, _): Binding) -> bool {
    key != gdk::Key::VoidSymbol && key.name().is_some()
}

fn watch_bindings(
    widget: &impl IsA<gtk::Widget>,
    enabled: impl Fn(Binding) -> bool + 'static,
    activate: impl Fn(Binding) -> glib::Propagation + 'static,
) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let enabled = Rc::new(enabled);
    let activate = Rc::new(activate);
    let modifier = Rc::new(Cell::new(None));
    let pressed = modifier.clone();
    let can_press = enabled.clone();
    let activate_pressed = activate.clone();
    keys.connect_key_pressed(move |controller, key, _, mods| {
        pressed.set(None);
        let binding = normalize(key, mods);
        if !can_press(binding) || !allowed(binding) {
            return glib::Propagation::Proceed;
        }
        if controller
            .current_event()
            .and_then(|event| event.downcast::<gdk::KeyEvent>().ok())
            .is_some_and(|event| event.is_modifier())
        {
            // Wait for release so a modifier can be assigned alone or held as part of a chord.
            pressed.set(Some(binding));
            return glib::Propagation::Proceed;
        }
        activate_pressed(binding)
    });
    keys.connect_key_released(move |_, key, _, _| {
        if let Some(binding) = modifier.get()
            && binding.0 == key.to_lower()
        {
            modifier.set(None);
            if enabled(binding) {
                activate(binding);
            }
        }
    });
    widget.add_controller(keys);
}

fn bindings_conflict(bindings: &[Binding]) -> bool {
    let mut seen = HashSet::new();
    bindings.iter().any(|binding| !seen.insert(*binding))
}

fn find_widget(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if widget.widget_name() == name && widget.is_mapped() {
        return Some(widget.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Some(found) = find_widget(&widget, name) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

pub(super) fn test_widget(name: &str) -> Option<gtk::Widget> {
    gtk::Window::list_toplevels()
        .iter()
        .find_map(|widget| find_widget(widget, name))
}

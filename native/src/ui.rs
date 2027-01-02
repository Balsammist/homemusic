mod artist;
mod artist_mix;
mod artist_preview;
mod audio_sources;
mod artwork;
mod autoscroll;
mod collection_disk;
mod cover_viewer;
mod details;
mod downloads;
mod home_art;
mod imports;
mod layout;
mod lyric_display;
mod lyric_sources;
mod lyric_translation;
mod material;
mod metadata_disk;
mod motion;
mod mpris;
mod pins;
mod playlists;
mod collection_playback;
mod queue;
mod recommendation_events;
mod ripple;
mod search;
mod search_dock;
mod settings;
mod taste;
mod timeline;
mod tray;
mod sources;
mod swipe;
mod ux_probe;
mod workspace;
mod wave_presets;
mod wave_tuning;
mod viewer;
use crate::{
    api::{self, Api, Track},
    audio::Player,
    navigation::{self, Display as CollectionDisplay, Generation, Navigation, PageAction, Revision, Stage},
    theme,
};
use gtk::{gdk, gio, glib, prelude::*};
use search::set_metadata_line;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Job = Box<dyn FnOnce() + Send>;
#[derive(Clone)]
struct Network(mpsc::SyncSender<Job>);
impl Network {
    fn new(n: usize) -> Self {
        Self::with_capacity(n, 256)
    }
    fn with_capacity(n: usize, queued: usize) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Job>(queued);
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..n {
            let rx = rx.clone();
            std::thread::spawn(move || {
                loop {
                    let job = { rx.lock().unwrap().recv() };
                    match job {
                        Ok(j) => j(),
                        Err(_) => break,
                    }
                }
            });
        }
        Self(tx)
    }
    fn run(&self, f: impl FnOnce() + Send + 'static) -> bool {
        self.0.try_send(Box::new(f)).is_ok()
    }
}
#[derive(Clone, PartialEq)]
enum Item {
    Track(Track),
    Card {
        title: String,
        sub: String,
        path: String,
        cover: String,
    },
}
#[derive(PartialEq)]
struct HomeShelves {
    recent: Vec<Value>,
    groups: Value,
    building: bool,
    show_mixes: bool,
}

const NAVIGATION_WORKERS: usize = 2;

enum Event {
    TestNavigationFence(async_channel::Sender<()>),
    Login(Result<(), String>),
    Stars(Result<Value, String>),
    Favorite(String, bool, Result<Value, String>),
    Page(Generation, String, Result<Value, String>),
    CollectionCache(&'static str, Revision, Result<Value, String>),
    EnrichedPage(Generation, String, Value, Value),
    ArtistAlbumCounts(Generation, HashMap<String, u64>),
    Resolved(u64, Result<Value, String>),
    NowLyrics(u64, Option<lyric_sources::Match>),
    DownloadWarning(String),
    CurrentDownload(String, Option<Value>),
    Notice(Result<Value, String>, String),
    Cover(String, Result<gdk::Texture, String>),
    Collection(u64, u64, collection_playback::Collection, Result<Value, String>),
    AlbumMetadata(Generation, Option<String>, Result<Value, String>),
    NowMetadata(u64, Option<Track>),
    ArtistMetadata(Generation, Result<String, String>),
    Import(Result<Value, String>),
    Sidebar(Result<Value, String>),
    PersonalMixes(Result<Value, String>),
    Continuation(u64, String, Result<Value, String>),
    PlaylistChanged(String, Result<Value, String>, bool),
    Recent(Result<Value, String>),
    HomeMix(u64, Value),
    TasteSuggestions(u64, String, Result<Value, String>),
    TasteSaved(Result<Value, String>),
    WaveNeedsArtists(Generation),
    More(Generation, Result<Value, String>),
}
struct Ui {
    window: gtk::ApplicationWindow,
    navigation_stage: motion::Stage,
    home_button: gtk::Button,
    artwork_layer: motion::ArtworkLayer,
    navigation_origin: RefCell<Option<motion::Origin>>,
    pending_origin: RefCell<Option<(Generation, motion::Origin)>>,
    history_origins: RefCell<VecDeque<(String, String, motion::Origin)>>,
    panel_stage: motion::Stage,
    api: Api,
    net: Network,
    navigation: Network,
    enrichment: Network,
    collection_writer: Network,
    home_recent: RefCell<Vec<Value>>,
    home_wave: std::cell::OnceCell<home_art::Wave>,
    images: Network,
    tx: async_channel::Sender<Event>,
    model: gio::ListStore,
    items: Rc<RefCell<Vec<Item>>>,
    list_revision: Rc<Cell<u64>>,
    source_items: RefCell<Vec<Item>>,
    artist_album_counts: RefCell<HashMap<String, u64>>,
    list_filter: gtk::SearchEntry,
    collection_view: gtk::DropDown,
    list_adjustment: gtk::Adjustment,
    restoring_list: Cell<bool>,
    list_update_ms: Cell<f64>,
    personal_refresh_due: Cell<Option<u64>>,
    list: gtk::ListView,
    title: gtk::Label,
    brand_mark: gtk::Label,
    nav_buttons: Vec<(gtk::ToggleButton, String)>,
    switching_nav: Cell<bool>,

    panel_revealer: gtk::Revealer,
    show_details: Cell<Option<bool>>,
    panel_button: gtk::Button,
    left_panel_face: material::PanelFace,
    right_panel_face: material::PanelFace,
    sidebar_widget: gtk::Box,
    right_widget: gtk::Box,
    sidebar_width: Cell<i32>,
    right_width: Cell<i32>,
    sidebar_drag: gtk::GestureDrag,
    left_resize_handle: gtk::Box,
    right_resize_handle: gtk::Box,
    right_drag: gtk::GestureDrag,
    top_bar: gtk::CenterBox,
    player_bar: gtk::Box,
    volume_control: gtk::Scale,
    more_button: gtk::Button,
    more_offset: Cell<Option<u64>>,
    subtitle: gtk::Label,
    status: gtk::Label,
    status_expires: Cell<bool>,
    status_timeout: Rc<RefCell<Option<glib::SourceId>>>,
    status_loader: gtk::DrawingArea,
    status_level: Cell<u32>,
    taste: taste::Picker,
    empty: gtk::Box,
    search: gtk::SearchEntry,
    search_dock: search_dock::Dock,
    search_scope: gtk::DropDown,
    search_kind: gtk::DropDown,
    search_filters: gtk::Box,
    wave_options: gtk::ScrolledWindow,
    wave_tuning: wave_tuning::Tuning,
    wave_buffer_revision: Cell<Option<u64>>,
    wave_buffer_request: RefCell<Option<String>>,
    wave_strict_policy: RefCell<Value>,
    wave_mood: RefCell<Value>,
    exposed_offers: RefCell<HashSet<String>>,
    sending_offers: Cell<bool>,
    wave_deadline: Cell<Instant>,
    wave_hint: RefCell<String>,
    wave_relax_language: gtk::Button,
    resolve: Cell<u64>,
    preview_transport_revision: Cell<u64>,
    source_upgrade: RefCell<Option<(u64, String)>>,
    page: Navigation<Value>,
    cache: RefCell<VecDeque<(String, Value)>>,
    stars: RefCell<HashSet<String>>,
    stars_loaded: Cell<bool>,
    favorites_snapshot: RefCell<Value>,
    favorite_pending: RefCell<HashSet<String>>,
    personal_mixes: RefCell<Value>,
    personal_rename: gtk::Button,
    personal_refresh: gtk::Button,
    player: Player,
    queue: RefCell<Vec<Track>>,
    queue_prefetch: Arc<Mutex<queue::Prefetch>>,
    index: Cell<usize>,
    user_queue_end: Cell<usize>,
    restore_position: Cell<Option<f64>>,
    resolving_pause: Cell<Option<bool>>,
    refill_after: Cell<Instant>,
    wave_waiting: Cell<bool>,
    consecutive_wave_failures: Cell<u8>,
    wave_start_request: Cell<Option<Generation>>,
    current: RefCell<Option<Track>>,
    metadata_warm: RefCell<metadata_disk::QueueWarm>,
    suspended_wave: RefCell<Value>,
    wave: RefCell<Option<String>>,
    playing: Cell<bool>,
    started: Cell<bool>,
    playback: RefCell<String>,
    listened: Cell<f64>,
    last_tick: Cell<Instant>,
    last_progress: Cell<u64>,
    play_button: gtk::Button,
    play_face: material::TransportFace,
    lyrics_button: gtk::Button,
    now_lyrics: lyric_display::NowLyrics,
    seek: gtk::Scale,
    position: gtk::Label,
    duration: gtk::Label,
    timeline: timeline::Timeline,
    now_title: gtk::Label,
    now_artist: gtk::Label,
    now_artist_card: artist_preview::ArtistCard,
    now_album: gtk::Label,
    now_separator: gtk::Box,
    source_label: gtk::Label,
    source_downloading: gtk::DrawingArea,
    source_icon: gtk::Label,
    source_download: RefCell<Value>,
    source_download_probe: Cell<Option<Instant>>,
    source_download_started: Cell<Option<Instant>>,
    source_selection: RefCell<Value>,
    personal_sidebar: gtk::Box,
    daily_playlist: RefCell<Option<(String, String)>>,
    mix_pictures: Vec<gtk::Picture>,
    album_artist: RefCell<Option<Track>>,
    now_picture: gtk::Picture,
    now_symbol: gtk::Label,
    mini_title: gtk::Label,
    mini_artist: gtk::Label,
    mini_album: gtk::Label,
    mini_picture: gtk::Picture,
    like_button: gtk::Button,
    cover_cache: RefCell<VecDeque<(String, gdk::Texture)>>,
    cover_pending: RefCell<HashSet<String>>,
    cover_flush_scheduled: Cell<bool>,
    wanted_covers: Arc<Mutex<HashSet<String>>>,
    deferred_covers: RefCell<HashMap<usize, (glib::WeakRef<gtk::Picture>, String)>>,
    cover_waiters: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Picture>>>>,
    cover_bindings: RefCell<HashMap<usize, (glib::WeakRef<gtk::Picture>, String)>>,
    cover_retries: RefCell<HashMap<String, u8>>,
    mpris: RefCell<Option<mpris::Mpris>>,
    _theme: gtk::CssProvider,
    _monitor: Option<gio::FileMonitor>,
    test: bool,
    pins: RefCell<HashMap<String, pins::Pin>>,
    active_rows: RefCell<Vec<glib::WeakRef<gtk::ListItem>>>,
    row_state: RefCell<Option<(Option<String>, material::RowPlayback)>>,
    static_row_plays: RefCell<Vec<(glib::WeakRef<gtk::Button>, String)>>,
    played_history: RefCell<VecDeque<Track>>,
    history: RefCell<Vec<String>>,
    history_index: Cell<usize>,
    history_move: Cell<isize>,
    shelves: gtk::Box,
    rendered_shelves: RefCell<Option<HomeShelves>>,
    sidebar_items: gtk::Box,
    page_cover: gtk::Picture,
    page_art: RefCell<String>,
    home_scroll: gtk::ScrolledWindow,
    page_tools: gtk::Box,
    collection_play: gtk::Button,
    collection_shuffle: gtk::Button,
    playlist_manage: gtk::Button,
    album_article: gtk::Button,
    album_download: gtk::Button,
    downloads_jobs: gtk::Button,
    download_snapshot: RefCell<Value>,
    download_collapsed: RefCell<HashSet<u64>>,
    download_watch: Cell<u64>,
    playlist_create: gtk::Button,
    sort: gtk::DropDown,
    album_info: RefCell<Option<(String, String)>>,
    content_list: gtk::Overlay,
    repeat: Cell<u8>,
    shuffled: Cell<bool>,
    queue_original: RefCell<Vec<Track>>,
    queue_source: RefCell<Option<String>>,
    queue_context: Cell<&'static str>,
    playback_context: RefCell<String>,
    queue_collection: RefCell<Option<String>>,
    pending_recent: RefCell<Option<(String, collection_playback::Collection)>>,
    collection_controls: RefCell<Vec<collection_playback::Control>>,
    motion_mode: Cell<u32>,
    repeat_button: gtk::Button,
    shuffle_button: gtk::ToggleButton,
    mini_like: gtk::Button,
    preview_wave: RefCell<Value>,
    queue_panel: gtk::Box,
    queue_model: RefCell<Option<gio::ListStore>>,
    queue_first_limit: Cell<Option<usize>>,
    queue_filling: Cell<bool>,
    queue_presentation: RefCell<Option<queue::QueuePresentation>>,
    queue_extra_rows: Cell<usize>,
    history_panel: gtk::Box,
    history_model: RefCell<Option<gio::ListStore>>,
    history_filling: Cell<bool>,
    panel_stack: gtk::Stack,
    panel_tabs: Vec<(gtk::ToggleButton, String)>,
    sidebar_revealer: gtk::Revealer,
    library_toggle: gtk::ToggleButton,
    sidebar_requested: Cell<bool>,
    updating_panels: Cell<bool>,
    sidebar_scroll: gtk::ScrolledWindow,

    settings_view: gtk::ScrolledWindow,
    settings: settings::Settings,
    artist_view: gtk::ScrolledWindow,
    artist_body: gtk::Box,
    artist_covers: RefCell<Vec<(glib::WeakRef<gtk::Picture>, String)>>,
    autoplay: Cell<bool>,
    autoplay_pending: Cell<bool>,
    continuation_generation: Cell<u64>,
    continuation_restarted: Cell<bool>,
}
pub fn build(app: &gtk::Application, present: bool) {
    if let Some(window) = app.active_window().or_else(|| app.windows().into_iter().next()) {
        if present {
            window.unminimize();
            window.present();
        }
        return;
    }
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_theme_name(Some("Adwaita"));
    }
    let (provider, monitor) = theme::install();
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(if std::env::var_os("HOMEMUSIC_TEST").is_some() {
            "HomeMusic · проверка"
        } else {
            "HomeMusic"
        })
        .default_width(1260)
        .default_height(820)
        .build();
    theme::install_fonts(&window);
    window.set_size_request(800, 620);
    window.set_decorated(false);
    let root = vbox(0);
    root.add_css_class("app-root");
    let top = hbox(8);
    top.add_css_class("nav-controls");
    let bar = gtk::CenterBox::new();
    bar.add_css_class("topbar");
    bar.set_start_widget(Some(&top));
    let handle = gtk::WindowHandle::new();
    handle.set_child(Some(&bar));
    root.append(&handle);
    let library_toggle = gtk::ToggleButton::new();
    let left_panel_face = material::PanelFace::new(&library_toggle, true);
    library_toggle.add_css_class("panel-toggle");
    library_toggle.add_css_class("library-toggle");
    library_toggle.set_widget_name("library-toggle");
    library_toggle.update_property(&[gtk::accessible::Property::Label("Медиатека")]);
    library_toggle.set_tooltip_text(Some("Медиатека"));
    library_toggle.set_active(true);
    top.append(&library_toggle);
    let back = icon_button("go-previous-symbolic", "Назад · Alt+←", "flat");
    let forward = icon_button("go-next-symbolic", "Вперёд · Alt+→", "flat");
    forward.set_widget_name("history-forward");
    let home = icon_button("go-home-symbolic", "Главная", "tonal");
    top.append(&back);
    top.append(&forward);
    home.set_widget_name("home-button");
    let body = hbox(0);
    body.set_vexpand(true);
    let body_overlay = gtk::Overlay::new();
    body_overlay.set_vexpand(true);
    body_overlay.set_child(Some(&body));
    let artwork_layer = motion::ArtworkLayer::new();
    root.append(&body_overlay);

    let sidebar = vbox(6);
    sidebar.add_css_class("sidebar");
    let sidebar_width = read_pref("sidebar_width")
        .as_i64()
        .unwrap_or(240)
        .clamp(200, 480) as i32;
    sidebar.set_width_request(sidebar_width);
    sidebar.set_hexpand(false);
    let sidebar_revealer = gtk::Revealer::new();
    sidebar_revealer.add_css_class("left-panel");
    let (sidebar_surface, sidebar_handle, sidebar_drag) = layout::resizable(&sidebar, true);
    sidebar_revealer.set_child(Some(&sidebar_surface));
    sidebar_revealer.set_reveal_child(true);
    sidebar_revealer.set_hexpand(false);
    body.append(&sidebar_revealer);
    let brand = hbox(9);
    brand.set_margin_bottom(10);
    let brand_mark = label("◉", "brand-mark");
    brand_mark.set_visible(false);
    brand.append(&brand_mark);
    brand.set_margin_start(20);
    brand.append(&label("Моя медиатека", "section-title"));
    sidebar.append(&brand);
    let create = icon_button("list-add-symbolic", "Создать плейлист", "flat");
    create.set_visible(false);
    create.set_widget_name("create-playlist");
    let mut navs = Vec::new();
    let mut first: Option<gtk::ToggleButton> = None;
    for (title, icon, key) in [
        ("Любимые треки", "emblem-favorite-symbolic", "likes"),
        ("Исполнители", "avatar-default-symbolic", "artists"),
        ("Плейлисты", "view-list-symbolic", "playlists"),
        ("Скачанное", "folder-download-symbolic", "downloads"),
    ] {
        let button = gtk::ToggleButton::new();
        button.add_css_class("nav");
        button.set_widget_name(&format!("library-{key}"));
        button.set_halign(gtk::Align::Fill);
        let row = hbox(12);
        row.append(&symbol(icon));
        row.append(&label(title, ""));
        button.set_child(Some(&row));
        if let Some(f) = &first {
            button.set_group(Some(f));
        } else {
            first = Some(button.clone());
        }
        sidebar.append(&button);
        navs.push((button, key.to_string()));
    }
    let sidebar_items = vbox(4);
    sidebar_items.set_margin_start(8);
    sidebar_items.set_margin_end(8);
    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&sidebar_items)
        .build();
    sidebar.append(&sidebar_scroll);

    let preferences = icon_button("emblem-system-symbolic", "Настройки", "flat");
    preferences.set_widget_name("settings-button");

    let spacer = vbox(0);
    spacer.set_vexpand(false);
    sidebar.append(&spacer);
    let import_button = button(
        "Импорт из Spotify",
        Some("document-import-symbolic"),
        "tonal",
    );
    import_button.set_visible(false);

    let center = vbox(16);
    center.add_css_class("content");
    center.set_hexpand(true);
    let navigation_stage = motion::Stage::new(&center);
    let interactive_root = ripple::wrap(&root);
    interactive_root.add_overlay(&navigation_stage.home_collapse_layer());
    window.set_child(Some(&viewer::stage(&interactive_root, &body_overlay)));
    let page_surface = gtk::Overlay::new();
    page_surface.set_hexpand(true);
    page_surface.set_child(Some(&navigation_stage));
    page_surface.add_overlay(&artwork_layer);
    page_surface.set_clip_overlay(&artwork_layer, true);
    body.append(&page_surface);

    let search = gtk::SearchEntry::new();
    search.set_widget_name("catalog-search");
    search.add_css_class("search");
    search.set_placeholder_text(Some("Трек, исполнитель или альбом"));
    search.update_property(&[gtk::accessible::Property::Label("Поиск музыки")]);
    search.set_hexpand(false);
    search.set_width_request(480);
    let search_group = hbox(8);
    search_group.set_widget_name("home-search-group");
    search_group.append(&home);
    search_group.append(&search);
    bar.set_center_widget(Some(&search_group));
    let search_dock = search_dock::Dock::new(&interactive_root, &search);
    let right_controls = hbox(4);
    bar.set_end_widget(Some(&right_controls));
    let refresh = icon_button("view-refresh-symbolic", "Обновить", "flat");
    refresh.set_visible(false);
    let panel_button = icon_button("right-panel-symbolic", "Сейчас играет", "flat panel-toggle");
    let right_panel_face = material::PanelFace::new(&panel_button, false);
    panel_button.set_widget_name("right-panel-toggle");
    right_controls.append(&panel_button);
    right_controls.append(&preferences);

    let page_header = hbox(24);
    page_header.add_css_class("page-header");
    page_header.set_widget_name("page-header");
    let page_cover = gtk::Picture::new();
    page_cover.set_can_shrink(true);
    page_cover.set_size_request(140, 140);
    page_cover.set_content_fit(gtk::ContentFit::Cover);
    page_cover.set_visible(false);
    let page_cover_frame = cover_frame(&page_cover, 140);
    page_cover.bind_property("visible", &page_cover_frame, "visible").sync_create().build();
    page_header.append(&page_cover_frame);
    let heading = vbox(8);
    heading.set_valign(gtk::Align::End);
    page_header.append(&heading);
    let title = label("Главная", "page-title");
    title.set_widget_name("page-title");
    title.set_halign(gtk::Align::Start);
    title.set_wrap(true);
    title.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    title.set_max_width_chars(42);
    heading.set_hexpand(true);
    let subtitle = label("", "muted");
    subtitle.set_widget_name("page-subtitle");
    subtitle.set_halign(gtk::Align::Start);
    subtitle.set_wrap(true);
    heading.append(&title);
    heading.append(&subtitle);
    page_header.set_margin_start(24);
    page_header.set_margin_end(24);
    center.append(&page_header);
    let taste = taste::Picker::new();
    let shelves = vbox(0);
    let home_body = vbox(0);
    home_body.set_margin_start(16);
    home_body.set_margin_end(16);
    home_body.set_margin_bottom(24);
    home_body.append(&taste.widget);
    home_body.append(&shelves);
    let home_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&home_body)
        .build();
    home_scroll.bind_property("visible", &page_header, "visible")
        .invert_boolean().sync_create().build();
    center.add_css_class("home-content");
    let content = center.downgrade();
    home_scroll.connect_visible_notify(move |scroll| {
        if let Some(content) = content.upgrade() {
            if scroll.is_visible() {
                content.add_css_class("home-content");
            } else {
                content.remove_css_class("home-content");
            }
        }
    });
    center.append(&home_scroll);
    let settings_view = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .visible(false)
        .build();
    let settings_button = preferences.downgrade();
    settings_view.connect_visible_notify(move |page| {
        if let Some(button) = settings_button.upgrade() {
            if page.is_visible() {
                button.add_css_class("tonal");
            } else {
                button.remove_css_class("tonal");
            }
        }
    });
    center.append(&settings_view);
    let artist_body = vbox(24);
    artist_body.set_margin_start(24);
    artist_body.set_margin_end(24);
    let artist_view = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&artist_body)
        .visible(false)
        .build();
    center.append(&artist_view);
    let tools = hbox(8);
    let queue_button = button("Очередь", Some("view-list-symbolic"), "");
    let mix_button = button("Слушать", Some("media-playback-start-symbolic"), "primary");
    tools.append(&mix_button);
    let personal_refresh = button("Обновить микс", Some("view-refresh-symbolic"), "tonal");
    personal_refresh.set_widget_name("personal-mix-refresh");
    personal_refresh.set_visible(false);
    tools.append(&personal_refresh);
    let personal_rename = button("Переименовать", None, "tonal");
    personal_rename.set_widget_name("personal-mix-rename");
    personal_rename.set_visible(false);
    tools.append(&personal_rename);
    queue_button.set_visible(false);
    let shuffle = button(
        "Перемешать",
        Some("media-playlist-shuffle-symbolic"),
        "flat",
    );
    tools.append(&shuffle);
    let sort = ripple::dropdown(&["Исходный порядок", "По названию", "По исполнителю"]);
    sort.set_tooltip_text(Some("Сортировка"));
    tools.append(&sort);
    let list_filter = gtk::SearchEntry::builder()
        .placeholder_text("Фильтр списка")
        .tooltip_text("Фильтр текущего списка")
        .build();
    list_filter.set_visible(false);
    let collection_view = ripple::dropdown(&["Карточки", "Список"]);
    collection_view.set_tooltip_text(Some("Вид раздела"));
    collection_view.set_visible(false);
    let list_options = hbox(8);
    list_options.set_halign(gtk::Align::Start);
    list_options.set_margin_start(24);
    list_options.set_margin_end(24);
    list_options.append(&list_filter);
    list_options.append(&collection_view);
    let search_filters = hbox(8);
    let search_scope = ripple::dropdown(settings::SEARCH_SCOPES);
    search_scope.set_selected(settings::default_search_scope());
    search_scope.set_tooltip_text(Some("Где искать"));
    let search_kind = ripple::dropdown(settings::SEARCH_KINDS);
    search_kind.set_selected(settings::default_search_kind());
    search_kind.set_tooltip_text(Some("Тип результатов"));
    let scopes = hbox(2);
    scopes.add_css_class("panel-tabs");
    search_filters.append(&scopes);
    search_filters.set_margin_start(24);
    search_filters.set_margin_end(24);
    let mut source_group: Option<gtk::ToggleButton> = None;
    for (index, name) in settings::SEARCH_SCOPES.iter().enumerate() {
        let tab = gtk::ToggleButton::with_label(name);
        tab.set_widget_name(&format!("search-scope-{index}"));
        if let Some(first) = &source_group {
            tab.set_group(Some(first));
        } else {
            source_group = Some(tab.clone());
        }
        tab.set_active(index as u32 == search_scope.selected());
        let scope = search_scope.clone();
        tab.connect_toggled(move |button| {
            if button.is_active() {
                scope.set_selected(index as u32);
            }
        });
        let weak = tab.downgrade();
        search_scope.connect_selected_notify(move |scope| {
            if let Some(tab) = weak.upgrade()
                && scope.selected() == index as u32
            {
                tab.set_active(true);
            }
        });
        scopes.append(&tab);
    }
    search_kind.set_visible(search_scope.selected() == 0);
    search_filters.append(&search_kind);
    search_filters.set_visible(false);
    center.insert_child_after(&search_filters, Some(&page_header));
    let wave_controls = hbox(8);
    let wave_settings = button("Настроить", None, "tonal");
    wave_controls.append(&wave_settings);
    let wave_options = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .child(&wave_controls)
        .margin_start(24)
        .margin_end(24)
        .visible(false)
        .build();
    center.insert_child_after(&wave_options, Some(&search_filters));
    let playlist_manage = icon_button("view-more-symbolic", "Управление плейлистом", "flat");
    playlist_manage.set_widget_name("playlist-manage");
    tools.append(&playlist_manage);
    let album_article = button("Об альбоме", Some("text-x-generic-symbolic"), "tonal");
    album_article.set_widget_name("album-article");
    tools.append(&album_article);
    let downloads_jobs = button("Задачи загрузки", None, "tonal");
    downloads_jobs.set_widget_name("download-jobs");
    tools.append(&downloads_jobs);
    let album_download = button("Скачать", Some("folder-download-symbolic"), "tonal");
    album_download.set_widget_name("album-download");
    tools.append(&album_download);
    tools.append(&create);
    let tools_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .child(&tools)
        .build();
    tools_scroll.set_margin_start(24);
    tools_scroll.set_margin_end(24);
    center.append(&tools_scroll);
    center.append(&list_options);
    let model = gio::ListStore::new::<glib::BoxedAnyObject>();
    let selection = gtk::SingleSelection::new(Some(model.clone()));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);
    let list = gtk::ListView::new(Some(selection), None::<gtk::ListItemFactory>);
    list.set_margin_start(16);
    list.set_margin_end(16);
    list.set_single_click_activate(false);
    list.set_vexpand(true);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&scroll));
    overlay.set_vexpand(true);
    let empty = vbox(10);
    empty.set_halign(gtk::Align::Center);
    empty.set_valign(gtk::Align::Center);
    empty.append(&label("Нет треков", "empty-title"));
    let e = label("", "muted");
    e.set_justify(gtk::Justification::Center);
    e.set_wrap(true);
    e.set_max_width_chars(52);
    empty.append(&e);
    let wave_relax_language = button("Предпочитать этот язык", None, "tonal");
    wave_relax_language.set_widget_name("wave-relax-language");
    wave_relax_language.set_halign(gtk::Align::Center);
    wave_relax_language.set_visible(false);
    empty.append(&wave_relax_language);
    overlay.add_overlay(&empty);
    center.append(&overlay);
    let more_button = button("Показать ещё", None, "tonal");
    more_button.set_visible(false);
    more_button.set_halign(gtk::Align::Center);
    center.append(&more_button);
    let status = label("Подключаемся к вашему серверу…", "status");
    status.set_widget_name("progress-status");
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status.set_max_width_chars(52);
    status.set_can_target(false);
    body_overlay.add_overlay(&status);
    body_overlay.set_clip_overlay(&status, true);
    let status_widget = status.downgrade();
    let sidebar_edge = sidebar.downgrade();
    let sidebar_slot = sidebar_revealer.downgrade();
    let page_edge = page_surface.downgrade();
    body_overlay.connect_get_child_position(move |overlay, child| {
        if status_widget.upgrade().as_ref().map(gtk::Label::upcast_ref) != Some(child) {
            return None;
        }
        let side_inset = 24;
        let bottom_inset = 20;
        // The resize handle belongs to the allocation past the visible panel edge.
        let sidebar_right = sidebar_edge.upgrade()?.compute_bounds(overlay)
            .map_or(0, |bounds| (bounds.x() + bounds.width()).round() as i32)
            .clamp(0, sidebar_slot.upgrade()?.width());
        let x = sidebar_right + side_inset;
        let page_right = page_edge.upgrade()?.compute_bounds(overlay)
            .map_or(overlay.width(), |bounds| (bounds.x() + bounds.width()).round() as i32);
        let (_, wanted_width, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
        let width = wanted_width.min((page_right - x - side_inset).max(0));
        let (_, height, _, _) = child.measure(gtk::Orientation::Vertical, width);
        Some(gdk::Rectangle::new(x, overlay.height() - height - bottom_inset, width, height))
    });
    let status_loader = material::loading_indicator(32);
    status_loader.set_widget_name("page-loading-indicator");
    status_loader.add_css_class("page-loading-indicator");
    status_loader.set_visible(false);
    status_loader.set_halign(gtk::Align::Center);
    status_loader.set_valign(gtk::Align::Start);
    status_loader.set_margin_top(16);
    status_loader.set_can_target(false);
    page_surface.add_overlay(&status_loader);
    let panel = vbox(15);
    panel.add_css_class("now-panel");
    let panel_revealer = gtk::Revealer::new();
    // Horizontal collapse must be configured even when initially hidden. The GTK
    // default vertical transition retains the child's full width when closed.
    panel_revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
    let (right_surface, right_handle, right_drag) = layout::resizable(&panel, false);
    panel_revealer.set_child(Some(&right_surface));
    let right_width = read_pref("right_panel_width")
        .as_i64()
        .unwrap_or(280)
        .clamp(240, 480) as i32;
    panel.set_width_request(right_width);
    panel.set_hexpand(false);
    panel_revealer.set_hexpand(false);
    body.append(&panel_revealer);
    let panel_head = hbox(8);
    let panel_stack = gtk::Stack::new();
    panel_stack.set_vexpand(true);
    let tabs = hbox(2);
    tabs.add_css_class("panel-tabs");
    tabs.set_hexpand(true);
    let mut panel_tabs = vec![];
    let mut first_tab: Option<gtk::ToggleButton> = None;
    for (name, title) in [
        ("now", "Сейчас играет"),
        ("queue", "Очередь"),
        ("history", "История"),
    ] {
        let b = gtk::ToggleButton::new();
        b.set_widget_name(&format!("panel-tab-{name}"));
        let l = label(title, "small");
        l.set_wrap(true);
        l.set_max_width_chars(8);
        l.set_justify(gtk::Justification::Center);
        l.set_xalign(0.5);
        b.set_child(Some(&l));
        b.set_hexpand(true);
        if let Some(first) = &first_tab {
            b.set_group(Some(first));
        } else {
            first_tab = Some(b.clone());
            b.set_active(true);
        }
        tabs.append(&b);
        panel_tabs.push((b, name));
    }
    panel_head.set_margin_start(20);
    panel_head.set_margin_end(20);
    panel_head.append(&tabs);
    panel.append(&panel_head);
    let details_panel = vbox(14);
    details_panel.set_margin_start(20);
    details_panel.set_margin_end(20);
    let now_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&details_panel)
        .build();
    panel_stack.add_titled(&now_scroll, Some("now"), "Сейчас играет");
    let queue_panel = vbox(8);

    queue_panel.set_vexpand(true);
    panel_stack.add_titled(&queue_panel, Some("queue"), "Очередь");
    let history_panel = vbox(8);
    panel_stack.add_titled(&history_panel, Some("history"), "История");
    let panel_stage = motion::Stage::wrap(&panel_stack);
    panel_stage.add_css_class("panel-motion-stage");
    panel_stage.set_vexpand(true);
    panel.append(&panel_stage);
    let art = gtk::Overlay::new();
    art.add_css_class("art-panel");
    art.set_overflow(gtk::Overflow::Hidden);
    let now_symbol = label("♫", "art-symbol");
    now_symbol.set_height_request(180);
    art.set_child(Some(&now_symbol));
    let now_picture = gtk::Picture::new();
    now_picture.set_content_fit(gtk::ContentFit::Cover);
    now_picture.set_can_shrink(true);
    now_picture.set_size_request(180, 180);
    now_picture.set_visible(false);
    now_picture.add_css_class("cover");
    art.add_overlay(&now_picture);
    let art_frame = gtk::AspectFrame::new(0.5, 0.5, 1., false);
    art_frame.set_child(Some(&art));
    details_panel.append(&art_frame);
    let now_title = label("Ничего не играет", "now-title");
    now_title.set_widget_name("now-track-title");
    now_title.set_wrap(true);
    now_title.set_lines(2);
    now_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let track_identity = hbox(4);
    let like_button = icon_button("emblem-favorite-symbolic", "В любимое", "flat now-like");
    like_button.set_sensitive(false);
    like_button.set_valign(gtk::Align::Center);
    like_button.set_widget_name("now-like");
    let track_details = vbox(4);
    track_details.set_hexpand(true);
    track_identity.add_css_class("now-track-details");
    track_details.append(&now_title);
    track_identity.append(&track_details);
    track_identity.append(&like_button);
    details_panel.append(&track_identity);
    let now_byline = layout::priority_line(6);
    track_details.append(&now_byline);
    let now_artist = label("", "now-byline-text");
    now_artist.set_visible(false);
    now_artist.set_single_line_mode(true);
    now_artist.set_ellipsize(gtk::pango::EllipsizeMode::End);
    now_artist.set_valign(gtk::Align::Center);
    now_byline.append(&now_artist);
    let now_separator = metadata_dot();
    now_separator.set_visible(false);
    now_separator.set_valign(gtk::Align::Center);
    now_byline.append(&now_separator);
    let now_album = label("", "now-byline-text now-byline-album");
    now_album.set_widget_name("now-track-album");
    now_album.set_visible(false);
    now_album.set_single_line_mode(true);
    now_album.set_ellipsize(gtk::pango::EllipsizeMode::End);
    now_album.set_valign(gtk::Align::Center);
    now_byline.append(&now_album);
    let now_lyrics = lyric_display::NowLyrics::new();
    // Keep the top of the lyric preview and the bottom of the artist card
    // fixed. The expandable card gives up room as the preview wraps.
    let now_extra = vbox(14);
    now_extra.set_valign(gtk::Align::Start);
    now_extra.set_vexpand(false);
    now_extra.append(now_lyrics.widget());
    details_panel.append(&now_extra);
    let source_label = label("", "now-source");
    source_label.set_widget_name("now-source-caption");
    source_label.set_single_line_mode(true);
    source_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    source_label.set_visible(false);
    let source_button = button("Источник аудио", None, "now-action now-source-action");
    source_button.set_widget_name("now-source-action");
    set_action_label(&source_button, "Источник аудио");
    let source_row = hbox(8);
    let source_glyph = gtk::Overlay::new();
    source_glyph.set_size_request(24, 24);
    source_glyph.set_valign(gtk::Align::Center);
    let source_icon = symbol("audio-volume-high-symbolic");
    source_glyph.set_child(Some(&source_icon));
    source_row.append(&source_glyph);
    source_row.set_valign(gtk::Align::Center);
    let source_text = hbox(6);
    source_text.set_hexpand(true);
    source_text.set_valign(gtk::Align::Center);
    let source_title = label("Источник", "");
    source_title.set_widget_name("now-source-title");
    source_title.set_valign(gtk::Align::Baseline);
    source_label.set_valign(gtk::Align::Baseline);
    source_text.append(&source_title);
    let source_downloading = material::loading_indicator(14);
    source_downloading.set_visible(false);
    source_downloading.set_tooltip_text(Some("Скачивается"));
    source_downloading.set_valign(gtk::Align::Center);
    source_downloading.set_halign(gtk::Align::Center);
    source_glyph.add_overlay(&source_downloading);
    source_text.append(&source_label);
    source_row.append(&source_text);
    source_button.set_child(Some(&source_row));
    let about_track = button("О треке", Some("text-x-generic-symbolic"), "now-action");
    let now_artist_card = artist_preview::ArtistCard::new();
    if let Some(row) = about_track.child() {
        row.set_halign(gtk::Align::Start);
    }
    let now_actions = vbox(2);
    now_actions.add_css_class("now-actions");
    now_actions.append(&source_button);
    now_actions.append(&about_track);
    now_extra.append(&now_actions);
    now_extra.append(&now_artist_card.widget);
    let extra = now_extra.downgrade();
    now_artist_card.widget.connect_visible_notify(move |card| {
        if let Some(extra) = extra.upgrade() {
            extra.set_height_request(if card.is_visible() { 348 } else { -1 });
        }
    });
    let panel_space = vbox(0);
    panel_space.set_vexpand(false);
    details_panel.append(&panel_space);
    let lyrics = icon_button("lyrics-text-symbolic", "Текст песни · Ctrl+L", "flat");
    lyrics.set_widget_name("player-lyrics");
    let player_bar = hbox(12);
    player_bar.add_css_class("player");
    root.append(&player_bar);
    let mini = hbox(12);
    mini.set_hexpand(false);
    mini.set_valign(gtk::Align::Center);
    let mini_picture = gtk::Picture::new();
    mini_picture.set_size_request(46, 46);
    mini_picture.set_content_fit(gtk::ContentFit::Cover);
    mini_picture.add_css_class("cover");
    mini_picture.set_can_shrink(true);
    let mini_cover = cover_frame(&mini_picture, 64);
    mini_cover.set_widget_name("player-track-cover");
    mini.append(&mini_cover);
    let mini_text = vbox(2);
    mini_text.set_valign(gtk::Align::Center);
    mini_text.set_widget_name("player-track-text");
    let mini_title = label("Ничего не играет", "track-title");
    mini_title.set_widget_name("player-track-title");
    mini_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let mini_like = icon_button("emblem-favorite-symbolic", "Нравится", "flat");
    mini_like.set_widget_name("player-like");
    mini_like.set_sensitive(false);
    mini_like.set_valign(gtk::Align::Center);
    let mini_artist = label("", "muted small");
    mini_artist.set_ellipsize(gtk::pango::EllipsizeMode::End);
    mini_text.append(&mini_title);
    let mini_album = label("", "small muted");
    mini_album.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let mini_byline = layout::priority_line(6);
    mini_byline.append(&mini_artist);
    let mini_separator = metadata_dot();
    mini_separator.set_visible(false);
    mini_album.bind_property("visible", &mini_separator, "visible").build();
    mini_album.set_visible(false);
    mini_byline.append(&mini_separator);
    mini_byline.append(&mini_album);
    mini_text.append(&mini_byline);
    mini.append(&mini_text);
    mini.append(&mini_like);
    // Keep the side allocations stable as the current title and album change.
    // Inside the slot the heart follows the text, until the text fills the slot.
    let mini_slot = gtk::Overlay::new();
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_size_request(248, 64);
    mini_slot.set_child(Some(&spacer));
    mini_slot.add_overlay(&mini);
    mini_slot.set_clip_overlay(&mini, true);
    player_bar.append(&mini_slot);
    let transport = vbox(2);
    transport.set_hexpand(true);
    let controls = hbox(6);
    controls.set_halign(gtk::Align::Center);
    let material::TrackControls { row: track_controls, previous, play: play_button, next, face: play_face } =
        material::TrackControls::new("player");
    let shuffle_player = gtk::ToggleButton::new();
    material::transport_mode_icon(shuffle_player.upcast_ref(), "media-playlist-shuffle-symbolic");
    shuffle_player.set_widget_name("player-shuffle");
    set_action_label(shuffle_player.upcast_ref(), "Перемешивание выключено");
    let repeat_player = gtk::Button::new();
    let repeat_icon = material::transport_mode_icon(&repeat_player, "media-playlist-repeat-symbolic");
    repeat_player.set_widget_name("player-repeat");
    set_action_label(&repeat_player, "Повтор выключен");
    controls.append(&shuffle_player);
    controls.append(&track_controls);
    controls.append(&repeat_player);
    transport.append(&controls);
    let timeline = hbox(10);
    timeline.set_widget_name("player-progress");
    let position = label("0:00", "small muted");
    let duration = label("0:00", "small muted");
    for clock in [&position, &duration] {
        clock.add_css_class("player-clock");
        clock.set_width_chars(7);
        clock.set_max_width_chars(7);
        clock.set_ellipsize(gtk::pango::EllipsizeMode::End);
        clock.set_xalign(0.5);
    }
    let seek = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 1., 1.);
    seek.set_hexpand(true);
    seek.set_draw_value(false);
    timeline.append(&position);
    let playback_timeline = timeline::Timeline::default();
    timeline.append(&material::slider(&seek, &playback_timeline));
    timeline.append(&duration);
    transport.append(&timeline);
    player_bar.append(&transport);
    let volume_row = hbox(4);
    volume_row.set_halign(gtk::Align::End);
    volume_row.set_valign(gtk::Align::Center);
    volume_row.append(&lyrics);
    let volume_button = icon_button("audio-volume-high-symbolic", "Отключить звук", "flat");
    volume_button.set_widget_name("volume-mute");
    volume_row.append(&volume_button);
    let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0., 100., 1.);
    volume.set_increments(1., 3.);
    volume.set_draw_value(false);
    volume.set_widget_name("volume-control");
    // Older preferences stored linear gain; preserve their audible level.
    let initial_volume = read_pref("volume_curve_v2").as_f64().unwrap_or_else(|| {
        read_pref("volume")
            .as_f64()
            .map(|v| (v.clamp(0., 100.) / 100.).sqrt() * 100.)
            .unwrap_or(20.)
    });
    volume.set_value(initial_volume.clamp(0., 100.));
    volume.set_hexpand(false);
    volume.set_width_request(100);
    volume.set_tooltip_text(Some("Громкость"));
    volume_row.append(&material::volume(&volume));
    let volume_side = hbox(0);
    volume_side.set_hexpand(false);
    volume_side.append(&volume_row);
    // Reserve the same space on both sides of the transport, even when the
    // right-side lyrics control is hidden or the track text changes.
    let sides = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
    sides.add_widget(&mini_slot);
    sides.add_widget(&volume_side);
    volume_row.set_hexpand(true);
    player_bar.append(&volume_side);
    let player = match Player::new() {
        Ok(p) => p,
        Err(e) => {
            status.set_text(&e);
            window.present();
            return;
        }
    };
    let sound_before_mute = Rc::new(Cell::new(volume.value().max(1.)));
    {
        let control = volume.clone();
        let remembered = sound_before_mute.clone();
        volume_button.connect_clicked(move |_| {
            if control.value() > 0. {
                control.set_value(0.);
            } else {
                control.set_value(remembered.get().min(control.adjustment().upper()));
            }
        });
    }
    let update_sound = |button: &gtk::Button, muted| {
        let (icon, action) = if muted {
            ("audio-volume-muted-symbolic", "Включить звук")
        } else {
            ("audio-volume-high-symbolic", "Отключить звук")
        };
        set_md_icon(button, icon);
        button.set_tooltip_text(Some(action));
        button.update_property(&[gtk::accessible::Property::Label(action)]);
    };
    update_sound(&volume_button, volume.value() == 0.);
    volume.connect_value_changed(move |control| {
        if control.value() > 0. {
            sound_before_mute.set(control.value());
        }
        update_sound(&volume_button, control.value() == 0.);
    });
    player.set("volume", &volume.value().to_string());
    if std::env::var_os("HOMEMUSIC_TEST").is_some() && std::env::var_os("HOMEMUSIC_TEST_AUDIO").is_none() {
        player.set("mute", "yes");
    }
    let (tx, rx) = async_channel::unbounded();
    let ui = Rc::new(Ui {
        window,
        navigation_stage,
        home_button: home.clone(),
        artwork_layer,
        navigation_origin: RefCell::new(None),
        pending_origin: RefCell::new(None),
        history_origins: RefCell::new(VecDeque::new()),
        panel_stage,
        api: Api::new(),
        net: Network::new(2),
        navigation: Network::new(NAVIGATION_WORKERS),
        enrichment: Network::with_capacity(1, 8),
        collection_writer: Network::with_capacity(1, 8),
        home_recent: RefCell::new(read_pref("home_played_collections").as_array()
            .into_iter().flatten().filter(|item| item["path"].is_string() && item["title"].is_string())
            .take(4).cloned().collect()),
        home_wave: std::cell::OnceCell::new(),
        images: Network::new(2),
        tx,
        model,
        items: Rc::new(RefCell::new(vec![])),
        list_revision: Rc::new(Cell::new(0)),
        source_items: RefCell::new(vec![]),
        artist_album_counts: RefCell::new(HashMap::new()),
        list_filter: list_filter.clone(),
        collection_view: collection_view.clone(),
        list_adjustment: scroll.vadjustment(),
        restoring_list: Cell::new(false),
        list_update_ms: Cell::new(0.),
        personal_refresh_due: Cell::new(None),
        list,
        title,
        brand_mark,
        nav_buttons: navs.clone(),
        switching_nav: Cell::new(false),
        panel_revealer,
        show_details: Cell::new(settings::right_panel_startup()),
        panel_button: panel_button.clone(),
        left_panel_face,
        right_panel_face,
        sidebar_widget: sidebar.clone(),
        right_widget: panel.clone(),
        sidebar_width: Cell::new(sidebar_width),
        right_width: Cell::new(right_width),
        sidebar_drag: sidebar_drag.clone(),
        left_resize_handle: sidebar_handle.clone(),
        right_resize_handle: right_handle.clone(),
        right_drag: right_drag.clone(),
        top_bar: bar.clone(),
        player_bar: player_bar.clone(),
        volume_control: volume.clone(),
        more_button,
        more_offset: Cell::new(None),
        subtitle,
        status,
        status_expires: Cell::new(false),
        status_timeout: Rc::new(RefCell::new(None)),
        status_loader,
        status_level: Cell::new(2),
        taste,
        empty,
        search,
        search_dock,
        search_scope: search_scope.clone(),
        search_kind: search_kind.clone(),
        search_filters,
        wave_options,
        wave_tuning: wave_tuning::Tuning::new(),
        wave_buffer_revision: Cell::new(None),
        wave_buffer_request: RefCell::new(None),
        wave_strict_policy: RefCell::new(Value::Null),
        wave_mood: RefCell::new(Value::Null),
        exposed_offers: RefCell::new(HashSet::new()),
        sending_offers: Cell::new(false),
        wave_deadline: Cell::new(Instant::now()),
        wave_hint: RefCell::new(String::new()),
        wave_relax_language,
        resolve: Cell::new(0),
        preview_transport_revision: Cell::new(0),
        source_upgrade: RefCell::new(None),
        page: Navigation::default(),
        cache: RefCell::new(VecDeque::new()),
        stars: RefCell::new(HashSet::new()),
        stars_loaded: Cell::new(false),
        favorites_snapshot: RefCell::new(Value::Null),
        favorite_pending: RefCell::new(HashSet::new()),
        personal_mixes: RefCell::new(Value::Null),
        personal_rename: personal_rename.clone(),
        personal_refresh: personal_refresh.clone(),
        player,
        queue: RefCell::new(vec![]),
        queue_prefetch: Default::default(),
        index: Cell::new(0),
        user_queue_end: Cell::new(0),
        restore_position: Cell::new(None),
        resolving_pause: Cell::new(None),
        refill_after: Cell::new(Instant::now()),
        wave_waiting: Cell::new(false),
        consecutive_wave_failures: Cell::new(0),
        wave_start_request: Cell::new(None),
        current: RefCell::new(None),
        metadata_warm: RefCell::default(),
        suspended_wave: RefCell::new(Value::Null),
        wave: RefCell::new(None),
        playing: Cell::new(false),
        started: Cell::new(false),
        playback: RefCell::new(String::new()),
        listened: Cell::new(0.),
        last_tick: Cell::new(Instant::now()),
        last_progress: Cell::new(0),
        play_button,
        play_face,
        lyrics_button: lyrics.clone(),
        now_lyrics,
        seek,
        position,
        duration,
        timeline: playback_timeline,
        now_title,
        now_artist,
        now_artist_card,
        now_album,
        now_separator,
        source_label,
        source_downloading,
        source_icon,
        source_download: RefCell::default(),
        source_download_probe: Cell::new(None),
        source_download_started: Cell::new(None),
        source_selection: RefCell::default(),
        personal_sidebar: vbox(2),
        daily_playlist: RefCell::default(),
        mix_pictures: (0..4)
            .map(|_| {
                let p = gtk::Picture::new();
                p.set_size_request(48, 48);
                p
            })
            .collect(),
        album_artist: RefCell::new(None),
        now_picture,
        now_symbol,
        mini_title,
        mini_artist,
        mini_album,
        mini_picture,
        like_button,
        cover_cache: RefCell::new(VecDeque::new()),
        cover_pending: RefCell::new(HashSet::new()),
        cover_flush_scheduled: Cell::new(false),
        wanted_covers: Arc::new(Mutex::new(HashSet::new())),
        deferred_covers: RefCell::new(HashMap::new()),
        cover_waiters: RefCell::new(HashMap::new()),
        cover_bindings: RefCell::new(HashMap::new()),
        cover_retries: RefCell::new(HashMap::new()),
        mpris: RefCell::new(None),
        _theme: provider,
        _monitor: monitor,
        test: std::env::var_os("HOMEMUSIC_TEST").is_some(),
        pins: RefCell::new(pins::load()),
        active_rows: RefCell::new(vec![]),
        row_state: RefCell::default(),
        static_row_plays: RefCell::default(),
        played_history: RefCell::new(VecDeque::new()),
        history: RefCell::new(vec![]),
        history_index: Cell::new(0),
        history_move: Cell::new(0),
        shelves,
        rendered_shelves: RefCell::default(),
        sidebar_items,
        page_cover,
        page_art: RefCell::new(String::new()),
        home_scroll,
        page_tools: tools,
        collection_play: mix_button.clone(),
        collection_shuffle: shuffle.clone(),
        playlist_manage: playlist_manage.clone(),
        album_article: album_article.clone(),
        album_download: album_download.clone(),
        downloads_jobs: downloads_jobs.clone(),
        download_snapshot: RefCell::new(Value::Null),
        download_collapsed: RefCell::default(),
        download_watch: Cell::new(0),
        playlist_create: create.clone(),
        sort: sort.clone(),
        album_info: RefCell::new(None),
        content_list: overlay,
        repeat: Cell::new(0),
        shuffled: Cell::new(false),
        queue_original: RefCell::new(vec![]),
        queue_source: RefCell::new(None),
        queue_context: Cell::new("queue"),
        playback_context: RefCell::new(String::new()),
        queue_collection: RefCell::new(None),
        pending_recent: RefCell::new(None),
        collection_controls: RefCell::new(Vec::new()),
        motion_mode: Cell::new(read_pref("motion_mode").as_u64().unwrap_or(
            if read_pref("animations").as_bool() == Some(false) {
                0
            } else {
                1
            },
        ) as u32),
        repeat_button: repeat_player.clone(),
        shuffle_button: shuffle_player.clone(),
        mini_like: mini_like.clone(),
        preview_wave: RefCell::new(Value::Null),
        queue_panel,
        queue_model: RefCell::new(None),
        queue_first_limit: Cell::new(Some(queue::QUEUE_FIRST_ROWS)),
        queue_filling: Cell::new(false),
        queue_presentation: RefCell::new(None),
        queue_extra_rows: Cell::new(0),
        history_panel,
        history_model: RefCell::new(None),
        history_filling: Cell::new(false),
        panel_stack,
        panel_tabs: panel_tabs
            .iter()
            .map(|(b, n)| (b.clone(), n.to_string()))
            .collect(),
        sidebar_revealer,
        library_toggle: library_toggle.clone(),
        sidebar_requested: Cell::new(true),
        updating_panels: Cell::new(false),
        sidebar_scroll,

        settings_view,
        settings: settings::Settings::new(),
        artist_view,
        artist_body,
        artist_covers: RefCell::new(vec![]),
        autoplay: Cell::new(read_pref("autoplay").as_bool().unwrap_or(true)),
        autoplay_pending: Cell::new(false),
        continuation_generation: Cell::new(0),
        continuation_restarted: Cell::new(false),
    });
    cover_viewer::install(&ui);
    layout::install(&ui, &sidebar_handle, &sidebar_drag, true);
    layout::install(&ui, &right_handle, &right_drag, false);
    {
        let weak = Rc::downgrade(&ui);
        ui.now_picture.connect_scale_factor_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.refresh_player_cover();
            }
        });
    }
    {
        let u = ui.clone();
        ui.more_button.connect_clicked(move |_| u.load_more());
    }
    {
        let u = ui.clone();
        library_toggle.connect_toggled(move |b| {
            if u.updating_panels.get() {
                return;
            }
            u.sidebar_requested.set(b.is_active());
            if b.is_active() && u.compact_layout() {
                u.show_details.set(Some(false));
            }
            u.update_panels();
        });
    }
    {
        let u = ui.clone();
        source_button.connect_clicked(move |_| {
            if let Some(t) = u.current.borrow().clone() {
                u.source_dialog(&t);
            }
        });
    }
    {
        let u = ui.clone();
        album_article.connect_clicked(move |_| {
            if let Some((title, artist)) = u.album_info.borrow().clone() {
                details::show_album(&u.window, u.api.clone(), title, artist);
            }
        });
    }
    motion::apply(&ui.window.clone().upcast(), ui.motion_mode.get());
    if let Some(settings) = gtk::Settings::default() {
        let weak = Rc::downgrade(&ui);
        settings.connect_gtk_enable_animations_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.apply_transport_motion(&read_pref("transport_motion"));
            }
        });
    }
    {
        let u = ui.clone();
        mini_like.connect_clicked(move |_| {
            if let Some(t) = u.current.borrow().clone() {
                u.favorite(&t, !t.liked);
            }
        });
    }
    {
        let u = ui.clone();
        about_track.connect_clicked(move |_| {
            if let Some(t) = u.current.borrow().clone() {
                u.open_track_info(t);
            }
        });
    }
    {
        let u = ui.clone();
        let weak = Rc::downgrade(&u);
        u.now_artist_card.button.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };
            let track = u.current.borrow().clone();
            if let Some(t) = track {
                details::show_artist(&u.window, u.api.clone(), t.artist);
            }
        });
        let weak = Rc::downgrade(&u);
        u.now_artist_card.open.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };
            let track = u.current.borrow().clone();
            if let Some(track) = track {
                u.capture_navigation_source(&u.now_artist_card.widget);
                u.open_artist(&track);
            }
        });
        let weak = Rc::downgrade(&u);
        u.now_artist_card.widget.connect_map(move |_| {
            if let Some(u) = weak.upgrade() && let Some(track) = u.current.borrow().as_ref() {
                u.now_artist_card.populate(&u, track);
            }
        });
    }
    {
        let u = ui.clone();
        panel_button.connect_clicked(move |_| {
            if u.panel_revealer.reveals_child() {
                u.show_details.set(Some(false));
                u.update_panels();
            } else {
                let tab = u
                    .panel_stack
                    .visible_child_name()
                    .unwrap_or_else(|| "now".into());
                u.select_panel(&tab);
            }
        });
    }
    {
        let u = ui.clone();
        ui.panel_stack.connect_visible_child_notify(move |stack| {
            for (button, name) in &u.panel_tabs {
                button.set_active(stack.visible_child_name().as_deref() == Some(name.as_str()));
            }
            if stack.visible_child_name().as_deref() == Some("history") {
                u.fill_history_panel();
            } else if stack.visible_child_name().as_deref() == Some("queue") {
                u.open_queue_panel();
            }
            u.update_panel_button();
        });
    }
    {
        let u = ui.clone();
        playlist_manage.connect_clicked(move |b| {
            let path = u.page.route().clone();
            if path.starts_with("/api/playlists/") {
                u.playlist_menu(path, u.title.text().to_string(), b.upcast_ref());
            }
        });
    }
    {
        let u = ui.clone();
        ui.artist_view
            .vadjustment()
            .connect_value_changed(move |_| u.flush_artist_covers());
    }
    for (button, name) in panel_tabs {
        let u = ui.clone();
        button.connect_toggled(move |b| {
            if b.is_active() && u.panel_stack.visible_child_name().as_deref() != Some(name) {
                u.select_panel(name);
            }
        });
    }
    ui.install_factory();
    ui.install_queue_list();
    ui.install_queue_drag();
    {
        let weak = Rc::downgrade(&ui);
        scroll.vadjustment().connect_value_changed(move |_| {
            if let Some(u) = weak.upgrade() {
                if !u.cover_flush_scheduled.replace(true) {
                    let weak=Rc::downgrade(&u);
                    glib::timeout_add_local_once(Duration::from_millis(80),move ||{if let Some(u)=weak.upgrade(){u.cover_flush_scheduled.set(false);u.flush_deferred_covers();}});
                }
            }
        });
    }
    {
        let weak = Rc::downgrade(&ui);
        search_scope.connect_selected_notify(move |_| {
            if let Some(u) = weak.upgrade() {
                u.cache.borrow_mut().retain(|(route, _)| !route.starts_with("search:"));
            }
        });
    }
    for filter in [&search_scope, &search_kind] {
        let u = ui.clone();
        filter.connect_selected_notify(move |_| {
            u.search_kind.set_visible(u.search_scope.selected() == 0);
            let query = u.search.text().trim().to_string();
            if !query.is_empty() && u.page.route().starts_with("search") {
                u.navigate(&format!("search:{query}"), true);
            }
        });
    }
    {
        let u = ui.clone();
        sort.connect_selected_notify(move |s| {
            if u.restoring_list.get() {
                return;
            }
            if let Some(key) = Ui::list_sort_section(&u.page.route()) {
                let mut sorts = read_pref("list_sorts");
                if !sorts.is_object() {
                    sorts = json!({});
                }
                sorts[key] = json!(s.selected());
                u.save_preferences(&[("list_sorts", sorts)], &[]);
            }
            u.apply_list_options();
        });
    }
    {
        let weak = Rc::downgrade(&ui);
        list_filter.connect_changed(move |_| {
            if let Some(u) = weak.upgrade() {
                if !u.restoring_list.get() {
                    u.apply_list_options();
                }
            }
        });
    }

    {
        let weak = Rc::downgrade(&ui);
        collection_view.connect_selected_notify(move |control| {
            let Some(u) = weak.upgrade() else { return };
            if u.restoring_list.get() || control.selected() > 1 {
                return;
            }
            let page = u.page.route().clone();
            if Ui::is_collection(&page) {
                let mut views = read_pref("list_views");
                if !views.is_object() {
                    views = json!({});
                }
                views[&page] = json!(control.selected());
                u.save_preferences(&[("list_views", views)], &[]);
                u.fill_card_page();
            }
        });
    }

    {
        let u = ui.clone();
        swipe::install(&ui);
        back.connect_clicked(move |_| u.history_step(-1));
    }
    {
        let u = ui.clone();
        forward.connect_clicked(move |_| u.history_step(1));
    }
    {
        let u = ui.clone();
        home.connect_clicked(move |_| u.navigate("home", false));
    }
    {
        let u = ui.clone();
        create.connect_clicked(move |_| u.create_playlist());
    }
    {
        let u = Rc::downgrade(&ui);
        album_download.connect_clicked(move |_| {
            let Some(u) = u.upgrade() else { return };
            let route = u.page.route().clone();
            if Ui::is_album(&route) {
                let name = u.title.text();
                let tracks = u.source_items.borrow().iter().filter_map(|item| match item {
                    Item::Track(track) => Some(track.clone()),
                    _ => None,
                }).collect::<Vec<_>>();
                if tracks.is_empty() {
                    u.download_release(&name, vec![route]);
                } else {
                    u.download_selection(&name, tracks);
                }
            }
        });
    }
    {
        let weak = Rc::downgrade(&ui);
        downloads_jobs.connect_clicked(move |source| {
            if let Some(u) = weak.upgrade() {
                let route = if u.page.route().as_str() == "downloads" { "download_jobs" } else { "downloads" };
                u.navigate_from_widget(route, source);
            }
        });
    }
    {
        let u = ui.clone();
        preferences.connect_clicked(move |source| {
            if u.page.route().as_str() == "settings" {
                if u.history_index.get() == 0 {
                    u.navigate("home", false);
                } else {
                    u.history_step(-1);
                }
            } else {
                u.navigate_from_widget("settings", source);
            }
        });
    }
    {
        let u = ui.clone();
        lyrics.connect_clicked(move |_| {
            if let Some(track) = u.current.borrow().clone() {
                u.open_details(track);
            }
        });
    }
    {
        let weak = Rc::downgrade(&ui);
        ui.now_lyrics.widget().connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade()
                && let Some(track) = ui.current.borrow().clone()
            {
                ui.open_details(track);
            }
        });
    }
    {
        let u = ui.clone();
        repeat_player.connect_clicked(move |b| {
            let mode = (u.repeat.get() + 1) % 3;
            u.repeat.set(mode);
            repeat_icon.set_text(glyph(if mode == 2 {
                "repeat-one"
            } else {
                "media-playlist-repeat-symbolic"
            }));
            if mode == 0 {
                b.remove_css_class("selected")
            } else {
                b.add_css_class("selected")
            }
            set_action_label(b, match mode {
                1 => "Повтор всей очереди",
                2 => "Повтор трека",
                _ => "Повтор выключен",
            });
        });
    }
    {
        let u = ui.clone();
        shuffle_player.connect_toggled(move |b| {
            set_action_label(b.upcast_ref(), if b.is_active() {
                "Перемешивание включено"
            } else {
                "Перемешивание выключено"
            });
            u.set_shuffle(b.is_active());
        });
    }

    *ui.mpris.borrow_mut() = mpris::install(&ui);
    for (b, key) in navs {
        let u = ui.clone();
        b.connect_toggled(move |b| {
            if b.is_active() && !u.switching_nav.get() {
                u.navigate_from_widget(&key, b);
            }
        });
    }
    {
        let u = ui.clone();
        refresh.connect_clicked(move |_| {
            let key = u.page.route().clone();
            u.navigate(&key, true);
        });
    }
    ui.install_search();
    taste::Picker::install(&ui);
    {
        let ui = Rc::downgrade(&ui);
        wave_settings.connect_clicked(move |_| {
            if let Some(ui) = ui.upgrade() { wave_presets::open(&ui); }
        });
    }
    {
        let weak = Rc::downgrade(&ui);
        personal_refresh.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.refresh_personal_mixes();
            }
        });
        let weak = Rc::downgrade(&ui);
        personal_rename.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.rename_personal_mix();
            }
        });
    }
    {
        let ui = Rc::downgrade(&ui);
        glib::timeout_add_seconds_local(6, move || {
            let Some(ui) = ui.upgrade() else { return glib::ControlFlow::Break };
            ui.flush_offers();
            glib::ControlFlow::Continue
        });
    }
    {
        let weak = Rc::downgrade(&ui);
        ui.wave_relax_language.connect_clicked(move |_| {
            if let Some(u) = weak.upgrade() {
                let mut choice = u.wave_tuning.selected();
                choice.preset = None;
                if let Some(language) = choice.options["language_policy"]["languages"][0].as_str() {
                    choice.options["language_policy"] = json!({"mode":"auto","languages":[language]});
                    u.change_wave_settings(choice);
                }
            }
        });
    }
    {
        let u = ui.clone();
        mix_button.connect_clicked(move |_| {
            let route = u.page.route().clone();
            if u.toggle_collection(&route) { return; }
            let first = u.items.borrow().iter().position(|i| matches!(i, Item::Track(_)));
            if let Some(first) = first {
                u.activate_collection(first);
            } else if u.page.route().as_str() == "wave" {
                u.start_wave();
            }
        });
    }
    {
        let u = ui.clone();
        queue_button.connect_clicked(move |_| u.show_queue());
    }
    {
        let u = ui.clone();
        shuffle.connect_clicked(move |_| {
            let mut q: Vec<_> = u
                .items
                .borrow()
                .iter()
                .filter_map(|i| {
                    if let Item::Track(t) = i {
                        Some(t.clone())
                    } else {
                        None
                    }
                })
                .collect();
            let seed = unique()
                .bytes()
                .fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
            for i in (1..q.len()).rev() {
                q.swap(i, seed.wrapping_mul(i + 17) % (i + 1));
            }
            if !q.is_empty() {
                u.invalidate_continuation();
                u.leave_wave();
                u.set_page_queue_source(&q, true);
                u.user_queue_end.set(0);
                *u.queue_original.borrow_mut() = q.clone();
                *u.queue.borrow_mut() = q;
                u.play_index(0);
                u.bind_recent_start();
            }
        });
    }
    {
        let u = ui.clone();
        import_button.connect_clicked(move |_| u.import_dialog());
    }
    {
        let u = ui.clone();
        ui.play_button.connect_clicked(move |button| {
            if button.is_sensitive() {
                u.toggle_play();
            }
        });
    }
    {
        let u = ui.clone();
        previous.connect_clicked(move |_| {
            if u.player.number("time-pos") > 3. {
                u.seek_to(0.);
            } else if u.index.get() > 0 {
                u.advance_to(u.index.get() - 1, false);
            }
        });
    }
    {
        let u = ui.clone();
        next.connect_clicked(move |_| u.next(false));
    }
    {
        let u = ui.clone();
        volume.connect_value_changed(move |s| u.player.set("volume", &s.value().to_string()));
    }
    ui.install_seek();
    ui.apply_seek_step();
    {
        let u = ui.clone();
        ui.like_button.connect_clicked(move |_| {
            let t = u.current.borrow().clone();
            if let Some(t) = t {
                u.favorite(&t, !t.liked);
            }
        });
    }
    {
        let u = ui.clone();
        ui.list.connect_activate(move |_, p| u.activate(p as usize));
    }
    {
        let u = Rc::downgrade(&ui);
        glib::timeout_add_local(Duration::from_millis(500), move || {
            if let Some(u) = u.upgrade() {
                u.tick();
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }
    ui.install_shortcuts(&ui.window);
    if let Some(app) = ui.window.application() {
        let weak = Rc::downgrade(&ui);
        app.connect_window_added(move |_, window| {
            if let Some(ui) = weak.upgrade()
                && window != ui.window.upcast_ref::<gtk::Window>()
            {
                ui.install_shortcuts(window);
            }
        });
    }
    autoscroll::install(&ui.window);
    for (label, action) in [
        (&ui.mini_title, 0),
        (&ui.now_title, 0),
        (&ui.mini_artist, 1),
        (&ui.mini_album, 2),
        (&ui.now_artist, 1),
        (&ui.now_album, 2),
    ] {
        let weak=Rc::downgrade(&ui);
        ui.link_track_field(label,move || {let u=weak.upgrade()?;let track=u.current.borrow().clone();track},action==1);
    }

    {
        let u = ui.clone();
        search::bind_link(&ui.title, move || {
            let album = u.album_info.borrow().clone();
            if let Some((title, artist)) = album {
                details::show_album(&u.window, u.api.clone(), title, artist);
            } else if u.page.route().contains("/artist") {
                details::show_artist(&u.window, u.api.clone(), u.title.text().to_string());
            }
        });
    }
    {
        let u = ui.clone();
        search::bind_link(&ui.subtitle, move || {
            // Drop the RefCell guard before navigation resets album metadata.
            let artist = u.album_artist.borrow().clone();
            if let Some(track) = artist {
                u.capture_navigation_source(&u.subtitle);
                u.open_artist(&track);
            }
        });
    }

    // Reserve only the two navigation buttons; do not compete with primary drags.
    for (button, direction) in [(8, -1), (9, 1)] {
        let mouse = gtk::GestureClick::new();
        mouse.set_button(button);
        mouse.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&ui);
        mouse.connect_pressed(move |_, _, _, _| {
            if let Some(u) = weak.upgrade() {
                u.history_step(direction);
            }
        });
        ui.window.add_controller(mouse);
    }
    tray::install(app, &ui, &previous, &next, present);
    {
        let u = ui.clone();
        ui.window.connect_close_request(move |_| {
            u.finish_playback();
            glib::Propagation::Proceed
        });
    }
    {
        let u = ui.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = rx.recv().await {
                u.handle(event);
            }
        });
    }
    {
        let weak = Rc::downgrade(&ui);
        search::bind_link(&ui.status, move || {
            if let Some(u) = weak.upgrade() {
                u.navigate("download_jobs", true);
            }
        });
        let weak = Rc::downgrade(&ui);
        ui.window.connect_map(move |_| {
            if let Some(u) = weak.upgrade() {
                u.schedule_notice_expiry();
            }
        });
        let pending = ui.status_timeout.clone();
        ui.window.connect_unmap(move |_| {
            if let Some(timeout) = pending.borrow_mut().take() {
                timeout.remove();
            }
        });
    }
    if ui.test {
        install_test_control(&ui);
    }
    ui.apply_appearance();
    ui.apply_volume_limit();
    if present {
        ui.window.present();
    }
    ui.connect_backend();
}

impl Ui {
    fn finish_playback(&self) {
        self.page.close();
        if !self.test {
            let volume = self.player.number("volume");
            self.save_preferences(&[("volume_curve_v2", json!(volume)), ("volume", json!((volume / 100.).powi(2) * 100.))], &[]);
        }
        self.save_playback();
        self.save_startup_page();
        self.report("interrupted");
        self.player.command(&["stop"]);
    }

    fn quit(&self) {
        // GtkWindow.close() has no effect before the first realization.
        self.finish_playback();
        if let Some(app) = self.window.application() {
            app.quit();
        }
    }

    fn download_notice(&self, text: &str, error: bool) {
        self.notice(text, error);
        self.status.set_can_target(true);
        search::set_link_enabled(&self.status, true);
        self.status.set_tooltip_text(Some("Открыть задачи загрузки"));
    }

    fn notice(&self, text: &str, error: bool) {
        self.set_notice(text, error, true);
    }

    fn set_notice(&self, text: &str, error: bool, expires: bool) {
        if let Some(timeout) = self.status_timeout.borrow_mut().take() {
            timeout.remove();
        }
        self.status.set_can_target(false);
        search::set_link_enabled(&self.status, false);
        self.status.set_tooltip_text(None);
        self.status.set_text(text);
        if error {
            self.status.add_css_class("error");
        } else {
            self.status.remove_css_class("error");
        }
        self.update_status_visibility();
        self.status_expires.set(expires && !text.is_empty());
        self.schedule_notice_expiry();
    }

    fn schedule_notice_expiry(&self) {
        if self.window.is_mapped() && self.status_expires.get()
            && !self.status.text().is_empty() && self.status_timeout.borrow().is_none()
        {
            let status = self.status.downgrade();
            let pending = Rc::downgrade(&self.status_timeout);
            let timeout = glib::timeout_add_local_once(Duration::from_secs(5), move || {
                if let Some(pending) = pending.upgrade() {
                    pending.borrow_mut().take();
                }
                if let Some(status) = status.upgrade() {
                    status.set_text("");
                    status.set_visible(false);
                }
            });
            self.status_timeout.replace(Some(timeout));
        }
    }

    fn update_status_visibility(&self) {
        let visible = match self.status_level.get() {
            0 => false,
            1 => self.status.has_css_class("error"),
            _ => true,
        };
        self.status.set_visible(visible && !self.status.text().is_empty());
    }

    fn set_page_loading(&self, loading: bool) {
        self.status_loader.set_visible(loading);
        self.page.set_loading(loading);
    }
    fn load_collection(self: &Rc<Self>, route: &'static str, refresh: bool) {
        let Some(revision) = self.page.fetch(route, refresh, Instant::now()) else {
            return;
        };
        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.navigation.run(move || {
            let path = if route == "likes" { "/api/nd/liked" } else { "/api/downloads?status=done&limit=500" };
            let result = api.get_with_timeout(path, Duration::from_secs(40))
                .map(|value| collection_disk::snapshot(route, value));
            let _ = tx.send_blocking(Event::CollectionCache(route, revision, result));
        }) && self.page.on_collection(route, revision, None, Instant::now())
            .is_some_and(|action| action.display != CollectionDisplay::Skip)
        {
            self.set_page_loading(false);
            self.render_items();
            self.notice("Список занят. Повторите попытку.", true);
        }
    }

    fn restore_collections(&self) {
        for route in ["likes", "downloads"] {
            if let Some(value) = collection_disk::path(&self.api, route).and_then(|path| collection_disk::load(&path)) {
                self.page.restore(route, value);
            }
        }
    }

    fn open_cached_collection(self: &Rc<Self>, route: &'static str, refresh: bool) {
        let cached = self.page.cached(route);
        if let Some(value) = cached {
            let generation = self.page.generation();
            let ui = Rc::downgrade(self);
            self.navigation_stage.after_paint(move || {
                if let Some(ui) = ui.upgrade()
                    && ui.page.awaiting(generation)
                {
                    ui.handle(Event::Page(generation, route.to_owned(), Ok((*value).clone())));
                }
            });
        } else {
            self.subtitle.set_text("");
            self.notice("Загружаем…", false);
        }
        self.load_collection(route, refresh);
    }

    fn invalidate_collection(&self, route: &'static str) {
        self.page.invalidate(route);
    }

    fn show_popular_tracks(&self, page: &Value) {
        let tracks = api::tracks(&page["top_tracks"]);
        let name = text(&page["artist"], "name");
        self.title.set_text(&format!("Популярные треки · {name}"));
        self.subtitle.set_text(&artist::count_label(tracks.len(), ["трек", "трека", "треков"]));
        self.more_button.set_visible(false);
        self.set_items(tracks.into_iter().map(Item::Track).collect());
        self.notice("", false);
    }

    fn remember_page(&self, route: &str, value: &Value) {
        let mut cache = self.cache.borrow_mut();
        cache.retain(|(key, _)| key != route);
        cache.push_back((route.into(), value.clone()));
        while cache.len() > 6 {
            cache.pop_front();
        }
    }

    fn render_cached_page(self: &Rc<Self>, generation: Generation, route: String, value: Value) {
        if !self.page.loading() || self.page.route().as_str() != route {
            self.handle(Event::Page(generation, route, Ok(value)));
            return;
        }
        let u = Rc::downgrade(self);
        self.navigation_stage.after_paint(move || {
            if let Some(u) = u.upgrade()
                && u.page.awaiting(generation)
            {
                u.handle(Event::Page(generation, route, Ok(value)));
            }
        });
    }

    fn load_home_mix(&self) {
        let revision = self.taste.mix_revision.get() + 1;
        self.taste.mix_revision.set(revision);
        let api = self.api.clone();
        let tx = self.tx.clone();
        self.enrichment.run(move || {
            if let Ok(mix) = api.get_with_timeout("/api/mixes/today", Duration::from_secs(12)) {
                let _ = tx.send_blocking(Event::HomeMix(revision, mix));
            }
        });
    }

    fn request(
        self: &Rc<Self>,
        kind: String,
        path: String,
        query: Vec<(String, String)>,
        post: Option<Value>,
    ) {
        let generation = self.page.request();
        self.status_loader.set_visible(true);
        self.notice("Загружаем…", false);
        let metadata_page = post.is_none() && metadata_disk::is_page(&path);
        if navigation::use_snapshot(&kind, metadata_page, post.is_none(), path.ends_with("/start")) {
            let cached = self
                .cache
                .borrow()
                .iter()
                .find(|(k, _)| k == &kind)
                .map(|(_, v)| v.clone());
            if let Some(v) = cached {
                self.render_cached_page(generation, kind, v);
                return;
            }
        }
        let api = self.api.clone();
        let tx = self.tx.clone();
        let is_navigation = post.is_none();
        let pool = if is_navigation { &self.navigation } else { &self.net };
        let enrichment = self.enrichment.clone();
        let latest = self.page.latest();
        if metadata_page && let Some(store) = metadata_disk::Store::new(&api) {
            let weak = Rc::downgrade(self);
            let route = kind.clone();
            let key = metadata_disk::page_key(&path);
            let (send, receive) = async_channel::bounded(1);
            metadata_disk::disk().run(move || {
                let _ = send.send_blocking(store.read::<Value>(&key));
            });
            glib::spawn_future_local(async move {
                if let (Ok(Some(value)), Some(ui)) = (receive.recv().await, weak.upgrade())
                    && ui.page.awaiting(generation)
                {
                    ui.render_cached_page(generation, route, value);
                }
            });
        }
        let wave_deadline = (kind == "wave" || kind.starts_with("wave_preview:"))
            .then(|| self.wave_deadline.get());
        let artist_mix_seed = self.artist_mix_seed(&kind);
        if !pool.run(move || {
            if is_navigation && !latest.accepts(generation) {
                return;
            }
            let result = if let Some(mut body) = post {
                let expected_language = (body["language_policy"]["mode"] == "strict")
                    .then(|| body["language_policy"].clone());
                let preset = body["preset_id"].as_str().map(|id| (id.to_owned(), body["preset_revision"].clone()));
                if kind.starts_with("wave") && path.ends_with("/next") && let Some(fields) = body.as_object_mut() {
                    fields.remove("language_policy");
                }
                if preset.is_some() && let Some(fields) = body.as_object_mut() {
                    fields.remove("language_policy");
                }
                let personal_wave = (kind == "wave" || kind.starts_with("wave_preview:")) && path.ends_with("/start") && body["seed"].is_null() && preset.is_none();
                let timeout = wave_deadline.map_or(Duration::from_secs(100), |deadline| {
                    deadline.saturating_duration_since(Instant::now())
                });
                let response = if timeout.is_zero() {
                    Err("Источники волны не ответили вовремя".into())
                } else {
                    match api.post_with_status(&path, body, timeout) {
                        Err((Some(409), _)) if personal_wave => {
                            let _ = tx.send_blocking(Event::WaveNeedsArtists(generation));
                            return;
                        }
                        Err((_, message)) => Err(message),
                        Ok(value) => Ok(value),
                    }
                };
                response.and_then(|value| {
                    if let Some((id, revision)) = preset
                        && (value["preset_id"].as_str() != Some(&id) || value["preset_revision"] != revision)
                    {
                        return Err("Сервер не подтвердил версию пресета".into());
                    }
                    if let Some(policy) = &expected_language {
                        api::confirm_wave_policy(value, policy)
                    } else {
                        Ok(value)
                    }
                })
            } else if let Some(artist_ref) = kind.strip_prefix(artist_mix::PREFIX) {
                artist_mix::load(&api, artist_ref, artist_mix_seed)
            } else if query.is_empty() {
                api.get_with_timeout(&path, Duration::from_secs(30))
            } else {
                let params: Vec<_> = query.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                api.query_with_timeout(&path, &params, Duration::from_secs(25))
            };
            if is_navigation && !latest.accepts(generation) {
                return;
            }
            let result = if metadata_page && let Some(store) = metadata_disk::Store::new(&api) {
                let key = metadata_disk::page_key(&path);
                match result {
                    Ok(value) => {
                        store.write(&key, &value);
                        if path.starts_with("/api/catalog/artist/") || path.starts_with("/api/nd/artists/") {
                            Self::refresh_liked_artist_art(&api, &path, &value);
                        }
                        Ok(value)
                    }
                    Err(error) => store.read(&key).ok_or(error),
                }
            } else {
                result
            };
            let local = result.as_ref().ok().filter(|_| {
                path.starts_with("/api/nd/artists/") || path.starts_with("/api/nd/albums/")
            }).cloned();
            let _ = tx.send_blocking(Event::Page(generation, kind.clone(), result));
            if let Some(local) = local {
                let artist = path.starts_with("/api/nd/artists/");
                enrichment.run(move || {
                    let complete = if artist {
                        artist::complete_artist(&api, local.clone())
                    } else {
                        complete_album(&api, local.clone())
                    };
                    if complete != local {
                        if let Some(store) = metadata_disk::Store::new(&api) {
                            store.write(&metadata_disk::page_key(&path), &complete);
                            if artist {
                                Self::refresh_liked_artist_art(&api, &path, &complete);
                            }
                        }
                        let _ = tx.send_blocking(Event::EnrichedPage(generation, kind, local, complete));
                    }
                });
            }
        }) {
            if self.wave_start_request.get() == Some(generation) {
                self.wave_start_request.set(None);
                self.update_play_control();
            }
            self.set_page_loading(false);
            self.render_items();
            self.notice("Запрос не отправлен. Повторите попытку", true);
        }
    }
    fn remember_list_anchor(&self) {
        if self.content_list.is_visible() && self.list_filter.text().is_empty()
            && !self.items.borrow().is_empty()
        {
            self.page.remember_anchor(self.list_adjustment.value());
        }
    }

    fn capture_navigation_source(&self, source: &impl IsA<gtk::Widget>) {
        if motion::container_enabled(self.motion_mode.get()) {
            self.navigation_origin.replace(self.navigation_stage.origin(source));
        }
    }

    fn navigate_from_widget(self: &Rc<Self>, key: &str, source: &impl IsA<gtk::Widget>) {
        self.capture_navigation_source(source);
        self.navigate(key, false);
    }

    fn defer_navigation_source(&self, generation: Generation) {
        let origin = self.navigation_origin.borrow_mut().take();
        self.pending_origin.replace(origin.map(|origin| (generation, origin)));
    }

    fn resume_navigation_source(&self, generation: Generation) {
        if let Some((request, origin)) = self.pending_origin.borrow_mut().take()
            && request == generation && motion::container_enabled(self.motion_mode.get())
        {
            self.navigation_origin.replace(Some(origin));
        }
    }

    fn animate_navigation(&self, key: &str, refresh: bool) {
        self.pending_origin.borrow_mut().take();
        let previous = self.page.route().clone();
        let source = ripple::take_source(&self.window);
        let movement = self.history_move.get();
        let origin = self.navigation_origin.borrow_mut().take();
        if previous == key || previous.is_empty() {
            return;
        }
        let dismiss = key == "home" || (previous == "settings" && movement < 0);
        let origin = origin.or_else(|| {
            if movement == 0 && key == "home" && motion::container_enabled(self.motion_mode.get()) {
                return self.navigation_stage.origin(&self.home_button);
            }
            if movement != 0 || refresh || key.starts_with("search:") || !motion::container_enabled(self.motion_mode.get()) {
                return None;
            }
            source.as_ref().and_then(|widget| self.navigation_stage.origin(widget))
        });
        let history_origin = || self.history_origins.borrow().iter().rev().find(|(from, to, _)| {
            if movement < 0 { from == key && to == &previous } else { from == &previous && to == key }
        }).map(|(_, to, origin)| (origin.clone(), to == "home"));
        let pattern = if movement != 0 {
            history_origin().map_or(motion::Transition::History(movement), |(origin, shrinks)| {
                motion::Transition::Container(origin, (movement < 0) ^ shrinks)
            })
        } else if let Some(origin) = origin {
            let mut origins = self.history_origins.borrow_mut();
            origins.retain(|(from, to, _)| from != &previous || to != key);
            origins.push_back((previous, key.into(), origin.clone()));
            if origins.len() > 4 { origins.pop_front(); }
            motion::Transition::Container(origin, key == "home")
        } else {
            motion::Transition::Section
        };
        let pattern = if dismiss {
            match pattern {
                motion::Transition::Container(origin, true) => motion::Transition::Dismiss(Some(origin)),
                motion::Transition::History(_) | motion::Transition::Section => motion::Transition::Dismiss(None),
                pattern => pattern,
            }
        } else {
            pattern
        };
        self.navigation_stage.transition(pattern, self.motion_mode.get());
    }

    fn record_navigation(&self, key: &str) {
        self.remember_startup_page(key);
        if self.history_move.get() == 0
            && self.history.borrow().get(self.history_index.get()).map(String::as_str) != Some(key)
        {
            let n = self.history_index.get();
            let mut history = self.history.borrow_mut();
            if !history.is_empty() {
                history.truncate(n + 1);
            }
            history.push(key.into());
            self.history_index.set(history.len() - 1);
        }
    }

    fn navigate(self: &Rc<Self>, key: &str, refresh: bool) {
        if key == "wave_preview" || key == "wave" {
            self.navigate("home", refresh);
            return;
        }
        self.search_dock.close();
        self.animate_navigation(key, refresh);
        viewer::close_inline();
        self.artwork_layer.cancel();
        self.record_navigation(key);
        self.remember_list_anchor();
        self.restoring_list.set(true);
        self.list_filter.set_text("");
        let sort = Self::list_sort_section(key)
            .and_then(|section| read_pref("list_sorts")[section].as_u64())
            .unwrap_or(0).min(2);
        self.sort.set_selected(sort as u32);
        self.collection_view.set_visible(Self::is_collection(key));
        self.collection_view.set_selected(
            read_pref("list_views")[key]
                .as_u64()
                .filter(|view| *view <= 1)
                .map_or_else(settings::default_collection_view, |view| view as u32),
        );
        self.list_filter.set_visible(Self::list_sort_section(key).is_some());
        self.restoring_list.set(false);
        self.search_filters.set_visible(key.starts_with("search"));
        self.notice("", false);
        self.page.navigate(key);
        self.status_loader.set_visible(self.page.loading());
        self.subtitle.set_text("");
        self.more_button.set_visible(false);
        self.settings_view.set_visible(false);
        self.artist_view.set_visible(false);
        self.home_scroll.set_visible(key == "home");
        self.page_tools.set_visible(key != "home");
        self.personal_refresh.set_visible(key.starts_with("personal:"));
        self.personal_rename.set_visible(false);
        self.configure_collection_actions(key);
        self.content_list.set_visible(!matches!(key, "home" | "settings"));
        if key == "home" && self.navigation_stage.dismissing() {
            self.items.borrow_mut().clear();
            self.source_items.borrow_mut().clear();
            self.list_revision.set(self.list_revision.get().wrapping_add(1));
            let ui = Rc::downgrade(self);
            self.navigation_stage.after_transition(move || {
                if let Some(ui) = ui.upgrade() && ui.page.route().as_str() == "home" {
                    ui.set_items(vec![]);
                }
            });
        } else {
            self.set_items(vec![]);
        }
        self.load_cover("", &self.page_cover);
        self.page_cover.set_visible(false);
        search::set_link_enabled(&self.title, false);
        search::set_link_enabled(&self.subtitle, false);
        *self.album_info.borrow_mut() = None;
        *self.album_artist.borrow_mut() = None;

        let section = if key.starts_with("search:") {
            "search"
        } else if key.starts_with("/api/playlists/") {
            "playlists"
        } else if key == "download_jobs" {
            "downloads"
        } else if key.starts_with("/api/nd/") {
            "library"
        } else if matches!(key, "mix" | "wave") {
            "home"
        } else {
            key
        };
        self.switching_nav.set(true);
        for (button, name) in &self.nav_buttons {
            button.set_active(name == section);
        }
        self.switching_nav.set(false);
        if refresh {
            self.cache.borrow_mut().retain(|(k, _)| k != key);
        }
        if key == "home" {
            self.title.set_text("Главная");
            self.fill_home();
            self.load_home_mix();
            return;
        }
        if let Some(path) = key.strip_prefix("artist_tracks:") {
            let snapshot = self.cache.borrow().iter()
                .find(|(route, _)| route == key).map(|(_, value)| value.clone());
            if let Some(value) = snapshot.filter(|_| !refresh) {
                self.show_popular_tracks(&value);
            } else if path.starts_with("/api/nd/artists/") || path.starts_with("/api/catalog/artist/") {
                self.title.set_text("Популярные треки");
                self.set_page_loading(true);
                self.request(key.into(), path.into(), vec![], None);
            } else {
                self.notice("Откройте список со страницы исполнителя", true);
            }
            return;
        }
        if let Some(id) = key.strip_prefix("personal:") {
            let group = self.personal_mixes.borrow()["groups"]
                .as_array()
                .and_then(|groups| groups.iter().find(|group| group["id"] == id
                    || id == "supermix" && group["kind"] == "supermix"))
                .cloned();
            if let Some(group) = group {
                self.personal_rename.set_visible(group["kind"] != "supermix" && id != "supermix");
                self.title.set_text(playlists::mix_title(&group));
                let count = group["tracks"].as_array().map_or(0, Vec::len);
                self.subtitle.set_text(&artist::count_label(count, ["трек", "трека", "треков"]));
                self.set_items(
                    api::tracks(&group["tracks"])
                        .into_iter()
                        .map(Item::Track)
                        .collect(),
                );
                self.more_button.set_visible(false);
            } else {
                self.title.set_text("Микс обновлён");
                self.subtitle.set_text("Выберите актуальный микс в плейлистах");
            }
            return;
        }
        if key.starts_with(artist_mix::PREFIX) {
            let title = self.artist_mix_seed(key).map(|mix| format!("Микс · {}", mix.name))
                .unwrap_or_else(|| "Микс по артисту".into());
            self.title.set_text(&title);
            self.request(key.into(), key.into(), vec![], None);
            return;
        }
        if key == "settings" {
            self.title.set_text("Настройки");
            self.subtitle.set_text("");
            self.page_tools.set_visible(false);
            self.home_scroll.set_visible(false);
            self.content_list.set_visible(false);
            self.show_preferences();
            self.settings_view.set_visible(true);
            self.more_button.set_visible(false);
            return;
        }
        let (title, sub, path) = match key {
            "search" => {
                self.title.set_text("Поиск");
                self.subtitle.set_text("");
                self.search.grab_focus();
                let query = self.search.text().trim().to_string();
                if query.is_empty() {
                    self.set_items(vec![]);
                    self.more_button.set_visible(false);
                } else {
                    self.navigate(&format!("search:{query}"), false);
                }
                return;
            }
            "likes" => {
                self.title.set_text("Любимые треки");
                self.open_cached_collection("likes", refresh);
                return;
            }
            "library" => ("Моя библиотека", "", "/api/nd/albums"),
            "artists" => ("Исполнители", "", "/api/nd/artists"),
            "playlists" => ("Ваши плейлисты", "", "/api/playlists"),
            "downloads" => {
                self.title.set_text("Скачанное");
                self.open_cached_collection("downloads", refresh);
                return;
            }
            "download_jobs" => ("Задачи загрузки", "", "/api/downloads"),
            "mix" => ("Микс дня", "", "/api/mixes/today"),
            _ if key.starts_with("search:") => {
                self.title.set_text("Результаты поиска");
                self.subtitle
                    .set_text(&format!("По запросу «{}»", &key[7..]));
                let scope = self.search_scope.selected();
                let mut params = vec![("q".into(), key[7..].into())];
                match scope {
                    1 => params.push(("group".into(), "sources".into())),
                    2 => params.push(("group".into(), "reuploads".into())),
                    _ => (),
                }
                self.request(
                    key.into(),
                    if scope == 0 {
                        "/api/search"
                    } else {
                        "/api/search/providers"
                    }
                    .into(),
                    params,
                    None,
                );
                return;
            }
            _ if key.starts_with('/') => {
                self.title.set_text("Медиатека");
                self.subtitle.set_text("");
                self.request(key.into(), key.into(), vec![], None);
                return;
            }
            _ => return,
        };
        self.title.set_text(title);
        self.subtitle.set_text(sub);
        self.request(key.into(), path.into(), vec![], None);
        if key == "download_jobs" { self.watch_downloads(); }
    }

    fn navigate_from(self: &Rc<Self>, key: &str, title: &str, source: &gtk::Button, artwork: &gtk::Picture) {
        self.navigate_from_widget(key, source);
        if self.page.loading() && key.starts_with("/api/") {
            self.title.set_text(title);
            if let Some(texture) = artwork.paintable() {
                self.page_cover.set_paintable(Some(&texture));
                self.page_cover.set_visible(true);
            }
        }
    }
    fn is_album(route: &str) -> bool {
        route.starts_with("/api/nd/albums/") || route.starts_with("/api/catalog/album/")
    }

    fn configure_collection_actions(self: &Rc<Self>, route: &str) {
        self.wave_options.set_visible(matches!(route, "wave" | "wave_preview"));
        let playlist = route.starts_with("/api/playlists/");
        let album = Self::is_album(route);
        let downloaded = route == "downloads";
        let jobs = route == "download_jobs";
        let index = route == "playlists";
        let playback = !matches!(route, "home" | "settings" | "playlists" | "download_jobs" | "artists" | "library");
        if let Some(header) = self.title.parent().and_then(|heading| heading.parent()) {
            for class in ["playlist-heading", "album-heading"] {
                header.remove_css_class(class);
            }
            if playlist || downloaded {
                header.add_css_class("playlist-heading");
            } else if album {
                header.add_css_class("album-heading");
            }
        }
        self.collection_play.set_visible(playback);
        self.collection_play.set_sensitive(false);
        self.collection_shuffle.set_visible(playback && !album);
        self.collection_shuffle.set_sensitive(false);
        self.playlist_manage.set_visible(playlist);
        self.album_article.set_visible(album);
        self.album_download.set_visible(album);
        self.downloads_jobs.set_visible(downloaded || jobs);
        self.downloads_jobs.set_label(if jobs { "Скачанное" } else { "Задачи загрузки" });
        self.playlist_create.set_visible(index);
        self.sort.set_visible(Self::list_sort_section(route).is_some() || route.starts_with("search:"));
        self.update_collection_header(route, false);
    }

    fn update_collection_playback(&self) {
        let available = self.items.borrow().iter().any(|item| matches!(item, Item::Track(_)));
        self.update_collection_header(&self.page.route(), available);
        self.collection_shuffle.set_sensitive(available);
    }

    fn is_collection(route: &str) -> bool {
        matches!(route, "library" | "artists" | "playlists")
    }

    fn list_sort_section(route: &str) -> Option<&str> {
        match route {
            "likes" | "library" | "artists" | "playlists" | "local" | "downloads" => Some(route),
            _ if route.starts_with("/api/playlists/") => Some("playlist-tracks"),
            _ if route.starts_with("artist_tracks:") => Some("artist-tracks"),
            _ => None,
        }
    }

    fn set_items(&self, mut items: Vec<Item>) {
        for item in &mut items {
            if let Item::Track(t) = item {
                *t = self.pinned(std::mem::take(t));
            }
        }
        *self.source_items.borrow_mut() = items;
        self.render_items();
        self.update_collection_playback();
        let anchor = self.page.anchor();
        if let Some(anchor) = anchor.filter(|_| self.model.n_items() > 0) {
            let first = self.model.item(0);
            let model = self.model.clone();
            let adjustment = self.list_adjustment.clone();
            let after_layout = Cell::new(false);
            self.list.add_tick_callback(move |_, _| {
                if !after_layout.replace(true) {
                    return glib::ControlFlow::Continue;
                }
                if model.item(0) == first {
                    adjustment.set_value(anchor);
                }
                glib::ControlFlow::Break
            });
        }
    }

    fn apply_list_options(self: &Rc<Self>) {
        self.render_items();
        if Self::is_collection(&self.page.route()) {
            self.fill_card_page();
        } else if self.page.route().starts_with("search:") && self.artist_view.is_visible() {
            self.fill_search();
        }
        self.update_collection_playback();
    }

    fn render_items(&self) {
        let started = Instant::now();
        let filter = if Self::list_sort_section(&self.page.route()).is_some() {
            self.list_filter.text().trim().to_lowercase()
        } else {
            String::new()
        };
        let mut items: Vec<_> = self.source_items.borrow().iter().filter(|item| {
            let (title, subtitle) = match item {
                Item::Track(track) => (&track.title, &track.artist),
                Item::Card { title, sub, .. } => (title, sub),
            };
            filter.is_empty() || title.to_lowercase().contains(&filter)
                || subtitle.to_lowercase().contains(&filter)
        }).cloned().collect();
        let sort = self.sort.selected();
        if sort != 0 && (Self::list_sort_section(&self.page.route()).is_some()
            || self.page.route().starts_with("search:"))
        {
            items.sort_by_cached_key(|item| {
                match item {
                    Item::Track(t) if sort == 1 => &t.title,
                    Item::Track(t) => &t.artist,
                    Item::Card { title, .. } if sort == 1 => title,
                    Item::Card { sub, .. } => sub,
                }.to_lowercase()
            });
        }
        let page = self.page.route();
        self.empty.set_visible(items.is_empty() && !self.page.loading() && page.as_str() != "home");
        if let Some(empty) = self.empty.first_child().and_downcast::<gtk::Label>() {
            empty.set_text(match page.as_str() {
                _ if self.page.loading() => "",
                "downloads" => "Нет скачанных треков",
                "download_jobs" => "Нет задач загрузки",
                "wave" | "wave_preview" => "Подборка «Моя волна»",
                _ => "Нет треков",
            });
            if let Some(detail) = empty.next_sibling().and_downcast::<gtk::Label>() {
                let hint = self.wave_hint.borrow();
                detail.set_text(if matches!(page.as_str(), "wave" | "wave_preview") { hint.as_str() } else { "" });
            }
        }

        let revision = self.list_revision.get().wrapping_add(1);
        self.list_revision.set(revision);
        let returning_to_tracks = self.page.dismissed()
            && !Self::is_collection(&page)
            && self.content_list.is_visible();
        let stage_tracks = (page.as_str() == "likes" || returning_to_tracks)
            && items.len() > 80
            && self.page.anchor().is_none_or(|value| value < 300.);
        let first = if stage_tracks { 20 } else { items.len() };
        let objects = list_objects(&items[..first]);
        let total = items.len();
        *self.items.borrow_mut() = items;
        self.model.splice(0, self.model.n_items(), &objects);
        if first < total {
            let model = self.model.clone();
            let items = self.items.clone();
            let clock = self.list_revision.clone();
            let stage = self.navigation_stage.downgrade();
            let adjustment = self.list_adjustment.clone();
            let end = Cell::new(first);
            self.list.add_tick_callback(move |_, _| {
                if clock.get() != revision {
                    return glib::ControlFlow::Break;
                }
                if stage.upgrade().and_then(|stage| stage.progress()).is_some_and(|p| p < 0.70)
                    && adjustment.value() < adjustment.page_size() / 2.
                {
                    return glib::ControlFlow::Continue;
                }
                let offset = end.get();
                let stride = if offset < 128 { 16 } else { 96 };
                let limit = (offset + stride).min(total);
                let objects = list_objects(&items.borrow()[offset..limit]);
                model.splice(offset as u32, 0, &objects);
                end.set(limit);
                if limit < total {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            });
        }
        self.row_state.borrow_mut().take();
        self.refresh_track_rows();
        self.list_update_ms
            .set(started.elapsed().as_secs_f64() * 1000.);
    }
    fn show_queue(self: &Rc<Self>) {
        self.select_panel("queue");
    }
    fn start_wave(self: &Rc<Self>) {
        self.play_personal_wave();
    }

    fn empty_wave_batch(self: &Rc<Self>, generation: Generation, kind: &str, value: &Value) {
        let strict = value["language_policy"]["mode"] == "strict";
        self.wave_relax_language.set_visible(strict);
        if value["pending"] == true && self.wave_deadline.get() > Instant::now() + Duration::from_secs(1)
            && let Some(sid) = value["session_id"].as_str()
        {
            *self.wave_hint.borrow_mut() = "Источники ещё подбирают треки…".into();
            self.render_items();
            let weak = Rc::downgrade(self);
            let path = format!("/api/wave/{sid}/next");
            let policy = value["language_policy"].clone();
            let revision = value["buffer_revision"].clone();
            let route = if kind.starts_with("wave_preview:") { "wave_preview" } else { "wave" };
            let kind = kind.to_owned();
            glib::timeout_add_local_once(Duration::from_secs(1), move || {
                if let Some(u) = weak.upgrade() && u.page.generation() == generation
                    && u.page.route().as_str() == route
                {
                    if route == "wave" {
                        u.wave_start_request.set(Some(generation.next()));
                    }
                    u.request(kind, path, vec![], Some(json!({
                        "append":true, "played":[], "queued":[], "language_policy":policy,
                        "buffer_revision":revision,
                    })));
                    u.update_play_control();
                }
            });
            return;
        }
        *self.wave_hint.borrow_mut() = if strict {
            "Мало треков с подтверждённым языком вокала. Можно сохранить язык как предпочтение.".into()
        } else if value["pending"] == true {
            "Источники пока не ответили. Нажмите «Применить», чтобы повторить подбор.".into()
        } else {
            "Подходящих рекомендаций пока нет. Измените параметры или выберите другой трек.".into()
        };
        self.render_items();
        self.notice("", false);
    }
    fn activate(self: &Rc<Self>, pos: usize) {
        self.activate_item(pos, false);
    }

    fn activate_collection(self: &Rc<Self>, pos: usize) {
        self.activate_item(pos, true);
    }

    fn activate_item(self: &Rc<Self>, pos: usize, explicit_collection: bool) {
        let item = self.items.borrow().get(pos).cloned();
        match item {
            Some(Item::Card { path, .. }) => {
                if let Some(id) = path.strip_prefix("download:").or_else(|| path.strip_prefix("download-track:"))
                    .and_then(|id| id.parse().ok()) {
                    self.open_download(id);
                } else if let Some(batch) = path.strip_prefix("download-batch:").and_then(|id| id.parse().ok()) {
                    let mut collapsed = self.download_collapsed.borrow_mut();
                    if !collapsed.remove(&batch) { collapsed.insert(batch); }
                    drop(collapsed);
                    self.refresh_download_rows();
                } else if !path.is_empty() {
                    self.navigate(&path, false);
                }
            }
            Some(Item::Track(track)) => {
                if self.page.route().starts_with("search") {
                    self.play_search_track(track);
                    return;
                }
                self.invalidate_continuation();
                if self.page.route().as_str() == "wave_preview" {
                    self.leave_wave();
                    self.accept_wave_session(&self.preview_wave.borrow());
                }
                if !matches!(
                    self.page.route().as_str(),
                    "wave" | "wave_preview" | "queue"
                ) {
                    self.leave_wave();
                }
                let queue: Vec<_> = self
                    .items
                    .borrow()
                    .iter()
                    .filter_map(|i| {
                        if let Item::Track(t) = i {
                            Some(t.clone())
                        } else {
                            None
                        }
                    })
                    .collect();
                let p = self
                    .items
                    .borrow()
                    .iter()
                    .take(pos)
                    .filter(|item| matches!(item, Item::Track(_)))
                    .count();
                self.set_page_queue_source(&queue, explicit_collection);
                self.user_queue_end.set(0);
                *self.queue_original.borrow_mut() = queue.clone();
                *self.queue.borrow_mut() = queue;
                self.play_index(p);
                self.bind_recent_start();
                if self.shuffled.get() {
                    self.shuffle_queue();
                }
            }
            _ => (),
        }
    }
    fn select_queue_index(self: &Rc<Self>, index: usize) {
        if let Some(track) = self.queue.borrow().get(index) {
            self.observe_offer(if index <= self.index.get() { "replay" } else { "select" }, track);
        }
        self.play_index(index);
    }

    fn play_index(self: &Rc<Self>, index: usize) {
        self.open_queue_entry(index, None, false);
    }

    fn advance_to(self: &Rc<Self>, index: usize, finished: bool) {
        let paused = !finished
            && settings::pref_bool("keep_paused_on_skip", false)
            && self.current.borrow().is_some()
            && self.resolving_pause.get().unwrap_or_else(|| self.player.flag("pause"));
        self.open_queue_entry(index, None, paused);
    }
    fn open_queue_entry(self: &Rc<Self>, index: usize, position: Option<f64>, paused: bool) {
        self.open_queue_entry_with(index, position, paused, None);
    }

    fn open_queue_entry_with(
        self: &Rc<Self>, index: usize, position: Option<f64>, paused: bool, prepared: Option<(Player, Value)>,
    ) {
        let track = self
            .queue
            .borrow()
            .get(index)
            .cloned()
            .map(|t| self.pinned(t));
        let Some(track) = track else {
            return;
        };
        if self.started.get() {
            self.report(if self.current.borrow().as_ref() == self.queue.borrow().get(self.index.get()) { "skip" } else { "selected_other" });
        }
        let previous_index = self.index.replace(index);
        self.restore_position.set(position.filter(|p| p.is_finite() && *p > 0.));
        self.resolving_pause.set(Some(paused));
        let prepared_source = if let Some((player, resolved)) = prepared {
            self.player.replace_prepared(player, paused);
            Some(resolved)
        } else {
            self.player.command(&["stop"]);
            None
        };
        self.playing.set(false);
        self.started.set(false);
        self.listened.set(0.);
        self.last_progress.set(0);
        *self.playback.borrow_mut() = unique();
        // Capture once. Navigating or replacing the queue must not relabel the old playback.
        let context = if track.offer.is_none() && index > previous_index && index <= self.user_queue_end.get() {
            "queue".to_owned()
        } else if let Some(id) = self.wave.borrow().as_ref() {
            format!("wave:{id}")
        } else {
            self.queue_context.get().to_owned()
        };
        self.playback_context.replace(context);
        *self.current.borrow_mut() = Some(track.clone());
        let duration = prepared_source.as_ref().map(|_| self.player.number("duration"))
            .filter(|duration| *duration > 0.).or(track.duration_s).unwrap_or(0.);
        self.reset_timeline(duration, position.unwrap_or(0.));
        self.warm_metadata();
        self.update_play_control();
        self.update_now(&track);
        if self.queue_is_visible() {
            self.fill_queue_panel();
        } else if self.queue_first_limit.get().is_some() {
            self.prepare_queue_viewport();
        }
        self.source_label.set_visible(false);
        *self.source_selection.borrow_mut() = Value::Null;
        *self.source_download.borrow_mut() = Value::Null;
        self.source_download_probe.set(None);
        self.source_download_started.set(None);
        self.source_icon.set_text(glyph("audio-volume-high-symbolic"));
        self.source_icon.set_opacity(1.);
        self.source_downloading.set_visible(false);
        self.probe_current_download();
        self.notice("Находим лучший файл…", false);
        let generation = self.resolve.get() + 1;
        self.resolve.set(generation);
        if track.album_title.as_deref().is_none_or(|title| title.trim().is_empty()) {
            let api = self.api.clone();
            let tx = self.tx.clone();
            let track = track.clone();
            self.enrichment.run(move || {
                let local = track.nd_album_id.as_deref().filter(|id| !id.is_empty()).and_then(|id| {
                    api.get_with_timeout(&format!("/api/nd/albums/{id}"), Duration::from_secs(4)).ok()
                }).and_then(|value| value["title"].as_str().filter(|title| !title.trim().is_empty()).map(str::to_owned));
                let metadata = if let Some(title) = local {
                    Some(Track { album_title: Some(title), ..Track::default() })
                } else if !track.reference.is_empty() {
                    api.get_with_timeout(&format!("/api/catalog/track/{}", track.reference), Duration::from_secs(6))
                        .ok().and_then(|value| api::tracks(&json!([value])).pop())
                        .filter(|found| found.reference == track.reference)
                } else {
                    None
                };
                let _ = tx.send_blocking(Event::NowMetadata(generation, metadata));
            });
        }
        if let Some(resolved) = prepared_source {
            self.resolving_pause.set(None);
            self.receive_audio_source(&resolved);
            self.update_play_control();
            self.show_timeline();
            return;
        }
        let api = self.api.clone();
        let tx = self.tx.clone();
        let (source, checked) = self.playback_source(&track);
        if !self.net.run(move || {
            let selected = source.as_str();
            let mut r = if selected.starts_with("local-file:") {
                audio_sources::resolve_local(selected)
            } else {
                api.query("/api/listen", &[("ref", selected), ("full", "1")])
            };
            if r.is_err() && !checked && track.playback_ref.is_some() && selected.starts_with("file:") {
                if let Some(provider) = selected.split(':').nth(1) {
                    let query = format!("{} - {}", track.artist, track.title);
                    if let Ok(found) = api.query(
                        "/api/search/providers",
                        &[("q", query.as_str()), ("provider", provider)],
                    ) {
                        if found["candidates"].as_array().is_some_and(|candidates| {
                            candidates.iter().any(|c| {
                                format!("file:{}:{}", text(c, "provider"), text(c, "provider_id"))
                                    == selected
                            })
                        }) {
                            r = api.query("/api/listen", &[("ref", selected), ("full", "1")]);
                        }
                    }
                }
            }
            let _ = tx.send_blocking(Event::Resolved(generation, r));
        }) {
            self.resolving_pause.set(None);
            self.update_play_control();
            self.notice("Не удалось открыть аудиопоток. Нажмите Play, чтобы повторить", true);
        }
    }
    fn next(self: &Rc<Self>, finished: bool) {
        if self.queue.borrow().is_empty() {
            return;
        }
        if self.current.borrow().is_none() {
            self.play_index(0);
            return;
        }
        if finished && self.repeat.get() == 2 {
            if self.started.replace(false) {
                self.report("finish");
            }
            self.play_index(self.index.get());
            return;
        }
        if finished {
            if self.started.replace(false) {
                self.report("finish");
            }
        }
        let next = self.index.get() + 1;
        if next < self.queue.borrow().len() {
            self.advance_to(next, finished);
        } else if let Some(sid) = self.wave.borrow().clone() {
            self.wave_waiting.set(true);
            self.continue_session(&sid);
        } else if self.autoplay_pending.get() {
            self.wave_waiting.set(true);
        } else if self.repeat.get() != 0 {
            self.advance_to(0, finished);
        } else if self.autoplay.get() {
            self.wave_waiting.set(true);
            let seed = self.current.borrow().clone();
            self.wave_from(seed.as_ref(), true);
        } else {
            self.clear_queue_collection();
            self.player.command(&["stop"]);
            self.reset_timeline(self.timeline_duration(), 0.);
            self.playing.set(false);
            self.update_play_control();
        }
    }
    fn update_now(self: &Rc<Self>, t: &Track) {
        self.now_lyrics.set_playing(false);
        self.now_lyrics.load(self, Some(t));
        self.now_title.set_text(&t.title);
        self.refresh_track_rows();
        self.now_artist.set_text(&t.artist);
        self.now_artist_card.reset(t);
        self.now_artist_card.populate(self, t);
        let album = t.album_title.as_deref().map(str::trim).unwrap_or("");
        self.now_album.set_text(album);
        self.now_album.set_visible(!album.is_empty());
        self.now_artist.set_visible(!t.artist.trim().is_empty());
        self.now_separator.set_visible(!album.is_empty() && self.now_artist.is_visible());
        self.source_label.set_text("");
        self.mini_title.set_text(&t.title);
        self.mini_title.set_tooltip_text(Some(&t.title));
        self.mini_artist.set_text(&t.artist);
        self.mini_album.set_text(album);
        self.mini_album.set_visible(!album.is_empty());
        self.update_like_controls();
        self.now_picture.set_paintable(None::<&gdk::Texture>);
        self.now_picture.set_visible(false);
        self.mini_picture.set_paintable(None::<&gdk::Texture>);
        self.now_symbol.set_opacity(1.);
        let cover = t.cover();
        self.load_cover(&t.player_cover(), &self.now_picture);
        self.load_cover(&cover, &self.mini_picture);
    }
    fn update_like_controls(&self) {
        let current = self.current.borrow();
        let Some(track) = current.as_ref() else { return };
        let pending = self.favorite_pending.borrow().contains(&track.reference);
        for button in [&self.mini_like, &self.like_button] {
            button.set_sensitive(!pending);
            set_like_icon(button, track.liked);
            set_action_label(button, if pending {
                "Сохраняем…"
            } else if track.liked {
                "Убрать из любимого"
            } else {
                "Добавить в любимое"
            });
        }
    }
    fn favorite(self: &Rc<Self>, track: &Track, liked: bool) {
        if !self.favorite_pending.borrow_mut().insert(track.reference.clone()) {
            return;
        }
        self.update_like_controls();
        let api = self.api.clone();
        let tx = self.tx.clone();
        let track = track.clone();
        self.notice("Сохраняем…", false);
        let reference = track.reference.clone();
        if !self.net.run(move || {
            let body = json!({"targets":[{"ref":track.reference,"nd_song_id":track.nd_song_id,
                "target_data":{"title":track.title,"artist":track.artist,"album":track.album_title,"duration_s":track.duration_s}}],
                "unstar":!liked,"client":"native/0.1","event_id":unique()});
            let result=api.post("/api/star",body);
            let _=tx.send_blocking(Event::Favorite(track.reference,liked,result));
        }) {
            self.favorite_pending.borrow_mut().remove(&reference);
            self.update_like_controls();
            self.notice("Не удалось сохранить лайк. Повторите попытку", true);
        }
    }
    fn download(self: &Rc<Self>, track: &Track) {
        self.download_selection(&track.title, vec![track.clone()]);
    }
    fn report(&self, kind: &str) {
        if self.test || !self.settings.record_history.get() {
            return;
        }
        let Some(t) = self.current.borrow().clone() else {
            return;
        };
        let pos = self.player.number("time-pos").max(0.);
        let duration = self.player.number("duration").max(0.);
        let api = self.api.clone();
        let context = self.playback_context.borrow().clone();
        let mut event = json!({"event_id":unique(),"ts":glib::DateTime::now_utc().unwrap().format_iso8601().unwrap().to_string(),"kind":kind,"ref":t.reference,"nd_song_id":t.nd_song_id,"playback_id":self.playback.borrow().clone(),"device_id":"homemusic-native-local","listened_ms":(self.listened.get()*1000.)as u64,"position_s":pos,"duration_s":duration,"client":"native/0.1","context":context,"track_metadata":{"title":t.title,"artist_credit":t.artist,"artists":[{"name":t.artist}],"album":t.album_title,"duration_s":t.duration_s}});
        if kind == "selected_other" {
            event["kind"] = json!("skip");
            event["end_reason"] = json!("selected_other");
        } else if kind == "finish" {
            event["end_reason"] = json!("natural_end");
        }
        if self.store_offer(&t, event.clone()) {
            return;
        }
        self.net.run(move || {
            let _ = api.post("/api/plays/events", json!({"events":[event]}));
        });
    }
    fn load_more(self: &Rc<Self>) {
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
    fn toggle_play(self: &Rc<Self>) {
        self.consecutive_wave_failures.set(0);
        self.preview_transport_revision.set(self.preview_transport_revision.get().wrapping_add(1));
        if self.current.borrow().is_none() {
            if self.queue.borrow().is_empty() {
                self.play_personal_wave();
            } else {
                self.play_index(0);
            }
        } else if let Some(paused) = self.resolving_pause.get() {
            self.resolving_pause.set(Some(!paused));
        } else if self.player.flag("idle-active") {
            let recent_start = self.pending_recent.borrow().as_ref()
                .is_some_and(|(playback, _)| playback == &*self.playback.borrow());
            self.open_queue_entry(self.index.get(), self.restore_position.get(), false);
            if recent_start { self.bind_recent_start(); }
        } else {
            self.player.toggle();
        }
        self.update_play_control();
        self.show_timeline();
    }

    // Keep the new stream paused until it can seek. Otherwise the first
    // buffers from time zero reach the speakers before the next UI tick.
    fn source_loaded(self: &Rc<Self>, source: &Value, paused: bool) {
        self.receive_audio_source(source);
        self.notice("", false);
        let Some(position) = self.restore_position.get() else { return };
        self.resolving_pause.set(Some(paused));
        let deadline = Instant::now() + Duration::from_secs(30);
        let generation = self.resolve.get();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(ui) = weak.upgrade() else { return glib::ControlFlow::Break };
            if ui.resolve.get() != generation || ui.resolving_pause.get().is_none() {
                return glib::ControlFlow::Break;
            }
            if ui.player.flag("idle-active") {
                ui.resolving_pause.set(None);
                ui.update_play_control();
                return glib::ControlFlow::Break;
            }
            if !ui.player.prerolled() {
                if Instant::now() < deadline {
                    return glib::ControlFlow::Continue;
                }
                ui.resolving_pause.set(None);
                ui.player.command(&["stop"]);
                ui.notice("Источник не ответил вовремя. Нажмите Play, чтобы повторить", true);
                ui.update_play_control();
                return glib::ControlFlow::Break;
            }
            let paused = ui.resolving_pause.take().unwrap_or(true);
            ui.update_timeline_duration(ui.player.number("duration"));
            if ui.seek_to(position) {
                if !paused {
                    ui.player.set("pause", "no");
                }
            } else {
                ui.restore_position.set(None);
                ui.notice("Не удалось восстановить позицию. Нажмите Play, чтобы начать с начала", true);
            }
            ui.update_play_control();
            ui.show_timeline();
            glib::ControlFlow::Break
        });
    }

    fn playback_failed(self: &Rc<Self>, message: &str, paused: bool) -> bool {
        let failures = self.consecutive_wave_failures.get();
        if !paused && failures < 3 && self.wave.borrow().is_some() {
            self.consecutive_wave_failures.set(failures + 1);
            if self.started.replace(false) {
                self.report("error");
            }
            self.notice("Источник недоступен. Переходим к следующему треку", false);
            self.next(false);
            return true;
        }
        self.notice(message, true);
        false
    }

    fn update_play_control(&self) {
        let wave_pending = self.wave_start_request.get() == Some(self.page.generation())
            || (self.current.borrow().is_none() && self.wave_tuning.pending.get());
        let requested_play = wave_pending || self.resolving_pause.get().map_or_else(
            || !self.player.flag("idle-active") && !self.player.flag("pause"),
            |paused| !paused,
        );
        let waiting_for_source = self.resolving_pause.get().is_some() || wave_pending;
        let busy = waiting_for_source || self.player.loading();
        if !requested_play || busy {
            self.now_lyrics.set_playing(false);
        }
        self.wave_tuning.update_play(self.personal_wave_active() && requested_play);
        self.play_face.update(requested_play, busy);
        self.play_button.set_sensitive(!waiting_for_source);
        if requested_play {
            self.play_button.add_css_class("transport-playing");
        } else {
            self.play_button.remove_css_class("transport-playing");
        }
        if busy {
            self.play_button.add_css_class("buffering");
        } else {
            self.play_button.remove_css_class("buffering");
        }
        let label = match (busy, requested_play) {
            _ if wave_pending => "Подбираем треки…",
            _ if waiting_for_source => "Открываем аудио…",
            (true, true) => "Загрузка · Пауза",
            (true, false) => "Загрузка · Воспроизвести",
            (false, true) => "Пауза",
            (false, false) => "Воспроизвести",
        };
        if self.play_button.tooltip_text().as_deref() != Some(label) {
            set_action_label(&self.play_button, label);
        }
        self.update_collection_controls();
        self.refresh_track_rows();
    }
    fn update_panels(&self) {
        self.apply_panel_widths();
        let compact = self.compact_layout();
        let right = self.show_details.get().unwrap_or(!compact);
        let left = self.sidebar_requested.get() && !(compact && right);
        self.updating_panels.set(true);
        self.library_toggle.set_active(left);
        self.updating_panels.set(false);
        for (revealer, visible) in [
            (&self.sidebar_revealer, left),
            (&self.panel_revealer, right),
        ] {
            if revealer.reveals_child() != visible {
                motion::reveal(revealer, visible, self.motion_mode.get());
            }
        }
        self.update_panel_button();
    }
    fn tick(self: &Rc<Self>) {
        if self.playing.get() {
            self.prefetch_queue();
        }
        self.warm_metadata();
        let waiting_for_download = audio_sources::download_pending(&self.source_download.borrow());
        let check_import = self.current.borrow().as_ref().is_some_and(|track| {
            track.reference.starts_with("dz:") || track.reference.starts_with("hm:")
        }) && self.source_selection.borrow()["format"] != "flac"
            && self.source_download.borrow()["status"] != "done";
        let probe_interval = Duration::from_secs(if waiting_for_download { 3 } else { 12 });
        if (waiting_for_download || check_import)
            && self.source_download_probe.get().is_none_or(|last| last.elapsed() > probe_interval)
        {
            self.probe_current_download();
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if self
            .personal_refresh_due
            .get()
            .is_some_and(|due| due <= now)
        {
            self.personal_refresh_due.set(None);
            let api = self.api.clone();
            let tx = self.tx.clone();
            self.net.run(move || {
                let _ = tx.send_blocking(Event::PersonalMixes(api.get("/api/mixes/personal")));
            });
        }
        let volume_width = ((self.window.width() as f64 * 0.085).round() as i32).clamp(100, 180);
        if self.volume_control.width_request() != volume_width {
            self.volume_control.set_width_request(volume_width);
        }
        self.flush_deferred_covers();
        self.resize_search();
        self.update_panels();
        if self.refill_after.get() <= Instant::now()
            && self
                .queue
                .borrow()
                .len()
                .saturating_sub(self.index.get() + 1)
                < 15
        {
            let sid = self.wave.borrow().clone();
            if let Some(sid) = sid {
                self.continue_session(&sid);
            }
        }
        let elapsed = self
            .last_tick
            .replace(Instant::now())
            .elapsed()
            .as_secs_f64()
            .min(1.);
        if let Some(m) = self.mpris.borrow().as_ref() {
            m.publish(self);
        }
        if self.current.borrow().is_none() {
            self.update_play_control();
            return;
        }
        let time = self.player.number("time-pos").max(0.);
        let dur = self.player.number("duration").max(0.);
        let paused = self.player.flag("pause");
        if self.player.take_failure()
            && self.playback_failed("Ошибка воспроизведения. Нажмите Play, чтобы повторить", paused)
        {
            return;
        }
        if self.player.take_end() {
            self.next(true);
            return;
        }
        let active = !paused && !self.player.flag("idle-active") && time > 0.;
        self.playing.set(active);
        self.now_lyrics.set_playing(active && !self.player.loading());
        self.update_timeline_duration(dur);
        self.show_timeline();
        self.update_play_control();
        if active {
            self.consecutive_wave_failures.set(0);
            self.listened.set(self.listened.get() + elapsed);
            if !self.started.replace(true) {
                let t = self.current.borrow().clone();
                if let Some(t) = t {
                    self.record_played_track(t);
                }
                self.report("start");
                self.commit_recent_start();
            }
            let n = (self.listened.get() / 15.) as u64;
            if n > self.last_progress.get() {
                self.last_progress.set(n);
                self.report("progress");
            }
        }
    }
    fn handle(self: &Rc<Self>, event: Event) {
        match event {
            Event::TestNavigationFence(done) => {
                let _ = done.try_send(());
            }
            Event::NowLyrics(generation, found) => {
                self.now_lyrics.loaded(generation, found, self.player.position().unwrap_or(0.));
            }
            Event::Continuation(generation, session, result) => {
                if generation != self.continuation_generation.get() {
                    return;
                }
                let active = self.wave.borrow().clone();
                if session.is_empty() || active.as_deref() == Some(session.as_str()) {
                    self.receive_continuation(result);
                } else {
                    self.autoplay_pending.set(false);
                    self.wave_waiting.set(false);
                }
            }
            Event::CollectionCache(route, revision, result) => {
                let Some(action) = self.page.on_collection(route, revision, result.as_ref().ok(), Instant::now()) else {
                    return;
                };
                if action.persist && let Ok(value) = &result
                    && let Some(path) = collection_disk::path(&self.api, route)
                {
                    let value = value.clone();
                    self.collection_writer.run(move || { let _ = collection_disk::save(&path, &value); });
                }
                if action.display != CollectionDisplay::Skip {
                    if action.display == CollectionDisplay::PreserveAnchor { self.remember_list_anchor(); }
                    if let Ok(value) = result {
                        self.render_cached_page(self.page.generation(), route.to_owned(), value);
                    } else {
                        self.handle(Event::Page(self.page.generation(), route.to_owned(), result));
                    }
                }
            }
            Event::EnrichedPage(generation, route, local, value) => {
                if self.page.generation() == generation && self.page.route().as_str() == route {
                    self.remember_list_anchor();
                    self.handle(Event::Page(generation, route, Ok(value)));
                } else if let Some((_, cached)) = self.cache.borrow_mut().iter_mut().find(|(key, _)| key == &route)
                    && *cached == local
                {
                    *cached = value;
                }
            }
            Event::ArtistAlbumCounts(generation, counts) => self.apply_artist_album_counts(generation, counts),
            Event::HomeMix(revision, mix) => {
                if revision != self.taste.mix_revision.get() {
                    return;
                }
                let needed = self.taste.wave_needs_artists.get() || mix["onboarding"].as_bool() == Some(true);
                self.show_taste(needed);
                if needed && self.page.route().as_str() == "home" && self.status.text() == api::NOT_FOUND {
                    self.notice("", false);
                }
                let tracks: Vec<_> = api::tracks(&mix["mix"]["tracks"]).into_iter().take(4).collect();
                let daily = tracks.first().map(|track| (text(&mix["mix"], "nd_playlist_id"), track.cover()));
                if *self.daily_playlist.borrow() != daily {
                    self.daily_playlist.replace(daily);
                    self.refresh_playlist_index();
                }
                for (p, t) in self.mix_pictures.iter().zip(tracks.iter()) {
                    self.load_cover(&t.cover(), p);
                }
            }
            Event::TasteSuggestions(revision, query, result) => self.taste_suggestions(revision, &query, result),
            Event::TasteSaved(result) => self.taste_saved(result),
            Event::WaveNeedsArtists(generation) => {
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
            Event::Recent(result) => {
                if let Ok(v) = result {
                    self.set_played_history(api::tracks(&v["tracks"]).into_iter().take(100).collect());
                }
            }
            Event::PlaylistChanged(path, result, deleted) => match result {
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
            },
            Event::PersonalMixes(result) => {
                if let Ok(value) = result {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                    let building = value["building"] == true;
                    self.personal_refresh_due
                        .set(if building { Some(now + 7) }
                             else { value["next_refresh_at"].as_f64().map(|n| (n as u64 + 1).max(now + 7)) });
                    self.personal_refresh.set_sensitive(!building);
                    self.personal_refresh.set_label(if building { "Собирается…" } else { "Обновить микс" });
                    let previous = self.personal_mixes.replace(value);
                    let latest = self.personal_mixes.borrow();
                    let changed = previous["groups"] != latest["groups"];
                    let page = self.page.route().clone();
                    let current_changed = page.strip_prefix("personal:").is_some_and(|id| {
                        let group = |snapshot: &Value| snapshot["groups"].as_array()
                            .and_then(|groups| groups.iter().find(|group| group["id"] == id
                        || id == "supermix" && group["kind"] == "supermix")).cloned();
                        group(&previous) != group(&latest)
                    });
                    drop(latest);
                    if changed {
                        self.fill_personal_sidebar();
                        self.refresh_playlist_index();
                    }
                    if page == "home" {
                        self.fill_home();
                    }
                    if current_changed {
                        self.navigate(&page, false);
                    }
                } else {
                    self.personal_refresh_due.set(Some(
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs()
                            + 60,
                    ));
                }
            }
            Event::Sidebar(result) => {
                if let Ok(v) = result {
                    self.fill_sidebar(&v);
                }
            }
            Event::More(generation, result) => {
                if generation != self.page.generation() {
                    return;
                }
                self.more_button.set_sensitive(true);
                match result {
                    Err(e) => self.notice(&e, true),
                    Ok(v) => {
                        let mut items = self.source_items.borrow_mut();
                        for track in api::tracks(&v["tracks"]) {
                            if !items.iter().any(|i| matches!(i, Item::Track(t) if t.reference == track.reference)) {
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
            Event::Stars(Ok(v)) => {
                self.stars_loaded.set(true);
                self.retain_liked_artists(&v);
                *self.favorites_snapshot.borrow_mut() = v.clone();
                *self.stars.borrow_mut() = pins::favorite_refs(&v);
            }
            Event::Stars(Err(_)) => {}
            Event::Favorite(reference, liked, result) => {
                self.favorite_pending.borrow_mut().remove(&reference);
                match result {
                    Err(e) => self.notice(&e, true),
                    Ok(_) => {
                        if liked && let Some(track) = self.current.borrow().as_ref().filter(|track| track.reference == reference) {
                            self.observe_offer("save", track);
                        }
                        let mut aliases = vec![reference.clone()];
                        for track in self
                            .queue
                            .borrow()
                            .iter()
                            .chain(self.current.borrow().iter())
                        {
                            if track.reference == reference {
                                if let Some(id) = &track.nd_song_id {
                                    aliases.push(format!("nd:{id}"));
                                }
                            }
                        }
                        for item in self.items.borrow().iter() {
                            if let Item::Track(track) = item {
                                if track.reference == reference {
                                    if let Some(id) = &track.nd_song_id {
                                        aliases.push(format!("nd:{id}"));
                                    }
                                }
                            }
                        }
                        for alias in aliases {
                            if liked {
                                self.stars.borrow_mut().insert(alias);
                            } else {
                                self.stars.borrow_mut().remove(&alias);
                            }
                        }
                        self.invalidate_collection("likes");
                        if let Some(path) = collection_disk::path(&self.api, "likes") {
                            self.collection_writer.run(move || collection_disk::forget(&path));
                        }
                        self.load_collection("likes", true);
                        for track in self.queue.borrow_mut().iter_mut() {
                            if track.reference == reference {
                                track.liked = liked;
                            }
                        }
                        for item in self.source_items.borrow_mut().iter_mut() {
                            if let Item::Track(track) = item {
                                if track.reference == reference {
                                    track.liked = liked;
                                }
                            }
                        }
                        for (index, item) in self.items.borrow_mut().iter_mut().enumerate() {
                            if let Item::Track(track) = item {
                                if track.reference == reference {
                                    track.liked = liked;
                                    if (index as u32) < self.model.n_items() {
                                        self.model.splice(
                                            index as u32,
                                            1,
                                            &[glib::BoxedAnyObject::new(Item::Track(track.clone()))],
                                        );
                                    }
                                }
                            }
                        }
                        if let Some(track) = self.current.borrow_mut().as_mut() {
                            if track.reference == reference {
                                track.liked = liked;
                            }
                        }
                        self.notice(
                            if liked {
                                "Добавлено в любимые"
                            } else {
                                "Убрано из любимого"
                            },
                            false,
                        );
                    }
                }
                self.update_like_controls();
            }
            Event::Login(result) => self.connection_result(result),
            Event::Page(generation, kind, result) => {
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
                            if let Some(ui) = ui.upgrade() && ui.page.finish_dismissal(generation) {
                                ui.handle(Event::Page(generation, kind, result));
                            }
                        });
                        return;
                    }
                    PageAction::WaitForPaint => {
                        let ui = Rc::downgrade(self);
                        self.navigation_stage.after_paint(move || {
                            if let Some(ui) = ui.upgrade() && ui.page.awaiting(generation) {
                                ui.handle(Event::Page(generation, kind, result));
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
                    self.navigation_stage.transition(motion::Transition::Content, self.motion_mode.get());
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
                            *self.wave_hint.borrow_mut() = "Подбор не загрузился. Нажмите «Применить», чтобы повторить.".into();
                            self.wave_relax_language.set_visible(self.wave_tuning.selected().options["language_policy"]["mode"] == "strict");
                        }
                        self.render_items();
                        self.notice(&e, true);
                    }
                    Ok(v) => {
                        if metadata_disk::is_page(&kind) {
                            let identical_visible = (self.artist_view.is_visible() || self.content_list.is_visible())
                                && self.cache.borrow().iter().any(|(route, previous)| route == &kind && previous == &v);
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
                        let mut items = Vec::new();
                        if kind.starts_with("/api/catalog/artist/")
                            || kind.starts_with("/api/nd/artists/")
                        {
                            search::set_link_enabled(&self.title, true);
                            self.fill_artist(&v);
                            self.artist_view.set_visible(true);
                            self.content_list.set_visible(false);
                            self.page_tools.set_visible(false);
                            self.title.set_text(&text(&v["artist"], "name"));
                            let albums = v["albums"].as_array().map_or(0, Vec::len);
                            let singles = v["singles"].as_array().map_or(0, Vec::len);
                            self.subtitle.set_text(&format!(
                                "{} · {}",
                                artist::count_label(albums, ["альбом", "альбома", "альбомов"]),
                                artist::count_label(singles, ["сингл / EP", "сингла / EP", "синглов / EP"]),
                            ));
                            if let Some(url) = v["artist"]["picture_url"]
                                .as_str()
                                .or(v["artist"]["cover_url"].as_str())
                            {
                                self.page_cover.set_visible(true);
                                self.load_cover(url, &self.page_cover);
                            }
                            self.notice("", false);
                            return;
                        }

                        if kind == "home" {
                            self.fill_home();
                        } else if kind.starts_with("/api/catalog/artist/") {
                            self.title.set_text(&text(&v["artist"], "name"));
                            items = api::tracks(&v["top_tracks"])
                                .into_iter()
                                .map(Item::Track)
                                .collect();
                            for x in v["albums"].as_array().unwrap_or(&vec![]) {
                                items.push(Item::Card {
                                    title: text(x, "title"),
                                    sub: text(x, "artist"),
                                    path: format!("/api/catalog/album/{}", text(x, "ref")),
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
                                if playlist && daily.as_ref().is_some_and(|(id, _)| !id.is_empty() && x["id"] == *id) {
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
                            items = downloads::tracks(&v).into_iter().map(Item::Track).collect();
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
                            } else if kind == "home" || kind == "mix" || kind == "mix_play" {
                                &v["mix"]["tracks"]
                            } else {
                                &v["tracks"]
                            };
                            items = api::tracks(value).into_iter().map(Item::Track).collect();
                        }
                        for item in &mut items {
                            if let Item::Track(track) = item {
                                if Self::is_album(&kind)
                                    && track.album_title.as_deref().is_none_or(|title| title.trim().is_empty())
                                {
                                    track.album_title = v["title"].as_str().filter(|title| !title.trim().is_empty())
                                        .map(str::to_owned);
                                }
                                track.liked = kind == "likes"
                                    || kind == "likes_play"
                                    || self.stars.borrow().contains(&track.reference)
                                    || track.nd_song_id.as_ref().is_some_and(|id| {
                                        self.stars.borrow().contains(&format!("nd:{id}"))
                                    });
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
                            let subtitle = if v["has_related"] == true { count }
                                else { format!("{count} · Похожие треки пока недоступны") };
                            self.subtitle.set_text(&subtitle);
                            self.page_cover.set_visible(true);
                            self.load_cover(&text(&v, "cover_url"), &self.page_cover);
                        }
                        if kind.starts_with('/') {
                            if Self::is_album(&kind) {
                                search::set_link_enabled(&self.title, true);
                                search::set_link_enabled(&self.subtitle, true);
                                *self.album_artist.borrow_mut() = Some(Track {
                                    artist: text(&v, "artist"),
                                    artist_ref: v["artist_ref"].as_str().map(String::from),
                                    nd_artist_id: v["artist_id"].as_str().map(String::from),
                                    ..Track::default()
                                });
                                *self.album_info.borrow_mut() =
                                    Some((text(&v, "title"), text(&v, "artist")));
                            }
                            let title = text(&v, "title");
                            let name = text(&v, "name");
                            if !title.is_empty() || !name.is_empty() {
                                self.title
                                    .set_text(if title.is_empty() { &name } else { &title });
                            }
                            let playlist = kind.starts_with("/api/playlists/");
                            let mix = kind.starts_with("/api/mixes/");
                            self.subtitle.set_text(&format!(
                                "{} · {} треков",
                                if playlist { "Плейлист".into() } else if mix { "Микс".into() } else { text(&v, "artist") },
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
                        if kind.starts_with("search:") {
                            if self.search_scope.selected() > 0 {
                                items = v["candidates"]
                                    .as_array()
                                    .unwrap_or(&vec![])
                                    .iter()
                                    .map(|c| {
                                        Item::Track(Track {
                                            reference: format!(
                                                "file:{}:{}",
                                                text(c, "provider"),
                                                text(c, "provider_id")
                                            ),
                                            title: text(c, "title"),
                                            artist: text(c, "artist"),
                                            duration_s: c["duration_s"].as_f64(),
                                            cover_url: c["cover_url"].as_str().map(String::from),
                                            ..Track::default()
                                        })
                                    })
                                    .collect();
                            } else {
                                self.search_dock.best_artist.set(v["best_artist"] == true);
                                let mut tracks = if self.search_kind.selected() == 4 { vec![] } else {
                                    items.into_iter().filter_map(|item| match item {
                                        Item::Track(t) => Some(t), _ => None,
                                    }).collect()
                                };
                                search_dock::merge_library(&mut tracks, &v);
                                items = tracks.into_iter().map(Item::Track).collect();
                                if !matches!(self.search_kind.selected(), 0 | 1) {
                                    self.more_offset.set(None);
                                    self.more_button.set_visible(false);
                                }
                            }
                            for (field, route) in [("albums", "album"), ("artists", "artist")] {
                                for x in v[field].as_array().unwrap_or(&vec![]) {
                                    let path = format!("/api/catalog/{route}/{}", text(x, "ref"));
                                    items.push(Item::Card {
                                        title: x["title"]
                                            .as_str()
                                            .or(x["name"].as_str())
                                            .unwrap_or("")
                                            .into(),
                                        sub: if field == "artists" {
                                            self.artist_album_subtitle(&path)
                                        } else {
                                            [year_text(x), text(x, "artist")]
                                                .into_iter()
                                                .filter(|s| !s.is_empty())
                                                .collect::<Vec<_>>()
                                                .join(" · ")
                                        },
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
                            }
                            items.extend(v["collections"].as_array().into_iter().flatten().filter_map(|c| {
                                let (path, sub) = search_dock::collection_route(c)?;
                                Some(Item::Card {
                                    title: text(c, "title"), sub: sub.into(), path, cover: text(c, "cover_url"),
                                })
                            }));
                        }
                        if kind.starts_with("search:") && self.search_scope.selected() == 0 {
                            match self.search_kind.selected() {
                                1 | 4 => items.retain(|i| matches!(i,Item::Track(_))),
                                2 => items.retain(|i| matches!(i,Item::Card{path,..} if path.contains("/album/"))),
                                3 => items.retain(|i| matches!(i,Item::Card{path,..} if path.contains("/artist/"))),
                                5 => items.retain(|i| matches!(i,Item::Card{path,..}
                                    if path.starts_with("/api/playlists/") || path.starts_with("/api/mixes/"))),
                                _ => (),
                            }
                            let errors = v["errors"]
                                .as_array()
                                .map(|e| {
                                    e.iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(" · ")
                                })
                                .unwrap_or_default();
                            if !errors.is_empty() {
                                self.subtitle.set_text(&errors);
                            }
                        }
                        let n = items.len();
                        if kind == "likes" { self.subtitle.set_text(&format!("{n} треков")); }
                        self.set_items(items);
                        if kind.starts_with("search:") {
                            self.fill_search();
                        } else if Self::is_collection(&kind) {
                            self.fill_card_page();
                        }
                        if kind == "artists" || kind.starts_with("search:") {
                            self.load_artist_album_counts(generation);
                        }
                        if kind.starts_with("wave_preview:") {
                            *self.preview_wave.borrow_mut() = v.clone();
                            if n == 0 {
                                self.empty_wave_batch(generation, &kind, &v);
                                return;
                            }
                            self.notice("", false);
                            return;
                        }
                        if kind == "mix_play" || kind == "likes_play" {
                            self.invalidate_continuation();
                            self.leave_wave();
                            self.set_queue_source(if kind == "mix_play" { "Микс дня" } else { "Любимые треки" });
                            self.queue_context.set(if kind == "mix_play" { "mix:daily" } else { "library" });
                            let tracks: Vec<_> = self
                                .items
                                .borrow()
                                .iter()
                                .filter_map(|i| {
                                    if let Item::Track(t) = i {
                                        Some(t.clone())
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            self.user_queue_end.set(0);
                            *self.queue_original.borrow_mut() = tracks.clone();
                            *self.queue.borrow_mut() = tracks;
                            self.play_index(0);
                            return;
                        }
                        if kind == "mix" {
                            if v["onboarding"].as_bool() == Some(true) {
                                self.subtitle.set_text(
                                    "Перенесите любимую музыку — и волна узнает ваш вкус",
                                );
                            } else if let Some(t) = v["mix"]["title"].as_str() {
                                self.subtitle.set_text(t);
                            }
                        }
                        if kind.starts_with("wave") {
                            let q: Vec<_> = self
                                .items
                                .borrow()
                                .iter()
                                .filter_map(|i| {
                                    if let Item::Track(t) = i {
                                        Some(t.clone())
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            if !q.is_empty() {
                                self.invalidate_continuation();
                                self.accept_wave_session(&v);
                                if kind == "wave_autoplay" || kind == "wave_next" {
                                    let previous =
                                        self.current.borrow().as_ref().map(|t| t.reference.clone());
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
                                self.empty_wave_batch(generation, &kind, &v);
                                return;
                            }
                        }
                        self.notice(if n == 0 { "" } else { "" }, false);
                    }
                }
            }
            Event::CurrentDownload(reference, value) => {
                if self.current.borrow().as_ref().is_some_and(|track| track.reference == reference) {
                    if let Some(download) = value {
                        let mut current = self.source_download.borrow_mut();
                        let expanding = current["expanding_batch"].as_bool() == Some(true);
                        if download["expanding_batch"] == true {
                            self.source_download_started.set(Some(Instant::now()));
                            *current = download;
                        } else if !expanding || !download.is_null()
                            || self.source_download_started.get()
                                .is_none_or(|started| started.elapsed() > Duration::from_secs(90))
                        {
                            self.source_download_started.set(None);
                            *current = download;
                        }
                    }
                    let download = self.source_download.borrow().clone();
                    self.update_audio_source_badge();
                    self.offer_imported_source(&reference, &download);
                }
            }
            Event::Resolved(generation, result) => {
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
                        if self.playback_failed("Доступно только превью. Выберите другой источник.", paused) {
                            return;
                        }
                    }
                    Ok(v) => {
                        if let Some(path) = v["local_path"].as_str() {
                            let buffer = read_pref("audio_buffer").as_u64().unwrap_or(0);
                            if self.player.load_local(std::path::Path::new(path), start_paused, buffer) {
                                self.source_loaded(&v, paused);
                            } else if self.playback_failed("Не удалось открыть выбранный файл", paused) {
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
                            let loaded = self.player.load(&url, &self.api.cookie(), start_paused, buffer);
                            if loaded {
                                self.source_loaded(&v, paused);
                            } else if self.playback_failed("Аудиоплеер не смог открыть поток. Нажмите Play, чтобы повторить", paused) {
                                return;
                            }
                        } else if self.playback_failed("Сервер не вернул аудиопоток. Нажмите Play, чтобы повторить", paused) {
                            return;
                        }
                    }
                }
                self.update_play_control();
                self.show_timeline();
                if let Some(reference) = self.current.borrow().as_ref().map(|track| track.reference.clone()) {
                    let download = self.source_download.borrow().clone();
                    self.offer_imported_source(&reference, &download);
                }
            }
            Event::DownloadWarning(message) => self.download_notice(&message, true),
            Event::Notice(r, text) => match r {
                Ok(_) => self.notice(&text, false),
                Err(e) => self.notice(&e, true),
            },
            Event::ArtistMetadata(generation, result) => {
                if generation != self.page.generation() {
                    return;
                }
                match result {
                    Ok(route) => {
                        self.resume_navigation_source(generation);
                        self.navigate(&route, false);
                    }
                    Err(message) => {
                        self.pending_origin.borrow_mut().take();
                        self.notice(&message, true);
                    }
                }
            }
            Event::NowMetadata(generation, metadata) => {
                if generation == self.resolve.get()
                    && let Some(metadata) = metadata
                    && let Some(track) = self.current.borrow_mut().as_mut()
                {
                    if let Some(title) = metadata.album_title.filter(|title| !title.trim().is_empty()) {
                        self.now_album.set_text(&title);
                        self.now_album.set_visible(true);
                        self.now_separator.set_visible(self.now_artist.is_visible());
                        self.mini_album.set_text(&title);
                        self.mini_album.set_visible(true);
                        track.album_title = Some(title);
                    }
                    if track.album_ref.is_none() {
                        track.album_ref = metadata.album_ref;
                    }
                    if track.nd_album_id.is_none() {
                        track.nd_album_id = metadata.nd_album_id;
                    }
                    if let Some(entry) = self.queue.borrow_mut().get_mut(self.index.get())
                        && entry.reference == track.reference
                    {
                        entry.album_title = track.album_title.clone();
                        entry.album_ref = track.album_ref.clone();
                        entry.nd_album_id = track.nd_album_id.clone();
                    }
                }
            }
            Event::AlbumMetadata(generation, from_now, result) => {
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
                                track.reference == reference && self.current.borrow().as_ref()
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
            Event::Collection(generation, source, collection, result) => {
                if !self.wave_tuning.is_latest(generation) || source != self.resolve.get() {
                    return;
                }
                match result {
                    Ok(value) => self.play_loaded_collection(collection, &value),
                    Err(error) => self.notice(&error, true),
                }
            }
            Event::Cover(url, result) => {
                self.cover_pending.borrow_mut().remove(&url);
                let waiters = self.cover_waiters.borrow_mut().remove(&url);
                if result.is_err() {
                    // Fall back only for the track still bound to this request.
                    let current_art = self.cover_bindings.borrow()
                        .get(&(self.now_picture.as_ptr() as usize))
                        .is_some_and(|(_, key)| key == &url);
                    if current_art
                        && let Some(track) = self.current.borrow().as_ref()
                        && let Some((_, source)) = url.split_once('|')
                        && source != track.cover()
                    {
                        self.load_cover(&track.cover(), &self.now_picture);
                    }
                    let retry = {
                        let mut retries = self.cover_retries.borrow_mut();
                        if retries.len() > 256 {
                            retries.clear();
                        }
                        let attempts = retries.entry(url.clone()).or_default();
                        *attempts += 1;
                        *attempts <= 2
                    };
                    if retry {
                        let weak = Rc::downgrade(self);
                        let retry_key = url.clone();
                        glib::timeout_add_local_once(Duration::from_millis(750), move || {
                            if let Some(u) = weak.upgrade() {
                                for weak in waiters.unwrap_or_default() {
                                    if let Some(p) = weak.upgrade() {
                                        let still_bound = u
                                            .cover_bindings
                                            .borrow()
                                            .get(&(p.as_ptr() as usize))
                                            .is_some_and(|(_, key)| key == &retry_key);
                                        if still_bound && p.is_mapped() {
                                            if let Some((_, source)) = retry_key.split_once('|') {
                                                u.load_cover(source, &p);
                                            }
                                        }
                                    }
                                }
                            }
                        });
                    }
                    return;
                }
                if let Ok(texture) = result {
                    self.cover_retries.borrow_mut().remove(&url);
                    if let Some(waiters) = waiters {
                        for weak in waiters {
                            if let Some(p) = weak.upgrade()
                                && self.cover_bindings.borrow().get(&(p.as_ptr() as usize))
                                    .is_some_and(|(_, key)| key == &url)
                            {
                                self.set_loaded_cover(&p, &texture);
                            }
                        }
                    }
                    let mut cache = self.cover_cache.borrow_mut();
                    cache.push_back((url, texture));
                    while cache.len() > 80 || cache.iter().map(|(_, image)| {
                        image.width() as usize * image.height() as usize * 4
                    }).sum::<usize>() > 18 * 1024 * 1024 {
                        cache.pop_front();
                    }
                }
            }
            Event::Import(r) => match r {
                Ok(v) => self.preview_import(v),
                Err(e) => self.notice(&e, true),
            },
        }
    }
    fn defer_cover(self: &Rc<Self>, source: &str, picture: &gtk::Picture) {
        self.cover_bindings.borrow_mut().insert(
            picture.as_ptr() as usize,
            (picture.downgrade(), format!("deferred|{source}")),
        );
        self.deferred_covers.borrow_mut().insert(
            picture.as_ptr() as usize,
            (picture.downgrade(), source.into()),
        );
    }
    fn flush_deferred_covers(self: &Rc<Self>) {
        *self.wanted_covers.lock().unwrap() = self
            .cover_bindings
            .borrow()
            .values()
            .filter_map(|(weak, key)| {
                weak.upgrade()
                    .filter(|p| {
                        p.is_mapped()
                            && p.compute_bounds(&self.window).is_some_and(|b| {
                                b.y() < self.window.height() as f32 && b.y() + b.height() > 0.
                            })
                    })
                    .map(|_| key.clone())
            })
            .collect();
        self.cover_bindings
            .borrow_mut()
            .retain(|_, (weak, _)| weak.upgrade().is_some());
        self.cover_waiters.borrow_mut().retain(|_, waiters| {
            waiters.retain(|weak| weak.upgrade().is_some());
            !waiters.is_empty()
        });
        let mut pending = self.deferred_covers.borrow_mut();
        let mut ready = vec![];
        pending.retain(|_, (weak, source)| {
            let Some(p) = weak.upgrade() else {
                return false;
            };
            let visible = p.is_mapped()
                && p.compute_bounds(&self.window).is_some_and(|b| {
                    b.y() < self.window.height() as f32 + 80. && b.y() + b.height() > -80.
                });
            if visible {
                ready.push((p, source.clone()));
                false
            } else {
                true
            }
        });
        drop(pending);
        for (p, source) in ready {
            self.load_cover(&source, &p);
        }
    }
    fn set_loaded_cover(&self, picture: &gtk::Picture, texture: &gdk::Texture) {
        if picture.paintable().as_ref() == Some(texture.upcast_ref::<gdk::Paintable>()) {
            return;
        }
        picture.set_paintable(Some(texture));
        picture.set_visible(true);
        if picture == &self.mini_picture && read_pref("palette_source").as_str() == Some("cover") {
            theme::update_cover(&self._theme, picture);
            self.timeline.canvas.queue_draw();
        }
        if picture == &self.now_picture {
            self.now_symbol.set_opacity(0.);
        }
        if picture == &self.now_picture || picture == &self.mini_picture {
            motion::page(picture, self.motion_mode.get());
        }
    }

    fn bind_queue_cover(self: &Rc<Self>, source: &str, picture: &gtk::Picture) {
        let id = picture.as_ptr() as usize;
        self.deferred_covers.borrow_mut().remove(&id);
        if !source.is_empty() {
            let key = format!("{}|{source}", Self::cover_size(picture));
            if let Some((_, texture)) = self.cover_cache.borrow().iter().find(|(k, _)| k == &key) {
                self.cover_bindings.borrow_mut().insert(id, (picture.downgrade(), key));
                self.set_loaded_cover(picture, texture);
                return;
            }
            if picture.paintable().is_some() && self.cover_bindings.borrow().get(&id)
                .is_some_and(|(_, previous)| previous == &key)
            {
                return;
            }
        }
        self.load_cover("", picture);
        if !source.is_empty() {
            self.defer_cover(source, picture);
        }
    }

    fn player_cover_size(&self) -> i32 {
        // Bucket by panel width so dragging the divider cannot fill the texture cache.
        let width = self.right_width.get();
        let edge = match width {
            ..=288 => 288,
            ..=384 => 384,
            _ => 480,
        };
        (edge * self.now_picture.scale_factor()).min(960)
    }

    fn refresh_player_cover(self: &Rc<Self>) {
        if let Some(track) = self.current.borrow().as_ref() {
            let size = self.player_cover_size();
            let bound = self.cover_bindings.borrow()
                .get(&(self.now_picture.as_ptr() as usize))
                .is_some_and(|(_, key)| key.starts_with(&format!("{size}|")));
            if !bound {
                self.load_cover(&track.player_cover(), &self.now_picture);
            }
        }
    }

    fn cover_size(picture: &gtk::Picture) -> i32 {
        match (picture.width_request(), picture.scale_factor() > 1) {
            (161.., _) | (65..=160, true) => 384,
            (65..=160, false) => 192,
            (..=64, true) => 128,
            _ => 96,
        }
    }

    fn load_cover(self: &Rc<Self>, source: &str, picture: &gtk::Picture) {
        if picture == &self.page_cover {
            self.page_art.borrow_mut().replace_range(.., source);
        }
        if source.is_empty() {
            let key = picture.as_ptr() as usize;
            self.cover_bindings.borrow_mut().remove(&key);
            self.deferred_covers.borrow_mut().remove(&key);
            picture.set_paintable(None::<&gdk::Texture>);
            return;
        }
        let size = if picture == &self.now_picture {
            self.player_cover_size()
        } else {
            Self::cover_size(picture)
        };
        let url = source.to_owned();
        let key = format!("{size}|{source}");
        self.cover_bindings.borrow_mut().insert(
            picture.as_ptr() as usize,
            (picture.downgrade(), key.clone()),
        );
        if let Some((_, texture)) = self.cover_cache.borrow().iter().find(|(u, _)| u == &key) {
            self.set_loaded_cover(picture, texture);
            return;
        }
        picture.set_paintable(None::<&gdk::Texture>);
        self.cover_waiters
            .borrow_mut()
            .entry(key.clone())
            .or_default()
            .push(picture.downgrade());
        if !self.cover_pending.borrow_mut().insert(key.clone()) {
            return;
        }
        let api = self.api.clone();
        let tx = self.tx.clone();
        let pool = if size > 256
            || picture == &self.page_cover
            || picture == &self.now_picture
            || picture == &self.mini_picture
        {
            &self.net
        } else {
            &self.images
        };
        let pending_key = key.clone();
        let weak_picture = picture.downgrade();
        let weak_ui = Rc::downgrade(self);
        let original = source.to_string();
        let wanted = self.wanted_covers.clone();
        let visible_request = picture.is_mapped();
        wanted.lock().unwrap().insert(key.clone());
        if !pool.run(move || {
            // Recycled/offscreen rows must not hold up the newly visible viewport.
            let result = if visible_request && !wanted.lock().unwrap().contains(&key) {
                Err("Artwork request no longer visible".into())
            } else {
                // Only the immutable texture crosses into the GTK frame loop.
                decode_artwork(&api, &url, size)
            };
            let _ = tx.send_blocking(Event::Cover(key, result));
        }) {
            self.cover_pending.borrow_mut().remove(&pending_key);
            let weak = weak_ui.clone();
            glib::timeout_add_local_once(Duration::from_millis(250), move || {
                if let (Some(u), Some(p)) = (weak.upgrade(), weak_picture.upgrade()) {
                    let still_bound = u
                        .cover_bindings
                        .borrow()
                        .get(&(p.as_ptr() as usize))
                        .is_some_and(|(_, key)| key == &pending_key);
                    if still_bound {
                        u.defer_cover(&original, &p);
                    }
                }
            });
        }
    }
    fn install_factory(self: &Rc<Self>) {
        let factory = gtk::SignalListItemFactory::new();
        let u = self.clone();
        factory.connect_setup(move |_, obj| {
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let item_ref = item.downgrade();
            let (row, play, _, _) = u.track_row_frame(move || {
                let object = item_ref.upgrade()?.item()?.downcast::<glib::BoxedAnyObject>().ok()?;
                match &*object.borrow::<Item>() {
                    Item::Track(track) => Some(track.clone()),
                    _ => None,
                }
            });
            let like = icon_button("emblem-favorite-symbolic", "Добавить в любимое", "flat");
            row.append(&like);
            let duration = label("", "small muted");
            duration.set_width_chars(5);
            duration.set_xalign(1.);
            row.append(&duration);
            let gesture = gtk::GestureClick::new();
            gesture.set_button(3);
            gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = item.downgrade();
            let ui = u.clone();
            gesture.connect_pressed(move |gesture, _, x, y| {
                if let Some(item) = weak.upgrade() {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    ui.context_menu(&item, gesture.widget().as_ref().unwrap(), x, y);
                }
            });
            row.add_controller(gesture);
            let drag = gtk::DragSource::new();
            drag.set_actions(gdk::DragAction::MOVE);
            let weak = item.downgrade();
            let source_ui = u.clone();
            drag.connect_prepare(move |source, _, _| {
                // A pending gesture can outlive a row detached by link navigation.
                let _surface=source.widget()?.native()?.surface()?;
                let item = weak.upgrade()?;
                let path = source_ui.page.route().clone();
                if !path.starts_with("/api/playlists/") || source_ui.sort.selected() != 0 {
                    return None;
                }
                Some(gdk::ContentProvider::for_value(
                    &format!("playlist|{}|{}", path, item.position()).to_value(),
                ))
            });
            row.add_controller(drag);
            let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
            let weak = item.downgrade();
            let ui = u.clone();
            drop.connect_drop(move |_, v, _, _| {
                let Ok(s) = v.get::<String>() else {
                    return false;
                };
                let Some((source, position)) =
                    s.strip_prefix("playlist|").and_then(|s| s.rsplit_once('|'))
                else {
                    return false;
                };
                if source != ui.page.route().as_str() {
                    return false;
                }
                let Ok(from) = position.parse() else {
                    return false;
                };
                weak.upgrade()
                    .is_some_and(|i| ui.reorder_playlist(from, i.position() as usize))
            });
            row.add_controller(drop);

            u.active_rows.borrow_mut().push(item.downgrade());
            item.set_child(Some(&row));
            let weak = item.downgrade();
            let ui = u.clone();
            play.connect_clicked(move |_| {
                if let Some(item) = weak.upgrade() {
                    ui.activate_or_toggle(item.position() as usize);
                }
            });
            let weak = item.downgrade();
            let ui = u.clone();
            like.connect_clicked(move |_| {
                if let Some(item) = weak.upgrade() {
                    if let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() {
                        if let Item::Track(t) = &*obj.borrow::<Item>() {
                            ui.favorite(t, !t.liked);
                        }
                    }
                }
            });
        });
        let u = self.clone();
        factory.connect_bind(move |_, obj| {
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            let Some(value) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let data = value.borrow::<Item>();
            let row = item.child().unwrap();
            let picture = child(&row, 1)
                .downcast::<gtk::Overlay>()
                .unwrap()
                .last_child()
                .unwrap()
                .downcast::<gtk::Picture>()
                .unwrap();
            picture.set_paintable(None::<&gdk::Texture>);
            let texts = child(&row, 2);
            let title = child(&texts, 0).downcast::<gtk::Label>().unwrap();
            let sub = child(&texts, 1).downcast::<gtk::Box>().unwrap();
            let subtitle = child(sub.upcast_ref(), 0);
            subtitle.set_widget_name("track-artist");
            let duration = child(&row, 4).downcast::<gtk::Label>().unwrap();
            let like = child(&row, 3);
            row.remove_css_class("download-batch-row");
            row.set_widget_name("track-list-row");
            row.set_margin_start(match &*data {
                Item::Card { path, .. } if path.starts_with("download-track:") => 24,
                _ => 0,
            });
            match &*data {
                Item::Track(t) => {
                    cover_placeholder(&picture, false);
                    let active = u
                        .current
                        .borrow()
                        .as_ref()
                        .is_some_and(|c| c.reference == t.reference);
                    if active {
                        row.add_css_class("playing")
                    } else {
                        row.remove_css_class("playing")
                    }
                    if let Ok(b) = child(&row, 0).downcast::<gtk::Button>() {
                        let state = if active { u.track_row_playback() } else { material::RowPlayback::Idle };
                        material::set_row_playback(&b, state);
                    }
                    title.set_text(&t.title);
                    let page = u.page.route();
                    let album = if Self::is_album(&page) || page.starts_with("wave") {
                        ""
                    } else {
                        t.album_title.as_deref().unwrap_or("")
                    };
                    set_metadata_line(&sub, &t.artist, album);
                    duration.set_text(
                        &t.duration_s
                            .filter(|n| *n > 0.)
                            .map(time_text)
                            .unwrap_or_else(|| "—".into()),
                    );
                    like.set_visible(true);
                    like.set_tooltip_text(Some(if t.liked {
                        "Убрать из любимого"
                    } else {
                        "Добавить в любимое"
                    }));
                    set_like_icon(&like.clone().downcast::<gtk::Button>().unwrap(), t.liked);
                    if t.liked {
                        like.add_css_class("liked");
                    } else {
                        like.remove_css_class("liked");
                    }
                    u.defer_cover(&t.cover(), &picture);
                }
                Item::Card {
                    title: t,
                    sub: s,
                    path,
                    cover,
                } => {
                    row.remove_css_class("playing");
                    if let Ok(button) = child(&row, 0).downcast::<gtk::Button>() {
                        if let Some(id) = path.strip_prefix("download-batch:").and_then(|id| id.parse().ok()) {
                            row.add_css_class("download-batch-row");
                            row.set_widget_name(&format!("download-batch-{id}"));
                            let collapsed = u.download_collapsed.borrow().contains(&id);
                            material::set_row_command(&button, "view-list-symbolic",
                                if collapsed { "Развернуть группу" } else { "Свернуть группу" });
                        } else if path.starts_with("download:") || path.starts_with("download-track:") {
                            material::set_row_command(&button, "view-more-symbolic", "Сведения о загрузке");
                        } else if path.starts_with("seed:") {
                            material::set_row_command(&button, "view-more-symbolic", "Управление раздачей");
                        } else {
                            material::set_row_playback(&button, material::RowPlayback::Idle);
                        }
                    }
                    title.set_text(t);
                    cover_placeholder(&picture, path == "likes");
                    set_metadata_line(&sub, s, "");
                    if let Some(name) = artist::album_count_label_name(path) {
                        subtitle.set_widget_name(&name);
                    }
                    duration.set_text("");
                    like.set_visible(false);
                    u.defer_cover(cover, &picture);
                }
            }
        });
        let u = self.clone();
        factory.connect_unbind(move |_, obj| {
            let item = obj.downcast_ref::<gtk::ListItem>().unwrap();
            if let Some(row) = item.child() {
                let picture = child(&row, 1)
                    .downcast::<gtk::Overlay>()
                    .unwrap()
                    .last_child()
                    .unwrap()
                    .downcast::<gtk::Picture>()
                    .unwrap();
                u.cover_bindings
                    .borrow_mut()
                    .remove(&(picture.as_ptr() as usize));
                child(&row, 1)
                    .downcast::<gtk::Overlay>()
                    .unwrap()
                    .last_child()
                    .unwrap()
                    .downcast::<gtk::Picture>()
                    .unwrap()
                    .set_paintable(None::<&gdk::Texture>);
            }
        });
        self.list.set_factory(Some(&factory));
    }
    fn import_dialog(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder()
            .title("Экспорт Spotify: ZIP, CSV или JSON")
            .build();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Экспорт Spotify"));
        for ext in ["*.zip", "*.csv", "*.json"] {
            filter.add_pattern(ext);
        }
        dialog.set_default_filter(Some(&filter));
        let dir = gio::File::for_path(crate::config::root().join("spotify-inbox"));
        dialog.set_initial_folder(Some(&dir));
        let u = self.clone();
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |result| {
            if let Ok(file) = result {
                if let Some(path) = file.path() {
                    u.notice("Читаем экспорт Spotify…", false);
                    let api = u.api.clone();
                    let tx = u.tx.clone();
                    u.net.run(move || {
                        let r = api.upload(&path);
                        let _ = tx.send_blocking(Event::Import(r));
                    });
                }
            }
        });
    }
    fn preview_import(self: &Rc<Self>, v: Value) {
        let dialog = viewer::Reader::new(&self.window, "Перенос из Spotify", (480, 420));
        let content = vbox(16);
        content.set_margin_top(24);
        content.set_margin_bottom(24);
        content.set_margin_start(24);
        content.set_margin_end(24);
        content.append(&label("Ваша музыка нашлась", "section-title"));
        let collections = v["collections"].as_array().cloned().unwrap_or_default();
        let text = collections
            .iter()
            .map(|c| {
                format!(
                    "{} · {} треков",
                    self::text(c, "title"),
                    c["count"].as_u64().unwrap_or(0)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let details = label(&text, "");
        details.set_wrap(true);
        let sc = gtk::ScrolledWindow::builder()
            .max_content_height(300)
            .propagate_natural_height(true)
            .child(&details)
            .build();
        content.append(&sc);
        let note = label(
            "Плейлисты и лайки будут перенесены.\nФайлы скачиваются при первом прослушивании.",
            "muted",
        );
        note.set_wrap(true);
        content.append(&note);
        let start = button(
            "Перенести музыку",
            Some("document-import-symbolic"),
            "primary",
        );
        content.append(&start);
        dialog.panel(&content, Some(start.upcast_ref()));
        let u = self.clone();
        let d = dialog.clone();
        start.connect_clicked(move|_|{let api=u.api.clone();let tx=u.tx.clone();let id=v["id"].as_u64().unwrap_or(0);let ids:Vec<_>=collections.iter().filter_map(|c|c["id"].as_u64()).collect();u.net.run(move||{let r=api.post(&format!("/api/imports/{id}/start"),json!({"collection_ids":ids,"mode":"economy","download_albums":false,"keep_token":false}));let _=tx.send_blocking(Event::Notice(r,"Перенос запущен. Ваши лайки и плейлисты появятся после сопоставления треков.".into()));});d.close();});
    }
}

fn list_objects(items: &[Item]) -> Vec<glib::BoxedAnyObject> {
    items.iter().cloned().map(glib::BoxedAnyObject::new).collect()
}

fn label(text: &str, classes: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.);
    for c in classes.split_whitespace() {
        l.add_css_class(c);
    }
    l
}
fn decode_artwork(api: &Api, url: &str, size: i32) -> Result<gdk::Texture, String> {
    let decode = |bytes: Vec<u8>| {
        let input = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
        gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(&input, size, size, true, gio::Cancellable::NONE)
            .map(|image| gdk::Texture::for_pixbuf(&image))
            .map_err(|error| error.to_string())
    };
    if let Some(bytes) = metadata_disk::cached_art(api, url)
        && let Ok(texture) = decode(bytes)
    {
        return Ok(texture);
    }
    decode(api.image(url)?).or_else(|_| decode(api.refresh_image(url)?))
}
fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}
fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}
fn button(text: &str, icon: Option<&str>, classes: &str) -> gtk::Button {
    let b = gtk::Button::new();
    if let Some(i) = icon {
        let row = hbox(8);
        row.set_halign(gtk::Align::Center);
        row.append(&symbol(i));
        row.append(&label(text, ""));
        b.set_child(Some(&row));
    } else {
        b.set_label(text);
    }
    for c in classes.split_whitespace() {
        b.add_css_class(c);
    }
    b
}
fn metadata_dot() -> gtk::Box {
    let dot = hbox(0);
    dot.add_css_class("metadata-dot");
    dot.set_valign(gtk::Align::Center);
    dot.set_can_target(false);
    dot.set_accessible_role(gtk::AccessibleRole::Presentation);
    dot
}

fn icon_button(icon: &str, tip: &str, classes: &str) -> gtk::Button {
    let b = gtk::Button::new();
    set_md_icon(&b, icon);
    set_action_label(&b, tip);
    for c in classes.split_whitespace() {
        b.add_css_class(c);
    }
    b
}
fn set_action_label(button: &gtk::Button, name: &str) {
    button.set_tooltip_text(Some(name));
    button.update_property(&[gtk::accessible::Property::Label(name)]);
}
fn child(parent: &gtk::Widget, index: usize) -> gtk::Widget {
    let mut w = parent.first_child().unwrap();
    for _ in 0..index {
        w = w.next_sibling().unwrap();
    }
    w
}
fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").into()
}
fn wave_payload(origin: &str, track: Option<&Track>, language: u32, mood: u32) -> Value {
    let mut body = json!({"client":"native/0.3","origin":origin});
    if let Some(t) = track {
        body["seed"] = t.nd_song_id.as_ref().map_or_else(
            || json!({"ref":t.reference}), |id| json!({"nd_song_id":id}),
        );
        body["seed_as_anchor"] = json!(true);
    }
    if let Some(code) = match language {
        1 => Some("ru"),
        2 => Some("en"),
        _ => None,
    } {
        body["language_policy"] = json!({"mode":"strict","languages":[code]});
    }
    if language == 3 {
        body["language_policy"] = json!({"mode":"strict","languages":[],"allow_instrumental":true});
    }
    if let Some((_, key)) = wave_tuning::MOODS.get(mood as usize).filter(|(_, key)| !key.is_empty()) {
        body["mood"] = json!(key);
    }
    body
}
fn time_text(v: f64) -> String {
    let seconds = if v.is_finite() { v.max(0.) as u64 } else { 0 };
    format!("{}:{:02}", seconds / 60, seconds % 60)
}
fn unique() -> String {
    format!(
        "n{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn install_test_control(ui: &Rc<Ui>) {
    // Opt-in test-only IPC; never available in normal launches. No credentials enter this socket.
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::{fs::PermissionsExt, net::UnixListener},
    };
    let path = crate::config::socket_path();
    let Ok(listener) = UnixListener::bind(&path) else {
        return;
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let (tx, rx) = async_channel::unbounded::<(Value, mpsc::Sender<Value>)>();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() {
                continue;
            }
            let Ok(command) = serde_json::from_str(&line) else {
                continue;
            };
            let (rtx, rrx) = mpsc::channel();
            let _ = tx.send_blocking((command, rtx));
            if let Ok(reply) = rrx.recv_timeout(Duration::from_secs(5)) {
                let _ = writeln!(stream, "{reply}");
            }
        }
    });
    let u = ui.clone();
    glib::spawn_future_local(async move {
        while let Ok((cmd, reply)) = rx.recv().await {
            let mut capture = Value::Null;
            match cmd["action"].as_str().unwrap_or("") {
                "navigation_fence" => {
                    // Hold each worker until every earlier reply has crossed the UI event queue.
                    let (done, markers) = async_channel::bounded(NAVIGATION_WORKERS);
                    let mut workers = Vec::new();
                    for _ in 0..NAVIGATION_WORKERS {
                        let (release, wait) = mpsc::channel::<()>();
                        let (tx, done) = (u.tx.clone(), done.clone());
                        if u.navigation.run(move || {
                            let _ = tx.send_blocking(Event::TestNavigationFence(done));
                            let _ = wait.recv_timeout(Duration::from_secs(3));
                        }) {
                            workers.push(release);
                        }
                    }
                    drop(done);
                    for _ in 0..NAVIGATION_WORKERS {
                        if markers.recv().await.is_err() {
                            break;
                        }
                    }
                    let _ = reply.send(json!({"workers": workers.len(), "expected": NAVIGATION_WORKERS}));
                    continue;
                }
                "navigation_probe" => {
                    let selection = u.list.model().and_downcast::<gtk::SingleSelection>().unwrap();
                    if let Some(index) = cmd["select"].as_u64() {
                        selection.set_selected(index as u32);
                    }
                    let selected = selection.selected();
                    let rows: Vec<_> = u.items.borrow().iter().map(|item| match item {
                        Item::Track(track) => track.reference.clone(),
                        Item::Card { path, .. } => path.clone(),
                    }).collect();
                    let refs = |value: &Value| api::tracks(value).into_iter()
                        .map(|track| track.reference).collect::<Vec<_>>();
                    let playlists: Vec<_> = u.cache.borrow().iter()
                        .filter(|(path, _)| path.starts_with("/api/playlists/"))
                        .map(|(path, data)| (path.clone(), refs(&data["tracks"]))).collect();
                    let likes = u.page.cached("likes").map(|data| refs(&data["songs"]));
                    let _ = reply.send(json!({
                        "rows": rows, "selected": (selected != gtk::INVALID_LIST_POSITION).then_some(selected),
                        "playlists": playlists, "likes": likes, "loading": u.page.loading(),
                    }));
                    continue;
                }
                "screenshot" => {
                    let name = cmd["name"].as_str().unwrap_or("window");
                    capture = match capture_test_window(&u.window, name) {
                        Ok(path) => json!({"path": path}),
                        Err(error) => json!({"error": error}),
                    };
                }
                "search_options" => {
                    u.search_scope
                        .set_selected(cmd["scope"].as_u64().unwrap_or(0) as u32);
                    u.search_kind
                        .set_selected(cmd["kind"].as_u64().unwrap_or(0) as u32);
                }
                "search" => {
                    u.search.set_text(cmd["query"].as_str().unwrap_or(""));
                }
                "clear_fixture_playback" => {
                    u.player.command(&["stop"]);
                    u.playing.set(false);
                    u.current.borrow_mut().take();
                    u.now_lyrics.load(&u, None);
                    u.queue.borrow_mut().clear();
                    u.queue_original.borrow_mut().clear();
                    u.clear_queue_collection();
                    u.index.set(0);
                    u.user_queue_end.set(0);
                    u.started.set(false);
                    u.reset_timeline(0., 0.);
                }
                "play" => u.activate(cmd["index"].as_u64().unwrap_or(0) as usize),
                "pause" => u.toggle_play(),
                "next" => u.next(false),
                "toggle_play" => u.toggle_play(),
                "enqueue" => {
                    let track = u
                        .items
                        .borrow()
                        .get(cmd["index"].as_u64().unwrap_or(0) as usize)
                        .and_then(|i| {
                            if let Item::Track(t) = i {
                                Some(t.clone())
                            } else {
                                None
                            }
                        });
                    if let Some(t) = track {
                        u.enqueue(t, cmd["next"].as_bool().unwrap_or(false));
                    }
                }
                "scroll_media" => {
                    let scroll = match cmd["area"].as_str().unwrap_or("artist") {
                        "home" => &u.home_scroll,
                        "sidebar" => &u.sidebar_scroll,
                        _ => &u.artist_view,
                    };
                    let a = scroll.vadjustment();
                    a.set_value(
                        (a.upper() - a.page_size()).max(0.)
                            * cmd["fraction"].as_f64().unwrap_or(0.),
                    );
                }
                "save_playback" => u.save_playback(),
                "restore_playback" => u.restore_playback(),
                "close_dialogs" => {
                    viewer::close_inline();
                    for widget in gtk::Window::list_toplevels() {
                        if let Ok(window) = widget.downcast::<gtk::Window>() {
                            if window != u.window.clone().upcast::<gtk::Window>() {
                                window.close();
                            }
                        }
                    }
                }
                "single_queue" => {
                    let current = u.current.borrow().clone();
                    if let Some(t) = current {
                        *u.wave.borrow_mut() = None;
                        u.invalidate_continuation();
                        u.user_queue_end.set(0);
                        *u.queue.borrow_mut() = vec![t];
                        u.play_index(0);
                    }
                }
                "queue_last" => {
                    let n = u.queue.borrow().len();
                    if n > 0 {
                        u.play_index(n - 1);
                    }
                }
                "autoplay" => {
                    u.autoplay.set(cmd["enabled"].as_bool().unwrap_or(true));
                }
                "shuffle" => u.shuffle_button.set_active(!u.shuffle_button.is_active()),
                "repeat" => u.repeat_button.emit_clicked(),
                "queue_panel" => u.show_queue(),
                "size" => u.window.set_default_size(
                    cmd["width"].as_i64().unwrap_or(952) as i32,
                    cmd["height"].as_i64().unwrap_or(850) as i32,
                ),
                "panel_toggle" => u.panel_button.emit_clicked(),
                "resize_panel" => {
                    let drag = if cmd["side"] == "left" {
                        &u.sidebar_drag
                    } else {
                        &u.right_drag
                    };
                    let dx = cmd["dx"].as_f64().unwrap_or(0.);
                    drag.emit_by_name::<()>("drag-begin", &[&0.0f64, &0.0f64]);
                    drag.emit_by_name::<()>("drag-update", &[&dx, &0.0f64]);
                    drag.emit_by_name::<()>("drag-end", &[&dx, &0.0f64]);
                }
                "library_toggle" => u.library_toggle.set_active(!u.library_toggle.is_active()),
                "close_panel" => {
                    u.show_details.set(Some(false));
                    u.update_panels();
                }
                "panel_tab" => u.select_panel(cmd["tab"].as_str().unwrap_or("now")),
                "queue_move" => {
                    u.reorder_queue(
                        cmd["from"].as_u64().unwrap_or(0) as usize,
                        cmd["to"].as_u64().unwrap_or(0) as usize,
                    );
                }
                "play_track" => {
                    if let Ok(track) = serde_json::from_value::<Track>(cmd["track"].clone()) {
                        u.page.navigate("test_tracks");
                        u.page.set_loading(false);
                        u.home_scroll.set_visible(false);
                        u.artist_view.set_visible(false);
                        u.settings_view.set_visible(false);
                        u.content_list.set_visible(true);
                        u.set_items(vec![Item::Track(track.clone())]);
                        u.invalidate_continuation();
                        u.user_queue_end.set(0);
                        *u.queue.borrow_mut() = vec![track];
                        u.play_index(0);
                    }
                }
                "collection_view" => u.collection_view.set_selected(cmd["index"].as_u64().unwrap_or(0).min(1) as u32),
                "filter_list" => u.list_filter.set_text(cmd["text"].as_str().unwrap_or("")),
                "sort_list" => u.sort.set_selected(cmd["index"].as_u64().unwrap_or(0).min(2) as u32),
                "row_toggle" => u.activate_or_toggle(cmd["index"].as_u64().unwrap_or(0) as usize),
                "pin" => {
                    let current = u.current.borrow().clone();
                    if let Some(t) = current {
                        u.pin_source(
                            &t,
                            pins::Pin {
                                reference: cmd["ref"].as_str().unwrap_or(&t.reference).into(),
                                provider: cmd["provider"].as_str().unwrap_or("test").into(),
                                duration_s: cmd["duration"].as_f64(),
                            },
                        );
                    }
                }

                "motion" => {
                    let mode = cmd["mode"].as_u64().unwrap_or(1) as u32;
                    u.motion_mode.set(mode);
                    motion::apply(&u.window.clone().upcast(), mode);
                    u.apply_transport_motion(&read_pref("transport_motion"));
                    motion::page(&u.content_list, mode);
                }
                "quick" => match cmd["kind"].as_str().unwrap_or("mix") {
                    "likes" => u.request("likes_play".into(), "/api/nd/liked".into(), vec![], None),
                    "wave" => u.start_wave(),
                    _ => u.request("mix_play".into(), "/api/mixes/today".into(), vec![], None),
                },
                "import_status" => u.import_status(),
                "sources" => {
                    if let Some(t) = u.current.borrow().clone() {
                        u.source_dialog(&t);
                    }
                }
                "wave" => {
                    let t = u
                        .items
                        .borrow()
                        .get(cmd["index"].as_u64().unwrap_or(0) as usize)
                        .and_then(|i| {
                            if let Item::Track(t) = i {
                                Some(t.clone())
                            } else {
                                None
                            }
                        });
                    u.wave_from(t.as_ref(), false);
                }
                "context" => {
                    let index = cmd["index"].as_u64().unwrap_or(0) as usize;
                    let item = u.items.borrow().get(index).cloned();
                    if let Some(item) = item {
                        u.context_item(
                            item,
                            index,
                            &u.list.clone().upcast::<gtk::Widget>(),
                            100.,
                            100.,
                        );
                    }
                }
                "preferences" => u.preferences(),
                "fixture_focus" => {
                    if let Some(widget) = settings::test_widget(cmd["widget"].as_str().unwrap_or_default()) {
                        widget.grab_focus();
                    }
                }
                "fixture_select_settings" => {
                    let name = cmd["widget"].as_str().unwrap_or_default();
                    let index = cmd["index"].as_u64().unwrap_or_default() as u32;
                    if name == "settings-sections" {
                        if let Some(tab) = settings::test_widget(&format!("settings-section-{index}"))
                            .and_downcast::<gtk::ToggleButton>()
                        {
                            tab.emit_clicked();
                        }
                    } else if let Some(widget) = settings::test_widget(name).and_downcast::<gtk::DropDown>() {
                        widget.set_selected(index);
                    }
                }
                "fixture_toggle_setting" => {
                    if let Some(widget) = settings::test_widget(cmd["widget"].as_str().unwrap_or_default())
                        .and_downcast::<gtk::Switch>()
                    {
                        widget.set_active(cmd["enabled"].as_bool().unwrap_or_default());
                    }
                }
                "fixture_value_setting" => {
                    let widget = settings::test_widget(cmd["widget"].as_str().unwrap_or_default());
                    let value = cmd["value"].as_f64().unwrap_or_default();
                    if let Some(spin) = widget.as_ref().and_then(|w| w.downcast_ref::<gtk::SpinButton>()) {
                        spin.set_value(value);
                    } else if let Some(scale) = widget.and_downcast::<gtk::Scale>() {
                        scale.set_value(value);
                    }
                }
                "fixture_search_settings" => {
                    if let Some(widget) = settings::test_widget("settings-search").and_downcast::<gtk::SearchEntry>()
                    {
                        widget.set_text(cmd["query"].as_str().unwrap_or_default());
                    }
                }
                "fixture_text_setting" => {
                    let widget = settings::test_widget(cmd["widget"].as_str().unwrap_or_default());
                    let value = cmd["text"].as_str().unwrap_or_default();
                    if let Some(entry) = widget.as_ref().and_then(|w| w.downcast_ref::<gtk::Entry>())
                        .filter(|entry| entry.is_sensitive())
                    {
                        entry.set_text(value);
                        entry.emit_activate();
                    } else if let Some(entry) = widget.as_ref().and_then(|w| w.downcast_ref::<gtk::SearchEntry>())
                        .filter(|entry| entry.is_sensitive())
                    {
                        entry.set_text(value);
                        entry.emit_by_name::<()>("activate", &[]);
                    } else if let Some(view) = widget.and_downcast::<gtk::TextView>() {
                        view.buffer().set_text(value);
                    }
                }
                "fixture_click_settings" => {
                    let widget = settings::test_widget(cmd["widget"].as_str().unwrap_or_default())
                        .filter(|widget| widget.is_sensitive());
                    if let Some(button) = widget.as_ref().and_then(|w| w.downcast_ref::<gtk::Button>())
                    {
                        button.emit_clicked();
                    } else if let Some(button) = widget.and_downcast::<gtk::MenuButton>() {
                        button.popup();
                    }
                }
                "fixture_focus_setting" => {
                    if let Some(widget) = settings::test_widget(cmd["widget"].as_str().unwrap_or_default()) {
                        widget.grab_focus();
                    }
                }
                "download_index" | "details_index" => {
                    let track = u
                        .items
                        .borrow()
                        .get(cmd["index"].as_u64().unwrap_or(0) as usize)
                        .and_then(|i| {
                            if let Item::Track(t) = i {
                                Some(t.clone())
                            } else {
                                None
                            }
                        });
                    if let Some(t) = track {
                        if cmd["action"] == "download_index" {
                            u.download(&t);
                        } else {
                            u.open_details(t);
                        }
                    }
                }
                "details" => {
                    if let Some(t) = u.current.borrow().clone() {
                        u.open_details(t);
                    }
                }
                "history_back" => u.history_step(-1),
                "more" => u.load_more(),
                "navigate" => u.navigate(cmd["page"].as_str().unwrap_or("home"), !cmd["cached"].as_bool().unwrap_or(false)),
                "scroll_list" => {
                    if let Some(scroll) = u
                        .list
                        .ancestor(gtk::ScrolledWindow::static_type())
                        .and_downcast::<gtk::ScrolledWindow>()
                    {
                        let a = scroll.vadjustment();
                        a.set_value(
                            (a.upper() - a.page_size())
                                * cmd["fraction"].as_f64().unwrap_or(0.).clamp(0., 1.),
                        );
                    }
                }
                "seek" => {
                    u.seek_to(cmd["position"].as_f64().unwrap_or(0.));
                }
                "close_window" => u.window.close(),
                "quit" => u.quit(),
                _ => (),
            };
            // Walking the entire widget tree for geometry on each poll can
            // stall the very animation or playback start being measured.
            if cmd["timing_only"].as_bool() == Some(true) {
                let _ = reply.send(json!({
                    "position": u.player.position().unwrap_or(0.),
                    "playing": u.playing.get(),
                    "canonical_ref": u.current.borrow().as_ref().map(|track| track.reference.clone()),
                    "panel_tab": u.panel_stack.visible_child_name().map(|name| name.to_string()),
                    "panel_width": u.panel_revealer.width(),
                    "panel_motion": u.panel_stage.probe(),
                }));
                continue;
            }
            let mut value = json!({"title":u.title.text().as_str(),"subtitle":u.subtitle.text().as_str(),"primary":Some(u.brand_mark.color().to_string()),"status":u.status.text().as_str(),"items":u.items.borrow().len(),"track":u.current.borrow().as_ref().map(|t|t.title.clone()),"position":u.player.number("time-pos"),"duration":u.player.number("duration"),"paused":u.player.flag("pause"),"playing":u.playing.get(),"theme":theme::path().to_string_lossy(),"queue":u.queue.borrow().len(),"details":u.panel_revealer.reveals_child(),"width":u.window.width(),"covers_pending":u.cover_pending.borrow().len(),"engine":"GStreamer","repeat":u.repeat.get(),"shuffled":u.shuffled.get(),"queue_refs":u.queue.borrow().iter().map(|t|t.reference.clone()).collect::<Vec<_>>(),"index":u.index.get(),"user_queue_end":u.user_queue_end.get(),"volume":u.player.number("volume"),"page":u.page.route().clone(),"motion_mode":u.motion_mode.get(),"page_opacity":u.content_list.opacity(),"page_margin":u.content_list.margin_top(),"settings_height":u.settings_view.height(),"settings_visible":u.settings_view.is_visible(),"queue_panel":u.queue_is_visible(), "wave_id":u.wave.borrow().clone(), "autoplay":u.autoplay.get(), "lyrics":details::test_state()});
            value.as_object_mut().unwrap().extend(json!({"panel_tab":u.panel_stack.visible_child_name().map(|s|s.to_string()),"history_count":u.played_history.borrow().len(),"source_pin_count":u.pins.borrow().len(),"playback_ref":u.current.borrow().as_ref().and_then(|t|t.playback_ref.clone()),"canonical_ref":u.current.borrow().as_ref().map(|t|t.reference.clone()),"metadata_duration":u.current.borrow().as_ref().and_then(|t|t.duration_s),"sidebar_scroll_height":u.sidebar_scroll.height(),"sidebar_scroll_parent_height":u.sidebar_revealer.height(),"cover_cache_count":u.cover_cache.borrow().len(),"cover_pixels":u.cover_cache.borrow().iter().map(|(_,t)|t.width()).max(),"artist_visible":u.artist_view.is_visible(),"playing_rows":u.active_rows.borrow().iter().filter_map(|w|w.upgrade()).filter(|i|i.child().is_some_and(|r|r.has_css_class("playing"))).count()}).as_object().unwrap().clone());
            value["status_link"] = json!(u.status.can_target() && u.status.has_css_class("media-link"));
            value["search_focused"] = json!(u.search.focus_child().is_some());
            value["search_query"] = json!(u.search.text().as_str());
            value["window_visible"] = json!(u.window.is_visible());
            value["window_css_classes"] = json!(u.window.css_classes().iter().map(|s| s.as_str()).collect::<Vec<_>>());
            if u.page.route().as_str() == "home" {
                value["home_recent_count"] = json!(u.home_recent.borrow().len());
                value["home_recent_paths"] = json!(u.home_recent.borrow().iter().map(|row| &row["path"]).collect::<Vec<_>>());
                value["home_mix_count"] = json!(settings::test_widget("home-mix-grid")
                    .map(|grid| grid.observe_children().n_items()));
                value["home_mood_scroll"] = json!(settings::test_widget("home-mood-scroll")
                    .and_downcast::<gtk::ScrolledWindow>().map(|scroll| {
                        let adjustment = scroll.hadjustment();
                        [adjustment.value(), adjustment.upper() - adjustment.page_size()]
                    }));
                value["home_wave_motion"] = json!(u.home_wave.get().map(home_art::Wave::probe));
            }
            value["ripple"] = ripple::test_press();
            value["bars"] = material::test_state();
            value["cover_viewer"] = cover_viewer::test_state();
            value["page_cover_rect"] = json!(named_test_bounds(&u.window.clone().upcast(), &u.window, "page-cover-preview"));
            value["settings_motion"] = json!(settings::test_widget("settings-pages").as_ref().map(motion::state));
            value["navigation_motion"] = u.navigation_stage.probe();
            value["shared_artwork_progress"] = json!(u.artwork_layer.progress());
            value["shared_artwork_clip"] = json!(u.artwork_layer.parent().and_downcast::<gtk::Overlay>()
                .filter(|overlay| overlay.is_clip_overlay(&u.artwork_layer))
                .and_then(|_| u.artwork_layer.compute_bounds(&u.window))
                .map(|b| (b.x(), b.y(), b.width(), b.height())));
            value["reader_inline"] = json!(viewer::inline_active());
            value["reader"] = viewer::test_state();
            value["page_loader_visible"] = json!(u.status_loader.is_mapped());
            let window = u.window.clone().upcast::<gtk::Widget>();
            for name in [
                "page-loading-indicator", "player-loading-indicator",
                "player-progress", "player-like", "settings-button", "progress-status",
                "player-previous-face", "player-next-face",
            ] {
                value[name] = json!(named_test_bounds(&window, &u.window, name));
            }
            if let Some(name) = cmd["probe_widget"].as_str() {
                value["widget_rect"] = json!(named_test_bounds(&window, &u.window, name));
                let widget = settings::test_widget(name);
                value["widget_text"] = json!(widget.as_ref().and_then(|w| w.downcast_ref::<gtk::Label>())
                    .map(|w| w.text().to_string()));
                value["widget_button_label"] = json!(widget.as_ref().and_then(|w| w.downcast_ref::<gtk::Button>())
                    .and_then(|w| w.label()).map(|label| label.to_string()));
                value["widget_opacity"] = json!(widget.as_ref().map(gtk::Widget::opacity));
                value["widget_can_target"] = json!(widget.as_ref().map(gtk::Widget::can_target));
                value["widget_collection_playing"] = json!(widget.as_ref().is_some_and(|widget| widget.has_css_class("collection-playing")));
                value["widget_sensitive"] = json!(widget.as_ref().map(gtk::Widget::is_sensitive));
                value["widget_active"] = json!(widget.as_ref().and_then(|w| w.downcast_ref::<gtk::Switch>())
                    .map(gtk::Switch::is_active));
                value["widget_instance"] = json!(widget.as_ref().map(|widget| widget.as_ptr() as usize));
                value["widget_choices"] = json!(widget.and_downcast::<gtk::DropDown>()
                    .and_then(|w| w.model()).map(|model| model.n_items()));
            }
            if u.page.route().as_str() == "wave" {
                value["wave_hint"] = json!(u.wave_hint.borrow().as_str());
                value["wave_mood_index"] = json!(wave_tuning::MOODS.iter().position(|(_, mood)| u.wave_tuning.selected().options["mood"] == *mood).unwrap_or(0));
                value["nav_active"] = json!(u.nav_buttons.iter().filter(|(button, _)| button.is_active())
                    .map(|(_, route)| route).collect::<Vec<_>>());
            }
            value["source_selected"] = json!(u.source_selection.borrow()["source_ref"]);
            value["wave_options_confirmed"] = u.wave_tuning.confirmed().options;
            value["wave_options_selected"] = u.wave_tuning.selected().options;
            value["wave_tuning_pending"] = json!(u.wave_tuning.pending.get());
            value["source_download_active"] = json!(u.source_downloading.is_visible());
            value["source_badge_glyph"] = json!(u.source_icon.text().as_str());
            value["playing_level_buttons"] = json!(count_css_class(&window, "playing-level"));
            value["page_stage_rect"] = json!(u.navigation_stage.compute_bounds(&u.window)
                .map(|b| (b.x(), b.y(), b.width(), b.height())));
            value["settings_button_tonal"] = json!(settings::test_widget("settings-button")
                .is_some_and(|widget| widget.has_css_class("tonal")));
            value["interface_font"] = json!(u.title.pango_context().font_description()
                .and_then(|description| description.family()).map(|family| family.to_string()));
            value["renderer"] = json!(u.window.renderer().map(|renderer| renderer.type_().name().to_string()));
            value["panel_motion"] = u.panel_stage.probe();
            value["panel_tabs"] = json!(u.panel_tabs.iter().filter_map(|(button, name)| {
                let b = button.compute_bounds(&u.window)?;
                Some((name.clone(), [b.x(), b.y(), b.width(), b.height()]))
            }).collect::<std::collections::BTreeMap<_, _>>());
            let history = u.history_panel.first_child().and_downcast::<gtk::ScrolledWindow>();
            value["history_bound"] = json!(history.and_then(|scroll| scroll.child())
                .is_some_and(|child| child.is_mapped() && child.height() > 0));
            value["history_rendered"] = json!(u.history_model.borrow().as_ref().map(gio::ListStore::n_items));
            value["timeline_display"] = json!({
                "position": u.position.text().as_str(),
                "fraction": u.timeline.fraction.get(),
                "seek": u.seek.value(),
                "duration": u.timeline_duration(),
            });

            value["settings_container"] = settings::test_widget("settings-motion-stage")
                .and_downcast::<motion::Stage>().map(|stage| stage.probe()).unwrap_or(Value::Null);
            let preview = u.now_lyrics.probe();
            value["now_lyrics"] = json!({"state": preview.state, "label": preview.label,
                 "animation_running": preview.animation_running});
            value["now_album"] = json!({"text": u.now_album.text().as_str(), "visible": u.now_album.is_visible()});
            value["now_title_rect"] = json!(label_text_bounds(&u.now_title, &u.window));
            value["now_cover_size"] = json!(u.now_picture.paintable().map(|p| p.intrinsic_width()));
            value["now_cover_width"] = json!(u.now_picture.width());
            value["now_has_cover"] = json!(u.now_picture.paintable().is_some());
            value["transport_face"] = json!({
                "loading": u.play_button.has_css_class("buffering"),
                "playing_shape": u.play_button.has_css_class("transport-playing"),
                "enabled": u.play_button.is_sensitive(),
            });
            value["preview_motion"] = json!(settings::test_widget("motion-preview-pages").as_ref().map(motion::state));
            value["preview_container"] = settings::test_widget("motion-preview-stage")
                .and_downcast::<motion::Stage>().map(|stage| stage.probe()).unwrap_or(Value::Null);
            value["player_lyrics_visible"] = json!(u.lyrics_button.is_visible());
            value["player_live_lyrics_visible"] = json!(u.now_lyrics.widget().is_visible());
            value["lyrics_preview"] = settings::lyrics_preview_probe();
            value["player_cover_fit"] = json!(u.mini_picture.content_fit() == gtk::ContentFit::Cover);
            value["timeline_fraction"] = json!(u.timeline.fraction.get());
            value["normalized"] = json!(u.player.flag("normalized"));
            value["timeline_rect"] = json!(u.timeline.canvas.compute_bounds(&u.window)
                .map(|b| (b.x(), b.y(), b.width(), b.height())));
            value["ux"] = ux_probe::state(&u);
            if u.settings_view.is_visible() {
                value["preview_player"] = json!({
                    "track": settings::test_widget("preview-player-track").and_downcast::<gtk::Label>()
                        .map(|label| label.text().to_string()),
                    "playing": settings::test_widget("preview-player-play")
                        .is_some_and(|widget| widget.has_css_class("transport-playing")),
                    "position": settings::test_widget("preview-player-seek").and_downcast::<gtk::Scale>()
                        .map(|scale| scale.value()),
                    "play_face": named_test_bounds(&window, &u.window, "preview-player-play-face"),
                });
                value["settings-sections"] = json!(u.settings_section());
                if let Some(name) = cmd["probe_setting"].as_str() {
                    let widget = settings::test_widget(name);
                    value["setting_visible"] = json!(widget.is_some());
                    value["setting_rect"] = json!(widget.and_then(|w| w.compute_bounds(&u.window))
                        .map(|b| (b.x(), b.y(), b.width(), b.height())));

                }
            }
            if u.settings_view.is_visible() || matches!(u.page.route().as_str(), "downloads" | "download_jobs") {
                for name in ["pref-theme_mode", "connection-status", "download-status", "shortcut-settings", "shortcut-search"] {
                    if let Some(widget) = settings::test_widget(name) {
                        value[name] = if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                            json!(label.text().as_str())
                        } else if let Some(dropdown) = widget.downcast_ref::<gtk::DropDown>() {
                            json!(dropdown.selected())
                        } else {
                            Value::Null
                        };
                        value[format!("{name}-rect")] = json!(widget.compute_bounds(&u.window).map(|b| (b.x(), b.y(), b.width(), b.height())));
                    }
                }
            }
            value["list_update_ms"] = json!(u.list_update_ms.get());
            let visible: Vec<_> = u
                .cover_bindings
                .borrow()
                .values()
                .filter_map(|(weak, _)| weak.upgrade())
                .filter(|p| {
                    p.is_mapped()
                        && p.compute_bounds(&u.window).is_some_and(|b| {
                            b.y() < u.window.height() as f32 && b.y() + b.height() > 0.
                        })
                })
                .collect();
            value["visible_cover_slots"] = json!(visible.len());
            value["visible_cover_ready"] =
                json!(visible.iter().filter(|p| p.paintable().is_some()).count());
            value["main_list_rect"] = json!(u.list.compute_bounds(&u.window).map(|b| (
                b.x(),
                b.y(),
                b.width(),
                b.height()
            )));
            value["play_button_rect"] = json!(u.play_face.bounds(&u.window).map(|b| (
                b.x(), b.y(), b.width(), b.height()
            )));
            value["play_hit_rect"] = json!(u.play_button.compute_bounds(&u.window).map(|b| (
                b.x(), b.y(), b.width(), b.height()
            )));
            value["list_sort"] = json!(u.sort.selected());
            value["resolving"] = json!(u.resolving_pause.get().is_some());
            value["collection_view"] = json!(u.collection_view.selected());
            value["mini_title_rect"] = json!(label_text_bounds(&u.mini_title, &u.window));
            value["context_origins"] =
                json!(count_css_class(&u.window.clone().upcast(), "context-open"));
            value["keyboard_navigation"] = json!(u.window.has_css_class("keyboard-navigation"));
            value["mini_like_color"] = json!(u.mini_like.child().map(|w| w.color().to_string()));
            value["search_sections"] =
                json!(u.page.route().starts_with("search:") && u.artist_view.is_visible());
            value["cover_debug"] = json!({"deferred":u.deferred_covers.borrow().len(),"pending":u.cover_pending.borrow().len(),"sample":u.deferred_covers.borrow().values().take(4).filter_map(|(w,_)|w.upgrade()).map(|p|json!({"mapped":p.is_mapped(),"visible":p.is_visible(),"bounds":p.compute_bounds(&u.window).map(|b|(b.x(),b.y(),b.width(),b.height()))})).collect::<Vec<_>>()});
            value["content_right"] = json!(
                u.content_list
                    .parent()
                    .and_then(|w| w.parent())
                    .and_then(|w| w.compute_bounds(&u.window))
                    .map(|b| b.x() + b.width())
            );
            value["panel_button_rect"] = json!(u.panel_button.compute_bounds(&u.window).map(|b| (
                b.x(),
                b.y(),
                b.width(),
                b.height()
            )));
            value["height"] = json!(u.window.height());
            value["scale"] = json!(u.window.scale_factor());
            value["resize_handles"] = json!(
                [
                    Some(u.left_resize_handle.clone().upcast::<gtk::Widget>()),
                    Some(u.right_resize_handle.clone().upcast::<gtk::Widget>())
                ]
                .iter()
                .map(|w| w
                    .as_ref()
                    .and_then(|w| w.compute_bounds(&u.window))
                    .map(|b| (b.x(), b.y(), b.width(), b.height())))
                .collect::<Vec<_>>()
            );
            value["content_width"] = json!(u.content_list.parent().and_then(|w| w.parent()).map(|w| w.width()));
            value["sidebar_open"] = json!(u.sidebar_revealer.reveals_child());
            value["sidebar_width"] = json!(u.sidebar_revealer.width());
            value["panel_width"] = json!(u.panel_revealer.width());
            value["library_active"] = json!(u.library_toggle.is_active());
            value["track_titles"] = json!(test_track_title_layout(&u.list.clone().upcast()));
            value["list_scroll"] = json!(
                u.list
                    .ancestor(gtk::ScrolledWindow::static_type())
                    .and_downcast::<gtk::ScrolledWindow>()
                    .map(|s| {
                        let a = s.vadjustment();
                        (a.value(), a.upper(), a.page_size())
                    })
            );
            value["player_alignment"] = json!([
                named_test_bounds(&u.window.clone().upcast(), &u.window, "player-track-cover"),
                named_test_bounds(&u.window.clone().upcast(), &u.window, "player-track-text")
            ]);
            value["volume_mute_rect"] = json!(named_test_bounds(
                &u.window.clone().upcast(), &u.window, "volume-mute"
            ));
            value["download_jobs_rect"] = json!(u.downloads_jobs.compute_bounds(&u.window)
                .map(|b| (b.x(), b.y(), b.width(), b.height())));
            value["collection_play_rect"] = json!(u.collection_play.compute_bounds(&u.window)
                .map(|b| (b.x(), b.y(), b.width(), b.height())));
            value["queue_collection"] = json!(*u.queue_collection.borrow());
            value["collection_play_label"] = json!(u.collection_play.tooltip_text().as_deref());
            value["collection_actions"] = json!({
                "play": u.collection_play.is_visible() && u.collection_play.is_sensitive(),
                "shuffle": u.collection_shuffle.is_visible() && u.collection_shuffle.is_sensitive(),
                "playlist": u.playlist_manage.is_visible(),
                "album": u.album_article.is_visible(),
                "jobs": u.downloads_jobs.is_visible(),
            });
            value["volume_rect"] = json!(named_test_bounds(
                &u.window.clone().upcast(),
                &u.window,
                "volume-control"
            ));
            value["artist_more_rect"] = json!(named_test_bounds(
                &u.window.clone().upcast(),
                &u.window,
                "artist-all-tracks"
            ));
            value["subtitle_rect"] = json!(u.subtitle.compute_bounds(&u.window).map(|b| (
                b.x(),
                b.y(),
                b.width(),
                b.height()
            )));
            value["chrome"] = json!({"top":u.top_bar.compute_bounds(&u.window).map(|b|b.height()),"bottom":u.player_bar.compute_bounds(&u.window).map(|b|b.height()),"panel_button_active":u.panel_button.has_css_class("selected"),"panel_button_height":u.panel_button.height(),"panel_button_tip":u.panel_button.tooltip_text().map(|s|s.to_string()),"sidebar_preferred":u.sidebar_width.get(),"right_preferred":u.right_width.get(),"panel_opacity":u.panel_stack.opacity()});
            value["screenshot"] = capture;
            value["queue_rows"] =
                json!(queue_positions(&u.queue_panel.clone().upcast(), &u.window));
            if u.queue_is_visible() {
                u.queue_display_test_state(&mut value);
                if let Some(clear) = settings::test_widget("queue-clear").filter(|w| w.is_mapped()) {
                    value["queue_clear_rect"] = json!(clear.compute_bounds(&u.window)
                        .map(|b| (b.x(), b.y(), b.width(), b.height())));
                }
                value["queue_grouped"] = json!(u.queue_panel.has_css_class("grouped-queue"));
            }
            let _ = reply.send(value);
        }
    });
}

fn glyph(name: &str) -> &'static str {
    match name {
        "media-playback-start-symbolic" => "\u{e037}",
        "media-playback-pause-symbolic" => "\u{e034}",
        "media-skip-backward-symbolic" => "\u{e045}",
        "media-skip-forward-symbolic" => "\u{e044}",
        "go-home-symbolic" => "\u{e88a}",
        "system-search-symbolic" => "\u{e8b6}",
        "go-up-symbolic" => "\u{e5d8}",
        "go-down-symbolic" => "\u{e5db}",
        "go-previous-symbolic" => "\u{e5c4}",
        "go-next-symbolic" => "\u{e5c8}",
        "media-playlist-shuffle-symbolic" => "\u{e043}",
        "media-playlist-repeat-symbolic" => "\u{e040}",
        "repeat-one" => "\u{e041}",
        "view-more-symbolic" => "\u{e5d3}",
        "view-list-symbolic" => "\u{e03d}",
        "document-open-recent-symbolic" => "\u{e889}",
        "folder-music-symbolic" => "\u{e030}",
        "media-optical-symbolic" => "\u{e019}",
        "avatar-default-symbolic" => "\u{e7fd}",
        "emblem-favorite-symbolic" => "\u{e87d}",
        "list-add-symbolic" => "\u{e145}",
        "folder-download-symbolic" => "\u{f090}",
        "emblem-system-symbolic" => "\u{e8b8}",
        "preferences-system-symbolic" => "\u{e429}",
        "document-edit-symbolic" => "\u{e3c9}",
        "window-close-symbolic" => "\u{e5cd}",
        "view-refresh-symbolic" => "\u{e5d5}",
        "view-reveal-symbolic" => "\u{e8f4}",
        "left-panel-symbolic" => "\u{f716}",
        "right-panel-symbolic" => "\u{f704}",
        "object-rotate-left-symbolic" => "\u{e419}",
        "object-rotate-right-symbolic" => "\u{e41a}",
        "zoom-out-symbolic" => "\u{e900}",
        "zoom-in-symbolic" => "\u{e8ff}",
        "zoom-fit-best-symbolic" => "\u{e56b}",
        "view-fullscreen-symbolic" => "\u{e5d0}",
        "window-new-symbolic" => "\u{e89e}",
        "audio-wave-symbolic" => "\u{e1b8}",
        "object-select-symbolic" => "\u{e5ca}",
        "folder-symbolic" => "\u{e2c7}",
        "document-open-symbolic" => "\u{e2c8}",
        "go-jump-symbolic" => "\u{e5c8}",
        "lyrics-follow-symbolic" => "\u{e55c}",
        "view-restore-symbolic" => "\u{e5d1}",
        "preferences-desktop-locale-symbolic" => "\u{e894}",
        "audio-volume-high-symbolic" => "\u{e050}",
        "audio-volume-muted-symbolic" => "\u{e04f}",
        "text-x-generic-symbolic" => "\u{e01c}",
        "document-import-symbolic" => "\u{e2c6}",
        _ => "\u{e405}",
    }
}
fn symbol(name: &str) -> gtk::Label {
    let l = label(glyph(name), "md-icon");
    style_symbol(&l, name);
    l.set_size_request(24, 24);
    l.set_xalign(0.5);
    l.set_yalign(0.5);
    l.set_halign(gtk::Align::Center);
    l.set_valign(gtk::Align::Center);
    l
}
fn icon_widget(name: &str) -> gtk::Widget {
    if name == "lyrics-text-symbolic" {
        return material::lyrics_icon().upcast();
    }
    symbol(name).upcast()
}

fn style_symbol(label: &gtk::Label, name: &str) {
    if matches!(name, "media-playback-start-symbolic" | "media-playback-pause-symbolic") {
        let attributes = gtk::pango::AttrList::new();
        let mut font = gtk::pango::FontDescription::new();
        font.set_variations(Some("FILL=1"));
        attributes.insert(gtk::pango::AttrFontDesc::new(&font));
        label.set_attributes(Some(&attributes));
    } else {
        label.set_attributes(None);
    }
}

fn set_md_icon(b: &gtk::Button, name: &str) {
    if name != "lyrics-text-symbolic"
        && let Some(label) = b.child().and_downcast::<gtk::Label>()
    {
        if label.text().as_str() != glyph(name) {
            label.set_text(glyph(name));
            style_symbol(&label, name);
        }
    } else {
        b.set_child(Some(&icon_widget(name)));
    }
}
fn read_pref(key: &str) -> Value {
    crate::config::preference(key)
}

fn complete_album(api: &Api, local: Value) -> Value {
    let title = text(&local, "title");
    let artist = text(&local, "artist");
    if title.trim().is_empty() || artist.trim().is_empty() {
        return local;
    }
    for query in [format!("{artist} {title}"), title.clone()] {
        if let Ok(search) = api.query_with_timeout(
            "/api/search", &[("q", query.as_str())], Duration::from_secs(5),
        ) {
            if let Some(albums) = search["albums"].as_array() {
                for album in albums
                    .iter()
                    .filter(|a| artist::same_release(&local, a))
                    .take(4)
                {
                    let reference = text(album, "ref");
                    if reference.is_empty() {
                        continue;
                    }
                    if let Ok(full) = api.get_with_timeout(&format!("/api/catalog/album/{reference}"), Duration::from_secs(4)) {
                        if artist::same_release(&local, &full)
                            && full["tracks"].as_array().is_some_and(|v| !v.is_empty())
                        {
                            return full;
                        }
                    }
                }
            }
        }
    }
    local
}

fn cover_frame(picture: &gtk::Picture, size: i32) -> gtk::Overlay {
    let frame = gtk::Overlay::new();
    frame.set_hexpand(false);
    frame.set_valign(gtk::Align::Center);
    frame.add_css_class("cover-frame");
    let fallback = symbol("folder-music-symbolic");
    fallback.set_size_request(size, size);
    frame.set_child(Some(&fallback));
    frame.add_overlay(picture);
    frame.set_measure_overlay(picture, false);
    frame.set_overflow(gtk::Overflow::Hidden);
    frame
}
fn cover_placeholder(picture: &gtk::Picture, favorites: bool) {
    if let Some(frame) = picture.parent().and_downcast::<gtk::Overlay>()
        && let Some(icon) = frame.child().and_downcast::<gtk::Label>()
    {
        icon.set_text(glyph(if favorites {
            "emblem-favorite-symbolic"
        } else {
            "folder-music-symbolic"
        }));
        if favorites {
            frame.add_css_class("favorites-cover");
        } else {
            frame.remove_css_class("favorites-cover");
        }
    }
}

fn set_like_icon(button: &gtk::Button, liked: bool) {
    set_md_icon(button, "emblem-favorite-symbolic");
    if let Some(label) = button.child().and_downcast::<gtk::Label>() {
        let attrs = gtk::pango::AttrList::new();
        let mut font = gtk::pango::FontDescription::from_string("Material Symbols Rounded");
        font.set_variations(Some(if liked { "FILL=1" } else { "FILL=0" }));
        attrs.insert(gtk::pango::AttrFontDesc::new(&font));
        label.set_attributes(Some(&attrs));
    }
    if liked {
        button.add_css_class("liked")
    } else {
        button.remove_css_class("liked")
    }
}

fn queue_positions(widget: &gtk::Widget, window: &gtk::ApplicationWindow) -> Vec<Value> {
    let mut rows = vec![];
    if let Some(index) = widget
        .widget_name()
        .strip_prefix("queue-row-")
        .and_then(|s| s.parse::<u64>().ok())
    {
        if let Some(b) = widget.compute_bounds(window) {
            if b.y() > 0. && b.y() < window.height() as f32 {
                let texts = child(widget, 1);
                let title = child(&texts, 0);
                let artist = child(&texts, 1);
                let ellipsized = |widget: &gtk::Widget| widget.downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.layout().is_ellipsized());
                let heading = widget.parent().and_then(|group| group.first_child())
                    .filter(|heading| heading.is_visible())
                    .and_then(|heading| heading.first_child().and_downcast::<gtk::Label>())
                    .map(|label| label.text().to_string());
                rows.push(json!({"index":index,"x":b.x(),"y":b.y(),"width":b.width(),"height":b.height(),
                    "section":heading,"title_link":title.has_css_class("media-link"),"artist_link":artist.has_css_class("media-link"),
                    "has_album":artist.next_sibling().is_some(), "title_ellipsized":ellipsized(&title),
                    "artist_ellipsized":ellipsized(&artist)}));
            }
        }
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        rows.extend(queue_positions(&c, window));
        child = c.next_sibling();
    }
    rows
}

// Snapshot this owned test widget, never the compositor or another application's pixels.
fn capture_test_window(window: &gtk::ApplicationWindow, name: &str) -> Result<String, String> {
    use gtk::gsk::prelude::*;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("Invalid screenshot name".into());
    }
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
    let node = snapshot.to_node().ok_or_else(|| {
        window.queue_draw();
        "Window has no rendered content"
    })?;
    let renderer = window.renderer().ok_or("Window has no renderer")?;
    let texture = renderer.render_texture(&node, None);
    let path = crate::config::test_root().join(format!("{name}.png"));
    texture.save_to_png(&path).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

fn test_track_title_layout(widget: &gtk::Widget) -> Vec<Value> {
    let mut result = Vec::new();
    if widget.has_css_class("track-title") {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            result.push(json!({"text":label.text().as_str(), "width":label.width(), "ellipsized":label.layout().is_ellipsized()}));
        }
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        result.extend(test_track_title_layout(&current));
        child = current.next_sibling();
    }
    result
}

fn label_text_bounds(label: &gtk::Label, window: &gtk::ApplicationWindow) -> Option<(f32, f32, f32, f32)> {
    let area = label.compute_bounds(window)?;
    let (x, y) = label.layout_offsets();
    let (width, height) = label.layout().pixel_size();
    Some((area.x() + x as f32, area.y() + y as f32, width as f32, height as f32))
}

fn named_test_bounds(
    widget: &gtk::Widget,
    window: &gtk::ApplicationWindow,
    name: &str,
) -> Option<(f32, f32, f32, f32)> {
    if widget.widget_name() == name && widget.is_mapped() {
        if widget.has_css_class("media-link") && let Some(label) = widget.downcast_ref::<gtk::Label>() {
            return label_text_bounds(label, window);
        }
        return widget
            .compute_bounds(window)
            .map(|b| (b.x(), b.y(), b.width(), b.height()));
    }
    let mut child = widget.first_child();
    while let Some(w) = child {
        if let Some(rect) = named_test_bounds(&w, window, name) {
            return Some(rect);
        }
        child = w.next_sibling();
    }
    None
}

fn count_css_class(widget: &gtk::Widget, class: &str) -> usize {
    let mut count = usize::from(widget.has_css_class(class));
    let mut child = widget.first_child();
    while let Some(w) = child {
        count += count_css_class(&w, class);
        child = w.next_sibling();
    }
    count
}

fn year_text(value: &Value) -> String {
    value["year"]
        .as_i64()
        .map(|n| n.to_string())
        .or_else(|| value["year"].as_str().map(String::from))
        .or_else(|| {
            value["release_date"]
                .as_str()
                .map(|s| s.split('-').next().unwrap_or("").to_string())
        })
        .unwrap_or_default()
}

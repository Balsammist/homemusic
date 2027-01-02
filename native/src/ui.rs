mod pages;
mod favorites;
mod covers;
mod lifetime;
mod player_bar;
mod navigation_controls;
mod now_panel;
mod test_control;
mod mixes;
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
    PersonalRefreshed,
    PersonalRenamed,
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
    source_request: crate::playback::SourceRequest,
    preview_transport_revision: Cell<u64>,
    source_upgrade: RefCell<Option<(u64, String)>>,
    page: Navigation<Value>,
    cache: RefCell<VecDeque<(String, Value)>>,
    stars: RefCell<HashSet<String>>,
    stars_loaded: Cell<bool>,
    favorites_snapshot: RefCell<Value>,
    favorite_pending: RefCell<HashSet<String>>,
    mixes: RefCell<crate::personal_mixes::Mixes>,
    personal_rename: gtk::Button,
    personal_refresh: gtk::Button,
    player: Player,
    queue: RefCell<Vec<Track>>,
    queue_prefetch: Arc<Mutex<queue::Prefetch>>,
    index: Cell<usize>,
    user_queue_end: Cell<usize>,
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
    theme: theme::Theme,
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
    create_window(app, present);
}

fn create_window(app: &gtk::Application, present: bool) -> Option<Rc<Ui>> {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_theme_name(Some("Adwaita"));
    }
    let theme = theme::install();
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
    let now_panel::NowPanel {
        panel,
        panel_revealer,
        right_width,
        right_handle,
        right_drag,
        panel_stack,
        panel_stage,
        panel_tabs,
        queue_panel,
        history_panel,
        now_title,
        now_artist,
        now_album,
        now_separator,
        now_picture,
        now_symbol,
        now_lyrics,
        now_artist_card,
        like_button,
        source_icon,
        source_label,
        source_downloading,
        source_button,
        about_track,
    } = now_panel::build(&body);
    let player_bar::PlayerBar {
        player_bar,
        mini_picture,
        mini_title,
        mini_artist,
        mini_album,
        mini_like,
        lyrics,
        previous,
        next,
        play_button,
        play_face,
        repeat_player,
        repeat_icon,
        shuffle_player,
        volume,
        seek,
        playback_timeline,
        position,
        duration,
    } = player_bar::build(&root);
    let player = match Player::new() {
        Ok(p) => p,
        Err(e) => {
            status.set_text(&e);
            window.present();
            return None;
        }
    };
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
        list,
        title,
        brand_mark,
        nav_buttons: navs,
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
        player_bar,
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
        source_request: Default::default(),
        preview_transport_revision: Cell::new(0),
        source_upgrade: RefCell::new(None),
        page: Navigation::default(),
        cache: RefCell::new(VecDeque::new()),
        stars: RefCell::new(HashSet::new()),
        stars_loaded: Cell::new(false),
        favorites_snapshot: RefCell::new(Value::Null),
        favorite_pending: RefCell::new(HashSet::new()),
        mixes: RefCell::default(),
        personal_rename,
        personal_refresh,
        player,
        queue: RefCell::new(vec![]),
        queue_prefetch: Default::default(),
        index: Cell::new(0),
        user_queue_end: Cell::new(0),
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
        theme,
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
    navigation_controls::bind(&ui, back, forward, home, create, downloads_jobs, preferences);
    now_panel::bind(&ui, source_button, about_track);
    player_bar::bind(&ui, &previous, &next, repeat_icon);
    cover_viewer::install(&ui);
    layout::install(&ui, &sidebar_handle, &sidebar_drag, true);
    layout::install(&ui, &right_handle, &right_drag, false);
    {
        let weak_u = Rc::downgrade(&ui);
        ui.more_button.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.load_more()
        });
    }
    {
        let weak_u = Rc::downgrade(&ui);
        album_article.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            if let Some((title, artist)) = u.album_info.borrow().clone() {
                details::show_album(&u.window, u.api.clone(), title, artist);
            }
        });
    }
    motion::apply(&ui.window.clone().upcast(), ui.motion_mode.get());
    {
        let weak_u = Rc::downgrade(&ui);
        playlist_manage.connect_clicked(move |b| {
            let Some(u) = weak_u.upgrade() else { return };
            let path = u.page.route().clone();
            if path.starts_with("/api/playlists/") {
                u.playlist_menu(path, u.title.text().to_string(), b.upcast_ref());
            }
        });
    }
    {
        let weak_u = Rc::downgrade(&ui);
        ui.artist_view
            .vadjustment()
            .connect_value_changed(move |_| {
                let Some(u) = weak_u.upgrade() else { return };
                u.flush_artist_covers()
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
        let weak_u = Rc::downgrade(&ui);
        filter.connect_selected_notify(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.search_kind.set_visible(u.search_scope.selected() == 0);
            let query = u.search.text().trim().to_string();
            if !query.is_empty() && u.page.route().starts_with("search") {
                u.navigate(&format!("search:{query}"), true);
            }
        });
    }
    {
        let weak_u = Rc::downgrade(&ui);
        sort.connect_selected_notify(move |s| {
            let Some(u) = weak_u.upgrade() else { return };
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
        let weak_u = Rc::downgrade(&ui);
        refresh.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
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
    ui.bind_mix_controls();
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
        let weak_u = Rc::downgrade(&ui);
        mix_button.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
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
        let weak_u = Rc::downgrade(&ui);
        queue_button.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.show_queue()
        });
    }
    {
        let weak_u = Rc::downgrade(&ui);
        shuffle.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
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
        let weak_u = Rc::downgrade(&ui);
        import_button.connect_clicked(move |_| {
            let Some(u) = weak_u.upgrade() else { return };
            u.import_dialog()
        });
    }
    {
        let weak_u = Rc::downgrade(&ui);
        ui.list.connect_activate(move |_, p| {
            let Some(u) = weak_u.upgrade() else { return };
            u.activate(p as usize)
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
        let weak_u = Rc::downgrade(&ui);
        search::bind_link(&ui.title, move || {
            let Some(u) = weak_u.upgrade() else { return };
            let album = u.album_info.borrow().clone();
            if let Some((title, artist)) = album {
                details::show_album(&u.window, u.api.clone(), title, artist);
            } else if u.page.route().contains("/artist") {
                details::show_artist(&u.window, u.api.clone(), u.title.text().to_string());
            }
        });
    }
    {
        let weak_u = Rc::downgrade(&ui);
        search::bind_link(&ui.subtitle, move || {
            let Some(u) = weak_u.upgrade() else { return };
            // Drop the RefCell guard before navigation resets album metadata.
            let artist = u.album_artist.borrow().clone();
            if let Some(track) = artist {
                u.capture_navigation_source(&u.subtitle);
                u.open_artist(&track);
            }
        });
    }

    lifetime::install(app, &ui, rx, &previous, &next, present);
    if ui.test && !cfg!(test) {
        test_control::install(&ui);
    }
    ui.apply_appearance();
    ui.apply_volume_limit();
    if present {
        ui.window.present();
    }
    ui.connect_backend();
    Some(ui)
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
            self.window.destroy();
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
    fn show_popular_tracks(&self, page: &Value) {
        let tracks = api::tracks(&page["top_tracks"]);
        let name = text(&page["artist"], "name");
        self.title.set_text(&format!("Популярные треки · {name}"));
        self.subtitle.set_text(&artist::count_label(tracks.len(), ["трек", "трека", "треков"]));
        self.more_button.set_visible(false);
        self.set_items(tracks.into_iter().map(Item::Track).collect());
        self.notice("", false);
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
            let group = crate::personal_mixes::group(&self.personal_mixes(), id).cloned();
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
            && self.source_request.paused().unwrap_or_else(|| self.player.flag("pause"));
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
        let generation = self.source_request.begin(position, paused);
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
            self.source_request.resolved(generation);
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
            self.source_request.resolved(generation);
            self.update_play_control();
            self.notice("Не удалось открыть аудиопоток. Нажмите Play, чтобы повторить", true);
        }
    }
    fn next(self: &Rc<Self>, finished: bool) {
        use crate::playback::{Next, QueueCursor};
        let wave = self.wave.borrow().clone();
        let cursor = QueueCursor {
            index: self.current.borrow().as_ref().map(|_| self.index.get()),
            len: self.queue.borrow().len(),
            repeat: self.repeat.get(),
            wave: wave.is_some(),
            pending: self.autoplay_pending.get(),
            autoplay: self.autoplay.get(),
        };
        let action = cursor.next(finished);
        if finished && cursor.index.is_some() && cursor.len != 0 && self.started.replace(false) {
            self.report("finish");
        }
        match action {
            Next::Stay => (),
            Next::Play(index) => self.play_index(index),
            Next::Advance(index) => self.advance_to(index, finished),
            Next::ContinueWave => {
                self.wave_waiting.set(true);
                if let Some(sid) = wave {
                    self.continue_session(&sid);
                }
            }
            Next::Wait => self.wave_waiting.set(true),
            Next::Autoplay => {
                self.wave_waiting.set(true);
                let seed = self.current.borrow().clone();
                self.wave_from(seed.as_ref(), true);
            }
            Next::Stop => {
                self.clear_queue_collection();
                self.player.command(&["stop"]);
                self.reset_timeline(self.timeline_duration(), 0.);
                self.playing.set(false);
                self.update_play_control();
            }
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
    fn toggle_play(self: &Rc<Self>) {
        self.consecutive_wave_failures.set(0);
        self.preview_transport_revision.set(self.preview_transport_revision.get().wrapping_add(1));
        if self.current.borrow().is_none() {
            if self.queue.borrow().is_empty() {
                self.play_personal_wave();
            } else {
                self.play_index(0);
            }
        } else if let Some(paused) = self.source_request.paused() {
            self.source_request.set_paused(!paused);
        } else if self.player.flag("idle-active") {
            let recent_start = self.pending_recent.borrow().as_ref()
                .is_some_and(|(playback, _)| playback == &*self.playback.borrow());
            self.open_queue_entry(self.index.get(), self.source_request.position(), false);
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
        use crate::playback::Restore;
        if !self.source_request.start_restore(paused) {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let generation = self.source_request.generation();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(ui) = weak.upgrade() else { return glib::ControlFlow::Break };
            if ui.source_request.generation() != generation {
                return glib::ControlFlow::Break;
            }
            let idle = ui.player.flag("idle-active");
            let (position, paused) = match ui.source_request.restore(
                generation, idle, !idle && ui.player.prerolled(), Instant::now() >= deadline,
            ) {
                Restore::Ignore => return glib::ControlFlow::Break,
                Restore::Wait => return glib::ControlFlow::Continue,
                Restore::Idle => {
                    ui.update_play_control();
                    return glib::ControlFlow::Break;
                }
                Restore::Timeout => {
                    ui.player.command(&["stop"]);
                    ui.notice("Источник не ответил вовремя. Нажмите Play, чтобы повторить", true);
                    ui.update_play_control();
                    return glib::ControlFlow::Break;
                }
                Restore::Seek { position, paused } => (position, paused),
            };
            ui.update_timeline_duration(ui.player.number("duration"));
            if ui.seek_to(position) {
                if !paused {
                    ui.player.set("pause", "no");
                }
            } else {
                ui.source_request.clear_position();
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
        let requested_play = wave_pending || self.source_request.paused().map_or_else(
            || !self.player.flag("idle-active") && !self.player.flag("pause"),
            |paused| !paused,
        );
        let waiting_for_source = self.source_request.paused().is_some() || wave_pending;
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
        self.poll_mixes();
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
                self.now_lyrics
                    .loaded(generation, found, self.player.position().unwrap_or(0.));
            }
            Event::Continuation(generation, session, result) => {
                self.receive_continuation(generation, session, result)
            }
            Event::CollectionCache(route, revision, result) => {
                self.receive_collection_cache(route, revision, result)
            }
            Event::EnrichedPage(generation, route, local, value) => {
                self.receive_enriched_page(generation, route, local, value)
            }
            Event::ArtistAlbumCounts(generation, counts) => {
                self.apply_artist_album_counts(generation, counts)
            }
            Event::HomeMix(revision, mix) => self.receive_home_mix(revision, mix),
            Event::TasteSuggestions(revision, query, result) => {
                self.taste_suggestions(revision, &query, result)
            }
            Event::TasteSaved(result) => self.taste_saved(result),
            Event::WaveNeedsArtists(generation) => self.receive_wave_needs_artists(generation),
            Event::Recent(result) => self.receive_recent(result),
            Event::PlaylistChanged(path, result, deleted) => {
                self.receive_playlist_changed(path, result, deleted)
            }
            Event::PersonalMixes(result) => self.receive_mixes(result),
            Event::PersonalRefreshed => self.receive_personal_refreshed(),
            Event::PersonalRenamed => self.reload_mixes(),
            Event::Sidebar(result) => self.receive_sidebar(result),
            Event::More(generation, result) => self.receive_more(generation, result),
            Event::Stars(result) => self.receive_stars(result),
            Event::Favorite(reference, liked, result) => {
                self.receive_favorite(reference, liked, result)
            }
            Event::Login(result) => self.connection_result(result),
            Event::Page(generation, kind, result) => self.receive_page(generation, kind, result),
            Event::CurrentDownload(reference, value) => {
                self.receive_current_download(reference, value)
            }
            Event::Resolved(generation, result) => self.receive_resolved(generation, result),
            Event::DownloadWarning(message) => self.download_notice(&message, true),
            Event::Notice(r, text) => match r {
                Ok(_) => self.notice(&text, false),
                Err(e) => self.notice(&e, true),
            },
            Event::ArtistMetadata(generation, result) => {
                self.receive_artist_metadata(generation, result)
            }
            Event::NowMetadata(generation, metadata) => {
                self.receive_now_metadata(generation, metadata)
            }
            Event::AlbumMetadata(generation, from_now, result) => {
                self.receive_album_metadata(generation, from_now, result)
            }
            Event::Collection(generation, source, collection, result) => {
                self.receive_collection(generation, source, collection, result)
            }
            Event::Cover(url, result) => self.receive_cover(url, result),
            Event::Import(r) => self.receive_import(r),
        }
    }

    fn install_factory(self: &Rc<Self>) {
        let factory = gtk::SignalListItemFactory::new();
        let weak_u = Rc::downgrade(self);
        factory.connect_setup(move |_, obj| {
            let Some(u) = weak_u.upgrade() else { return };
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
            let weak_ui = Rc::downgrade(&u);
            gesture.connect_pressed(move |gesture, _, x, y| {
                let Some(ui) = weak_ui.upgrade() else { return };
                if let Some(item) = weak.upgrade() {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    ui.context_menu(&item, gesture.widget().as_ref().unwrap(), x, y);
                }
            });
            row.add_controller(gesture);
            let drag = gtk::DragSource::new();
            drag.set_actions(gdk::DragAction::MOVE);
            let weak = item.downgrade();
            let weak_source_ui = Rc::downgrade(&u);
            drag.connect_prepare(move |source, _, _| {
                let source_ui = weak_source_ui.upgrade()?;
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
            let weak_ui = Rc::downgrade(&u);
            drop.connect_drop(move |_, v, _, _| {
                let Some(ui) = weak_ui.upgrade() else { return false };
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
            let weak_ui = Rc::downgrade(&u);
            play.connect_clicked(move |_| {
                let Some(ui) = weak_ui.upgrade() else { return };
                if let Some(item) = weak.upgrade() {
                    ui.activate_or_toggle(item.position() as usize);
                }
            });
            let weak = item.downgrade();
            let weak_ui = Rc::downgrade(&u);
            like.connect_clicked(move |_| {
                let Some(ui) = weak_ui.upgrade() else { return };
                if let Some(item) = weak.upgrade() {
                    if let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() {
                        if let Item::Track(t) = &*obj.borrow::<Item>() {
                            ui.favorite(t, !t.liked);
                        }
                    }
                }
            });
        });
        let weak_u = Rc::downgrade(self);
        factory.connect_bind(move |_, obj| {
            let Some(u) = weak_u.upgrade() else { return };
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
        let weak_u = Rc::downgrade(self);
        factory.connect_unbind(move |_, obj| {
            let Some(u) = weak_u.upgrade() else { return };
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
        let weak_u = Rc::downgrade(self);
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |result| {
            let Some(u) = weak_u.upgrade() else { return };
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
        let weak_u = Rc::downgrade(self);
        let d = dialog.clone();
        start.connect_clicked(move|_| {
                let Some(u) = weak_u.upgrade() else { return };let api=u.api.clone();let tx=u.tx.clone();let id=v["id"].as_u64().unwrap_or(0);let ids:Vec<_>=collections.iter().filter_map(|c|c["id"].as_u64()).collect();u.net.run(move||{let r=api.post(&format!("/api/imports/{id}/start"),json!({"collection_ids":ids,"mode":"economy","download_albums":false,"keep_token":false}));let _=tx.send_blocking(Event::Notice(r,"Перенос запущен. Ваши лайки и плейлисты появятся после сопоставления треков.".into()));});d.close();});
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

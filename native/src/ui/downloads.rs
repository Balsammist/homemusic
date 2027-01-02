use super::*;

pub(super) fn tracks(value: &Value) -> Vec<Track> {
    let mut seen = HashSet::new();
    value.as_array().into_iter().flatten()
        .filter(|item| item["status"] == "done")
        .filter_map(|item| {
            let id = item["nd_song_id"].as_str().filter(|id| !id.is_empty())?;
            if !seen.insert(id) {
                return None;
            }
            let local = format!("nd:{id}");
            Some(Track {
                reference: item["track_ref"].as_str().filter(|reference| !reference.is_empty())
                    .map(str::to_owned).unwrap_or_else(|| local.clone()),
                playback_ref: Some(local),
                title: text(item, "title"),
                artist: text(item, "artist"),
                album_title: item["album"].as_str().map(str::to_owned),
                nd_song_id: Some(id.into()),
                owned: true,
                ..Track::default()
            })
        }).collect()
}

fn rows(value: &Value, collapsed: &HashSet<u64>) -> Vec<Item> {
    let visible = value.as_array().into_iter().flatten().filter(|item| item["star"] != true);
    let mut batches = HashMap::<u64, Vec<&Value>>::new();
    for item in visible.clone() {
        if let Some(batch) = item["batch_id"].as_u64() {
            batches.entry(batch).or_default().push(item);
        }
    }
    let track_row = |item: &Value, prefix: &str| {
        let id = item["id"].as_u64()?;
        Some(Item::Card {
            title: text(item, "title"),
            sub: [text(item, "artist"), description(item)].join(" · "),
            path: format!("{prefix}:{id}"),
            cover: String::new(),
        })
    };
    let mut rows = Vec::new();
    for item in visible {
        let batch = item["batch_id"].as_u64().unwrap_or_default();
        if let Some(members) = batches.remove(&batch) {
            if members.len() == 1 {
                rows.extend(track_row(item, "download"));
                continue;
            }
            let done = members.iter().filter(|item| item["status"] == "done").count();
            let working = members.iter().filter(|item| active(item)).count();
            let attention = members.iter().filter(|item| failed(item)).count();
            let fraction = members.iter().map(|item| item["progress"].as_f64().unwrap_or_default())
                .sum::<f64>() / members.len() as f64;
            let name = item["album"].as_str().unwrap_or("Группа загрузок");
            rows.push(Item::Card {
                title: name.into(),
                sub: format!("Готово {done}/{} · {:.0} % · в работе {working} · сбои {attention}",
                             members.len(), 100. * fraction),
                path: format!("download-batch:{batch}"),
                cover: String::new(),
            });
            if !collapsed.contains(&batch) {
                rows.extend(members.into_iter().rev().filter_map(|row| track_row(row, "download-track")));
            }
        } else if batch == 0 {
            rows.extend(track_row(item, "download"));
        }
    }
    rows
}

pub(super) fn active(item: &Value) -> bool {
    matches!(item["status"].as_str(), Some("queued" | "searching" | "downloading" | "tagging" | "importing"))
}

pub(super) fn description(item: &Value) -> String {
    let status = match item["status"].as_str() {
        Some("queued") => "В очереди",
        Some("searching") => "Поиск источника",
        Some("downloading") => "Скачивание",
        Some("tagging") => "Добавление метаданных",
        Some("importing") => "Добавление в библиотеку",
        Some("done") => "Готово",
        Some("failed") => "Ошибка",
        Some("needs_review") => "Нужен другой источник",
        Some("cancelled") => "Отменено",
        _ => "Статус неизвестен",
    };
    if let Some(error) = item["error"].as_str().filter(|error| !error.is_empty()) {
        format!("{status} · {error}")
    } else if item["status"] == "downloading" {
        let progress = item["progress"].as_f64().unwrap_or(0.).clamp(0., 1.);
        format!("{status} · {:.0} %", progress * 100.)
    } else {
        status.into()
    }
}

fn failed(item: &Value) -> bool {
    item["can_retry"] != false && matches!(item["status"].as_str(), Some("failed" | "needs_review"))
}

#[derive(Clone)]
struct SourceChoices {
    widget: gtk::DropDown,
    labels: gtk::StringList,
    ids: Rc<RefCell<Vec<String>>>,
}

impl SourceChoices {
    fn new(name: &str, id: &str, caption: &str) -> Self {
        let labels = gtk::StringList::new(&[caption]);
        let widget = gtk::DropDown::new(Some(labels.clone()), gtk::Expression::NONE);
        widget.set_widget_name(name);
        Self { widget, labels, ids: Rc::new(RefCell::new(vec![id.into()])) }
    }

    fn append(&self, id: &str, caption: &str) {
        self.ids.borrow_mut().push(id.into());
        self.labels.append(caption);
    }

    fn selected(&self) -> Option<String> {
        self.ids.borrow().get(self.widget.selected() as usize).cloned()
    }
}

fn download_header(dialog: &Rc<viewer::Reader>) -> (gtk::Box, gtk::Button) {
    let root = vbox(0);
    root.add_css_class("download-shell");
    let header = hbox(8);
    header.add_css_class("download-heading");
    let title = label("Скачивание", "download-heading-title");
    title.set_hexpand(true);
    header.append(&title);
    let close = dialog.controls(&header);
    close.set_label("Закрыть");
    close.add_css_class("download-close");
    root.append(&header);
    (root, close)
}

fn download_scroll(body: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder().child(body).vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never).build()
}

fn download_target(ui: &Rc<Ui>, title: &str, subtitle: &str, cover: &str) -> gtk::Box {
    let row = hbox(13);
    row.add_css_class("download-target");
    let picture = gtk::Picture::new();
    picture.set_content_fit(gtk::ContentFit::Cover);
    let frame = cover_frame(&picture, 52);
    frame.add_css_class("download-art");
    row.append(&frame);
    ui.load_cover(cover, &picture);
    let metadata = vbox(1);
    metadata.set_valign(gtk::Align::Center);
    metadata.set_hexpand(true);
    let title = label(title, "download-target-title");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    metadata.append(&title);
    if !subtitle.is_empty() {
        let subtitle = label(subtitle, "muted download-caption");
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        metadata.append(&subtitle);
    }
    row.append(&metadata);
    row
}

fn download_sources_title(title: &str) -> gtk::Label {
    let title = label(title, "download-section-title");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title
}

fn download_scope(name: &str, active: bool) -> gtk::Button {
    let chip = button(name, None, "download-chip");
    if active {
        chip.add_css_class("selected");
        chip.set_can_focus(false);
        chip.set_can_target(false);
        chip.update_property(&[gtk::accessible::Property::Description("Текущая область скачивания")]);
    }
    chip
}

fn download_candidate(
    title: &str, subtitle: &str, choice: Option<&gtk::CheckButton>, action: Option<&gtk::Button>,
) -> gtk::Box {
    let row = hbox(10);
    row.add_css_class("download-candidate");
    let metadata = vbox(3);
    metadata.append(&download_sources_title(title));
    let caption = label(subtitle, "download-caption muted");
    caption.set_wrap(true);
    metadata.append(&caption);
    if let Some(choice) = choice {
        choice.set_child(Some(&metadata));
        choice.set_hexpand(true);
        row.append(choice);
        let update_style = |row: &gtk::Box, active| {
            if active { row.add_css_class("selected"); }
            else { row.remove_css_class("selected"); }
        };
        update_style(&row, choice.is_active());
        let weak = row.downgrade();
        choice.connect_toggled(move |check| {
            if let Some(row) = weak.upgrade() { update_style(&row, check.is_active()); }
        });
    } else {
        metadata.set_hexpand(true);
        row.append(&metadata);
    }
    if let Some(action) = action {
        action.set_valign(gtk::Align::Center);
        row.append(action);
    }
    row
}

fn set_download_summary(summary: &gtk::Label, count: usize, total: usize) {
    let selection = if count == 1 && total == 1 { "1 трек".to_owned() }
        else { format!("Выбрано треков: {count} из {total}") };
    summary.set_text(&selection);
}

#[derive(Clone)]
struct ScopeNavigation {
    reader: std::rc::Weak<viewer::Reader>,
    pages: glib::WeakRef<gtk::Stack>,
    track: Option<Track>,
    album: Option<(String, String)>,
    artist: Option<(String, String)>,
    revision: Rc<Cell<u64>>,
}

impl ScopeNavigation {
    fn new(reader: &Rc<viewer::Reader>, pages: &gtk::Stack, track: &Track, single: bool) -> Self {
        let album = track.nd_album_id.as_deref().filter(|id| !id.is_empty())
            .map(|id| format!("/api/nd/albums/{id}"))
            .or_else(|| track.album_ref.as_deref().filter(|id| !id.is_empty()).map(|id| {
                id.strip_prefix("nd:").map_or_else(|| format!("/api/catalog/album/{id}"),
                    |id| format!("/api/nd/albums/{id}"))
            })).map(|path| (track.album_title.clone().unwrap_or_else(|| "Альбом".into()), path));
        let artist = track.artist_ref.as_deref().filter(|id| !id.is_empty())
            .map(|id| id.strip_prefix("nd:").map_or_else(|| format!("/api/catalog/artist/{id}"),
                |id| format!("/api/nd/artists/{id}")))
            .or_else(|| track.nd_artist_id.as_deref().filter(|id| !id.is_empty())
                .map(|id| format!("/api/nd/artists/{id}")))
            .map(|path| (track.artist.clone(), path));
        Self { reader: Rc::downgrade(reader), pages: pages.downgrade(), track: single.then(|| track.clone()),
            album, artist, revision: Rc::default() }
    }

    fn controls(&self, ui: &Rc<Ui>, current: &str, artist_return: bool) -> gtk::Box {
        let row = hbox(6);
        for (page, title, enabled) in [
            ("track", "Трек", self.track.is_some()),
            ("album", "Альбом", self.album.is_some()),
            ("artist", "Релизы артиста", self.artist.is_some()),
        ] {
            if artist_return && page == "artist" { continue; }
            let chip = download_scope(title, current == page);
            if current != page {
                chip.set_sensitive(enabled);
                if enabled {
                    let (navigation, ui) = (self.clone(), Rc::downgrade(ui));
                    chip.connect_clicked(move |_| {
                        if let Some(ui) = ui.upgrade() { navigation.show(&ui, page); }
                    });
                }
            }
            row.append(&chip);
        }
        row
    }

    fn show(&self, ui: &Rc<Ui>, name: &'static str) {
        let Some(pages) = self.pages.upgrade() else { return };
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        if pages.child_by_name(name).is_some() {
            pages.set_visible_child_name(name);
            return;
        }
        let target = match name { "album" => self.album.as_ref(), "artist" => self.artist.as_ref(), _ => None };
        let Some((title, path)) = target.cloned() else { return };
        let api = ui.api.clone();
        let (send, receive) = async_channel::bounded(1);
        if !details::reader_workers().run(move || {
            let _ = send.send_blocking(api.get_with_timeout(&path, Duration::from_secs(12)));
        }) {
            ui.notice("Получение списка занято.", true);
            return;
        }
        ui.notice("Загружаем список…", false);
        let (navigation, ui) = (self.clone(), Rc::downgrade(ui));
        glib::spawn_future_local(async move {
            let result = receive.recv().await;
            let (Some(ui), Some(pages), Some(_)) = (ui.upgrade(), navigation.pages.upgrade(), navigation.reader.upgrade()) else { return };
            if navigation.revision.get() != revision || !pages.is_mapped() { return; }
            let Ok(Ok(value)) = result else {
                ui.notice("Не удалось открыть список.", true);
                return;
            };
            if name == "album" {
                let name = value["title"].as_str().filter(|name| !name.is_empty()).unwrap_or(&title);
                ui.confirm_downloads(name, api::tracks(&value["tracks"]), None, "Альбом", DownloadView::Scope(navigation));
            } else {
                let albums = ["albums", "singles"].into_iter().flat_map(|key| value[key].as_array().into_iter().flatten())
                    .filter_map(|album| {
                        let path = if let Some(id) = album["ref"].as_str() { format!("/api/catalog/album/{id}") }
                            else { format!("/api/nd/albums/{}", album["id"].as_str()?) };
                        Some((text(album, "title"), path))
                    }).collect::<Vec<_>>();
                if albums.is_empty() {
                    ui.notice("У исполнителя нет доступных релизов.", true);
                } else {
                    ui.select_releases_in(&title, albums, Some(navigation));
                }
            }
        });
    }
}

#[derive(Clone)]
struct ReleaseFlow {
    reader: std::rc::Weak<viewer::Reader>,
    stack: glib::WeakRef<gtk::Stack>,
    selected: Rc<RefCell<Vec<String>>>,
    revision: Rc<Cell<u64>>,
    navigation: Option<ScopeNavigation>,
}

enum DownloadView {
    New(Rc<viewer::Reader>),
    Release(ReleaseFlow),
    Scope(ScopeNavigation),
}

struct DownloadPreview {
    player: Player,
    button: glib::WeakRef<gtk::Button>,
    playback: String,
    transport: u64,
    resume: Option<(String, Option<f64>, u64)>,
}

struct PreviewState {
    revision: Cell<u64>,
    active: RefCell<Option<DownloadPreview>>,
}

impl PreviewState {
    fn stop(&self, ui: Option<&Rc<Ui>>) -> u64 {
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        if let Some(preview) = self.active.take() {
            drop(preview.player);
            if let Some(button) = preview.button.upgrade() {
                button.set_label("Прослушать");
                button.remove_css_class("download-listening");
            }
            if let (Some(ui), Some((playback, position, transport))) = (ui, preview.resume)
                && *ui.playback.borrow() == playback
                && ui.preview_transport_revision.get() == transport
                && ui.player.flag("pause")
                && !ui.player.flag("idle-active")
                && position.zip(ui.player.position()).is_none_or(|(a, b)| (a - b).abs() < 0.3)
            {
                ui.player.set("pause", "no");
                ui.update_play_control();
                ui.show_timeline();
            }
        }
        revision
    }
}

impl Ui {
    pub(super) fn filtered_download_rows(&self) -> Vec<Item> {
        rows(&self.download_snapshot.borrow(), &self.download_collapsed.borrow())
    }

    pub(super) fn update_download_summary(&self) {
        let data = self.download_snapshot.borrow();
        let visible = data.as_array().into_iter().flatten().filter(|item| item["star"] != true);
        let active = visible.clone().filter(|item| active(item)).count();
        self.subtitle.set_text(&format!("В работе: {active} · задач: {}", visible.count()));
    }

    pub(super) fn refresh_download_rows(&self) {
        self.update_download_summary();
        let items = self.filtered_download_rows();
        if *self.source_items.borrow() != items {
            self.set_items(items);
        }
    }

    pub(super) fn watch_downloads(self: &Rc<Self>) {
        let generation = self.download_watch.get().wrapping_add(1);
        self.download_watch.set(generation);
        let ui = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            loop {
                glib::timeout_future(Duration::from_secs(3)).await;
                let Some(u) = ui.upgrade() else { return };
                if u.download_watch.get() != generation || u.page.route().as_str() != "download_jobs" { return; }
                let api = u.api.clone();
                let (send, receive) = async_channel::bounded(1);
                if !u.net.run(move || {
                    let jobs = api.query_with_timeout("/api/downloads", &[("limit", "500")], Duration::from_secs(5));
                    let _ = send.send_blocking(jobs);
                }) { continue; }
                drop(u);
                let (Some(u), Ok(jobs)) = (ui.upgrade(), receive.recv().await) else { return };
                if u.download_watch.get() != generation || u.page.route().as_str() != "download_jobs" { return; }
                if let Ok(jobs) = jobs { u.download_snapshot.replace(jobs); }
                if !u.page.loading() { u.refresh_download_rows(); }
            }
        });
    }

    pub(super) fn batch_download_action(self: &Rc<Self>, batch: u64, action: &'static str) {
        let ids = self.download_snapshot.borrow().as_array().into_iter().flatten()
            .filter(|item| item["batch_id"].as_u64() == Some(batch))
            .filter(|item| if action == "retry" { failed(item) } else {
                matches!(item["status"].as_str(), Some("queued" | "searching" | "downloading"))
            })
            .filter_map(|item| item["id"].as_u64()).collect::<Vec<_>>();
        let count = ids.len();
        if count == 0 { return; }
        let api = self.api.clone();
        let tx = self.tx.clone();
        if !self.net.run(move || {
            let mut ok = 0;
            let mut last = String::new();
            for id in ids {
                match api.post_with_status(&format!("/api/downloads/items/{id}/{action}"), json!({}), Duration::from_secs(8)) {
                    Ok(_) => ok += 1,
                    Err((_, message)) => last = message,
                }
            }
            let message = if action == "retry" { "Отправлено на повтор" } else { "Отменено" };
            let result = if last.is_empty() { Ok(Value::Null) } else { Err(format!("{message}: {ok} из {count} · {last}")) };
            let _ = tx.send_blocking(Event::Notice(result, format!("{message}: {ok}")));
        }) { self.notice("Очередь Hub занята.", true); }
    }

    pub(super) fn download_release(self: &Rc<Self>, title: &str, paths: Vec<String>) {
        let reader = viewer::Reader::new(&self.window, "Скачивание", (880, 744));
        self.download_release_with(title, paths, DownloadView::New(reader));
    }

    fn download_release_with(self: &Rc<Self>, title: &str, paths: Vec<String>, view: DownloadView) {
        let selection = if let DownloadView::Release(flow) = &view {
            let revision = flow.revision.get().wrapping_add(1);
            flow.revision.set(revision);
            Some((flow.clone(), revision))
        } else { None };
        if let Some((flow, _)) = &selection
            && *flow.selected.borrow() == paths
            && let Some(stack) = flow.stack.upgrade()
            && stack.child_by_name("options").is_some()
        {
            stack.set_visible_child_name("options");
            return;
        }
        let completed_paths = selection.as_ref().map(|_| paths.clone());
        let release_count = paths.len();
        let api = self.api.clone();
        let name = title.to_owned();
        let u = Rc::downgrade(self);
        let (send, receive) = async_channel::bounded(1);
        if !details::reader_workers().run(move || {
            let mut tracks = Vec::new();
            let mut unavailable = 0;
            let mut last_error = None;
            for path in paths {
                if send.is_closed() { return; }
                match api.get_with_timeout(&path, Duration::from_secs(12)) {
                    Ok(value) => {
                        let album = api::tracks(&value["tracks"]);
                        if album.is_empty() {
                            unavailable += 1;
                        } else {
                            tracks.extend(album);
                        }
                    }
                    Err(message) => {
                        unavailable += 1;
                        last_error = Some(message);
                    }
                }
            }
            let result = if tracks.is_empty() {
                Err(last_error.unwrap_or_else(|| "В выбранных релизах нет доступных треков.".into()))
            } else {
                Ok((tracks, (unavailable > 0).then(|| format!("Не удалось открыть релизов: {unavailable}."))))
            };
            let _ = send.send_blocking(result);
        }) {
            self.notice("Не удалось открыть список релиза.", true);
            return;
        }
        self.notice("Загружаем трек-лист…", false);
        glib::spawn_future_local(async move {
            let (Some(u), Ok(result)) = (u.upgrade(), receive.recv().await) else { return };
            let flow = match selection {
                Some((flow, revision)) if flow.revision.get() == revision && flow.stack.upgrade().is_some_and(|s| s.is_mapped()) => Some(flow),
                Some(_) => return,
                None => None,
            };
            match result {
                Ok((tracks, warning)) => {
                    if let (Some(flow), Some(paths)) = (&flow, completed_paths) { flow.selected.replace(paths); }
                    u.confirm_downloads(&name, tracks, warning.as_deref(),
                        if flow.is_some() { "Релизы артиста" } else if release_count == 1 { "Альбом" } else { "Релизы" },
                        view);
                }
                Err(message) => u.notice(&message, true),
            }
        });
    }

    pub(super) fn select_releases(self: &Rc<Self>, title: &str, albums: Vec<(String, String)>) {
        self.select_releases_in(title, albums, None);
    }

    fn select_releases_in(self: &Rc<Self>, title: &str, albums: Vec<(String, String)>, navigation: Option<ScopeNavigation>) {
        let dialog = if let Some(navigation) = &navigation {
            let Some(reader) = navigation.reader.upgrade() else { return };
            reader
        } else {
            viewer::Reader::new(&self.window, "Скачивание", (880, 744))
        };
        let stack = gtk::Stack::new();
        stack.set_vhomogeneous(false);
        stack.set_vexpand(true);
        let content = vbox(0);
        let header = vbox(16);
        header.add_css_class("download-scope-header");
        header.append(&download_target(self, title, "Выберите релизы", ""));
        if let Some(navigation) = &navigation {
            header.append(&navigation.controls(self, "artist", false));
        } else {
            let chip = download_scope("Релизы артиста", true);
            chip.set_halign(gtk::Align::Start);
            header.append(&chip);
        }
        content.append(&header);
        let body = vbox(10);
        body.add_css_class("download-body");
        body.append(&download_sources_title("Релизы артиста"));
        let list = vbox(0);
        let mut releases = Vec::new();
        for (name, path) in albums {
            let choice = gtk::CheckButton::with_label(&name);
            choice.add_css_class("download-track-check");
            choice.set_active(true);
            list.append(&choice);
            releases.push((choice, path));
        }
        body.append(&download_scroll(&list));
        content.append(&body);
        let bottom = hbox(12);
        bottom.add_css_class("download-footer");
        let summary = label(&format!("Выбрано релизов: {} из {}", releases.len(), releases.len()), "download-summary");
        summary.set_hexpand(true);
        bottom.append(&summary);
        let next = button("Выбрать источник", None, "primary download-action");
        next.set_widget_name("release-download-next");
        next.set_sensitive(!releases.is_empty());
        bottom.append(&next);
        content.append(&bottom);
        stack.add_named(&content, Some("releases"));
        if let Some(navigation) = &navigation {
            let Some(pages) = navigation.pages.upgrade() else { return };
            pages.add_named(&stack, Some("artist"));
            pages.set_visible_child_name("artist");
            next.grab_focus();
        } else {
            let (root, close) = download_header(&dialog);
            root.append(&stack);
            dialog.mount(&root, &close, || {});
        }
        let release_checks = releases.iter().map(|(choice, _)| choice.downgrade()).collect::<Vec<_>>();
        for (choice, _) in &releases {
            let (summary, next, checks) = (summary.downgrade(), next.downgrade(), release_checks.clone());
            choice.connect_toggled(move |_| {
                let count = checks.iter().filter_map(glib::WeakRef::upgrade).filter(|check| check.is_active()).count();
                if let Some(summary) = summary.upgrade() {
                    summary.set_text(&format!("Выбрано релизов: {count} из {}", checks.len()));
                }
                if let Some(next) = next.upgrade() { next.set_sensitive(count != 0); }
            });
        }
        let ui = Rc::downgrade(self);
        let flow = ReleaseFlow {
            reader: Rc::downgrade(&dialog), stack: stack.downgrade(),
            selected: Rc::default(), revision: Rc::default(), navigation,
        };
        let title = title.to_owned();
        next.connect_clicked(move |_| {
            let paths = releases.iter().filter(|(choice, _)| choice.is_active())
                .map(|(_, path)| path.clone()).collect::<Vec<_>>();
            if paths.is_empty() { return; }
            if let Some(u) = ui.upgrade() {
                u.download_release_with(&title, paths, DownloadView::Release(flow.clone()));
            }
        });
    }

    pub(super) fn download_selection(self: &Rc<Self>, title: &str, tracks: Vec<Track>) {
        let scope = if tracks.len() == 1 { "Трек" } else { "Альбом" };
        let reader = viewer::Reader::new(&self.window, "Скачивание", (880, 744));
        self.confirm_downloads(title, tracks, None, scope, DownloadView::New(reader));
    }

    fn confirm_downloads(
        self: &Rc<Self>, title: &str, tracks: Vec<Track>, warning: Option<&str>,
        scope: &str, view: DownloadView,
    ) {
        if tracks.is_empty() {
            self.notice("Нет треков для загрузки.", true);
            return;
        }
        let (dialog, flow, navigation) = match view {
            DownloadView::Release(flow) => {
                let Some(dialog) = flow.reader.upgrade() else { return };
                (dialog, Some(flow), None)
            }
            DownloadView::Scope(navigation) => {
                let Some(reader) = navigation.reader.upgrade() else { return };
                (reader, None, Some(navigation))
            }
            DownloadView::New(reader) => (reader, None, None),
        };
        let single = scope == "Трек";
        let target = &tracks[0];
        let scope_page = if flow.is_some() { "artist" } else if single { "track" } else { "album" };
        let mount = (flow.is_none() && navigation.is_none()).then(|| {
            let (root, _) = download_header(&dialog);
            let pages = gtk::Stack::new();
            pages.set_vhomogeneous(false);
            pages.set_vexpand(true);
            root.append(&pages);
            (root, pages)
        });
        let navigation = navigation
            .or_else(|| flow.as_ref().and_then(|flow| flow.navigation.clone()))
            .or_else(|| mount.as_ref().map(|(_, pages)| ScopeNavigation::new(&dialog, pages, target, single)));
        let details = if flow.is_some() { "Выбранные релизы".to_owned() } else { target.artist.clone() };
        let cover = if flow.is_some() { String::new() } else { target.cover() };
        let panel = vbox(0);
        let content = vbox(0);
        let header = vbox(16);
        header.add_css_class("download-scope-header");
        header.append(&download_target(self, title, &details, &cover));
        let scopes = navigation.as_ref().map_or_else(|| hbox(6), |navigation| navigation.controls(self, scope_page, flow.is_some()));
        if let Some(outer) = flow.as_ref().and_then(|flow| flow.stack.upgrade()) {
            let switch = download_scope("Релизы артиста", true);
            switch.set_can_focus(true);
            switch.set_can_target(true);
            switch.set_tooltip_text(Some("Вернуться к выбору релизов"));
            let weak = outer.downgrade();
            switch.connect_clicked(move |_| {
                if let Some(outer) = weak.upgrade() { outer.set_visible_child_name("releases"); }
            });
            scopes.append(&switch);
        } else if navigation.is_none() {
            scopes.append(&download_scope(scope, true));
        }
        header.append(&scopes);
        panel.append(&header);

        let body = vbox(10);
        body.add_css_class("download-body");
        let body_scroll = download_scroll(&body);
        content.append(&body_scroll);
        let track_list = vbox(0);
        track_list.add_css_class("download-track-list");
        if !single {
            body.append(&download_sources_title(if flow.is_some() { "Треки выбранных релизов" } else { "Треки альбома" }));
            let scroller = gtk::ScrolledWindow::builder().child(&track_list)
                .propagate_natural_height(true).max_content_height(156)
                .hscrollbar_policy(gtk::PolicyType::Never).build();
            body.append(&scroller);
        }
        body.append(&download_sources_title("Версия для скачивания"));
        let default_provider = SourceChoices::new("download-default-provider", "auto", "Автоматически");
        let providers_box = vbox(7);
        let provider_group = gtk::CheckButton::new();
        provider_group.set_active(true);
        if single {
            providers_box.append(&track_list);
        } else {
            providers_box.append(&download_candidate("Автоподбор", "Подбор по записи и доступным источникам", Some(&provider_group), None));
            let weak = default_provider.widget.downgrade();
            provider_group.connect_toggled(move |choice| {
                if choice.is_active() && let Some(dropdown) = weak.upgrade() { dropdown.set_selected(0); }
            });
        }
        body.append(&providers_box);
        let status = label(warning.unwrap_or_default(), "muted download-caption");
        status.set_wrap(true);
        status.set_widget_name("download-confirm-status");
        status.set_visible(!status.text().is_empty());
        status.connect_label_notify(|status| status.set_visible(!status.text().is_empty()));
        let preview = Rc::new(PreviewState { revision: Cell::new(0), active: RefCell::new(None) });
        let preview_strip = hbox(12);
        preview_strip.add_css_class("download-preview");
        let preview_info = vbox(5);
        preview_info.set_hexpand(true);
        preview_info.append(&download_sources_title("Предпрослушивание"));
        let preview_title = label("", "download-caption muted");
        preview_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        preview_info.append(&preview_title);
        let progress = gtk::ProgressBar::new();
        progress.set_hexpand(true);
        progress.update_property(&[gtk::accessible::Property::Label("Позиция предпрослушивания")]);
        let stop = button("Вернуться к треку", None, "tonal download-action");
        stop.set_valign(gtk::Align::Center);
        preview_info.append(&progress);
        preview_strip.append(&preview_info);
        preview_strip.append(&stop);
        preview_strip.set_visible(false);
        preview_strip.set_widget_name("download-preview-strip");
        {
            let (preview, ui, strip) = (preview.clone(), Rc::downgrade(self), preview_strip.downgrade());
            stop.connect_clicked(move |_| {
                preview.stop(ui.upgrade().as_ref());
                if let Some(strip) = strip.upgrade() { strip.set_visible(false); }
            });
        }
        content.connect_unmap({
            let (preview, ui, strip) = (preview.clone(), Rc::downgrade(self), preview_strip.downgrade());
            move |_| {
                preview.stop(ui.upgrade().as_ref());
                if let Some(strip) = strip.upgrade() { strip.set_visible(false); }
            }
        });
        let mut rows = Vec::new();
        for track in tracks {
            let entry_name = if single { "Источники трека" } else { &track.title };
            let entry = gtk::Expander::new(Some(entry_name));
            entry.set_widget_name(&format!("download-track-{}", track.reference));
            let inline = vbox(8);
            let choices = SourceChoices::new("download-track-source", "default", "Источник по умолчанию");
            inline.add_css_class("download-inline-sources");
            let source_controls = hbox(8);
            choices.widget.set_hexpand(true);
            source_controls.append(&choices.widget);
            let listen = button("Прослушать", None, "tonal download-action");
            listen.set_widget_name("download-track-preview");
            source_controls.append(&listen);
            inline.append(&source_controls);
            entry.set_child(Some(&inline));
            let row = hbox(8);
            row.add_css_class("download-track-check");
            let include = gtk::CheckButton::new();
            include.set_active(true);
            include.set_widget_name("download-include-track");
            include.update_property(&[gtk::accessible::Property::Label(&format!("Скачать «{}»", track.title))]);
            if !single { row.append(&include); }
            entry.set_hexpand(true);
            row.append(&entry);
            track_list.append(&row);

            let api = self.api.clone();
            let queue = preview.clone();
            let files = choices.clone();
            let preferred = default_provider.clone();
            let title_search = format!("{} - {}", track.artist, track.title);
            let preview_caption = format!("{} · {}", track.title, track.artist);
            let preview_title = preview_title.downgrade();
            let player_ui = Rc::downgrade(self);
            let track_ref = track.reference.clone();
            let status_display = status.downgrade();
            let strip = preview_strip.downgrade();
            let progress = progress.downgrade();
            let play = move |button: &gtk::Button, selected_file: Option<String>, candidate: Option<String>| {
                let stopping = queue.active.borrow().as_ref()
                    .and_then(|preview| preview.button.upgrade()).as_ref() == Some(button);
                let revision = queue.stop(player_ui.upgrade().as_ref());
                if let Some(strip) = strip.upgrade() { strip.set_visible(false); }
                if stopping { return; }
                let mut reference = match selected_file {
                    Some(id) if id == "default" => None,
                    Some(id) => Some(id),
                    None => files.selected().filter(|id| id != "default"),
                };
                let provider = preferred.selected().filter(|id| id != "auto");
                let track_ref = track_ref.clone();
                let query = title_search.clone();
                let (send, receive) = async_channel::bounded(1);
                let worker_api = api.clone();
                if !details::reader_workers().run(move || {
                    let result = (|| {
                        if reference.is_none() && let Some(provider) = provider {
                            let result = worker_api.query_with_timeout("/api/search/providers",
                                &[("q", &query), ("picker", "true"), ("provider", &provider)], Duration::from_secs(8))?;
                            let key = result["candidates"][0]["provider_id"].as_str()
                                .ok_or("У выбранного источника нет фрагмента")?;
                            reference = Some(format!("file:{provider}:{key}"));
                        }
                        let reference = reference.unwrap_or(track_ref);
                        let selected = worker_api.query_with_timeout("/api/listen",
                            &[("ref", &reference), ("compare", "1")], Duration::from_secs(8));
                        // This is a deliberate click on the preview control. Never replace a specific file.
                        if selected.is_err() && reference.starts_with("dz:") {
                            worker_api.query_with_timeout("/api/listen",
                                &[("ref", &reference), ("preview", "1")], Duration::from_secs(8))
                        } else {
                            selected
                        }
                    })();
                    let _ = send.send_blocking(result);
                }) { return; }
                let button = button.downgrade();
                let (preview_title, preview_caption) = (preview_title.clone(), candidate.unwrap_or_else(|| preview_caption.clone()));
                let (status_display, api, queue, player_ui, strip, progress) = (
                    status_display.clone(), api.clone(), queue.clone(), player_ui.clone(), strip.clone(), progress.clone());
                glib::spawn_future_local(async move {
                    let result = receive.recv().await;
                    let (Some(button), Some(ui)) = (button.upgrade(), player_ui.upgrade()) else { return };
                    if !button.is_mapped() || queue.revision.get() != revision { return; }
                    let message = |text: &str| {
                        if let Some(status) = status_display.upgrade() { status.set_text(text); }
                    };
                    let Ok(Ok(value)) = result else {
                        message("У выбранного источника нет доступного фрагмента");
                        return;
                    };
                    let Some(path) = value["stream_url"].as_str().filter(|path| path.starts_with("/api/listen/stream?")) else {
                        message("У выбранного источника нет доступного фрагмента");
                        return;
                    };
                    let Ok(player) = Player::new() else { return };
                    player.set("volume", &ui.player.number("volume").to_string());
                    player.set("mute", if ui.player.flag("mute") { "yes" } else { "no" });
                    if !player.load(&format!("{}{path}&compare=1", api.base), &api.cookie(), true, 1) {
                        message("Источник не открылся для прослушивания");
                        return;
                    }
                    message("Открываем фрагмент…");
                    let mut staged = Some(player);
                    let deadline = Instant::now() + Duration::from_secs(10);
                    let mut start = None;
                    let button = button.downgrade();
                    glib::timeout_add_local(Duration::from_millis(80), move || {
                        let (Some(ui), Some(button)) = (player_ui.upgrade(), button.upgrade()) else {
                            queue.stop(None);
                            return glib::ControlFlow::Break;
                        };
                        if queue.revision.get() != revision || !button.is_mapped() {
                            return glib::ControlFlow::Break;
                        }
                        if let Some(player) = staged.as_ref() {
                            if !player.ready() {
                                if player.take_failure() || Instant::now() >= deadline {
                                    if let Some(status) = status_display.upgrade() {
                                        status.set_text("Фрагмент недоступен");
                                    }
                                    return glib::ControlFlow::Break;
                                }
                                return glib::ControlFlow::Continue;
                            }
                            let player = staged.take().unwrap();
                            let resume = (!ui.player.flag("pause") && !ui.player.flag("idle-active")).then(|| {
                                ui.player.set("pause", "yes");
                                ui.update_play_control();
                                (ui.playback.borrow().clone(), ui.player.position(), ui.preview_transport_revision.get())
                            });
                            player.set("pause", "no");
                            queue.active.replace(Some(DownloadPreview {
                                player, button: button.downgrade(), resume,
                                playback: ui.playback.borrow().clone(), transport: ui.preview_transport_revision.get(),
                            }));
                            button.set_label("Остановить");
                            button.add_css_class("download-listening");
                            if let Some(title) = preview_title.upgrade() { title.set_text(&preview_caption); }
                            if let Some(progress) = progress.upgrade() { progress.set_fraction(0.); }
                            if let Some(strip) = strip.upgrade() { strip.set_visible(true); }
                            if let Some(status) = status_display.upgrade() { status.set_text(""); }
                            start = Some(Instant::now());
                        }
                        let elapsed = start.unwrap().elapsed().as_secs_f64();
                        let ended = queue.active.borrow().as_ref().is_none_or(|preview| {
                            preview.player.take_end() || preview.player.take_failure()
                                || *ui.playback.borrow() != preview.playback
                                || ui.preview_transport_revision.get() != preview.transport
                        });
                        if ended || elapsed >= 20. {
                            queue.stop(Some(&ui));
                            if let Some(strip) = strip.upgrade() { strip.set_visible(false); }
                            return glib::ControlFlow::Break;
                        }
                        if let Some(progress) = progress.upgrade() { progress.set_fraction(elapsed / 20.); }
                        glib::ControlFlow::Continue
                    });
                });
            };
            let candidate_rows = vbox(7);
            let default_choice = gtk::CheckButton::new();
            if single {
                default_choice.set_active(true);
                let automatic = button("Прослушать", None, "tonal download-action");
                automatic.set_widget_name("download-track-preview");
                let play_default = play.clone();
                let default_widget = choices.widget.downgrade();
                automatic.connect_clicked(move |button| play_default(button, Some("default".into()), None));
                default_choice.connect_toggled(move |choice| {
                    if choice.is_active() && let Some(widget) = default_widget.upgrade() { widget.set_selected(0); }
                });
                candidate_rows.append(&download_candidate("Автоподбор", "Подбор по записи и доступным источникам",
                    Some(&default_choice), Some(&automatic)));
                track_list.remove(&row);
                track_list.append(&candidate_rows);
            } else {
                listen.connect_clicked({
                    let play = play.clone();
                    move |button| play(button, None, None)
                });
            }

            let api = self.api.clone();
            let files = choices.clone();
            let loaded = Cell::new(false);
            let query = format!("{} - {}", track.artist, track.title);
            let load_sources = move || {
                if loaded.replace(true) { return; }
                let api = api.clone();
                let query = query.clone();
                let files = files.clone();
                let (candidate_rows, default_choice, play) = (candidate_rows.downgrade(), default_choice.downgrade(), play.clone());
                let (send, receive) = async_channel::bounded(1);
                if details::reader_workers().run(move || {
                    let result = api.query_with_timeout("/api/search/providers", &[("q", &query),
                        ("picker", "true"), ("group", "sources"), ("audio_details", "true")], Duration::from_secs(12));
                    let _ = send.send_blocking(result);
                }) {
                    glib::spawn_future_local(async move {
                        let Ok(Ok(value)) = receive.recv().await else { return };
                        for row in value["candidates"].as_array().into_iter().flatten() {
                            let Some((provider, key)) = row["provider"].as_str().zip(row["provider_id"].as_str()) else { continue };
                            let mut details = Vec::new();
                            if let Some(format) = row["format"].as_str().or_else(|| row["codec"].as_str())
                                .or_else(|| row["extra"]["audio_ext"].as_str()).filter(|value| !value.is_empty() && *value != "none") {
                                details.push(format.to_uppercase());
                            }
                            if let Some(rate) = row["bitrate_kbps"].as_u64() {
                                details.push(format!("{rate} кбит/с"));
                            }
                            let megabytes = row["size_bytes"].as_f64().map(|bytes| bytes / 1_000_000.)
                                .or_else(|| row["extra"]["size_mb"].as_f64());
                            if let Some(size) = megabytes.filter(|size| *size > 0.) {
                                details.push(format!("{size:.1} МБ"));
                            } else if let Some(bytes) = row["extra"]["size_estimate_bytes"].as_f64().filter(|size| *size > 0.) {
                                details.push(format!("≈ {:.1} МБ", bytes / 1_000_000.));
                            }
                            let name = text(row, "title");
                            let source = format!("file:{provider}:{key}");
                            files.append(&source, &format!("{provider} · {name}"));
                            if let (Some(candidates), Some(group)) = (candidate_rows.upgrade(), default_choice.upgrade()) {
                                let index = files.labels.n_items() - 1;
                                let widget = files.widget.downgrade();
                                let choice = gtk::CheckButton::new();
                                choice.set_group(Some(&group));
                                choice.connect_toggled(move |choice| {
                                    if choice.is_active() && let Some(widget) = widget.upgrade() { widget.set_selected(index); }
                                });
                                let listen = button("Прослушать", None, "tonal download-action");
                                let caption = format!("{provider} · {name}");
                                let play = play.clone();
                                let preview_caption = caption.clone();
                                listen.connect_clicked(move |button| play(button, Some(source.clone()), Some(preview_caption.clone())));
                                let detail = if details.is_empty() { name } else { details.join(" · ") };
                                candidates.append(&download_candidate(&caption, &detail, Some(&choice), Some(&listen)));
                            }
                        }
                    });
                }
            };
            if single {
                load_sources();
            } else {
                entry.connect_expanded_notify(move |entry| {
                    if entry.is_expanded() { load_sources(); }
                });
            }

            rows.push((track, choices, include));
        }
        let count = rows.len();
        let submit = button("Скачать", None, "primary download-action");
        submit.set_widget_name("download-confirm");
        content.append(&preview_strip);
        let stack = gtk::Stack::new();
        stack.set_vhomogeneous(false);
        stack.set_vexpand(true);
        let bottom = hbox(12);
        bottom.add_css_class("download-footer");
        let footer_text = vbox(3);
        footer_text.set_hexpand(true);
        let summary = label("", "download-summary");
        set_download_summary(&summary, count, count);
        footer_text.append(&summary);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.set_lines(2);
        footer_text.append(&status);
        bottom.append(&footer_text);
        let queue_button = button("Очередь", None, "tonal download-action");
        queue_button.set_widget_name("download-queue");
        for button in [&queue_button, &submit] {
            button.set_valign(gtk::Align::Center);
            bottom.append(button);
        }
        content.append(&bottom);
        stack.add_named(&content, Some("sources"));

        let jobs = vbox(0);
        let jobs_heading = hbox(12);
        jobs_heading.add_css_class("download-queue-heading");
        let queue_title = download_sources_title("Очередь скачивания");
        queue_title.set_hexpand(true);
        jobs_heading.append(&queue_title);
        let back = button("К источникам", None, "tonal download-action");
        back.set_widget_name("download-back-options");
        jobs_heading.append(&back);
        jobs.append(&jobs_heading);
        let job_rows = vbox(0);
        job_rows.add_css_class("download-queue-list");
        jobs.append(&download_scroll(&job_rows));
        stack.add_named(&jobs, Some("queue"));
        panel.append(&stack);
        {
            let stack = stack.downgrade();
            back.connect_clicked(move |_| {
                if let Some(stack) = stack.upgrade() { stack.set_visible_child_name("sources"); }
            });
        }
        {
            let (stack, ui, job_rows) = (stack.downgrade(), Rc::downgrade(self), job_rows.downgrade());
            queue_button.connect_clicked(move |_| {
                let (Some(stack), Some(ui), Some(rows)) = (stack.upgrade(), ui.upgrade(), job_rows.upgrade()) else { return };
                stack.set_visible_child_name("queue");
                while let Some(child) = rows.first_child() { rows.remove(&child); }
                rows.append(&label("Загружаем задачи…", "muted"));
                let api = ui.api.clone();
                let (send, receive) = async_channel::bounded(1);
                if ui.net.run(move || {
                    let _ = send.send_blocking(api.get_with_timeout("/api/downloads", Duration::from_secs(8)));
                }) {
                    glib::spawn_future_local(async move {
                        let result = receive.recv().await;
                        while let Some(child) = rows.first_child() { rows.remove(&child); }
                        match result {
                            Ok(Ok(value)) => {
                                let mut items = value.as_array().into_iter().flatten().filter(|row| row["star"] != true).peekable();
                                if items.peek().is_none() {
                                    rows.append(&label("Очередь скачивания пуста", "muted"));
                                }
                                for row in items {
                                    let item = hbox(12);
                                    item.add_css_class("download-job");
                                    let name = label(&text(row, "title"), "track-title");
                                    name.set_hexpand(true);
                                    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
                                    let state = label(&self::description(row), "download-caption muted");
                                    state.set_max_width_chars(40);
                                    state.set_wrap(true);
                                    item.append(&name);
                                    item.append(&state);
                                    rows.append(&item);
                                }
                            }
                            _ => rows.append(&label("Не удалось открыть задачи загрузки", "muted")),
                        }
                    });
                }
            });
        }
        if let Some(flow) = &flow {
            let Some(outer) = flow.stack.upgrade() else { return };
            if let Some(previous) = outer.child_by_name("options") { outer.remove(&previous); }
            outer.add_named(&panel, Some("options"));
            outer.set_visible_child_name("options");
            submit.grab_focus();
        } else if let Some(pages) = navigation.as_ref().and_then(|navigation| navigation.pages.upgrade()) {
            pages.add_named(&panel, Some(scope_page));
            pages.set_visible_child_name(scope_page);
            if let Some((root, _)) = mount {
                dialog.mount(&root, &submit, || {});
            } else {
                submit.grab_focus();
            }
        }
        let preferred = default_provider.clone();
        let provider_radios = (providers_box.downgrade(), provider_group.downgrade());
        let api = self.api.clone();
        let (send, receive) = async_channel::bounded(1);
        if self.net.run(move || {
            let providers = api.get_with_timeout("/api/search/download-providers", Duration::from_secs(5));
            let _ = send.send_blocking(providers);
        }) {
            glib::spawn_future_local(async move {
                if let Ok(Ok(providers)) = receive.recv().await {
                    for provider in providers.as_array().into_iter().flatten().filter_map(Value::as_str) {
                        preferred.append(provider, provider);
                        if !single && let (Some(list), Some(group)) = (provider_radios.0.upgrade(), provider_radios.1.upgrade()) {
                            let index = preferred.labels.n_items() - 1;
                            let dropdown = preferred.widget.downgrade();
                            let choice = gtk::CheckButton::new();
                            choice.set_group(Some(&group));
                            choice.connect_toggled(move |choice| {
                                if choice.is_active() && let Some(dropdown) = dropdown.upgrade() { dropdown.set_selected(index); }
                            });
                            list.append(&download_candidate(provider, "Предпочтительный источник для треков", Some(&choice), None));
                        }
                    }
                }
            });
        }

        let includes = rows.iter().map(|(_, _, include)| include.downgrade()).collect::<Vec<_>>();
        for (_, _, include) in &rows {
            let (submit, summary) = (submit.downgrade(), summary.downgrade());
            let includes = includes.clone();
            include.connect_toggled(move |_| {
                let (Some(submit), Some(summary)) = (submit.upgrade(), summary.upgrade()) else { return };
                let included = includes.iter().filter_map(glib::WeakRef::upgrade)
                    .filter(|check| check.is_active()).count();
                submit.set_sensitive(included != 0);
                set_download_summary(&summary, included, count);
            });
        }
        let ui = Rc::downgrade(self);
        let status = status.downgrade();
        let dialog = Rc::downgrade(&dialog);
        submit.connect_clicked(move |submit| {
            let (Some(u), Some(status)) = (ui.upgrade(), status.upgrade()) else { return };
            let default = default_provider.selected().filter(|id| id != "auto");
            let included = rows.iter().filter(|(_, _, include)| include.is_active());
            let tracks = included.clone().map(|(track, _, _)| track.clone()).collect::<Vec<_>>();
            let count = tracks.len();
            if count == 0 { return; }
            let items = included.map(|(track, choices, _)| {
                let source = choices.selected().filter(|id| id != "default")
                    .or_else(|| track.reference.starts_with("file:").then(|| track.reference.clone()));
                json!({"artist": track.artist, "title": track.title, "album": track.album_title,
                       "duration_s": track.duration_s.filter(|duration| *duration > 0.).map(|duration| duration.round() as u64),
                       "catalog_ref": (!track.reference.is_empty() && !track.reference.starts_with("file:")).then_some(&track.reference),
                       "source_ref": source, "preferred_provider": default.as_deref()})
            }).collect::<Vec<_>>();
            let api = u.api.clone();
            let (send, receive) = async_channel::bounded(1);
            if !u.net.run(move || {
                let response = api.post("/api/downloads", json!({"items": &items}))
                    .map(|value| value["queued"].as_u64().map(|count| count as usize).unwrap_or(items.len()));
                let (queued, error) = match response {
                    Ok(count) => (count, None),
                    Err(message) => (0, Some(message)),
                };
                let _ = send.send_blocking((queued, error));
            }) {
                status.set_text("Очередь Hub занята.");
                return;
            }
            submit.set_sensitive(false);
            status.set_text("Создаём задачи загрузки…");
            let submit = submit.downgrade();
            let dialog = dialog.clone();
            glib::spawn_future_local(async move {
                if let Ok((queued, error)) = receive.recv().await {
                    if let Some(error) = error {
                        status.set_text(&format!("Добавлено {queued} из {count} · {error}"));
                        if let Some(submit) = submit.upgrade() { submit.set_sensitive(true); }
                    } else {
                        if let Some(dialog) = dialog.upgrade() { dialog.close(); }
                        u.download_notice(&format!("Добавлено в загрузки: {queued} · Открыть"), false);
                        let api = u.api.clone();
                        let events = u.tx.clone();
                        let extras = ["download_artwork", "download_lyrics", "download_info"]
                            .map(|key| read_pref(key).as_bool().unwrap_or(true));
                        u.enrichment.run(move || {
                            if tracks.len() == 1 {
                                let track = &tracks[0];
                                let status = audio_sources::latest_download(&api, &track.reference);
                                let _ = events.send_blocking(Event::CurrentDownload(track.reference.clone(), status));
                            }
                            let mut extra_error = None;
                            for track in tracks {
                                if let Err(message) = details::save_extras(&api, &track, extras[0], extras[1], extras[2]) {
                                    extra_error.get_or_insert(message);
                                }
                            }
                            if let Some(message) = extra_error {
                                let _ = events.send_blocking(Event::DownloadWarning(message));
                            }
                        });
                    }
                }
            });
        });
    }

    pub(super) fn open_download(self: &Rc<Self>, id: u64) {
        let window = viewer::Reader::new(&self.window, "Загрузка", (440, 260));
        let content = vbox(14);
        content.set_margin_top(24);
        content.set_margin_bottom(24);
        content.set_margin_start(24);
        content.set_margin_end(24);
        let title = label("", "section-title");
        title.set_wrap(true);
        let state = label("", "");
        state.set_widget_name("download-status");
        state.set_wrap(true);
        let bar = gtk::ProgressBar::new();
        bar.set_visible(false);
        let actions = hbox(8);
        let refresh = button("Обновить", Some("view-refresh-symbolic"), "tonal");
        let retry = button("Повторить", None, "primary");
        retry.set_visible(false);
        retry.set_widget_name("download-retry");
        let cancel = button("Отменить", Some("process-stop-symbolic"), "tonal");
        cancel.set_visible(false);
        cancel.set_widget_name("download-cancel");
        actions.append(&refresh);
        actions.append(&retry);
        actions.append(&cancel);
        content.append(&title);
        content.append(&state);
        content.append(&bar);
        content.append(&actions);
        window.panel(&content, None);

        let run = {
            let u = Rc::downgrade(self);
            let window = Rc::downgrade(&window);
            let state = state.downgrade();
            let title = title.downgrade();
            let refresh = refresh.downgrade();
            let retry = retry.downgrade();
            let cancel = cancel.downgrade();
            let bar = bar.downgrade();
            move |operation: &'static str| {
                let (Some(u), Some(state), Some(refresh), Some(retry), Some(cancel)) = (
                    u.upgrade(), state.upgrade(), refresh.upgrade(), retry.upgrade(), cancel.upgrade(),
                ) else { return };
                if !refresh.is_sensitive() { return; }
                let (tx, rx) = async_channel::bounded(1);
                let api = u.api.clone();
                if !u.net.run(move || {
                    let result = if operation == "retry" || operation == "cancel" {
                        api.post_with_status(&format!("/api/downloads/items/{id}/{operation}"), json!({}), Duration::from_secs(8))
                            .map_err(|(_, message)| message)
                    } else {
                        api.get_with_timeout(&format!("/api/downloads/{id}"), Duration::from_secs(8))
                    };
                    let _ = tx.send_blocking(result);
                }) {
                    state.set_text("Не удалось отправить запрос");
                    return;
                }
                refresh.set_sensitive(false);
                retry.set_sensitive(false);
                cancel.set_sensitive(false);
                let window = window.clone();
                let title = title.clone();
                let bar = bar.clone();
                glib::spawn_future_local(async move {
                    let Ok(result) = rx.recv().await else { return };
                    if window.upgrade().is_none() { return; }
                    refresh.set_sensitive(true);
                    retry.set_sensitive(true);
                    cancel.set_sensitive(true);
                    match result {
                        Ok(item) => {
                            if let Some(title) = title.upgrade() {
                                title.set_text(&format!("{} — {}", text(&item, "artist"), text(&item, "title")));
                            }
                            state.set_text(&description(&item));
                            retry.set_visible(failed(&item));
                            cancel.set_visible(matches!(item["status"].as_str(), Some("queued" | "searching" | "downloading")));
                            if let Some(bar) = bar.upgrade() {
                                let fraction = item["progress"].as_f64().unwrap_or_default().clamp(0., 1.);
                                bar.set_visible(item["status"] == "downloading" && fraction > 0.);
                                bar.set_fraction(fraction);
                            }
                        }
                        Err(error) => state.set_text(&error),
                    }
                });
            }
        };
        run("get");
        let load = run.clone();
        refresh.connect_clicked(move |_| load("get"));
        let repeat = run.clone();
        retry.connect_clicked(move |_| repeat("retry"));
        let stop = run.clone();
        cancel.connect_clicked(move |_| stop("cancel"));
        let cancel = cancel.downgrade();
        let dialog = Rc::downgrade(&window);
        glib::spawn_future_local(async move {
            loop {
                glib::timeout_future(Duration::from_secs(2)).await;
                let (Some(_), Some(cancel)) = (dialog.upgrade(), cancel.upgrade()) else { return };
                if cancel.is_visible() { run("get"); }
            }
        });
    }
}

impl Ui {
    pub(super) fn receive_current_download(
        self: &Rc<Self>,
        reference: String,
        value: Option<Value>,
    ) {
        if self
            .current
            .borrow()
            .as_ref()
            .is_some_and(|track| track.reference == reference)
        {
            if let Some(download) = value {
                let mut current = self.source_download.borrow_mut();
                let expanding = current["expanding_batch"].as_bool() == Some(true);
                if download["expanding_batch"] == true {
                    self.source_download_started.set(Some(Instant::now()));
                    *current = download;
                } else if !expanding
                    || !download.is_null()
                    || self
                        .source_download_started
                        .get()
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
}

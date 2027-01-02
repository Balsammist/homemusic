//! Docked search. The entry keeps focus while arrow keys move the active suggestion.
use super::*;

pub(super) struct Dock {
    panel: gtk::Box,
    entry: gtk::SearchEntry,
    revision: Arc<AtomicU64>,
    selected: Cell<i32>,
    focus_width: Cell<f64>,
    motion_id: Cell<u64>,
    pub summary: glib::WeakRef<gtk::Box>,
    pub featured: glib::WeakRef<gtk::Box>,
    rows: RefCell<Vec<gtk::Button>>,
    catalog: Network,
    complete: Cell<bool>,
    pub best_artist: Cell<bool>,
}

impl Dock {
    pub fn new(root: &gtk::Overlay, search: &gtk::SearchEntry) -> Self {
        let panel = vbox(2);
        panel.set_widget_name("search-suggestions");
        panel.add_css_class("search-dock");
        panel.set_visible(false);
        root.add_overlay(&panel);
        let entry = search.downgrade();
        root.connect_get_child_position(move |root, widget| {
            if widget.widget_name() != "search-suggestions" {
                return None;
            }
            let bounds = entry.upgrade()?.compute_bounds(root)?;
            let width = bounds.width().round() as i32;
            let top = (bounds.y() + bounds.height()).round() as i32 + 6;
            let height = widget.measure(gtk::Orientation::Vertical, width).1;
            Some(gdk::Rectangle::new(
                bounds.x().round() as i32,
                top,
                width,
                height,
            ))
        });
        Self {
            panel,
            entry: search.clone(),
            revision: Arc::new(AtomicU64::new(0)),
            selected: Cell::new(-1),
            focus_width: Cell::new(0.),
            motion_id: Cell::new(0),
            summary: glib::WeakRef::new(),
            featured: glib::WeakRef::new(),
            rows: RefCell::new(vec![]),
            // A slow speculative lookup must not queue ahead of Enter or page navigation.
            catalog: Network::new(2),
            complete: Cell::new(false),
            best_artist: Cell::new(false),
        }
    }

    fn clear(&self) {
        self.entry
            .reset_relation(gtk::AccessibleRelation::ActiveDescendant);
        self.entry
            .reset_property(gtk::AccessibleProperty::Description);
        self.selected.set(-1);
        self.rows.borrow_mut().clear();
        while let Some(child) = self.panel.first_child() {
            self.panel.remove(&child);
        }
    }

    pub fn close(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
        self.panel.set_visible(false);
        self.complete.set(false);
        self.clear();
    }

    fn step(&self, delta: i32) {
        let rows = self.rows.borrow();
        if rows.is_empty() {
            return;
        }
        let old = self.selected.get();
        let n = rows.len() as i32;
        let next = if old < 0 && delta < 0 {
            n - 1
        } else {
            (old + delta).rem_euclid(n)
        };
        self.selected.set(next);
        for (i, row) in rows.iter().enumerate() {
            if i as i32 == next {
                row.add_css_class("selected");
                self.entry
                    .update_relation(&[gtk::accessible::Relation::ActiveDescendant(
                        row.upcast_ref(),
                    )]);
            } else {
                row.remove_css_class("selected");
            }
        }
    }
}

impl Ui {
    fn leave_search(&self) {
        if self.search.focus_child().is_some() {
            // The focus-leave handler also invalidates pending suggestions.
            gtk::prelude::RootExt::set_focus(&self.window, None::<&gtk::Widget>);
        } else if self.search_dock.panel.is_visible() {
            self.search_dock.close();
        }
    }

    pub(super) fn install_search(self: &Rc<Self>) {
        let outside = gtk::GestureClick::new();
        outside.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        outside.connect_pressed(move |_, _, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(hit) = ui.window.pick(x, y, gtk::PickFlags::DEFAULT)
                && hit != *ui.search_dock.panel.upcast_ref::<gtk::Widget>()
                && !hit.is_ancestor(&ui.search_dock.panel)
                && !hit.is_ancestor(&ui.search)
                && hit != *ui.search.upcast_ref::<gtk::Widget>()
            {
                ui.leave_search();
            }
        });
        self.window.add_controller(outside);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let dock = &ui.search_dock;
            if key == gdk::Key::Escape {
                ui.leave_search();
                return glib::Propagation::Stop;
            }
            if !dock.panel.is_visible() {
                return glib::Propagation::Proceed;
            }
            match key {
                gdk::Key::Down => dock.step(1),
                gdk::Key::Up => dock.step(-1),
                gdk::Key::Return | gdk::Key::KP_Enter if dock.selected.get() >= 0 => {
                    let row = dock
                        .rows
                        .borrow()
                        .get(dock.selected.get() as usize)
                        .cloned();
                    if let Some(row) = row {
                        row.emit_clicked();
                    }
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.search.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(self);
        focus.connect_enter(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.animate_search_focus(true);
                if ui.search_scope.selected() == 0 && ui.search.text().is_empty() {
                    let hint = label(
                        "Введите запрос · ↑ ↓ для выбора · Enter для поиска",
                        "muted small search-hint",
                    );
                    hint.set_wrap(true);
                    ui.search_dock.panel.append(&hint);
                    ui.search_dock
                        .panel
                        .set_opacity(if motion::enabled(ui.motion_mode.get()) {
                            0.
                        } else {
                            1.
                        });
                    ui.search_dock.panel.set_visible(true);
                } else if ui.search_scope.selected() == 0 {
                    let q = ui.search.text().trim().to_owned();
                    if q.chars().count() >= 2 {
                        ui.render_suggestions(&q, &Value::Null, false);
                        ui.suggest(q.clone(), true);
                        ui.suggest(q, false);
                    }
                }
            }
        });
        let weak = Rc::downgrade(self);
        focus.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.animate_search_focus(false);
                ui.search_dock.close();
            }
        });
        self.search.add_controller(focus);
        let weak = Rc::downgrade(self);
        self.search.connect_changed(move |entry| {
            let Some(ui) = weak.upgrade() else { return };
            ui.search_dock.close();
            let q = entry.text().trim().to_owned();
            if q.chars().count() < 2 {
                return;
            }
            if ui.search_scope.selected() == 0 && entry.focus_child().is_some() {
                ui.render_suggestions(&q, &Value::Null, false);
                ui.suggest(q.clone(), true);
                ui.suggest(q, false);
            } else {
                let weak = Rc::downgrade(&ui);
                let revision = ui.search_dock.revision.load(Ordering::Relaxed);
                glib::timeout_add_local_once(Duration::from_millis(320), move || {
                    if let Some(ui) = weak.upgrade()
                        && ui.search_dock.revision.load(Ordering::Relaxed) == revision
                    {
                        ui.navigate(&format!("search:{q}"), false);
                    }
                });
            }
        });
        let weak = Rc::downgrade(self);
        self.search.connect_activate(move |entry| {
            let Some(ui) = weak.upgrade() else { return };
            let query = entry.text().trim().to_string();
            if query.is_empty() {
                return;
            }
            if !ui.page.route().starts_with("search:") {
                ui.capture_navigation_source(entry);
            }
            ui.navigate(&format!("search:{query}"), false);
        });
    }

    pub(super) fn search_overview_orientation(&self) -> gtk::Orientation {
        if self.window.width() < 1280 || self.navigation_stage.width() < 760 {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        }
    }

    pub(super) fn resize_search(&self) {
        if let Some(summary) = self.search_dock.summary.upgrade() {
            let orientation = self.search_overview_orientation();
            if summary.orientation() != orientation {
                summary.set_orientation(orientation);
            }
            if let Some(featured) = self.search_dock.featured.upgrade() {
                if orientation == gtk::Orientation::Vertical {
                    featured.add_css_class("search-featured-compact");
                    featured.set_orientation(gtk::Orientation::Horizontal);
                } else {
                    featured.remove_css_class("search-featured-compact");
                    featured.set_orientation(gtk::Orientation::Vertical);
                }
            }
        }
        let width = if self.window.width() < 1000 {
            320
        } else {
            480 + (40. * self.search_dock.focus_width.get()).round() as i32
        };
        if width != self.search.width_request() {
            self.search.set_width_request(width);
            self.search_dock.panel.queue_allocate();
        }
    }

    fn animate_search_focus(self: &Rc<Self>, active: bool) {
        let dock = &self.search_dock;
        let id = dock.motion_id.get().wrapping_add(1);
        dock.motion_id.set(id);
        let target = if active { 1. } else { 0. };
        if !motion::enabled(self.motion_mode.get()) {
            dock.focus_width.set(target);
            dock.panel.set_opacity(1.);
            self.resize_search();
            return;
        }
        let start = dock.focus_width.get();
        let first = Cell::new(None);
        let weak = Rc::downgrade(self);
        self.search.add_tick_callback(move |_, clock| {
            let Some(ui) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let dock = &ui.search_dock;
            if dock.motion_id.get() != id {
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let began = first.get().unwrap_or_else(|| {
                first.set(Some(now));
                now
            });
            let p = ((now - began) as f64 / if active { 220_000. } else { 160_000. }).min(1.);
            dock.focus_width
                .set(start + (target - start) * (1. - (1. - p).powi(3)));
            if active && dock.rows.borrow().is_empty() {
                dock.panel.set_opacity(((p - 0.12) / 0.7).clamp(0., 1.));
            }
            ui.resize_search();
            if p == 1. {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn suggest(self: &Rc<Self>, query: String, local: bool) {
        let weak = Rc::downgrade(self);
        let revision = self.search_dock.revision.clone();
        let id = revision.load(Ordering::Relaxed);
        glib::spawn_future_local(async move {
            glib::timeout_future(Duration::from_millis(if local { 32 } else { 210 })).await;
            if revision.load(Ordering::Relaxed) != id {
                return;
            }
            let Some(ui) = weak.upgrade() else { return };
            let api = ui.api.clone();
            let q = query.clone();
            let (tx, rx) = async_channel::bounded(1);
            let current = revision.clone();
            let network = if local {
                &ui.net
            } else {
                &ui.search_dock.catalog
            };
            network.run(move || {
                if current.load(Ordering::Relaxed) != id {
                    return;
                }
                let mut params = vec![("q", q.as_str())];
                if local {
                    params.push(("local_only", "true"));
                }
                let result = api.query_with_timeout("/api/search", &params, Duration::from_secs(8));
                let _ = tx.send_blocking(result);
            });
            drop(ui);
            let result = rx.recv().await;
            if revision.load(Ordering::Relaxed) != id {
                return;
            }
            let Some(ui) = weak.upgrade() else { return };
            let dock = &ui.search_dock;
            if dock.complete.get() {
                return;
            }
            if !local {
                dock.complete.set(true);
            }
            if let Ok(Ok(value)) = result {
                if !local && value["errors"].as_array().is_none_or(Vec::is_empty) {
                    ui.remember_page(&format!("search:{query}"), &value);
                }
                // Don't change the action under a keyboard selection.
                if dock.selected.get() < 0 {
                    ui.render_suggestions(&query, &value, !local);
                }
            } else if !local && dock.rows.borrow().len() == 1 && dock.selected.get() < 0 {
                ui.render_suggestions(&query, &json!({"errors": ["offline"]}), true);
            }
        });
    }

    fn suggestion(
        self: &Rc<Self>,
        title: &str,
        detail: &str,
        icon: &str,
        cover: &str,
        action: impl Fn(&Rc<Self>) + 'static,
    ) {
        let dock = &self.search_dock;
        let row = gtk::Button::new();
        row.add_css_class("suggestion");
        row.set_focus_on_click(false);
        row.set_focusable(false);
        let line = hbox(12);
        if cover.is_empty() {
            let glyph = symbol(icon);
            glyph.set_width_request(40);
            line.append(&glyph);
        } else {
            let image = gtk::Picture::new();
            image.set_can_shrink(true);
            image.set_content_fit(gtk::ContentFit::Cover);
            line.append(&cover_frame(&image, 40));
            self.load_cover(cover, &image);
        }
        let column = vbox(2);
        column.set_hexpand(true);
        column.set_valign(gtk::Align::Center);
        for (value, class) in [(title, "suggestion-title"), (detail, "muted small")] {
            if value.is_empty() {
                continue;
            }
            let text = label(value, class);
            text.set_ellipsize(gtk::pango::EllipsizeMode::End);
            text.set_max_width_chars(36);
            column.append(&text);
        }
        line.append(&column);
        line.append(&symbol(if icon == "audio-x-generic-symbolic" {
            "media-playback-start-symbolic"
        } else {
            "go-jump-symbolic"
        }));
        row.set_child(Some(&line));
        row.set_tooltip_text(Some(format!("{title} {detail}").trim()));
        let weak = Rc::downgrade(self);
        row.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.leave_search();
                action(&ui);
            }
        });
        dock.panel.append(&row);
        dock.rows.borrow_mut().push(row);
    }

    fn render_suggestions(self: &Rc<Self>, query: &str, value: &Value, complete: bool) {
        let dock = &self.search_dock;
        dock.clear();
        let artist = value["artists"].as_array().and_then(|a| a.first());
        let limit = ((self.window.height() - 190) / 62).clamp(2, 6) as usize;
        let mut tracks = api::tracks(&value["tracks"]);
        merge_library(&mut tracks, value);
        if self.search_kind.selected() == 4 {
            tracks.retain(|t| t.owned);
        }
        let kind = self.search_kind.selected();
        if matches!(kind, 0 | 3) {
            if let Some(a) =
                artist.filter(|_| value["best_artist"] == true || tracks.is_empty() || kind == 3)
            {
                let route = format!("/api/catalog/artist/{}", text(a, "ref"));
                self.suggestion(
                    &text(a, "name"),
                    "Исполнитель",
                    "avatar-default-symbolic",
                    &text(a, "picture_small_url"),
                    move |u| u.navigate(&route, false),
                );
            } else if (!complete || tracks.is_empty())
                && let Some(name) = value["suggestions"][0].as_str()
            {
                let q = name.to_string();
                self.suggestion(
                    name,
                    "Уточнить запрос",
                    "system-search-symbolic",
                    "",
                    move |u| {
                        u.search.set_text(&q);
                        u.search.emit_activate();
                    },
                );
            }
        }
        if matches!(kind, 0 | 1 | 4) {
            let mut seen = HashSet::new();
            for t in tracks {
                if dock.rows.borrow().len() >= limit {
                    break;
                }
                if !seen.insert((t.artist.to_lowercase(), t.title.to_lowercase())) {
                    continue;
                }
                let detail = format!(
                    "{} · {}",
                    if t.owned {
                        "В библиотеке"
                    } else {
                        "Трек"
                    },
                    t.artist
                );
                let title = t.title.clone();
                let cover = t
                    .cover_small_url
                    .clone()
                    .or(t.cover_url.clone())
                    .unwrap_or_default();
                self.suggestion(
                    &title,
                    &detail,
                    "audio-x-generic-symbolic",
                    &cover,
                    move |u| u.play_search_track(u.pinned(t.clone())),
                );
            }
        }
        if matches!(kind, 0 | 2)
            && dock.rows.borrow().len() < limit
            && let Some(album) = value["albums"].as_array().and_then(|a| a.first())
        {
            let route = format!("/api/catalog/album/{}", text(album, "ref"));
            self.suggestion(
                &text(album, "title"),
                &format!("Альбом · {}", text(album, "artist")),
                "media-optical-symbolic",
                &text(album, "cover_small_url"),
                move |u| u.navigate(&route, false),
            );
        }
        if matches!(kind, 0 | 5) {
            for c in value["collections"].as_array().into_iter().flatten() {
                if dock.rows.borrow().len() >= limit {
                    break;
                }
                if let Some((path, caption)) = collection_route(c) {
                    self.suggestion(
                        &text(c, "title"),
                        caption,
                        "view-list-symbolic",
                        &text(c, "cover_url"),
                        move |u| u.navigate(&path, false),
                    );
                }
            }
        }
        let count = dock.rows.borrow().len();
        let detail = if value["errors"][0].is_string() {
            "Каталог недоступен · Повторить"
        } else if complete && count == 0 {
            "Совпадений нет · Изменить фильтры"
        } else {
            "Все результаты · Enter"
        };
        self.suggestion(
            &format!("Искать «{query}»"),
            detail,
            "system-search-symbolic",
            "",
            |u| u.search.emit_activate(),
        );
        dock.panel.set_opacity(1.);
        dock.panel.set_visible(true);
        if count > 0 || complete {
            self.search
                .update_property(&[gtk::accessible::Property::Description(&format!(
                    "Подсказок: {count}. Выбор стрелками вверх и вниз."
                ))]);
        }
    }

    pub(super) fn play_search_track(self: &Rc<Self>, track: Track) {
        self.invalidate_continuation();
        self.leave_wave();
        self.set_queue_source("Волна по треку");
        self.queue_context.set("search");
        self.user_queue_end.set(0);
        self.queue_original.replace(vec![track.clone()]);
        self.queue.replace(vec![track.clone()]);
        self.play_index(0);
        self.continue_from_track(Some(&track), "search");
    }
}

pub(super) fn collection_route(value: &Value) -> Option<(String, &'static str)> {
    let id = value["id"].as_str()?;
    match value["kind"].as_str()? {
        "mix" => Some((format!("/api/mixes/{}", id.parse::<u64>().ok()?), "Микс")),
        "playlist"
            if !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) =>
        {
            Some((format!("/api/playlists/{id}"), "Плейлист"))
        }
        _ => None,
    }
}

pub(super) fn merge_library(tracks: &mut Vec<Track>, value: &Value) {
    for local in api::tracks(&value["library"]).into_iter().rev() {
        if !tracks.iter().any(|t| {
            t.reference == local.reference
                || (local.nd_song_id.is_some() && local.nd_song_id == t.nd_song_id)
        }) {
            tracks.insert(0, local);
        }
    }
    if let Some(order) = value["track_order"].as_array() {
        tracks.sort_by_key(|t| {
            order
                .iter()
                .position(|id| id == &t.reference)
                .unwrap_or(usize::MAX)
        });
    }
}

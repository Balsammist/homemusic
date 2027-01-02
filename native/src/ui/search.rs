//! Shared media cards and sectioned catalog search.
use super::*;
impl Ui {
    pub(super) fn link_track_title(
        self: &Rc<Self>,
        label: &gtk::Label,
        track: impl Fn() -> Option<Track> + 'static,
    ) {
        self.link_track_field(label, track, false);
    }
    pub(super) fn link_track_field(
        self: &Rc<Self>,
        label: &gtk::Label,
        track: impl Fn() -> Option<Track> + 'static,
        artist: bool,
    ) {
        set_link_enabled(label, true);
        label.set_halign(gtk::Align::Fill);
        label.set_valign(gtk::Align::Center);
        let from_now = label == &self.now_title || label == &self.now_album;
        let action: Rc<dyn Fn()> = {
            let weak = Rc::downgrade(self);
            let source = label.downgrade();
            Rc::new(move || {
                if let (Some(u), Some(t), Some(source)) = (weak.upgrade(), track(), source.upgrade()) {
                    u.capture_navigation_source(&source);
                    if artist {
                        u.open_artist(&t)
                    } else {
                        u.open_album_from(&t, from_now)
                    }
                }
            })
        };
        bind_link(label, move || action());
    }
    pub(super) fn metadata_line(
        self: &Rc<Self>,
        track: impl Fn() -> Option<Track> + 'static,
    ) -> gtk::Box {
        let track: Rc<dyn Fn() -> Option<Track>> = Rc::new(track);
        let row = layout::priority_line(4);
        row.set_hexpand(true);
        row.set_widget_name("track-metadata");
        for (i, text) in ["", "·", ""].iter().enumerate() {
            let label = label(text, "small muted");
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            if i != 1 {
                label.set_widget_name(if i == 0 { "track-artist" } else { "track-album" });
                let getter = track.clone();
                self.link_track_field(&label, move || getter(), i == 0);
            }
            row.append(&label);
        }
        if let Some(t) = track() {
            set_metadata_line(&row, &t.artist, t.album_title.as_deref().unwrap_or(""));
        }
        row
    }

    pub(super) fn media_card(
        self: &Rc<Self>,
        title: &str,
        subtitle: &str,
        path: &str,
        cover: &str,
    ) -> gtk::Widget {
        self.build_media_card(title, subtitle, path, cover, true)
    }

    pub(super) fn build_media_card(
        self: &Rc<Self>,
        title: &str,
        subtitle: &str,
        path: &str,
        cover: &str,
        show_tooltip: bool,
    ) -> gtk::Widget {
        let artist = path.contains("/artist/") || path.contains("/artists/");
        let card = button("", None, "album-tile");
        let mix = path == "mix" || path.starts_with("personal:") || path.starts_with(artist_mix::PREFIX);
        if mix {
            card.set_widget_name(&format!("playlist-open-{path}"));
        }
        card.set_width_request(160);
        let column = vbox(8);
        let picture = gtk::Picture::new();
        picture.set_size_request(144, 144);
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        let frame = cover_frame(&picture, 144);
        if path == "likes" {
            cover_placeholder(&picture, true);
        }
        if artist {
            frame.add_css_class("artist-portrait");
            frame.set_overflow(gtk::Overflow::Hidden);
        }
        // The fixed overlay measures only its144px fallback, not the remote
        // texture or desktop GtkFrame padding. It remains square in every theme.
        let square=frame;
        square.set_widget_name("media-card-cover");
        square.set_size_request(144,144);square.set_hexpand(false);square.set_vexpand(false);
        square.set_halign(gtk::Align::Start);square.set_valign(gtk::Align::Start);
        column.append(&square);
        self.defer_cover(cover, &picture);
        let name = label(title, "track-title");
        name.set_max_width_chars(16);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name.set_lines(2);
        name.set_wrap(true);
        column.append(&name);
        let description = label(subtitle, "small muted");
        description.set_max_width_chars(16);
        description.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let album_count = artist::album_count_label_name(path);
        if let Some(widget_name) = &album_count {
            description.set_widget_name(widget_name);
            description.set_visible(!subtitle.is_empty());
        }
        if !subtitle.is_empty() || album_count.is_some() {
            column.append(&description);
        }
        let footer = hbox(6);
        footer.append(&label(
            if artist {
                "Исполнитель"
            } else {
                "Альбом / подборка"
            },
            "small muted",
        ));

        if subtitle.is_empty() && album_count.is_none() {
            column.append(&footer);
        }
        card.set_child(Some(&column));
        if show_tooltip {
            card.set_tooltip_text(Some(title));
        }
        let weak_u = Rc::downgrade(self);
        let route = path.to_string();
        let heading = title.to_owned();
        card.connect_clicked(move |card| {
            let Some(u) = weak_u.upgrade() else { return };
            u.navigate_from(&route, &heading, card, &picture)
        });
        let gesture = gtk::GestureClick::new();
        gesture.set_button(3);
        let weak_u = Rc::downgrade(self);
        let data = Item::Card {
            title: title.into(),
            sub: subtitle.into(),
            path: path.into(),
            cover: cover.into(),
        };
        gesture.connect_pressed(move |g, _, x, y| {
            let Some(u) = weak_u.upgrade() else { return };
            if let Some(anchor) = g.widget() {
                u.context_item(data.clone(), 0, &anchor, x, y);
            }
        });
        card.add_controller(gesture);
        let root = gtk::Overlay::new();
        root.add_css_class("media-card");
        root.set_halign(gtk::Align::Start);
        root.set_valign(gtk::Align::Start);
        root.set_child(Some(&card));
        if !artist {
            let play = icon_button(
                "media-playback-start-symbolic",
                "Слушать подборку",
                "primary card-play",
            );
            if mix {
                play.set_widget_name(&format!("playlist-play-{path}"));
            } else {
                play.set_widget_name("media-card-play");
            }
            play.set_halign(gtk::Align::Start);
            play.set_width_request(44);
            play.set_height_request(44);
            play.set_margin_start(98);
            play.set_valign(gtk::Align::Start);
            play.set_margin_top(98);
            play.set_margin_end(0);
            let collection = collection_playback::Collection::new(path, title, subtitle, cover);
            let u = Rc::downgrade(self);
            let source = collection.clone();
            play.connect_clicked(move |_| {
                if let Some(u) = u.upgrade() { u.request_collection(source.clone()); }
            });
            let hover = gtk::EventControllerMotion::new();
            let focus = gtk::EventControllerFocus::new();
            let update = {
                let (button, hover, focus) = (play.downgrade(), hover.downgrade(), focus.downgrade());
                Rc::new(move || {
                    if let Some(button) = button.upgrade() {
                        button.set_can_target(button.has_css_class("collection-playing")
                            || focus.upgrade().is_some_and(|focus| focus.contains_focus())
                            || hover.upgrade().is_some_and(|hover| hover.contains_pointer()));
                    }
                })
            };
            let pointer = update.clone();
            hover.connect_contains_pointer_notify(move |_| pointer());
            let keyboard = update.clone();
            focus.connect_contains_focus_notify(move |_| keyboard());
            root.add_controller(focus);
            root.add_controller(hover);
            play.set_can_target(false);
            play.connect_css_classes_notify(move |_| update());
            self.register_collection_control(&play, &collection);
            root.add_overlay(&play);
        }
        root.upcast()
    }
    fn card_flow(self: &Rc<Self>, entries: &[Item]) -> gtk::FlowBox {
        let flow = gtk::FlowBox::new();
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_min_children_per_line(1);
        flow.set_max_children_per_line(12);
        flow.set_column_spacing(8);
        flow.set_row_spacing(16);
        flow.set_homogeneous(true);
        flow.set_halign(gtk::Align::Start);
        self.append_card_batch(&flow, entries);
        flow
    }

    fn append_card_batch(self: &Rc<Self>, flow: &gtk::FlowBox, entries: &[Item]) {
        for entry in entries {
            if let Item::Card {
                title,
                sub,
                path,
                cover,
            } = entry
            {
                flow.insert(&self.media_card(title, sub, path, cover), -1);
            }
        }
    }
    pub(super) fn fill_card_page(self: &Rc<Self>) {
        if self.collection_view.selected() == 1 {
            self.artist_view.set_visible(false);
            self.content_list.set_visible(true);
            return;
        }
        while let Some(child) = self.artist_body.first_child() {
            self.artist_body.remove(&child);
        }
        if self.items.borrow().is_empty() {
            self.artist_body.append(&label("Ничего не найдено", "empty-title"));
        } else {
            let entries = self.items.borrow();
            if self.page.route().as_str() == "playlists" {
                let (mixes, playlists): (Vec<_>, Vec<_>) = entries.iter().cloned().partition(|item| {
                    matches!(item, Item::Card { path, .. } if path == "mix"
                        || path.starts_with("personal:") || path.starts_with(artist_mix::PREFIX))
                });
                if !playlists.is_empty() {
                    self.append_card_section(&playlists);
                }
                if !mixes.is_empty() {
                    self.artist_body.append(&label("Миксы", "section-title"));
                    self.append_card_section(&mixes);
                }
            } else {
                self.append_card_section(&entries);
            }
        }
        self.artist_view.set_visible(true);
        self.content_list.set_visible(false);
    }
    fn append_card_section(self: &Rc<Self>, entries: &[Item]) {
        const PAGE: usize = 32;
        let head = entries.len().min(PAGE);
        let flow = self.card_flow(&entries[..head]);
        self.artist_body.append(&flow);
        if entries.len() > head {
            let more = button("Показать ещё", None, "tonal");
            let ui = Rc::downgrade(self);
            let tail = entries[head..].to_vec();
            let offset = Cell::new(0);
            more.connect_clicked(move |button| {
                let Some(ui) = ui.upgrade() else { return };
                let start = offset.get();
                let end = (start + PAGE).min(tail.len());
                ui.append_card_batch(&flow, &tail[start..end]);
                offset.set(end);
                button.set_visible(end < tail.len());
            });
            self.artist_body.append(&more);
        }
    }

    pub(super) fn fill_search(self: &Rc<Self>) {
        while let Some(child) = self.artist_body.first_child() {
            self.artist_body.remove(&child);
        }
        let entries = self.items.borrow().clone();
        if entries.is_empty() {
            self.artist_body
                .append(&label("Ничего не найдено", "empty-title"));
        }
        let tracks: Vec<_> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                if let Item::Track(t) = e {
                    Some((i, t.clone()))
                } else {
                    None
                }
            })
            .collect();
        let all = self.search_scope.selected() == 0 && self.search_kind.selected() == 0;
        let artist_path = |path: &str| path.contains("/artist/") || path.contains("/artists/");
        let album_path = |path: &str| path.contains("/album/");
        let mut featured = None;
        if all {
            let summary = gtk::Box::new(self.search_overview_orientation(), 16);
            let best = vbox(8);
            best.set_hexpand(false);
            best.add_css_class("search-best");
            best.set_widget_name("search-best-result");
            best.append(&label("Лучший результат", "section-title"));
            let artist = entries.iter().find(|item| matches!(item, Item::Card {path, ..} if artist_path(path)));
            let card = if self.search_dock.best_artist.get() {
                artist
            } else if tracks.is_empty() {
                entries.iter().find(|item| matches!(item, Item::Card {..}))
            } else {
                None
            };
            if let Some(Item::Card { title, sub, path, cover }) = card {
                let card = self.media_card(title, sub, path, cover);
                card.set_halign(gtk::Align::Start);
                best.append(&card);
                featured = Some(path.as_str());
            } else if let Some((index, track)) = tracks.first() {
                best.append(&self.search_featured_track(*index, track));
            }
            if best.first_child().and_then(|heading| heading.next_sibling()).is_some() {
                summary.append(&best);
            }
            if !tracks.is_empty() {
                let list = vbox(2);
                list.set_hexpand(true);
                list.append(&label("Треки", "section-title"));
                for (index, track) in tracks.iter().take(4) {
                    list.append(&self.search_track(*index, track));
                }
                summary.append(&list);
            }
            if summary.first_child().is_some() {
                self.search_dock.summary.set(Some(&summary));
                self.artist_body.append(&summary);
            }
        }
        for (name, kind) in [("Альбомы", 2), ("Исполнители", 3), ("Плейлисты и миксы", 5)] {
            let cards: Vec<_> = entries.iter().filter(|entry| matches!(entry, Item::Card {path, ..}
                if featured != Some(path.as_str()) && match kind {
                    2 => album_path(path), 3 => artist_path(path), _ => !artist_path(path) && !album_path(path),
                })).cloned().collect();
            if cards.is_empty() {
                continue;
            }
            self.artist_body.append(&label(name, "section-title"));
            if all {
                let shelf = hbox(10);
                for card in &cards {
                    if let Item::Card { title, sub, path, cover } = card {
                        shelf.append(&self.media_card(title, sub, path, cover));
                    }
                }
                let strip = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Automatic)
                    .vscrollbar_policy(gtk::PolicyType::Never).kinetic_scrolling(true)
                    .child(&shelf).build();
                strip.set_widget_name(match kind {
                    2 => "search-albums-row", 3 => "search-artists-row", _ => "search-collections-row",
                });
                self.artist_body.append(&strip);
            } else {
                self.artist_body.append(&self.card_flow(&cards));
            }
        }
        let shown = if all { 4 } else { 0 };
        if tracks.len() > shown {
            self.artist_body.append(&label(if all { "Все треки" } else { "Треки" }, "section-title"));
            for (index, track) in tracks.iter().skip(shown) {
                self.artist_body.append(&self.search_track(*index, track));
            }
        }
        self.artist_view.set_visible(true);
        self.content_list.set_visible(false);
    }
    fn search_featured_track(self: &Rc<Self>, index: usize, track: &Track) -> gtk::Widget {
        let card = vbox(10);
        card.add_css_class("search-featured-track");
        card.set_width_request(230);
        self.search_dock.featured.set(Some(&card));
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        let cover = cover_frame(&picture, 96);
        cover.set_halign(gtk::Align::Start);
        self.defer_cover(&track.cover(), &picture);
        card.append(&cover);
        let text = vbox(6);
        text.set_hexpand(true);
        let title = label(&track.title, "search-featured-title");
        title.set_widget_name("search-featured-title");
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_max_width_chars(18);
        let recording = track.clone();
        self.link_track_title(&title, move || Some(recording.clone()));
        text.append(&title);
        let byline = hbox(4);
        byline.append(&label("Трек", "muted"));
        if !track.artist.trim().is_empty() {
            byline.append(&metadata_dot());
            let artist = label(&track.artist, "muted");
            artist.set_widget_name("search-featured-artist");
            artist.set_ellipsize(gtk::pango::EllipsizeMode::End);
            artist.set_max_width_chars(20);
            let recording = track.clone();
            self.link_track_field(&artist, move || Some(recording.clone()), true);
            byline.append(&artist);
        }
        text.append(&byline);
        let play = button("Слушать", Some("media-playback-start-symbolic"), "tonal");
        play.set_halign(gtk::Align::Start);
        let weak = Rc::downgrade(self);
        play.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() { ui.activate_or_toggle(index); }
        });
        text.append(&play);
        card.append(&text);
        card.upcast()
    }

    fn search_track(self: &Rc<Self>, index: usize, track: &Track) -> gtk::Widget {
        let weak_u = Rc::downgrade(self);
        self.track_action_row(index, track, move || {
            let Some(u) = weak_u.upgrade() else { return };
            u.activate_or_toggle(index)
        })
    }

    pub(super) fn track_row_frame(
        self: &Rc<Self>,
        get_track: impl Fn() -> Option<Track> + Clone + 'static,
    ) -> (gtk::Box, gtk::Button, gtk::Picture, gtk::Label) {
        let row = hbox(12);
        let play = material::row_play_button(&row);
        row.append(&play);
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        picture.set_size_request(44, 44);
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.add_css_class("cover");
        row.append(&cover_frame(&picture, 48));
        let texts = vbox(3);
        texts.set_hexpand(true);
        texts.set_valign(gtk::Align::Center);
        let title = label("", "track-title");
        title.set_widget_name("track-row-title");
        title.set_halign(gtk::Align::Start);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        self.link_track_title(&title, get_track.clone());
        texts.append(&title);
        texts.append(&self.metadata_line(get_track));
        row.append(&texts);
        (row, play, picture, title)
    }

    pub(super) fn track_action_row(
        self: &Rc<Self>,
        index: usize,
        track: &Track,
        activate: impl Fn() + 'static,
    ) -> gtk::Widget {
        let recording = track.clone();
        let (row, play, picture, title) = self.track_row_frame(move || Some(recording.clone()));
        row.add_css_class("artist-track");
        title.set_text(&track.title);
        self.defer_cover(&track.cover(), &picture);
        let activate = Rc::new(activate);
        let active = self.current.borrow().as_ref().is_some_and(|current| current.reference == track.reference);
        let state = if active { self.track_row_playback() } else { material::RowPlayback::Idle };
        material::set_row_playback(&play, state);
        {
            let mut rows = self.static_row_plays.borrow_mut();
            rows.retain(|(widget, _)| widget.upgrade().is_some());
            rows.push((play.downgrade(), track.reference.clone()));
        }
        let start = activate.clone();
        play.connect_clicked(move |_| start());
        let like = icon_button("emblem-favorite-symbolic", "Избранное", "flat");
        set_like_icon(&like, track.liked);
        if track.liked { like.add_css_class("liked"); }
        let u = Rc::downgrade(self);
        let recording = track.clone();
        like.connect_clicked(move |button| {
            if let Some(u) = u.upgrade() {
                let liked = !button.has_css_class("liked");
                u.favorite(&recording, liked);
                set_like_icon(button, liked);
                if liked { button.add_css_class("liked"); } else { button.remove_css_class("liked"); }
            }
        });
        row.append(&like);
        let more = icon_button("view-more-symbolic", "Действия с треком", "flat");
        more.add_css_class("row-action");
        let weak_u = Rc::downgrade(self);
        let data = Item::Track(track.clone());
        more.connect_clicked(move |b| {
            let Some(u) = weak_u.upgrade() else { return };
            u.context_item(data.clone(), index, b.upcast_ref(), 0., 0.)
        });
        let duration = label(&track.duration_s.map(time_text).unwrap_or_else(|| "—".into()), "small muted");
        duration.set_xalign(1.);
        duration.set_width_chars(5);
        row.append(&duration);
        row.append(&more);
        let activate_row = gtk::GestureClick::new();
        activate_row.set_button(1);
        activate_row.connect_released(move |_, presses, _, _| {
            if presses == 2 {
                activate();
            }
        });
        row.add_controller(activate_row);
        let click = gtk::GestureClick::new();
        click.set_button(3);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak_u = Rc::downgrade(self);
        let data = Item::Track(track.clone());
        click.connect_pressed(move |g, _, x, y| {
            let Some(u) = weak_u.upgrade() else { return };
            if let Some(anchor) = g.widget() {
                g.set_state(gtk::EventSequenceState::Claimed);
                u.context_item(data.clone(), index, &anchor, x, y);
            }
        });
        row.add_controller(click);
        row.upcast()
    }
}

pub(super) fn set_metadata_line(row: &gtk::Box, artist: &str, album: &str) {
    child(row.upcast_ref(), 0)
        .downcast::<gtk::Label>()
        .unwrap()
        .set_text(artist);
    child(row.upcast_ref(), 1).set_visible(!artist.is_empty() && !album.is_empty());
    child(row.upcast_ref(), 2)
        .downcast::<gtk::Label>()
        .unwrap()
        .set_text(album);
    child(row.upcast_ref(), 2).set_visible(!album.is_empty());
}


pub(super) fn set_link_enabled(label: &gtk::Label, enabled: bool) {
    if enabled {
        label.add_css_class("media-link");
    } else {
        label.remove_css_class("media-link");
        label.remove_css_class("link-hover");
    }
    label.set_cursor_from_name(Some("default"));
    // Plain GtkLabels skip Tab traversal even with focusable set.
    label.set_selectable(enabled);
    label.set_focusable(enabled);
}

pub(super) fn bind_link(label: &gtk::Label, action: impl Fn() + 'static) {
    let hover = gtk::EventControllerMotion::new();
    let update = |event: &gtk::EventControllerMotion, x, y| {
        if let Some(widget) = event.widget() {
            let over = widget.has_css_class("media-link") && click_inside(&widget, x, y);
            widget.set_cursor_from_name(Some(if over { "pointer" } else { "default" }));
            if over { widget.add_css_class("link-hover"); } else { widget.remove_css_class("link-hover"); }
        }
    };
    hover.connect_enter(update);
    hover.connect_motion(update);
    hover.connect_leave(|event| {
        if let Some(widget) = event.widget() { widget.remove_css_class("link-hover"); }
    });
    // Selectable GtkLabels restore the I-beam on press and focus changes.
    // Only these link labels use selection to participate in Tab traversal.
    label.connect_cursor_notify(|label| {
        if label.cursor().and_then(|c| c.name()).as_deref() == Some("text") {
            let pointer = label.has_css_class("link-hover");
            label.set_cursor_from_name(Some(if pointer { "pointer" } else { "default" }));
        }
    });
    label.add_css_class("bounded-link");
    label.add_controller(hover);
    label.set_cursor_from_name(Some("default"));
    let action = Rc::new(action);
    click_on_release(label, { let action = action.clone(); move || action() });
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |event, key, _, _| {
        if event.widget().is_some_and(|w| w.has_css_class("media-link")) && matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space) {
            action();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    label.add_controller(keys);
}

pub(super) fn click_inside(widget: &gtk::Widget, x: f64, y: f64) -> bool {
    if !widget.contains(x, y) {
        return false;
    }
    let Some(label) = widget.downcast_ref::<gtk::Label>() else { return true };
    let (left, top) = label.layout_offsets();
    let scale = f64::from(gtk::pango::SCALE);
    label.layout().xy_to_index(
        ((x - f64::from(left)) * scale) as i32,
        ((y - f64::from(top)) * scale) as i32,
    ).0
}

// Motion across a link does not activate it. GTK capture on interactive labels
// prevents the enclosing track row from interpreting the same press.
pub(super) fn click_on_release(widget: &impl IsA<gtk::Widget>, action: impl Fn() + 'static) {
    let press = Rc::new(Cell::new(None::<(f64, f64)>));
    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_PRIMARY);
    if widget.as_ref().has_css_class("bounded-link") {
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
    }
    let at = press.clone();
    click.connect_pressed(move |gesture, count, x, y| {
        let inside = gesture.widget().is_some_and(|widget| {
            (!widget.has_css_class("bounded-link") || widget.has_css_class("media-link"))
                && click_inside(&widget, x, y)
        });
        at.set((count == 1 && inside).then_some((x, y)));
        if inside {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        }
    });
    let at = press.clone();
    click.connect_stopped(move |_| at.set(None));
    let at = press.clone();
    click.connect_released(move |gesture, _, x, y| {
        let started = at.take();
        if let (Some(widget), Some((start_x, start_y))) = (gesture.widget(), started)
            && click_inside(&widget, x, y)
            && (x - start_x).abs() <= 8.
            && (y - start_y).abs() <= 8.
        {
            action();
        }
    });
    widget.add_controller(click);
    let motion = gtk::EventControllerMotion::new();
    motion.connect_leave(move |_| press.set(None));
    widget.add_controller(motion);
}

impl Ui {
    pub(super) fn search_results(&self, v: &Value, mut items: Vec<Item>) -> Vec<Item> {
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
            let mut tracks = if self.search_kind.selected() == 4 {
                vec![]
            } else {
                items
                    .into_iter()
                    .filter_map(|item| match item {
                        Item::Track(t) => Some(t),
                        _ => None,
                    })
                    .collect()
            };
            search_dock::merge_library(&mut tracks, v);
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
        items.extend(
            v["collections"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    let (path, sub) = search_dock::collection_route(c)?;
                    Some(Item::Card {
                        title: text(c, "title"),
                        sub: sub.into(),
                        path,
                        cover: text(c, "cover_url"),
                    })
                }),
        );
        if self.search_scope.selected() == 0 {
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
        items
    }
}

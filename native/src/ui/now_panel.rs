use super::*;

pub(super) struct NowPanel {
    pub(super) panel: gtk::Box,
    pub(super) panel_revealer: gtk::Revealer,
    pub(super) right_width: i32,
    pub(super) right_handle: gtk::Box,
    pub(super) right_drag: gtk::GestureDrag,
    pub(super) panel_stack: gtk::Stack,
    pub(super) panel_stage: motion::Stage,
    pub(super) panel_tabs: Vec<(gtk::ToggleButton, &'static str)>,
    pub(super) queue_panel: gtk::Box,
    pub(super) history_panel: gtk::Box,
    pub(super) now_title: gtk::Label,
    pub(super) now_artist: gtk::Label,
    pub(super) now_album: gtk::Label,
    pub(super) now_separator: gtk::Box,
    pub(super) now_picture: gtk::Picture,
    pub(super) now_symbol: gtk::Label,
    pub(super) now_lyrics: lyric_display::NowLyrics,
    pub(super) now_artist_card: artist_preview::ArtistCard,
    pub(super) like_button: gtk::Button,
    pub(super) source_icon: gtk::Label,
    pub(super) source_label: gtk::Label,
    pub(super) source_downloading: gtk::DrawingArea,
    pub(super) source_button: gtk::Button,
    pub(super) about_track: gtk::Button,
}

pub(super) fn build(body: &gtk::Box) -> NowPanel {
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

    NowPanel {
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
    }
}

pub(super) fn bind(ui: &Rc<Ui>, source_button: gtk::Button, about_track: gtk::Button) {
    {
        let weak = Rc::downgrade(ui);
        ui.now_picture.connect_scale_factor_notify(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.refresh_player_cover();
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.library_toggle.connect_toggled(move |b| {
            let Some(u) = weak.upgrade() else { return };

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
        let weak = Rc::downgrade(ui);
        source_button.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };

            if let Some(t) = u.current.borrow().clone() {
                u.source_dialog(&t);
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        about_track.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };

            if let Some(t) = u.current.borrow().clone() {
                u.open_track_info(t);
            }
        });
    }
    {
        let u = ui;
        let weak = Rc::downgrade(u);
        u.now_artist_card.button.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };
            let track = u.current.borrow().clone();
            if let Some(t) = track {
                details::show_artist(&u.window, u.api.clone(), t.artist);
            }
        });
        let weak = Rc::downgrade(u);
        u.now_artist_card.open.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };
            let track = u.current.borrow().clone();
            if let Some(track) = track {
                u.capture_navigation_source(&u.now_artist_card.widget);
                u.open_artist(&track);
            }
        });
        let weak = Rc::downgrade(u);
        u.now_artist_card.widget.connect_map(move |_| {
            if let Some(u) = weak.upgrade()
                && let Some(track) = u.current.borrow().as_ref()
            {
                u.now_artist_card.populate(&u, track);
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.panel_button.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };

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
        let weak = Rc::downgrade(ui);
        ui.panel_stack.connect_visible_child_notify(move |stack| {
            let Some(u) = weak.upgrade() else { return };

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
    for (button, name) in &ui.panel_tabs {
        let name = name.clone();
        let weak = Rc::downgrade(ui);
        button.connect_toggled(move |b| {
            let Some(u) = weak.upgrade() else { return };

            if b.is_active() && u.panel_stack.visible_child_name().as_deref() != Some(&name) {
                u.select_panel(&name);
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.now_lyrics.widget().connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade()
                && let Some(track) = ui.current.borrow().clone()
            {
                ui.open_details(track);
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.like_button.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };

            let t = u.current.borrow().clone();
            if let Some(t) = t {
                u.favorite(&t, !t.liked);
            }
        });
    }
}

impl Ui {
    pub(super) fn receive_now_metadata(self: &Rc<Self>, generation: u64, metadata: Option<Track>) {
        if generation == self.source_request.generation()
            && let Some(metadata) = metadata
            && let Some(track) = self.current.borrow_mut().as_mut()
        {
            if let Some(title) = metadata
                .album_title
                .filter(|title| !title.trim().is_empty())
            {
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
}

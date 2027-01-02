use super::*;

pub(super) struct PlayerBar {
    pub(super) player_bar: gtk::Box,
    pub(super) mini_picture: gtk::Picture,
    pub(super) mini_title: gtk::Label,
    pub(super) mini_artist: gtk::Label,
    pub(super) mini_album: gtk::Label,
    pub(super) mini_like: gtk::Button,
    pub(super) lyrics: gtk::Button,
    pub(super) previous: gtk::Button,
    pub(super) next: gtk::Button,
    pub(super) play_button: gtk::Button,
    pub(super) play_face: material::TransportFace,
    pub(super) repeat_player: gtk::Button,
    pub(super) repeat_icon: gtk::Label,
    pub(super) shuffle_player: gtk::ToggleButton,
    pub(super) volume: gtk::Scale,
    pub(super) seek: gtk::Scale,
    pub(super) playback_timeline: timeline::Timeline,
    pub(super) position: gtk::Label,
    pub(super) duration: gtk::Label,
}

pub(super) fn build(root: &gtk::Box) -> PlayerBar {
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
    mini_album
        .bind_property("visible", &mini_separator, "visible")
        .build();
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
    let material::TrackControls {
        row: track_controls,
        previous,
        play: play_button,
        next,
        face: play_face,
    } = material::TrackControls::new("player");
    let shuffle_player = gtk::ToggleButton::new();
    material::transport_mode_icon(
        shuffle_player.upcast_ref(),
        "media-playlist-shuffle-symbolic",
    );
    shuffle_player.set_widget_name("player-shuffle");
    set_action_label(shuffle_player.upcast_ref(), "Перемешивание выключено");
    let repeat_player = gtk::Button::new();
    let repeat_icon =
        material::transport_mode_icon(&repeat_player, "media-playlist-repeat-symbolic");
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

    PlayerBar {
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
    }
}

pub(super) fn bind(
    ui: &Rc<Ui>,
    previous: &gtk::Button,
    next: &gtk::Button,
    repeat_icon: gtk::Label,
) {
    {
        let weak = Rc::downgrade(ui);
        ui.mini_like.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };

            if let Some(t) = u.current.borrow().clone() {
                u.favorite(&t, !t.liked);
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.lyrics_button.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };

            if let Some(track) = u.current.borrow().clone() {
                u.open_details(track);
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.repeat_button.connect_clicked(move |b| {
            let Some(u) = weak.upgrade() else { return };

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
            set_action_label(
                b,
                match mode {
                    1 => "Повтор всей очереди",
                    2 => "Повтор трека",
                    _ => "Повтор выключен",
                },
            );
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.shuffle_button.connect_toggled(move |b| {
            let Some(u) = weak.upgrade() else { return };

            set_action_label(
                b.upcast_ref(),
                if b.is_active() {
                    "Перемешивание включено"
                } else {
                    "Перемешивание выключено"
                },
            );
            u.set_shuffle(b.is_active());
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.play_button.connect_clicked(move |button| {
            let Some(u) = weak.upgrade() else { return };

            if button.is_sensitive() {
                u.toggle_play();
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        previous.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };

            if u.player.number("time-pos") > 3. {
                u.seek_to(0.);
            } else if u.index.get() > 0 {
                u.advance_to(u.index.get() - 1, false);
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        next.connect_clicked(move |_| {
            let Some(u) = weak.upgrade() else { return };
            u.next(false)
        });
    }
    {
        let weak = Rc::downgrade(ui);
        ui.volume_control.connect_value_changed(move |s| {
            let Some(u) = weak.upgrade() else { return };
            u.player.set("volume", &s.value().to_string())
        });
    }
    ui.install_seek();
    ui.apply_seek_step();
}

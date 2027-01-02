use super::*;

pub(super) fn install(ui: &Rc<Ui>) {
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
    let weak = Rc::downgrade(ui);
    glib::spawn_future_local(async move {
        while let Ok((cmd, reply)) = rx.recv().await {
            let Some(u) = weak.upgrade() else { break };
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
            value["resolving"] = json!(u.source_request.paused().is_some());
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
